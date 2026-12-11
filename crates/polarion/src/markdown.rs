//! Work item descriptions as Markdown (feature `markdown`), converted by [`polarion_markdown`].
//!
//! Diagrams are attached to the work item as images named after a hash of their source, and the
//! description shows them (`workitemimg:<attachment id>`): mermaid's as SVG files
//! (`mermaid-<hash>.svg`, rendered by [`polarion_markdown::mermaid`]), those of a language the
//! caller configured ([`Renderers`]) as `<language>-<hash>.<svg|png>`, rendered by its
//! [`DiagramRenderer`] and then sanitized or checked here. Writing renders and uploads only the
//! diagrams that have no attachment yet, renders all of them before it changes anything, and
//! (when it replaces the description) deletes the diagram attachments only the old description
//! showed. Reading fetches the images of the diagrams the description shows and turns them back
//! into fenced blocks (```` ```mermaid ````, ```` ```d2 ````, …): each image carries its source.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use polarion_markdown::diagram::{self, Diagram, DiagramFormat, MERMAID, png};
use polarion_markdown::mermaid::{self, MermaidError};
use polarion_markdown::{
    self as md, DiagramAttachments, DiagramKind, DiagramKinds, DiagramSources, ImageAttachments,
    ImagePaths, RawHtml, Syntaxes, ToHtmlOptions, ToMarkdownOptions, WorkItemIds,
};
use serde::Serialize;

use crate::error::{Error, Result};
use crate::items::WorkItems;
use crate::model::{Attachment, Text, WorkItem};
use crate::query::Fields;
use crate::uri::ItemRef;
use crate::write::WorkItemUpdate;

/// The title of the mermaid diagram attachments (a kind's are [`DiagramKind::title`]).
const DIAGRAM_TITLE: &str = "Mermaid diagram";

/// Longest first line of a diagram quoted in messages, in characters.
const QUOTED_LINE: usize = 60;

/// The widest and the highest PNG a renderer may return, in pixels.
const MAX_PNG_SIDE: u32 = 16_384;

/// Renders the diagrams of the languages an operator configured ([`DiagramKind`]): an external
/// program, typically ([`Renderers`]). This library never runs one itself.
///
/// The bytes returned are the image in the kind's format ([`DiagramKind::format`]), as the
/// program wrote it: the library sanitizes an SVG with the kind's policy
/// ([`polarion_markdown::diagram::sanitize_svg`]), checks a PNG's structure and size, and embeds
/// the source itself, so a renderer cannot skip either. It is called synchronously from the
/// async write, one diagram after the other, and blocks the calling thread until it returns.
pub trait DiagramRenderer: Send + Sync + fmt::Debug {
    /// Render the (normalized) source of a diagram of this kind. `deadline` is when the time
    /// budget of the write ([`RenderLimits::per_write`]) runs out, the time waited for a slot
    /// included: return [`RenderError::Timeout`] by then.
    fn render(
        &self,
        kind: &DiagramKind,
        source: &str,
        deadline: Instant,
    ) -> std::result::Result<Vec<u8>, RenderError>;
}

/// Why a diagram could not be rendered. The messages are shown to whoever writes the Markdown:
/// they must not quote what the program printed unless the operator allows it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RenderError {
    /// The renderer does not accept the source.
    #[error("{0}")]
    Invalid(String),
    /// The source or the image is larger than a limit allows, or the write renders more
    /// diagrams than it may ([`RenderLimits`]).
    #[error("{0}")]
    TooLarge(String),
    /// The renderer took too long, or the write's time budget is used up.
    #[error("{0}")]
    Timeout(String),
    /// There is no renderer: none configured, the program cannot be started, or (mermaid) the
    /// build leaves rendering out.
    #[error("{0}")]
    Unavailable(String),
    /// The renderer failed: its exit code, if it has one, and what it printed, when that may be
    /// shown.
    #[error("{}", failure(*.code, .stderr.as_deref()))]
    Failed {
        code: Option<i32>,
        stderr: Option<String>,
    },
    /// The image is refused: an SVG the sanitizer cannot make safe or that is not well-formed, a
    /// PNG whose structure or size is wrong.
    #[error("{0}")]
    Unsafe(String),
}

/// The message of [`RenderError::Failed`].
fn failure(code: Option<i32>, stderr: Option<&str>) -> String {
    let mut message = match code {
        Some(code) => format!("the renderer failed with exit code {code}"),
        None => "the renderer failed".to_owned(),
    };
    if let Some(stderr) = stderr.map(str::trim).filter(|s| !s.is_empty()) {
        message.push_str(": ");
        message.push_str(stderr);
    }
    message
}

impl From<MermaidError> for RenderError {
    fn from(error: MermaidError) -> RenderError {
        match error {
            MermaidError::Invalid(message) => RenderError::Invalid(message),
            MermaidError::TooLarge(message) => RenderError::TooLarge(message),
            MermaidError::Panicked(message) => RenderError::Failed {
                code: None,
                stderr: Some(message),
            },
            other => RenderError::Unavailable(other.to_string()),
        }
    }
}

/// The bounds of the diagrams one write renders with a [`DiagramRenderer`] (mermaid's have
/// limits of their own, [`polarion_markdown::mermaid::render_svg`]). Each is checked before
/// every render, the sizes also after it; past one, the diagram (and every one after it) is not
/// rendered: the write fails, or with [`MarkdownWriteOptions::allow_unrendered`] writes it as a
/// code block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderLimits {
    /// The time all renders of one write may take together, waiting for the renderer included
    /// (default: 60 s).
    pub per_write: Duration,
    /// How many diagrams one write may render (default: 50); those with an attachment are not
    /// rendered and do not count.
    pub max_diagrams: usize,
    /// The largest image a render may return, in bytes (default: 10 MiB).
    pub max_output_bytes: usize,
    /// The size of all images one write renders together, in bytes (default: 32 MiB): they are
    /// held until they are uploaded.
    pub max_write_bytes: usize,
}

impl Default for RenderLimits {
    fn default() -> Self {
        Self {
            per_write: Duration::from_secs(60),
            max_diagrams: 50,
            max_output_bytes: 10 << 20,
            max_write_bytes: 32 << 20,
        }
    }
}

/// The diagram languages besides mermaid a write renders ([`MarkdownWriteOptions::diagrams`]):
/// their kinds, the renderer of them all, and the limits. Default: none.
///
/// Two values are equal when their kinds and limits are and they share the renderer (the same
/// [`Arc`]) or both have none.
#[derive(Clone, Default)]
pub struct Renderers {
    /// The languages: a block of one of them is a diagram ([`DiagramKind`]). Without a renderer,
    /// a new diagram cannot be rendered ([`RenderError::Unavailable`]); one that has its
    /// attachment is still shown from it.
    pub kinds: DiagramKinds,
    pub renderer: Option<Arc<dyn DiagramRenderer>>,
    pub limits: RenderLimits,
}

impl Renderers {
    /// These kinds, rendered by `renderer`, with the default limits.
    pub fn new(kinds: DiagramKinds, renderer: Arc<dyn DiagramRenderer>) -> Renderers {
        Renderers {
            kinds,
            renderer: Some(renderer),
            limits: RenderLimits::default(),
        }
    }
}

impl PartialEq for Renderers {
    fn eq(&self, other: &Renderers) -> bool {
        self.kinds == other.kinds
            && self.limits == other.limits
            && match (&self.renderer, &other.renderer) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

// `Arc::ptr_eq` is reflexive.
impl Eq for Renderers {}

impl fmt::Debug for Renderers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Renderers")
            .field("kinds", &self.kinds.languages().collect::<Vec<_>>())
            .field("renderer", &self.renderer)
            .field("limits", &self.limits)
            .finish()
    }
}

/// Options of [`WorkItems::description_markdown`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkdownReadOptions {
    /// Formatting Markdown cannot express (colors, fonts, alignment, merged cells, ...): kept as
    /// inline HTML (default), so writing the Markdown back restores it, or dropped.
    pub raw_html: RawHtml,
    /// The ids that writing the Markdown back links (use the same value for both): a link to
    /// such an id is read as the plain id; another one stays its span (keep mode) or becomes its
    /// id as text (drop mode). `None`: the ids with the work item's own prefix (`MP` for `MP-42`).
    pub work_items: Option<WorkItemIds>,
    /// The diagram languages besides mermaid (default: none; use the kinds of
    /// [`MarkdownWriteOptions::diagrams`]): an image of an attachment named as one of theirs
    /// (`<language>-<hash>.<svg|png>`) that carries its source becomes a fenced block of that
    /// language. Without its kind it stays an image.
    pub diagrams: DiagramKinds,
}

/// Options of [`WorkItems::set_description_markdown`] and
/// [`WorkItems::append_description_markdown`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownWriteOptions {
    /// Which `PREFIX-123` ids in the text become work item links. `None` (default): the ids with
    /// the work item's own prefix (`MP` for `MP-42`), so `UTF-8` and the ids of other projects
    /// stay text.
    pub work_items: Option<WorkItemIds>,
    /// Highlight fenced code that names its language (needs the feature `highlight`; default:
    /// on).
    pub highlight: bool,
    /// The grammars code is highlighted with (default: the built-in ones). Custom grammars need
    /// the feature `custom-syntaxes`; whoever builds the options loads them
    /// ([`polarion_markdown::Syntaxes::with_sublime_syntaxes`]), as this library reads no files.
    pub syntaxes: Syntaxes,
    /// Keep the diagram attachments the old description showed and the new one does not
    /// (default: they are deleted). Appending never deletes.
    pub keep_orphans: bool,
    /// Write a diagram that cannot be rendered as a code block, with a warning, instead of
    /// failing (default: off).
    pub allow_unrendered: bool,
    /// Images of the Markdown to show from attachments of the work item (default: none): each is
    /// attached unless the work item already has an attachment with the same content.
    pub images: Vec<LocalImage>,
    /// The diagram languages besides mermaid and their renderer (default: none): a block of one
    /// of them becomes the image of an attachment, as a mermaid block does. Whoever builds the
    /// options configures them, as this library runs no programs.
    pub diagrams: Renderers,
}

/// An image of the Markdown and its content (see [`MarkdownWriteOptions::images`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalImage {
    /// The image's source as [`polarion_markdown::image_urls`] returns it for the Markdown.
    pub url: String,
    /// The file name to attach it under.
    pub file_name: String,
    pub data: Vec<u8>,
}

impl Default for MarkdownWriteOptions {
    fn default() -> Self {
        Self {
            work_items: None,
            highlight: true,
            syntaxes: Syntaxes::default(),
            keep_orphans: false,
            allow_unrendered: false,
            images: Vec::new(),
            diagrams: Renderers::default(),
        }
    }
}

/// The result of writing a work item's description as Markdown (set or append).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct MarkdownUpdate {
    /// Whether the description was written; `false` when it already was this HTML, or there was
    /// nothing to append.
    pub updated: bool,
    /// The diagrams of the Markdown (mermaid's and those of [`MarkdownWriteOptions::diagrams`]),
    /// in document order, each once.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagrams: Vec<DiagramAttachment>,
    /// The images shown from attachments ([`MarkdownWriteOptions::images`]), in the order given.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    /// Ids of the diagram attachments deleted because the description no longer shows them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deleted: Vec<String>,
    /// Diagrams written as code blocks, attachments that could not be deleted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// A diagram of written Markdown, and the attachment that shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct DiagramAttachment {
    /// `mermaid-<hash>.svg` or `<language>-<hash>.<svg|png>`, the hash covering the diagram's
    /// source.
    pub file_name: String,
    /// The diagram's language: `mermaid` or a configured kind's (lowercase).
    pub language: String,
    /// The id of the attachment the description shows; none when the diagram was written as a
    /// code block (see the warnings).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment: Option<String>,
    /// Uploaded by this call; `false`: an existing attachment was reused (or none was written).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub uploaded: bool,
}

/// An image of written Markdown, and the attachment that shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ImageAttachment {
    /// The image's source in the Markdown.
    pub url: String,
    /// The id of the attachment the description shows.
    pub attachment: String,
    /// Uploaded by this call; `false`: an attachment with the same content was reused.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub uploaded: bool,
}

/// A description as Markdown with the images it shows ([`WorkItems::description_markdown_export`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkdownExport {
    /// The work item's id, when the reference or the server gave one.
    pub id: Option<String>,
    /// The Markdown; the exported images have their `path` as source.
    pub markdown: String,
    /// The image attachments the description shows, each once.
    pub images: Vec<ExportedImage>,
    /// Images that could not be fetched: they keep their `workitemimg:` source.
    pub warnings: Vec<String>,
}

/// An image attachment a description shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedImage {
    /// The source the Markdown names it by: the image folder, `/`, and a file name made of the
    /// attachment id (only `A-Z a-z 0-9 . _ -`, anything else as `_`).
    pub path: String,
    /// The attachment's id.
    pub attachment: String,
    pub data: Vec<u8>,
}

impl<'a> WorkItems<'a> {
    /// The description as Markdown.
    ///
    /// Images of the work item's diagram attachments (`mermaid-<hash>.svg`, and
    /// `<language>-<hash>.<svg|png>` of the kinds in [`MarkdownReadOptions::diagrams`], as
    /// [`WorkItems::set_description_markdown`] writes them) become fenced blocks of their
    /// language again, from the source their image carries; one whose embedded language is not
    /// that of its file name stays an image. Each is fetched with `getAttachment`, which
    /// needs Polarion 3.20.1 or later: when the server answers with a SOAP fault, that diagram
    /// stays an image, and when the fault says the server does not know the operation, so do
    /// the others (they are not asked for). Only the work item's own attachments count:
    /// `workitemimg:` images and `/wi-attachment/` URLs of this work item. A `text/plain`
    /// description is read as text (without line breaks at its start and white space at its end).
    pub async fn description_markdown(
        &self,
        item: &ItemRef,
        options: &MarkdownReadOptions,
    ) -> Result<String> {
        let fetched = self.get_fields(item, &description_fields()).await?;
        let html = description_html(&fetched);
        let sources = self
            .diagram_sources(item, &html, &fetched, &options.diagrams)
            .await?;
        let options = ToMarkdownOptions {
            raw_html: options.raw_html,
            work_items: links(options.work_items.as_ref(), item, &fetched),
        };
        Ok(md::to_markdown_with_diagrams(&html, &options, &sources))
    }

    /// [`WorkItems::description_markdown`] together with the images the description shows.
    ///
    /// Every image of an attachment of this work item (a `workitemimg:` image or a
    /// `/wi-attachment/` URL of this work item) is fetched with `getAttachment` and written in
    /// the Markdown as `<image_dir>/<file name>` (see [`ExportedImage::path`]); with an empty
    /// `image_dir`, as the file name alone. Diagrams that become fenced blocks are not among the
    /// images; those of a language without its kind in [`MarkdownReadOptions::diagrams`] are.
    /// An image the server answers with a SOAP fault for keeps its source and is named in the
    /// warnings; when the fault says the server does not know the operation (before Polarion
    /// 3.20.1), the remaining images are not asked for.
    ///
    /// Writing the Markdown back with these images as [`MarkdownWriteOptions::images`] shows the
    /// same attachments without uploading them again.
    pub async fn description_markdown_export(
        &self,
        item: &ItemRef,
        options: &MarkdownReadOptions,
        image_dir: &str,
    ) -> Result<MarkdownExport> {
        let fetched = self.get_fields(item, &description_fields()).await?;
        let html = description_html(&fetched);
        let sources = self
            .diagram_sources(item, &html, &fetched, &options.diagrams)
            .await?;
        let listed = attachment_ids(&fetched.attachments);
        let own_url = own_attachment_url(item, &fetched);

        let mut paths = ImagePaths::new();
        let mut images: Vec<ExportedImage> = Vec::new();
        let mut warnings = Vec::new();
        // Attachments asked for that the server did not return.
        let mut failed: BTreeSet<String> = BTreeSet::new();
        let mut unknown = false;
        for (src, id) in md::image_refs(&html) {
            let own = src.to_ascii_lowercase().starts_with("workitemimg:")
                || own_url
                    .as_ref()
                    .is_some_and(|url| src.contains(url.as_str()));
            if !own || !listed.contains(&id) || sources.contains_key(&id) || failed.contains(&id) {
                continue;
            }
            if let Some(image) = images.iter().find(|i| i.attachment == id) {
                paths.insert(src, image.path.clone());
                continue;
            }
            if unknown {
                continue;
            }
            match self.attachment(item, &id).await {
                Ok(data) => {
                    let name = safe_file_name(&id, images.iter().map(|i| file_of(&i.path)));
                    let path = if image_dir.is_empty() {
                        name
                    } else {
                        format!("{image_dir}/{name}")
                    };
                    paths.insert(src, path.clone());
                    images.push(ExportedImage {
                        path,
                        attachment: id,
                        data,
                    });
                }
                Err(Error::Soap(polarion_soap::Error::Fault { message, .. })) => {
                    if unknown_operation(&message) {
                        unknown = true;
                        warnings.push(format!(
                            "the server cannot return attachments (getAttachment needs Polarion \
                             3.20.1 or later): the image {id} and any after it keep their \
                             `workitemimg:` source"
                        ));
                    } else {
                        warnings.push(format!(
                            "the image {id} could not be fetched and keeps its source: {message}"
                        ));
                    }
                    failed.insert(id);
                }
                Err(e) => return Err(e),
            }
        }
        let options = ToMarkdownOptions {
            raw_html: options.raw_html,
            work_items: links(options.work_items.as_ref(), item, &fetched),
        };
        Ok(MarkdownExport {
            id: item.id.clone().or_else(|| fetched.id.clone()),
            markdown: md::to_markdown_with_images(&html, &options, &sources, &paths),
            images,
            warnings,
        })
    }

    /// The sources of the diagram attachments of the work item the description shows (mermaid's
    /// and the kinds'), by attachment id, read from their images: each only when the language
    /// embedded is the one of its file name.
    async fn diagram_sources(
        &self,
        item: &ItemRef,
        html: &str,
        fetched: &WorkItem,
        kinds: &DiagramKinds,
    ) -> Result<DiagramSources> {
        let listed = attachment_ids(&fetched.attachments);
        let shown: Vec<String> = own_diagram_refs(html, item, fetched, kinds)
            .into_iter()
            .filter(|id| listed.contains(id))
            .collect();
        let mut sources = DiagramSources::new();
        for id in shown {
            match self.attachment(item, &id).await {
                Ok(data) => {
                    let language = diagram::language_of_file(md::attachment_file_name(&id), kinds);
                    let source = diagram::source_of_attachment(&data)
                        .filter(|source| Some(source.language.as_str()) == language);
                    if let Some(source) = source {
                        sources.insert(id, source);
                    }
                }
                // The diagram stays an image. Servers before 3.20.1 do not know `getAttachment`:
                // asking for the other diagrams would only fail again.
                Err(Error::Soap(polarion_soap::Error::Fault { message, .. })) => {
                    if unknown_operation(&message) {
                        break;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(sources)
    }

    /// The attachment of the work item that has the content of an image, if any: among the
    /// listed attachments of the same length, the one whose id is the file name of the image
    /// first, then those with its file name, then the others. A SOAP fault means it cannot be
    /// compared.
    async fn same_content(
        &self,
        item: &ItemRef,
        listed: &[Attachment],
        image: &LocalImage,
    ) -> Result<Option<String>> {
        let length = i64::try_from(image.data.len()).ok();
        let mut candidates: Vec<(u8, &str)> = listed
            .iter()
            .filter(|a| a.length.is_none() || a.length == length)
            .filter_map(|a| {
                let id = a.id.as_deref()?;
                let rank = if id == image.file_name {
                    0
                } else if named(a, &image.file_name) {
                    1
                } else {
                    2
                };
                Some((rank, id))
            })
            .collect();
        candidates.sort_by_key(|(rank, _)| *rank);
        for (_, id) in candidates {
            match self.attachment(item, id).await {
                Ok(data) if data == image.data => return Ok(Some(id.to_owned())),
                Ok(_) => {}
                Err(Error::Soap(polarion_soap::Error::Fault { message, .. })) => {
                    if unknown_operation(&message) {
                        break;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    /// Replace the description with Markdown, converted to Polarion's rich text (HTML).
    ///
    /// `PREFIX-123` ids in the text become work item links as
    /// [`MarkdownWriteOptions::work_items`] says; by default the ids with the work item's own
    /// prefix.
    ///
    /// Mermaid blocks are shown as images of SVG attachments named after a hash of their source
    /// (`mermaid-<hash>.svg`, titled `Mermaid diagram`), and so are the blocks of the languages
    /// in [`MarkdownWriteOptions::diagrams`] (`<language>-<hash>.<svg|png>`, titled with their
    /// kind's title, [`DiagramKind::title`]):
    /// - A diagram that has an attachment of that name (and, for a kind, of that title) is shown
    ///   from it (the one the old description shows, else the newest); it is neither rendered
    ///   nor uploaded again.
    /// - The others are rendered (mermaid with the feature `mermaid`, a kind by the
    ///   [`DiagramRenderer`], within the [`RenderLimits`]) and uploaded. A kind's image is
    ///   checked first: an SVG is sanitized with the kind's policy and must then be well-formed,
    ///   a PNG must have a valid chunk structure and at most 16384 × 16384 pixels; the source is
    ///   embedded in it. All of them are rendered before anything is changed: a diagram that
    ///   cannot be rendered fails the call with [`Error::Invalid`] and nothing is written, unless
    ///   [`MarkdownWriteOptions::allow_unrendered`] is set, which writes it as a code block with
    ///   a warning. Without the feature `mermaid` every new mermaid diagram is written as a code
    ///   block, with a warning.
    /// - Afterwards, the work item's diagram attachments the old description showed and the new
    ///   one does not are deleted, unless [`MarkdownWriteOptions::keep_orphans`] is set:
    ///   mermaid's, and a kind's that have its title (an attachment of another title is someone
    ///   else's). A failed delete is a warning: the description is written by then. Only the old
    ///   description counts, so later calls do not delete such an attachment either (nor one
    ///   left over when the reply to the update was lost): it has to be deleted by hand. Shown
    ///   means a `workitemimg:` image or a `/wi-attachment/` URL of this work item, not an
    ///   attachment of another work item that has the same id.
    ///
    /// A description that already is this HTML is not written again (`updated: false`).
    ///
    /// The reads and the rendering come first. Then the uploads, then the update and the deletes;
    /// each of the two steps of more than one write runs as one transaction in a Polarion session
    /// of its own. Two steps, because Polarion does not list an attachment uploaded in a
    /// transaction until it is committed, and the description needs the new attachments' ids. A
    /// call that fails in the second step leaves the uploaded diagrams behind, not shown; a later
    /// write of the same diagrams shows them instead of uploading them again. A delete that fails
    /// stays a warning, as said above.
    ///
    /// Images ([`MarkdownWriteOptions::images`]): each image of the Markdown named there is shown
    /// from an attachment of the work item. An attachment that already has the content of the
    /// image (same length, then compared with `getAttachment`) is reused; the others are
    /// uploaded with the diagrams, under the file name of the image (titled with it). Two
    /// images with the same file name and different content are refused before anything is
    /// written. Image attachments are never deleted, whatever the old description showed.
    ///
    /// Rendering blocks the calling thread until it is done: for mermaid, milliseconds for a
    /// typical diagram, up to a second for a large one (see
    /// [`polarion_markdown::mermaid::render_svg`]); for a kind, as long as its renderer takes,
    /// at most [`RenderLimits::per_write`] in all if it keeps the deadline.
    pub async fn set_description_markdown(
        &self,
        item: &ItemRef,
        markdown: &str,
        options: &MarkdownWriteOptions,
    ) -> Result<MarkdownUpdate> {
        self.write_markdown(item, markdown, options, false).await
    }

    /// Append Markdown to the description as a new paragraph. As
    /// [`WorkItems::set_description_markdown`], except that no attachment is deleted.
    ///
    /// A `text/plain` description is converted to HTML first. Blank Markdown changes nothing
    /// (`updated: false`) and sends nothing.
    ///
    /// The description is read, extended and written back: a change another user makes in
    /// between is lost.
    pub async fn append_description_markdown(
        &self,
        item: &ItemRef,
        markdown: &str,
        options: &MarkdownWriteOptions,
    ) -> Result<MarkdownUpdate> {
        self.write_markdown(item, markdown, options, true).await
    }

    /// Set (`append` false) or append the description: read the description and the
    /// attachments, render the new diagrams, upload them, read their ids, write the HTML, and
    /// (when setting) delete the diagram attachments no longer shown.
    async fn write_markdown(
        &self,
        item: &ItemRef,
        markdown: &str,
        options: &MarkdownWriteOptions,
        append: bool,
    ) -> Result<MarkdownUpdate> {
        // Before anything else, the first read included: a refused write sends nothing.
        self.writable("updateWorkItem", item)?;
        if append && markdown.trim().is_empty() {
            return Ok(MarkdownUpdate::default());
        }
        let renderers = &options.diagrams;
        let kinds = &renderers.kinds;
        let diagrams = diagram::diagrams(markdown, kinds);
        let fetched = self.get_fields(item, &description_fields()).await?;
        let old = description_html(&fetched);
        let shown_before = own_diagram_refs(&old, item, &fetched, kinds);
        let attachments = existing(&fetched.attachments, &diagrams, &shown_before, kinds);

        // Every diagram without an attachment is rendered before the first write.
        let mut warnings = Vec::new();
        let mut uploads: Vec<Upload> = Vec::new();
        let mut budget = Budget::new(renderers.limits);
        for diagram in &diagrams {
            if attachments.contains_key(&diagram.file_name) {
                continue;
            }
            let rendered = if diagram.language == MERMAID {
                match mermaid::render_svg(&diagram.source) {
                    Ok(svg) => Ok((svg.into_bytes(), DIAGRAM_TITLE)),
                    Err(e @ MermaidError::Disabled) => {
                        warnings.push(format!(
                            "mermaid diagram ({}) is written as a code block: {e}",
                            first_line(&diagram.source)
                        ));
                        continue;
                    }
                    Err(e) => Err(RenderError::from(e)),
                }
            } else {
                // `diagrams` found it by its kind, so the kind is there.
                match kinds.get(&diagram.language) {
                    Some(kind) => render(renderers, kind, diagram, &mut budget)
                        .map(|data| (data, kind.title())),
                    None => Err(RenderError::Unavailable(format!(
                        "{} is no configured diagram language",
                        diagram.language
                    ))),
                }
            };
            match rendered {
                Ok((data, title)) => uploads.push(Upload {
                    file_name: diagram.file_name.clone(),
                    title: title.to_owned(),
                    data,
                }),
                Err(e) => warnings.push(unrendered(diagram, &e, options.allow_unrendered)?),
            }
        }
        // The diagrams this call uploads (images may have file names of their own).
        let rendered: BTreeSet<String> = uploads.iter().map(|u| u.file_name.clone()).collect();

        // The images: the attachment that has the content of each, else the name to upload it
        // under. All of it is read and checked before the first write.
        let mut images = ImageAttachments::new();
        let mut new_images: BTreeMap<String, String> = BTreeMap::new();
        for image in &options.images {
            if let Some(id) = self.same_content(item, &fetched.attachments, image).await? {
                images.insert(image.url.clone(), id);
                continue;
            }
            let file_name = upload_name(image, &fetched.attachments);
            match uploads.iter().find(|u| u.file_name == file_name) {
                Some(upload) if upload.data == image.data => {}
                Some(_) => {
                    return Err(Error::Invalid(format!(
                        "two different images would be attached as {file_name}: rename one of them"
                    )));
                }
                None => uploads.push(Upload {
                    file_name: file_name.clone(),
                    title: file_name.clone(),
                    data: image.data.clone(),
                }),
            }
            new_images.insert(image.url.clone(), file_name);
        }

        let mut plan = Plan {
            item: item.clone(),
            markdown: markdown.to_owned(),
            html_options: ToHtmlOptions {
                work_items: links(options.work_items.as_ref(), item, &fetched),
                highlight: options.highlight,
                syntaxes: options.syntaxes.clone(),
                diagrams: kinds.clone(),
            },
            old,
            append,
            prune: !append && !options.keep_orphans,
            shown_before,
            prunable: own_diagrams(&fetched.attachments, kinds),
            uploads,
            attachments,
            images,
        };
        let uploaded: BTreeSet<String> = plan.uploads.iter().map(|u| u.file_name.clone()).collect();
        if !plan.uploads.is_empty() {
            let uploads = std::mem::take(&mut plan.uploads);
            let target = item.clone();
            self.polarion
                .atomic("createAttachment", uploads.len(), move |p| async move {
                    let items = p.items();
                    for upload in &uploads {
                        items
                            .add_attachment(&target, &upload.file_name, &upload.title, &upload.data)
                            .await?;
                    }
                    Ok(())
                })
                .await?;
            // Committed, so listed. `createAttachment` returns nothing; the ids are
            // `<counter>-<file name>`.
            let listed = self
                .get_fields(item, &Fields::new(["attachments"]))
                .await?
                .attachments;
            let mut ids: BTreeMap<&String, String> = BTreeMap::new();
            for file_name in &uploaded {
                let id =
                    newest(listed.iter().filter(|a| named(a, file_name))).ok_or_else(|| {
                        Error::Invalid(format!(
                            "{file_name} was uploaded to {item} but is not among its attachments"
                        ))
                    })?;
                ids.insert(file_name, id);
            }
            for diagram in diagrams.iter().filter(|d| rendered.contains(&d.file_name)) {
                if let Some(id) = ids.get(&diagram.file_name) {
                    plan.attachments
                        .insert(diagram.file_name.clone(), id.clone());
                }
            }
            for (url, file_name) in &new_images {
                if let Some(id) = ids.get(file_name) {
                    plan.images.insert(url.clone(), id.clone());
                }
            }
        }
        let images: Vec<ImageAttachment> = options
            .images
            .iter()
            .filter_map(|image| {
                Some(ImageAttachment {
                    url: image.url.clone(),
                    attachment: plan.images.get(&image.url)?.clone(),
                    uploaded: new_images.contains_key(&image.url),
                })
            })
            .collect();
        let (content, updated) = plan.content(&plan.attachments);
        let writes = usize::from(updated) + plan.orphans(&content).len();
        let done = self
            .polarion
            .atomic("updateWorkItem", writes, move |p| {
                plan.execute(p, content, updated)
            })
            .await?;
        warnings.extend(done.warnings);

        let diagrams = diagrams
            .into_iter()
            .map(|d| DiagramAttachment {
                attachment: done.attachments.get(&d.file_name).cloned(),
                uploaded: rendered.contains(&d.file_name),
                file_name: d.file_name,
                language: d.language,
            })
            .collect();
        Ok(MarkdownUpdate {
            updated: done.updated,
            diagrams,
            images,
            deleted: done.deleted,
            warnings,
        })
    }
}

/// The writes of a Markdown description, planned on the client: everything
/// [`Plan::execute`] needs, owned, so it can run in a session of its own.
struct Plan {
    item: ItemRef,
    markdown: String,
    html_options: ToHtmlOptions,
    /// The description before, as HTML.
    old: String,
    append: bool,
    /// Delete the diagram attachments no longer shown.
    prune: bool,
    /// The diagram attachments of this work item the old description shows.
    shown_before: BTreeSet<String>,
    /// The ids of the attachments the work item had that may be deleted as diagrams
    /// ([`own_diagrams`]).
    prunable: BTreeSet<String>,
    /// Rendered diagrams and new images to upload.
    uploads: Vec<Upload>,
    /// The diagrams that have an attachment (the uploaded ones once they are): file name and
    /// attachment id.
    attachments: DiagramAttachments,
    /// The images that have an attachment (the uploaded ones once they are): source in the
    /// Markdown and attachment id.
    images: ImageAttachments,
}

/// An attachment to create.
struct Upload {
    file_name: String,
    title: String,
    data: Vec<u8>,
}

/// What [`Plan::execute`] did.
struct Done {
    updated: bool,
    attachments: DiagramAttachments,
    deleted: Vec<String>,
    warnings: Vec<String>,
}

impl Plan {
    /// The new description with these diagram attachments, and whether it differs from the old.
    fn content(&self, attachments: &DiagramAttachments) -> (String, bool) {
        let html = md::to_html_with_images(
            &self.markdown,
            &self.html_options,
            attachments,
            &self.images,
        );
        let content = if self.append {
            md::append_html(&self.old, &html)
        } else {
            html
        };
        let updated = content != self.old;
        (content, updated)
    }

    /// The attachments to delete once `content` is written.
    fn orphans(&self, content: &str) -> Vec<String> {
        if !self.prune {
            return Vec::new();
        }
        // Every reference counts here, URLs of other work items included: deleting too little
        // is safe.
        let shown = md::diagram_refs_with(content, &self.html_options.diagrams);
        self.shown_before
            .difference(&shown)
            .filter(|id| self.prunable.contains(*id))
            .cloned()
            .collect()
    }

    /// Write `content` (when `updated`), then delete the orphans: through `p`, the client or
    /// (several writes) the session of its own of [`crate::Polarion::atomic`].
    async fn execute(self, p: crate::Polarion, content: String, updated: bool) -> Result<Done> {
        let items = p.items();
        let item = &self.item;
        if updated {
            let update = WorkItemUpdate {
                description: Some(Text {
                    content_type: "text/html".into(),
                    content: content.clone(),
                }),
                ..WorkItemUpdate::default()
            };
            // One write: it runs in this session (inside its transaction, if any).
            items.update(item, &update).await?;
        }

        let mut deleted = Vec::new();
        let mut warnings = Vec::new();
        for id in self.orphans(&content) {
            match items.delete_attachment(item, &id).await {
                Ok(()) => deleted.push(id),
                Err(e) => warnings.push(format!(
                    "the diagram attachment {id} is no longer shown but could not be deleted: \
                     {e} (later writes do not delete it either; delete it by hand)"
                )),
            }
        }
        Ok(Done {
            updated,
            attachments: self.attachments,
            deleted,
            warnings,
        })
    }
}

/// What the conversions need: the id (for the default links), the description and the
/// attachments (for the diagrams).
fn description_fields() -> Fields {
    Fields::new(["id", "description", "attachments"])
}

/// The description as HTML: a `text/plain` one converted (without the line breaks at its start
/// and the white space at its end, which would become `<br/>`s), none as `""`.
fn description_html(item: &WorkItem) -> String {
    match &item.description {
        Some(text) if is_plain_text(&text.content_type) => {
            md::text_to_html(text.content.trim_start_matches(['\r', '\n']).trim_end())
        }
        Some(text) => text.content.clone(),
        None => String::new(),
    }
}

/// Whether a MIME type (parameters ignored) is `text/plain`.
fn is_plain_text(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .eq_ignore_ascii_case("text/plain")
}

/// The ids that become links: the option, else the ids with the work item's own prefix (from
/// the id in the reference, else the id the server returned), else any.
fn links(option: Option<&WorkItemIds>, item: &ItemRef, fetched: &WorkItem) -> WorkItemIds {
    if let Some(ids) = option {
        return ids.clone();
    }
    let own = item
        .id
        .as_deref()
        .and_then(prefix)
        .or_else(|| fetched.id.as_deref().and_then(prefix));
    own.map_or(WorkItemIds::Any, |p| {
        WorkItemIds::Prefixes(vec![p.to_owned()])
    })
}

/// The prefix of a work item id: `MP` for `MP-42`.
fn prefix(id: &str) -> Option<&str> {
    let (prefix, number) = id.rsplit_once('-')?;
    (!prefix.is_empty() && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .then_some(prefix)
}

/// The work item's own diagram attachments the HTML shows, mermaid's and the kinds':
/// `workitemimg:` images and `/wi-attachment/PROJECT/ID/…` URLs of this work item.
/// [`md::diagram_refs_with`] also returns the ids in URLs of other work items, whose attachments
/// can have the same ids (the same diagram uploaded to two work items first gets the same id on
/// both). Diagram ids are ASCII without characters that are percent-encoded
/// (`<counter>-mermaid-<hash>.svg`, a kind's language is `[a-z0-9_-]`), so they appear in the
/// HTML as they are.
fn own_diagram_refs(
    html: &str,
    item: &ItemRef,
    fetched: &WorkItem,
    kinds: &DiagramKinds,
) -> BTreeSet<String> {
    let lower = html.to_ascii_lowercase();
    let own_url = own_attachment_url(item, fetched);
    md::diagram_refs_with(html, kinds)
        .into_iter()
        .filter(|id| {
            lower.contains(&format!("workitemimg:{}", id.to_ascii_lowercase()))
                || own_url
                    .as_ref()
                    .is_some_and(|url| html.contains(&format!("{url}{id}")))
        })
        .collect()
}

/// The start of the `/wi-attachment/` URLs of the attachments of this work item.
fn own_attachment_url(item: &ItemRef, fetched: &WorkItem) -> Option<String> {
    match (&item.project, item.id.as_ref().or(fetched.id.as_ref())) {
        (Some(project), Some(id)) => Some(format!("/wi-attachment/{project}/{id}/")),
        _ => None,
    }
}

/// The file name to attach a new image under: its own, or, when that is the id of a listed
/// attachment (an exported image that was changed), the file name of that attachment.
fn upload_name(image: &LocalImage, listed: &[Attachment]) -> String {
    listed
        .iter()
        .find(|a| a.id.as_deref() == Some(image.file_name.as_str()))
        .map(|a| {
            a.file_name
                .clone()
                .unwrap_or_else(|| md::attachment_file_name(&image.file_name).to_owned())
        })
        .unwrap_or_else(|| image.file_name.clone())
}

/// The last segment of the path of an exported image.
fn file_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A file name for an attachment id: `A-Z a-z 0-9 . _ -` kept, anything else as `_`; never empty,
/// `.` or `..`, and none of `taken` (a number is put in front then).
fn safe_file_name<'t>(id: &str, taken: impl Iterator<Item = &'t str>) -> String {
    let mut name: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.chars().all(|c| c == '.') {
        name = "image".to_owned();
    }
    let taken: BTreeSet<&str> = taken.collect();
    if !taken.contains(name.as_str()) {
        return name;
    }
    (2..)
        .map(|n| format!("{n}_{name}"))
        .find(|candidate| !taken.contains(candidate.as_str()))
        .unwrap_or(name)
}

/// Whether a SOAP fault says that the server does not know the operation.
fn unknown_operation(message: &str) -> bool {
    message.to_ascii_lowercase().contains("no such operation")
}

/// The ids of the attachments.
fn attachment_ids(attachments: &[Attachment]) -> BTreeSet<String> {
    attachments.iter().filter_map(|a| a.id.clone()).collect()
}

/// The attachment that shows each diagram that has one: among the attachments with the
/// diagram's file name (and, for a kind's diagram, the kind's title: an upload that only has
/// such a name was not rendered and sanitized here), the one the old description shows, else
/// the newest.
fn existing(
    listed: &[Attachment],
    diagrams: &[Diagram],
    shown: &BTreeSet<String>,
    kinds: &DiagramKinds,
) -> DiagramAttachments {
    diagrams
        .iter()
        .filter_map(|d| {
            let candidates = || {
                listed
                    .iter()
                    .filter(|a| named(a, &d.file_name) && titled(a, &d.language, kinds))
            };
            let id =
                newest(candidates().filter(|a| a.id.as_ref().is_some_and(|id| shown.contains(id))))
                    .or_else(|| newest(candidates()))?;
            Some((d.file_name.clone(), id))
        })
        .collect()
}

/// The ids of the attachments that are diagrams of ours, so a write may delete them: those
/// named as mermaid's (by their id), and those named as a kind's that have its title.
fn own_diagrams(listed: &[Attachment], kinds: &DiagramKinds) -> BTreeSet<String> {
    listed
        .iter()
        .filter_map(|a| {
            let id = a.id.as_deref()?;
            let language = diagram::language_of_file(md::attachment_file_name(id), kinds)?;
            titled(a, language, kinds).then(|| id.to_owned())
        })
        .collect()
}

/// Whether an attachment has the title of the diagrams of this language: any for mermaid's,
/// the kind's title for a kind's (none without the kind).
fn titled(attachment: &Attachment, language: &str, kinds: &DiagramKinds) -> bool {
    language == MERMAID
        || kinds
            .get(language)
            .is_some_and(|kind| attachment.title.as_deref() == Some(kind.title()))
}

/// Whether an attachment has this file name: its `fileName`, else the one in its id.
fn named(attachment: &Attachment, file_name: &str) -> bool {
    let name = match (&attachment.file_name, &attachment.id) {
        (Some(name), _) => name.as_str(),
        (None, Some(id)) => md::attachment_file_name(id),
        (None, None) => return false,
    };
    name == file_name
}

/// The id of the newest attachment: the highest counter (ids are `<counter>-<file name>`).
fn newest<'x>(attachments: impl Iterator<Item = &'x Attachment>) -> Option<String> {
    attachments
        .filter_map(|a| a.id.as_deref())
        .max_by_key(|id| counter(id))
        .map(str::to_owned)
}

/// The counter of an attachment id (`12` of `12-spec.png`).
fn counter(id: &str) -> Option<u64> {
    let (counter, _) = id.split_once('-')?;
    if counter.is_empty() || !counter.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    counter.parse().ok()
}

/// The warning for a diagram written as a code block, or the error when that is not allowed.
/// The diagram is named by its language and first line: a number would not match the
/// Markdown's blocks, because empty and repeated blocks are no diagrams of their own.
fn unrendered(diagram: &Diagram, error: &RenderError, allow: bool) -> Result<String> {
    let (language, first) = (&diagram.language, first_line(&diagram.source));
    if allow {
        Ok(format!(
            "{language} diagram ({first}) could not be rendered and is written as a code block: {error}"
        ))
    } else {
        Err(Error::Invalid(format!(
            "{language} diagram ({first}) could not be rendered: {error}; allow-unrendered writes it as a code block"
        )))
    }
}

/// What the renders of one write have used of their [`RenderLimits`].
struct Budget {
    limits: RenderLimits,
    /// The time spent in the renderer.
    spent: Duration,
    /// Diagrams rendered (or tried).
    diagrams: usize,
    /// Bytes of the images rendered.
    bytes: usize,
}

impl Budget {
    fn new(limits: RenderLimits) -> Budget {
        Budget {
            limits,
            spent: Duration::ZERO,
            diagrams: 0,
            bytes: 0,
        }
    }

    /// The time left, or why no further diagram may be rendered.
    fn admit(&self) -> std::result::Result<Duration, RenderError> {
        let limits = &self.limits;
        if self.diagrams >= limits.max_diagrams {
            return Err(RenderError::TooLarge(format!(
                "a write renders at most {} diagrams",
                limits.max_diagrams
            )));
        }
        if self.bytes >= limits.max_write_bytes {
            return Err(RenderError::TooLarge(format!(
                "the diagrams rendered by a write may have at most {} bytes in all",
                limits.max_write_bytes
            )));
        }
        match limits.per_write.checked_sub(self.spent) {
            Some(left) if !left.is_zero() => Ok(left),
            _ => Err(RenderError::Timeout(format!(
                "the diagrams of a write may take at most {} s to render in all",
                limits.per_write.as_secs_f64()
            ))),
        }
    }
}

/// A kind's diagram rendered by the renderer within the budget, then made safe ([`finish`]).
fn render(
    renderers: &Renderers,
    kind: &DiagramKind,
    diagram: &Diagram,
    budget: &mut Budget,
) -> std::result::Result<Vec<u8>, RenderError> {
    let Some(renderer) = &renderers.renderer else {
        return Err(RenderError::Unavailable(format!(
            "no renderer of {} diagrams is configured",
            kind.language()
        )));
    };
    let left = budget.admit()?;
    budget.diagrams += 1;
    let started = Instant::now();
    // A budget too large for the clock (`Duration::MAX`) is a year.
    let deadline = started
        .checked_add(left)
        .or_else(|| started.checked_add(Duration::from_secs(365 * 24 * 3600)))
        .unwrap_or(started);
    let output = renderer.render(kind, &diagram.source, deadline);
    budget.spent += started.elapsed();
    let output = output?;
    budget.bytes = budget.bytes.saturating_add(output.len());
    let limits = &budget.limits;
    if output.len() > limits.max_output_bytes {
        return Err(RenderError::TooLarge(format!(
            "the renderer returned {} bytes, more than the {} a diagram may have",
            output.len(),
            limits.max_output_bytes
        )));
    }
    if budget.bytes > limits.max_write_bytes {
        return Err(RenderError::TooLarge(format!(
            "the diagrams rendered by a write may have at most {} bytes in all",
            limits.max_write_bytes
        )));
    }
    finish(kind, &diagram.source, &output)
}

/// A renderer's image made fit to upload, with the source embedded: an SVG sanitized with the
/// kind's policy, then well-formed; a PNG with a valid chunk structure and at most
/// [`MAX_PNG_SIDE`] pixels each way (nothing is decoded). Anything else is
/// [`RenderError::Unsafe`].
fn finish(
    kind: &DiagramKind,
    source: &str,
    output: &[u8],
) -> std::result::Result<Vec<u8>, RenderError> {
    let unsafe_image = |why: &dyn fmt::Display| {
        RenderError::Unsafe(format!("the renderer's image is refused: {why}"))
    };
    match kind.format() {
        DiagramFormat::Svg => {
            let svg =
                std::str::from_utf8(output).map_err(|_| unsafe_image(&"the SVG is not UTF-8"))?;
            // A byte order mark would stay as text before the root element, which is not
            // well-formed.
            let svg = svg.strip_prefix('\u{FEFF}').unwrap_or(svg);
            let clean =
                diagram::sanitize_svg(svg, kind.svg_policy()).map_err(|e| unsafe_image(&e))?;
            let svg = diagram::embed_source(&clean, kind.language(), source);
            diagram::check_well_formed(&svg)
                .map_err(|e| unsafe_image(&format!("the SVG is not well-formed: {e}")))?;
            Ok(svg.into_bytes())
        }
        DiagramFormat::Png => {
            let (width, height) = png::dimensions(output).map_err(|e| unsafe_image(&e))?;
            if width > MAX_PNG_SIDE || height > MAX_PNG_SIDE {
                return Err(unsafe_image(&format!(
                    "the PNG has {width} × {height} pixels, more than {MAX_PNG_SIDE} × {MAX_PNG_SIDE}"
                )));
            }
            png::embed_source(output, kind.language(), source).map_err(|e| unsafe_image(&e))
        }
    }
}

/// The first line of a diagram's source, shortened for messages.
fn first_line(source: &str) -> String {
    let line = source.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(QUOTED_LINE) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn attachment(id: &str, file_name: Option<&str>) -> Attachment {
        Attachment {
            id: Some(id.to_owned()),
            file_name: file_name.map(str::to_owned),
            ..Attachment::default()
        }
    }

    fn titled_attachment(id: &str, title: &str) -> Attachment {
        Attachment {
            title: Some(title.to_owned()),
            ..attachment(id, None)
        }
    }

    fn d2() -> DiagramKind {
        DiagramKind::new("d2", DiagramFormat::Svg, "1")
            .unwrap()
            .with_title("D2 diagram")
            .unwrap()
    }

    fn dot_png() -> DiagramKind {
        DiagramKind::new("dot", DiagramFormat::Png, "").unwrap()
    }

    fn kinds() -> DiagramKinds {
        [d2(), dot_png()].into_iter().collect()
    }

    /// A renderer that returns these bytes, and how often it was called.
    #[derive(Debug)]
    struct Fixed(
        std::result::Result<Vec<u8>, RenderError>,
        std::sync::Mutex<usize>,
    );

    impl Fixed {
        fn new(output: std::result::Result<&[u8], RenderError>) -> Arc<Fixed> {
            Arc::new(Fixed(output.map(<[u8]>::to_vec), Default::default()))
        }

        fn calls(&self) -> usize {
            *self.1.lock().unwrap()
        }
    }

    impl DiagramRenderer for Fixed {
        fn render(
            &self,
            _: &DiagramKind,
            _: &str,
            _: Instant,
        ) -> std::result::Result<Vec<u8>, RenderError> {
            *self.1.lock().unwrap() += 1;
            self.0.clone()
        }
    }

    /// A PNG of `width` × `height` pixels (the image data is not decoded), with its CRCs.
    fn png_of(width: u32, height: u32) -> Vec<u8> {
        fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
            let mut crc = 0xffff_ffff_u32;
            for &byte in kind.iter().chain(data) {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        0xedb8_8320 ^ (crc >> 1)
                    } else {
                        crc >> 1
                    };
                }
            }
            let mut out = (data.len() as u32).to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&(!crc).to_be_bytes());
            out
        }
        let mut header = width.to_be_bytes().to_vec();
        header.extend_from_slice(&height.to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 0]);
        [
            png::SIGNATURE.to_vec(),
            chunk(b"IHDR", &header),
            chunk(b"IDAT", b"pixels"),
            chunk(b"IEND", &[]),
        ]
        .concat()
    }

    fn text(content_type: &str, content: &str) -> WorkItem {
        WorkItem {
            description: Some(Text {
                content_type: content_type.into(),
                content: content.into(),
            }),
            ..WorkItem::default()
        }
    }

    #[test]
    fn default_options() {
        let write = MarkdownWriteOptions::default();
        assert!(write.highlight);
        assert!(!write.keep_orphans && !write.allow_unrendered);
        assert_eq!(write.work_items, None);
        assert!(write.diagrams.kinds.is_empty() && write.diagrams.renderer.is_none());
        assert_eq!(
            write.diagrams.limits,
            RenderLimits {
                per_write: Duration::from_secs(60),
                max_diagrams: 50,
                max_output_bytes: 10 * 1024 * 1024,
                max_write_bytes: 32 * 1024 * 1024,
            }
        );
        let read = MarkdownReadOptions::default();
        assert_eq!((read.raw_html, read.work_items), (RawHtml::Keep, None));
        assert!(read.diagrams.is_empty());
    }

    /// Equal: the same kinds and limits, and the same renderer (or none).
    #[test]
    fn renderers_compare_by_their_renderer() {
        let renderer = Fixed::new(Ok(b""));
        let one = Renderers::new(kinds(), renderer.clone());
        assert_eq!(one, one.clone());
        assert_eq!(one, Renderers::new(kinds(), renderer.clone()));
        assert_ne!(one, Renderers::new(kinds(), Fixed::new(Ok(b""))));
        assert_ne!(one, Renderers::new(DiagramKinds::new(), renderer.clone()));
        assert_ne!(
            one,
            Renderers {
                renderer: None,
                ..one.clone()
            }
        );
        let limited = Renderers {
            limits: RenderLimits {
                max_diagrams: 1,
                ..RenderLimits::default()
            },
            ..one.clone()
        };
        assert_ne!(one, limited);
        assert_eq!(Renderers::default(), Renderers::default());
        let options = MarkdownWriteOptions {
            diagrams: one.clone(),
            ..MarkdownWriteOptions::default()
        };
        assert_eq!(options, options.clone());
        assert_ne!(options, MarkdownWriteOptions::default());

        let debug = format!("{one:?}");
        assert!(
            debug.starts_with(r#"Renderers { kinds: ["d2", "dot"], renderer: Some(Fixed("#),
            "{debug}"
        );
        assert!(debug.contains("max_diagrams: 50"), "{debug}");
    }

    #[test]
    fn render_errors() {
        assert_eq!(
            RenderError::from(MermaidError::Invalid("bad".into())),
            RenderError::Invalid("bad".into())
        );
        assert_eq!(
            RenderError::from(MermaidError::TooLarge("big".into())),
            RenderError::TooLarge("big".into())
        );
        // The messages stay mermaid's.
        for error in [
            MermaidError::Panicked("boom".into()),
            MermaidError::Disabled,
        ] {
            let message = error.to_string();
            assert_eq!(RenderError::from(error).to_string(), message);
        }
        let failed = |code, stderr: Option<&str>| {
            RenderError::Failed {
                code,
                stderr: stderr.map(str::to_owned),
            }
            .to_string()
        };
        assert_eq!(
            failed(Some(3), None),
            "the renderer failed with exit code 3"
        );
        assert_eq!(
            failed(Some(1), Some(" err: line 2\n")),
            "the renderer failed with exit code 1: err: line 2"
        );
        assert_eq!(failed(None, Some("  ")), "the renderer failed");
        assert_eq!(failed(None, Some("x")), "the renderer failed: x");
    }

    #[test]
    fn links_default_to_the_items_own_prefix() {
        let mp = || WorkItemIds::Prefixes(vec!["MP".to_owned()]);
        let fetched = WorkItem {
            id: Some("MP-42".into()),
            ..WorkItem::default()
        };
        let none = WorkItem::default();
        let by_uri = ItemRef::from_uri("not parsed");
        assert_eq!(links(None, &ItemRef::new("P", "MP-42"), &none), mp());
        assert_eq!(links(None, &by_uri, &fetched), mp());
        assert_eq!(links(None, &by_uri, &none), WorkItemIds::Any);
        let odd = ItemRef::new("P", "odd");
        assert_eq!(links(None, &odd, &fetched), mp());
        assert_eq!(links(None, &odd, &none), WorkItemIds::Any);
        assert_eq!(
            links(
                Some(&WorkItemIds::Off),
                &ItemRef::new("P", "MP-42"),
                &fetched
            ),
            WorkItemIds::Off
        );

        assert_eq!(prefix("MY_PROJ-12"), Some("MY_PROJ"));
        for id in ["MP-", "-1", "MP42", "MP-4a", ""] {
            assert_eq!(prefix(id), None, "{id:?}");
        }
    }

    #[test]
    fn descriptions_as_html() {
        assert_eq!(description_html(&WorkItem::default()), "");
        assert_eq!(description_html(&text("text/html", "<b>x</b>")), "<b>x</b>");
        assert_eq!(
            description_html(&text("text/plain", "a < b\nc")),
            "a &lt; b<br/>c"
        );
        assert_eq!(
            description_html(&text("Text/Plain; charset=UTF-8", "a&b")),
            "a&amp;b"
        );
    }

    #[test]
    fn existing_attachments_prefer_the_shown_one_else_the_newest() {
        let d = mermaid::diagram("graph TD\n    A-->B");
        let other = mermaid::diagram("graph LR\n    X-->Y");
        let name = d.file_name.as_str();
        let listed = [
            attachment(&format!("9-{name}"), Some(name)),
            attachment(&format!("10-{name}"), Some(name)),
            attachment(&format!("2-{name}"), Some(name)),
            // No `fileName`: the one in the id counts.
            attachment(&format!("3-{}", other.file_name), None),
            attachment("11-spec.png", Some("spec.png")),
        ];
        let diagrams = [d.clone(), other.clone()];

        let diagrams = diagrams.map(Diagram::from);
        let none = DiagramKinds::new();
        let by_counter = existing(&listed, &diagrams, &BTreeSet::new(), &none);
        assert_eq!(by_counter.get(name).cloned(), Some(format!("10-{name}")));
        assert_eq!(
            by_counter.get(&other.file_name).cloned(),
            Some(format!("3-{}", other.file_name))
        );

        let shown = BTreeSet::from([format!("2-{name}"), "11-spec.png".to_owned()]);
        let reused = existing(&listed, &diagrams, &shown, &none);
        assert_eq!(reused.get(name).cloned(), Some(format!("2-{name}")));

        assert!(existing(&listed[4..], &diagrams, &shown, &none).is_empty());
        assert_eq!(counter("12-x-1.svg"), Some(12));
        assert_eq!(
            (counter("x"), counter("-x"), counter("+1-x")),
            (None, None, None)
        );
    }

    /// A kind's attachment is reused, and may be deleted, only when it has the kind's title.
    #[test]
    fn a_kinds_attachments_need_its_title() {
        let kinds = kinds();
        let d = d2().diagram("a -> b");
        let p = dot_png().diagram("digraph { a -> b }");
        let m = Diagram::from(mermaid::diagram("graph TD"));
        let (d_name, p_name, m_name) = (&d.file_name, &p.file_name, &m.file_name);
        let listed = [
            titled_attachment(&format!("1-{d_name}"), "D2 diagram"),
            // Newer, but someone else's upload of that name.
            titled_attachment(&format!("5-{d_name}"), "d2 diagram"),
            titled_attachment(&format!("2-{p_name}"), "dot diagram"),
            // Mermaid's title is not checked (the default title of a kind is not D2's).
            titled_attachment(&format!("3-{m_name}"), "anything"),
            attachment(&format!("4-{d_name}"), None),
            titled_attachment("6-spec.png", "D2 diagram"),
        ];
        let found = existing(
            &listed,
            &[d.clone(), p.clone(), m.clone()],
            &BTreeSet::new(),
            &kinds,
        );
        assert_eq!(
            found,
            DiagramAttachments::from([
                (d_name.clone(), format!("1-{d_name}")),
                (p_name.clone(), format!("2-{p_name}")),
                (m_name.clone(), format!("3-{m_name}")),
            ])
        );
        assert_eq!(
            own_diagrams(&listed, &kinds),
            BTreeSet::from([
                format!("1-{d_name}"),
                format!("2-{p_name}"),
                format!("3-{m_name}")
            ])
        );
        // Without the kinds only mermaid's are ours.
        let none = DiagramKinds::new();
        assert_eq!(
            own_diagrams(&listed, &none),
            BTreeSet::from([format!("3-{m_name}")])
        );
        assert_eq!(
            existing(&listed, &[d, p, m], &BTreeSet::new(), &none).len(),
            1
        );
    }

    #[test]
    fn unrendered_diagrams() {
        let source = "flowchart LR\n  A --> B";
        let mermaid = Diagram::from(mermaid::diagram(source));
        let invalid = RenderError::from(MermaidError::Invalid("bad".into()));
        assert_eq!(
            unrendered(&mermaid, &invalid, true).unwrap(),
            "mermaid diagram (flowchart LR) could not be rendered and is written as a code block: bad"
        );
        match unrendered(&mermaid, &invalid, false) {
            Err(Error::Invalid(message)) => assert_eq!(
                message,
                "mermaid diagram (flowchart LR) could not be rendered: bad; allow-unrendered writes it as a code block"
            ),
            other => panic!("{other:?}"),
        }
        let failed = RenderError::Failed {
            code: Some(3),
            stderr: None,
        };
        match unrendered(&d2().diagram("a -> b\nb -> c"), &failed, false) {
            Err(Error::Invalid(message)) => assert_eq!(
                message,
                "d2 diagram (a -> b) could not be rendered: the renderer failed with exit code 3; allow-unrendered writes it as a code block"
            ),
            other => panic!("{other:?}"),
        }

        let long = "x".repeat(QUOTED_LINE + 5);
        assert_eq!(first_line(&long), format!("{}…", &long[..QUOTED_LINE]));
        assert_eq!(
            first_line(&"ä".repeat(QUOTED_LINE)),
            "ä".repeat(QUOTED_LINE)
        );
        assert_eq!(first_line("  graph TD  \nA"), "graph TD");
    }

    #[test]
    fn serialized_form() {
        assert_eq!(
            serde_json::to_value(MarkdownUpdate::default()).unwrap(),
            json!({"updated": false})
        );
        let update = MarkdownUpdate {
            updated: true,
            diagrams: vec![
                DiagramAttachment {
                    file_name: "mermaid-0123456789abcdef.svg".into(),
                    language: "mermaid".into(),
                    attachment: Some("1-mermaid-0123456789abcdef.svg".into()),
                    uploaded: true,
                },
                DiagramAttachment {
                    file_name: "d2-fedcba9876543210.png".into(),
                    language: "d2".into(),
                    attachment: Some("2-d2-fedcba9876543210.png".into()),
                    uploaded: false,
                },
                DiagramAttachment {
                    file_name: "mermaid-00000000ffffffff.svg".into(),
                    language: "mermaid".into(),
                    attachment: None,
                    uploaded: false,
                },
            ],
            images: vec![
                ImageAttachment {
                    url: "img/a.png".into(),
                    attachment: "4-a.png".into(),
                    uploaded: true,
                },
                ImageAttachment {
                    url: "P-1/5-b.png".into(),
                    attachment: "5-b.png".into(),
                    uploaded: false,
                },
            ],
            deleted: vec!["3-mermaid-1111111111111111.svg".into()],
            warnings: vec!["w".into()],
        };
        assert_eq!(
            serde_json::to_value(update).unwrap(),
            json!({
                "updated": true,
                "diagrams": [
                    {"fileName": "mermaid-0123456789abcdef.svg", "language": "mermaid", "attachment": "1-mermaid-0123456789abcdef.svg", "uploaded": true},
                    {"fileName": "d2-fedcba9876543210.png", "language": "d2", "attachment": "2-d2-fedcba9876543210.png"},
                    {"fileName": "mermaid-00000000ffffffff.svg", "language": "mermaid"},
                ],
                "images": [
                    {"url": "img/a.png", "attachment": "4-a.png", "uploaded": true},
                    {"url": "P-1/5-b.png", "attachment": "5-b.png"},
                ],
                "deleted": ["3-mermaid-1111111111111111.svg"],
                "warnings": ["w"],
            })
        );
    }

    #[test]
    fn exported_images_get_safe_file_names() {
        let none = || std::iter::empty::<&str>();
        assert_eq!(safe_file_name("1-a.png", none()), "1-a.png");
        assert_eq!(safe_file_name("2-ä b/c\\d.png", none()), "2-__b_c_d.png");
        assert_eq!(safe_file_name("..", none()), "image");
        assert_eq!(safe_file_name("", none()), "image");
        assert_eq!(
            safe_file_name("1-a b.png", ["1-a_b.png", "2_1-a_b.png"].into_iter()),
            "3_1-a_b.png"
        );
        assert_eq!(file_of("P-1/1-a.png"), "1-a.png");
        assert_eq!(file_of("1-a.png"), "1-a.png");
    }

    /// An SVG is sanitized with the kind's policy, gets the source and must be well-formed.
    #[test]
    fn finished_svgs() {
        let source = "a -> b: <x>";
        let evil = concat!(
            "\u{FEFF}<?xml version=\"1.0\"?><!-- d2 -->",
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" onload="alert(1)">"#,
            r#"<metadata><source xmlns="urn:polarion-rs:diagram" language="d2" version="1">spoofed</source></metadata>"#,
            r#"<script>alert(2)</script><a href="https://evil.example/"><rect fill="url(https://evil.example/f)" width="1"/></a>"#,
            r##"<image href="data:image/png;base64,AAAA"/><use xlink:href="#a"/></svg>"##,
        );
        let svg = String::from_utf8(finish(&d2(), source, evil.as_bytes()).unwrap()).unwrap();
        for gone in [
            "onload",
            "script",
            "alert",
            "evil.example",
            "spoofed",
            "<!--",
            "<?xml",
            "\u{FEFF}",
        ] {
            assert!(!svg.contains(gone), "{gone}: {svg}");
        }
        for kept in [
            r#"href="data:image/png;base64,AAAA""#,
            r##"xlink:href="#a""##,
            "<rect ",
        ] {
            assert!(svg.contains(kept), "{kept}: {svg}");
        }
        assert_eq!(
            diagram::source_of_attachment(svg.as_bytes()),
            Some(md::DiagramSource::new("d2", source))
        );
        assert_eq!(diagram::check_well_formed(&svg), Ok(()));

        // Fonts: stripped by `strict`, kept by `styled`.
        let fonts = concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@font-face { font-family: f; "#,
            r#"src: url("data:application/font-woff;base64,d09GRg=="); } text { font-family: f; }</style><text>x</text></svg>"#,
        );
        let strict = String::from_utf8(finish(&d2(), "x", fonts.as_bytes()).unwrap()).unwrap();
        assert!(
            !strict.contains("font-woff") && strict.contains("font-family: f"),
            "{strict}"
        );
        let styled = d2().with_svg_policy(diagram::SvgPolicy::Styled);
        let kept = String::from_utf8(finish(&styled, "x", fonts.as_bytes()).unwrap()).unwrap();
        assert!(
            kept.contains("data:application/font-woff;base64,d09GRg=="),
            "{kept}"
        );

        for (refused, why) in [
            (&b"\xff\xfe<svg/>"[..], "not UTF-8"),
            (b"<g xmlns=\"http://www.w3.org/2000/svg\"/>", "the root element is `g`"),
            // HTML is removed, so nothing is left.
            (b"<html><body/></html>", "no element"),
            (b"", "no element"),
            (
                br#"<svg xmlns="http://www.w3.org/2000/svg"><style>@import "https://evil.example/x.css";</style></svg>"#,
                "",
            ),
            (b"<svg xmlns=\"http://www.w3.org/2000/svg\"><g></svg>", "not well-formed"),
            // A PNG where the kind writes SVG.
            (&png_of(1, 1)[..], "not UTF-8"),
        ] {
            match finish(&d2(), "x", refused) {
                Err(RenderError::Unsafe(message)) => assert!(
                    message.starts_with("the renderer's image is refused: ") && message.contains(why),
                    "{message}"
                ),
                other => panic!("{:?}: {other:?}", String::from_utf8_lossy(refused)),
            }
        }
    }

    /// A PNG is structure-checked, not decoded, and gets the source in an `iTXt` chunk.
    #[test]
    fn finished_pngs() {
        let kind = dot_png();
        let image = png_of(16_384, 2);
        let with = finish(&kind, "digraph { a }", &image).unwrap();
        assert_eq!(
            png::source_of(&with),
            Some(md::DiagramSource::new("dot", "digraph { a }"))
        );
        assert_eq!(png::strip_source(&with).unwrap(), image);

        let mut wrong_crc = image.clone();
        let last = wrong_crc.len() - 1;
        wrong_crc[last] ^= 1;
        for (refused, why) in [
            (
                png_of(16_385, 1),
                "16385 × 1 pixels, more than 16384 × 16384",
            ),
            (png_of(1, 16_385), "1 × 16385 pixels"),
            (png_of(0, 1), "not one PNG allows"),
            (wrong_crc, "wrong CRC"),
            (image[..image.len() - 12].to_vec(), "IEND chunk is missing"),
            (b"<svg/>".to_vec(), "signature"),
        ] {
            match finish(&kind, "x", &refused) {
                Err(RenderError::Unsafe(message)) => assert!(message.contains(why), "{message}"),
                other => panic!("{why}: {other:?}"),
            }
        }
    }

    /// The limits are checked before each render, the sizes also after it.
    #[test]
    fn renders_stay_within_the_limits() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><g/></svg>"#;
        let kind = d2();
        let diagram = kind.diagram("a -> b");
        let renderers = |renderer: Arc<Fixed>, limits| Renderers {
            limits,
            ..Renderers::new(kinds(), renderer)
        };

        // No renderer: unavailable, and no budget used.
        let mut budget = Budget::new(RenderLimits::default());
        let none = Renderers {
            kinds: kinds(),
            ..Renderers::default()
        };
        assert!(matches!(
            render(&none, &kind, &diagram, &mut budget),
            Err(RenderError::Unavailable(m)) if m == "no renderer of d2 diagrams is configured"
        ));
        assert_eq!(budget.diagrams, 0);

        // Two diagrams at most: the third is not rendered.
        let renderer = Fixed::new(Ok(svg));
        let limits = RenderLimits {
            max_diagrams: 2,
            ..RenderLimits::default()
        };
        let all = renderers(renderer.clone(), limits);
        let mut budget = Budget::new(limits);
        assert!(render(&all, &kind, &diagram, &mut budget).is_ok());
        assert!(render(&all, &kind, &diagram, &mut budget).is_ok());
        assert!(matches!(
            render(&all, &kind, &diagram, &mut budget),
            Err(RenderError::TooLarge(m)) if m == "a write renders at most 2 diagrams"
        ));
        assert_eq!(renderer.calls(), 2);

        // A failed render counts, too.
        let failing = Fixed::new(Err(RenderError::Invalid("bad".into())));
        let mut budget = Budget::new(limits);
        let all = renderers(failing.clone(), limits);
        for _ in 0..3 {
            assert!(render(&all, &kind, &diagram, &mut budget).is_err());
        }
        assert_eq!(failing.calls(), 2);

        // The size of one image, and of all of them.
        let limits = RenderLimits {
            max_output_bytes: svg.len() - 1,
            ..RenderLimits::default()
        };
        let mut budget = Budget::new(limits);
        assert!(matches!(
            render(&renderers(Fixed::new(Ok(svg)), limits), &kind, &diagram, &mut budget),
            Err(RenderError::TooLarge(m)) if m.contains("more than the") && m.contains("a diagram may have")
        ));
        let limits = RenderLimits {
            max_write_bytes: svg.len() * 2 - 1,
            ..RenderLimits::default()
        };
        let renderer = Fixed::new(Ok(svg));
        let all = renderers(renderer.clone(), limits);
        let mut budget = Budget::new(limits);
        assert!(render(&all, &kind, &diagram, &mut budget).is_ok());
        // Past the total after the render, then before the next one.
        for _ in 0..2 {
            assert!(matches!(
                render(&all, &kind, &diagram, &mut budget),
                Err(RenderError::TooLarge(m)) if m.ends_with("bytes in all")
            ));
        }
        assert_eq!(renderer.calls(), 2);

        // No time left: not rendered at all.
        let limits = RenderLimits {
            per_write: Duration::ZERO,
            ..RenderLimits::default()
        };
        let renderer = Fixed::new(Ok(svg));
        let mut budget = Budget::new(limits);
        assert!(matches!(
            render(&renderers(renderer.clone(), limits), &kind, &diagram, &mut budget),
            Err(RenderError::Timeout(m)) if m == "the diagrams of a write may take at most 0 s to render in all"
        ));
        assert_eq!(renderer.calls(), 0);
    }

    #[test]
    fn a_changed_export_is_uploaded_under_the_attachments_file_name() {
        let listed = [
            attachment("3-shot.png", Some("shot.png")),
            attachment("4-x.png", None),
        ];
        let image = |file_name: &str| LocalImage {
            url: file_name.into(),
            file_name: file_name.into(),
            data: vec![1],
        };
        assert_eq!(upload_name(&image("3-shot.png"), &listed), "shot.png");
        assert_eq!(upload_name(&image("4-x.png"), &listed), "x.png");
        assert_eq!(
            upload_name(&image("2024-plan.png"), &listed),
            "2024-plan.png"
        );
    }
}
