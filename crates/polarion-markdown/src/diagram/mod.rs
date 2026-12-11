//! Diagrams of any language: fenced code blocks attached to work items as images named after a
//! hash of their source, which the conversion back to Markdown turns into the blocks again.
//!
//! Mermaid is built in ([`crate::mermaid`]: rendered by this crate, `mermaid-<hash>.svg`). Other
//! languages are [`DiagramKind`]s an operator configures, rendered by an external program that
//! this crate never runs: it names, hashes, embeds and sanitizes, so it does no I/O.
//! - A kind's file name is `<language>-<hash>.<svg|png>`; the hash covers [`PROFILE`], the
//!   language, the format, the operator's revision and the normalized source
//!   ([`DiagramKind::hash`]), not the program or its version: an upgrade does not upload every
//!   diagram again, a new revision does.
//! - The source travels in the image: an SVG's `<metadata>` ([`embed_source`], [`source_of`]),
//!   a PNG's `iTXt` chunk ([`png`]).
//! - An SVG from an external program is sanitized with the kind's [`SvgPolicy`]
//!   ([`sanitize_svg`]) before the source is embedded, and must then be well-formed
//!   ([`check_well_formed`]).
//! - Recognition depends on the configured kinds everywhere ([`is_diagram_file`],
//!   [`language_of_file`], [`ToHtmlOptions::diagrams`](crate::ToHtmlOptions::diagrams)): without
//!   its kind a diagram is an ordinary image, or a code block.

mod embed;
pub mod png;
mod sanitize;
mod xml;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt::{self, Write as _};

use comrak::Arena;
use sha2::{Digest, Sha256};

pub(crate) use embed::{embed_mermaid, mermaid_source_of};
pub use embed::{embed_source, source_of};
#[cfg(feature = "mermaid")]
pub(crate) use sanitize::{Rules, css_load, sanitize, xml_chars};
pub use sanitize::{UnsafeSvg, sanitize_svg};
pub use xml::check_well_formed;
#[cfg(feature = "mermaid")]
pub(crate) use xml::{Item, Markup};

use crate::mermaid;

/// The language of mermaid diagrams, built in: never a [`DiagramKind`].
pub const MERMAID: &str = "mermaid";

/// Fence names no kind may have: `mermaid` is built in, a `math` block is a formula.
pub const RESERVED: [&str; 2] = [MERMAID, "math"];

/// Prefix of the hash of every [`DiagramKind`]'s diagram. Change it only when the embedding
/// format changes: every such diagram then gets a new file name and is rendered again. Mermaid
/// has a profile of its own ([`crate::mermaid::PROFILE`]).
pub const PROFILE: &str = "polarion-markdown/diagram/1";

/// XML namespace of the `<source>` element holding a kind's source inside the SVG's
/// `<metadata>`.
pub const NAMESPACE: &str = "urn:polarion-rs:diagram";

/// Longest fence name of a kind, in bytes.
const MAX_LANGUAGE: usize = 32;
/// Longest revision of a kind, in bytes.
const MAX_REVISION: usize = 64;
/// Longest attachment title of a kind, in characters.
const MAX_TITLE: usize = 200;

/// The image format an external renderer writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum DiagramFormat {
    /// SVG, sanitized with the kind's [`SvgPolicy`].
    #[default]
    Svg,
    /// PNG, structure-checked; the source goes into an `iTXt` chunk ([`png`]).
    Png,
}

impl DiagramFormat {
    /// The file name extension, also the format's name in the hash: `svg` or `png`.
    pub fn extension(self) -> &'static str {
        match self {
            DiagramFormat::Svg => "svg",
            DiagramFormat::Png => "png",
        }
    }
}

impl fmt::Display for DiagramFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.extension())
    }
}

/// What the sanitizer keeps of an external renderer's SVG ([`sanitize_svg`]). Both remove what
/// runs or navigates (`script`, `foreignObject`, animation, HTML, event handlers, `metadata`) and
/// point every link that is not a fragment (`#id`) or an image data URL to `#`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum SvgPolicy {
    /// Styles may only refer to the diagram itself: `@font-face` rules are stripped; anything
    /// else in a `<style>` element that would load a resource refuses the SVG.
    #[default]
    Strict,
    /// [`SvgPolicy::Strict`], but an `@font-face` rule whose sources are font data URLs
    /// (`data:font/woff2;base64,…`, `data:application/font-woff;…`, …) is kept: d2 embeds its
    /// fonts that way.
    Styled,
}

/// Why a [`DiagramKind`] cannot be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidKind(String);

/// A diagram language an operator configured: the fence name, the image format its renderer
/// writes, the SVG policy, the revision (part of the hash) and the title of its attachments.
/// Plain data; this crate never renders it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DiagramKind {
    language: String,
    format: DiagramFormat,
    svg: SvgPolicy,
    revision: String,
    title: String,
}

impl DiagramKind {
    /// A kind for the fence name `language` (ASCII letters are lowercased; then it must match
    /// `[a-z0-9][a-z0-9_-]{0,31}` and not be `mermaid` or `math`), with the default SVG policy
    /// ([`SvgPolicy::Strict`]) and the title `<language> diagram`. `revision` (at most 64 bytes,
    /// no control characters, may be empty) is part of every diagram's hash: a new one renders
    /// every diagram of the language again.
    ///
    /// The grammar keeps names unchanged in `workitemimg:` URLs (no percent-encoding), so a
    /// description's references can be compared with attachment ids as they are.
    pub fn new(
        language: &str,
        format: DiagramFormat,
        revision: &str,
    ) -> Result<DiagramKind, InvalidKind> {
        let language = language.to_ascii_lowercase();
        if !valid_language(&language) {
            return Err(InvalidKind(format!(
                "`{language}` is no diagram language: it must be 1 to {MAX_LANGUAGE} lowercase \
                 ASCII letters, digits, `_` and `-`, starting with a letter or digit"
            )));
        }
        if RESERVED.contains(&language.as_str()) {
            return Err(InvalidKind(format!(
                "`{language}` is reserved: mermaid diagrams are built in, `math` blocks are formulas"
            )));
        }
        if revision.len() > MAX_REVISION || revision.chars().any(char::is_control) {
            return Err(InvalidKind(format!(
                "the revision of `{language}` must be at most {MAX_REVISION} bytes without \
                 control characters"
            )));
        }
        Ok(DiagramKind {
            title: format!("{language} diagram"),
            language,
            format,
            svg: SvgPolicy::default(),
            revision: revision.to_owned(),
        })
    }

    /// The kind with this SVG policy.
    pub fn with_svg_policy(mut self, policy: SvgPolicy) -> DiagramKind {
        self.svg = policy;
        self
    }

    /// The kind with this attachment title: not blank, at most 200 characters, no control
    /// characters. The title tells this kind's attachments from uploads that happen to have such
    /// a name: changing it leaves the attachments of the old title alone.
    pub fn with_title(mut self, title: &str) -> Result<DiagramKind, InvalidKind> {
        if title.trim().is_empty()
            || title.chars().count() > MAX_TITLE
            || title.chars().any(char::is_control)
        {
            return Err(InvalidKind(format!(
                "the title of `{}` must be 1 to {MAX_TITLE} characters without control characters",
                self.language
            )));
        }
        self.title = title.to_owned();
        Ok(self)
    }

    /// The fence name, lowercase.
    pub fn language(&self) -> &str {
        &self.language
    }

    pub fn format(&self) -> DiagramFormat {
        self.format
    }

    pub fn svg_policy(&self) -> SvgPolicy {
        self.svg
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// The title of the kind's attachments.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The hash of a source (normalized first, [`mermaid::normalize`]): the first 8 bytes of
    /// SHA-256([`PROFILE`] `\n` language `\n` format `\n` revision `\n` source) as 16 lowercase
    /// hex digits.
    pub fn hash(&self, source: &str) -> String {
        self.hash_normalized(&mermaid::normalize(source))
    }

    fn hash_normalized(&self, normalized: &str) -> String {
        let mut hasher = Sha256::new();
        for part in [
            PROFILE,
            &self.language,
            self.format.extension(),
            &self.revision,
        ] {
            hasher.update(part.as_bytes());
            hasher.update(b"\n");
        }
        hasher.update(normalized.as_bytes());
        hex16(&hasher.finalize())
    }

    /// `<language>-<hash>.<svg|png>`.
    pub fn file_name(&self, hash: &str) -> String {
        format!("{}-{hash}.{}", self.language, self.format.extension())
    }

    /// The diagram of a source of this kind.
    pub fn diagram(&self, source: &str) -> Diagram {
        let source = mermaid::normalize(source);
        let hash = self.hash_normalized(&source);
        Diagram {
            language: self.language.clone(),
            file_name: self.file_name(&hash),
            hash,
            source,
        }
    }
}

/// The configured [`DiagramKind`]s by language (default: none). Mermaid is always a diagram
/// language and never among them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct DiagramKinds(BTreeMap<String, DiagramKind>);

impl DiagramKinds {
    pub fn new() -> DiagramKinds {
        DiagramKinds::default()
    }

    /// Adds a kind; the one it replaces, of the same language, if any.
    pub fn insert(&mut self, kind: DiagramKind) -> Option<DiagramKind> {
        self.0.insert(kind.language.clone(), kind)
    }

    /// The kind of a fence name, ignoring ASCII case.
    pub fn get(&self, language: &str) -> Option<&DiagramKind> {
        match self.0.get(language) {
            Some(kind) => Some(kind),
            None if language.bytes().any(|b| b.is_ascii_uppercase()) => {
                self.0.get(&language.to_ascii_lowercase())
            }
            None => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// The kinds, sorted by language.
    pub fn iter(&self) -> impl Iterator<Item = &DiagramKind> {
        self.0.values()
    }

    /// The languages, sorted.
    pub fn languages(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    /// The diagram of a code block whose info string's first word (ignoring ASCII case) is
    /// `mermaid` or a kind's language; `None` for any other block.
    pub fn diagram(&self, info: &str, source: &str) -> Option<Diagram> {
        let language = info.split_whitespace().next()?;
        if language.eq_ignore_ascii_case(MERMAID) {
            return Some(mermaid::diagram(source).into());
        }
        self.get(language).map(|kind| kind.diagram(source))
    }
}

impl FromIterator<DiagramKind> for DiagramKinds {
    fn from_iter<I: IntoIterator<Item = DiagramKind>>(kinds: I) -> DiagramKinds {
        let mut all = DiagramKinds::new();
        for kind in kinds {
            all.insert(kind);
        }
        all
    }
}

impl<'k> IntoIterator for &'k DiagramKinds {
    type Item = &'k DiagramKind;
    type IntoIter = std::collections::btree_map::Values<'k, String, DiagramKind>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.values()
    }
}

/// A diagram of a Markdown document: mermaid or a configured kind's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagram {
    /// [`MERMAID`] or the kind's language (lowercase).
    pub language: String,
    /// The source, normalized ([`mermaid::normalize`]).
    pub source: String,
    /// 16 lowercase hex digits ([`mermaid::hash`], [`DiagramKind::hash`]).
    pub hash: String,
    /// `mermaid-<hash>.svg` or `<language>-<hash>.<svg|png>`.
    pub file_name: String,
}

impl From<mermaid::Diagram> for Diagram {
    fn from(diagram: mermaid::Diagram) -> Diagram {
        Diagram {
            language: MERMAID.to_owned(),
            source: diagram.source,
            hash: diagram.hash,
            file_name: diagram.file_name,
        }
    }
}

/// A diagram's source read from its attachment, with its language: what
/// [`to_markdown_with_diagrams`](crate::to_markdown_with_diagrams) writes as a fenced block.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiagramSource {
    /// The fence name: [`MERMAID`] or a kind's language.
    pub language: String,
    pub source: String,
}

impl DiagramSource {
    pub fn new(language: impl Into<String>, source: impl Into<String>) -> DiagramSource {
        DiagramSource {
            language: language.into(),
            source: source.into(),
        }
    }

    /// A mermaid diagram's source.
    pub fn mermaid(source: impl Into<String>) -> DiagramSource {
        DiagramSource::new(MERMAID, source)
    }
}

/// The diagram blocks of a Markdown document, mermaid's and the kinds', that
/// [`to_html_with_diagrams`](crate::to_html_with_diagrams) writes as images when their
/// attachments are known (with the same kinds in [`crate::ToHtmlOptions::diagrams`]): in document
/// order, each diagram once. Empty blocks are skipped, and so are blocks nested so deep that the
/// conversion writes them as text.
pub fn diagrams(markdown: &str, kinds: &DiagramKinds) -> Vec<Diagram> {
    let arena = Arena::new();
    let root = crate::parse::parse(&arena, markdown);
    let mut seen = BTreeSet::new();
    crate::emit::reached_diagrams(root, kinds)
        .into_iter()
        .filter(|d| !d.source.is_empty() && seen.insert(d.file_name.clone()))
        .collect()
}

/// The language of a diagram attachment's file name: [`MERMAID`] for `mermaid-<hash>.svg`
/// ([`mermaid::is_diagram_file`]), a kind's language for `<language>-<hash>.svg` and
/// `<language>-<hash>.png` (either format, whichever the kind writes now, so a kind that changes
/// its format still recognizes the old attachments), else `None`. The hash is 16 lowercase hex
/// digits, the name exactly lowercase.
pub fn language_of_file<'k>(name: &str, kinds: &'k DiagramKinds) -> Option<&'k str> {
    if mermaid::is_diagram_file(name) {
        return Some(MERMAID);
    }
    let stem = name
        .strip_suffix(".svg")
        .or_else(|| name.strip_suffix(".png"))?;
    let (language, hash) = stem.rsplit_once('-')?;
    if !is_hash(hash) {
        return None;
    }
    kinds.0.get(language).map(|kind| kind.language.as_str())
}

/// Whether an attachment file name is a diagram's ([`language_of_file`]).
pub fn is_diagram_file(name: &str, kinds: &DiagramKinds) -> bool {
    language_of_file(name, kinds).is_some()
}

/// The source embedded in a diagram attachment, PNG ([`png::source_of`]) or SVG
/// ([`source_of`]), with its language.
pub fn source_of_attachment(data: &[u8]) -> Option<DiagramSource> {
    if data.starts_with(&png::SIGNATURE) {
        return png::source_of(data);
    }
    source_of(std::str::from_utf8(data).ok()?)
}

/// Whether a fence name matches `[a-z0-9][a-z0-9_-]{0,31}` (reserved names included).
pub(crate) fn valid_language(language: &str) -> bool {
    let b = language.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_LANGUAGE
        && matches!(b[0], b'a'..=b'z' | b'0'..=b'9')
        && b.iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// Whether a language read back from an attachment or given with a source is one a diagram can
/// have: `mermaid`, or a valid fence name ([`valid_language`]) that is not reserved (a `math`
/// block would become a formula).
pub(crate) fn is_diagram_language(language: &str) -> bool {
    language == MERMAID || (valid_language(language) && !RESERVED.contains(&language))
}

/// 16 lowercase hex digits.
fn is_hash(hash: &str) -> bool {
    hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The first 8 bytes of a digest as 16 lowercase hex digits.
fn hex16(digest: &[u8]) -> String {
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d2() -> DiagramKind {
        DiagramKind::new("d2", DiagramFormat::Svg, "1").unwrap()
    }

    fn kinds() -> DiagramKinds {
        [
            d2(),
            DiagramKind::new("plant-uml", DiagramFormat::Png, "").unwrap(),
        ]
        .into_iter()
        .collect()
    }

    /// Pinned: a change renders every diagram of every kind again. The vector is the SHA-256 of
    /// `polarion-markdown/diagram/1\nd2\nsvg\n1\na -> b`, checked with another implementation.
    #[test]
    fn pinned_hashes_and_file_names() {
        let source = "a -> b";
        assert_eq!(d2().hash(source), "771c8b0d8e1a7c2f");
        assert_eq!(
            d2().diagram("\r\na -> b  \n\n"),
            Diagram {
                language: "d2".to_owned(),
                source: source.to_owned(),
                hash: "771c8b0d8e1a7c2f".to_owned(),
                file_name: "d2-771c8b0d8e1a7c2f.svg".to_owned(),
            }
        );
        // Language, format and revision each change the hash.
        let png = DiagramKind::new("d2", DiagramFormat::Png, "1").unwrap();
        let revised = DiagramKind::new("d2", DiagramFormat::Svg, "2").unwrap();
        let other = DiagramKind::new("dot", DiagramFormat::Svg, "1").unwrap();
        let hashes: BTreeSet<String> = [d2(), png.clone(), revised, other]
            .iter()
            .map(|kind| kind.hash(source))
            .collect();
        assert_eq!(hashes.len(), 4);
        assert_eq!(
            png.diagram(source).file_name,
            format!("d2-{}.png", png.hash(source))
        );
        // The SVG policy and the title are not part of it.
        assert_eq!(
            d2().with_svg_policy(SvgPolicy::Styled)
                .with_title("D2")
                .unwrap()
                .hash(source),
            d2().hash(source)
        );
        // Mermaid keeps its own naming.
        assert_eq!(
            DiagramKinds::new().diagram("mermaid", "graph TD\n    A-->B"),
            Some(Diagram {
                language: MERMAID.to_owned(),
                source: "graph TD\n    A-->B".to_owned(),
                hash: "744d43fa10d8c687".to_owned(),
                file_name: "mermaid-744d43fa10d8c687.svg".to_owned(),
            })
        );
    }

    #[test]
    fn languages() {
        for (given, stored) in [
            ("d2", "d2"),
            ("D2", "d2"),
            ("plantuml", "plantuml"),
            ("dot_2-x", "dot_2-x"),
            ("0", "0"),
            (&"a".repeat(32), &"a".repeat(32)),
        ] {
            let kind = DiagramKind::new(given, DiagramFormat::Svg, "").unwrap();
            assert_eq!(kind.language(), stored);
            assert_eq!(kind.title(), format!("{stored} diagram"));
        }
        for refused in [
            "",
            "c++",
            "-x",
            "_x",
            "a b",
            "ä",
            "a.b",
            "a/b",
            "mermaid",
            "MERMAID",
            "math",
            &"a".repeat(33),
        ] {
            assert!(
                DiagramKind::new(refused, DiagramFormat::Svg, "").is_err(),
                "{refused:?}"
            );
        }
        assert!(DiagramKind::new("d2", DiagramFormat::Svg, "a\nb").is_err());
        assert!(DiagramKind::new("d2", DiagramFormat::Svg, &"r".repeat(65)).is_err());
        for title in ["", "  ", "a\tb", &"t".repeat(201)] {
            assert!(d2().with_title(title).is_err(), "{title:?}");
        }
        assert_eq!(d2().with_title("D2 diagram").unwrap().title(), "D2 diagram");
    }

    #[test]
    fn kinds_by_fence_name() {
        let kinds = kinds();
        assert_eq!(kinds.languages().collect::<Vec<_>>(), ["d2", "plant-uml"]);
        assert_eq!(kinds.get("D2").map(DiagramKind::language), Some("d2"));
        assert!(kinds.get("mermaid").is_none());
        assert_eq!(
            kinds.diagram("D2 title", "x").map(|d| d.language),
            Some("d2".to_owned())
        );
        assert_eq!(kinds.diagram("d2x", "x"), None);
        assert_eq!(kinds.diagram("", "x"), None);
        assert_eq!(
            kinds.diagram("Mermaid", "x").map(|d| d.language),
            Some(MERMAID.to_owned())
        );
    }

    #[test]
    fn diagram_file_names_by_kind() {
        let kinds = kinds();
        for (name, language) in [
            ("mermaid-0123456789abcdef.svg", Some(MERMAID)),
            ("d2-0123456789abcdef.svg", Some("d2")),
            // Either format: the kind may have written the other one before.
            ("d2-0123456789abcdef.png", Some("d2")),
            ("plant-uml-0123456789abcdef.png", Some("plant-uml")),
            ("plant-uml-0123456789abcdef.svg", Some("plant-uml")),
            ("mermaid-0123456789abcdef.png", None),
            ("D2-0123456789abcdef.svg", None),
            ("d2-0123456789ABCDEF.svg", None),
            ("d2-0123456789abcde.svg", None),
            ("d2-0123456789abcdef.jpg", None),
            ("d2-0123456789abcdef.svg.svg", None),
            ("1-d2-0123456789abcdef.svg", None),
            ("dot-0123456789abcdef.svg", None),
            ("uml-0123456789abcdef.png", None),
            ("-0123456789abcdef.svg", None),
            ("d2.svg", None),
            ("", None),
        ] {
            assert_eq!(language_of_file(name, &kinds), language, "{name}");
            assert_eq!(is_diagram_file(name, &kinds), language.is_some(), "{name}");
        }
        // Without kinds only mermaid's.
        let none = DiagramKinds::new();
        assert!(is_diagram_file("mermaid-0123456789abcdef.svg", &none));
        assert!(!is_diagram_file("d2-0123456789abcdef.svg", &none));
    }

    #[test]
    fn sources_of_attachments() {
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><g/></svg>";
        assert_eq!(
            source_of_attachment(embed_source(svg, "d2", "a -> b").as_bytes()),
            Some(DiagramSource::new("d2", "a -> b"))
        );
        assert_eq!(
            source_of_attachment(embed_mermaid(svg, "graph TD").as_bytes()),
            Some(DiagramSource::mermaid("graph TD"))
        );
        let png =
            png::embed_source(&png::tests::tiny(), "plant-uml", "@startuml\n@enduml").unwrap();
        assert_eq!(
            source_of_attachment(&png),
            Some(DiagramSource::new("plant-uml", "@startuml\n@enduml"))
        );
        assert_eq!(source_of_attachment(svg.as_bytes()), None);
        assert_eq!(source_of_attachment(&[0xff, 0xfe]), None);
        assert_eq!(source_of_attachment(&png::tests::tiny()), None);
    }
}
