//! `items.*`: work items.

use polarion::polarion_markdown::{RawHtml, WorkItemIds};
use polarion::{
    MarkdownReadOptions, MarkdownWriteOptions, NewWorkItem, NewWorkRecord, WorkItemUpdate,
};
use polarion_commands_derive::cmd;
use schemars::JsonSchema;
use serde::Serialize;

use crate::tests_mgmt::StepRows;
use crate::{
    ACTION_COLUMNS, CHANGE_COLUMNS, Changed, CommandError, ConstraintArg, Context, Data,
    DocumentArg, Done, Download, FieldSelection, HyperlinkArg, ITEM_COLUMNS, ItemArg, JsonObject,
    JsonValue, LinkArg, OPTION_COLUMNS, OslcLinkArg, PathArg, PlanArg, QueryArgs, REF_COLUMNS,
    Result, RevisionArg, RichText, Run, TextArg, USER_COLUMNS,
};

/// Get a work item with all fields (or only `fields`/`custom`)
#[cmd(view = object)]
pub struct Get {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Fields to fetch: `standard`, `all`, or a list of field keys
    pub fields: Option<FieldSelection>,
    /// Custom field keys to fetch in addition
    pub custom: Vec<String>,
}

impl Run for Get {
    type Output = polarion::WorkItem;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let item = self.item.resolve(cx)?;
        Ok(
            match FieldSelection::fields(self.fields.as_ref(), &self.custom) {
                None => cx.polarion.items().get(&item).await?,
                Some(fields) => cx.polarion.items().get_fields(&item, &fields).await?,
            },
        )
    }
}

/// Get a work item as it was in a repository revision.
#[cmd(view = object)]
pub struct GetInRevision {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Repository revision
    pub revision: String,
    /// Fields to fetch: `standard`, `all`, or a list of field keys
    pub fields: Option<FieldSelection>,
    /// Custom field keys to fetch in addition
    pub custom: Vec<String>,
}

impl Run for GetInRevision {
    type Output = polarion::WorkItem;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let fields = FieldSelection::fields(self.fields.as_ref(), &self.custom);
        Ok(cx
            .polarion
            .items()
            .get_in_revision(&self.item.resolve(cx)?, &self.revision, fields.as_ref())
            .await?)
    }
}

/// Search work items with a Lucene query.
#[cmd(view = table(ITEM_COLUMNS))]
pub struct Query {
    #[flatten]
    pub search: QueryArgs,
}

impl Run for Query {
    type Output = Vec<polarion::WorkItem>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx.polarion.items().query(&self.search.query(cx)).await?)
    }
}

/// Search work items, returning only their references (cheaper)
#[cmd(view = table(REF_COLUMNS))]
pub struct QueryRefs {
    #[flatten]
    pub search: QueryArgs,
}

impl Run for QueryRefs {
    type Output = Vec<polarion::ItemRef>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .query_refs(&self.search.query(cx))
            .await?)
    }
}

/// Select work items with SQL.
#[cmd(view = table(ITEM_COLUMNS))]
pub struct QuerySql {
    /// SQL query (SELECT ... FROM ...)
    #[positional]
    pub sql: String,
    /// Fields to fetch: `standard`, `all`, or a list of field keys
    pub fields: Option<FieldSelection>,
    /// Custom field keys to fetch in addition
    pub custom: Vec<String>,
    /// Search as of this baseline revision
    pub baseline: Option<String>,
}

impl Run for QuerySql {
    type Output = Vec<polarion::WorkItem>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let baseline = self.baseline;
        Ok(cx
            .polarion
            .items()
            .query_sql(
                &self.sql,
                &FieldSelection::fields(self.fields.as_ref(), &self.custom).unwrap_or_default(),
                baseline.as_deref(),
            )
            .await?)
    }
}

/// Select work item references with SQL.
#[cmd(view = table(REF_COLUMNS))]
pub struct QueryRefsSql {
    /// SQL query (SELECT ... FROM ...)
    #[positional]
    pub sql: String,
    /// Search as of this baseline revision
    pub baseline: Option<String>,
}

impl Run for QueryRefsSql {
    type Output = Vec<polarion::ItemRef>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let baseline = self.baseline;
        Ok(cx
            .polarion
            .items()
            .query_refs_sql(&self.sql, baseline.as_deref())
            .await?)
    }
}

/// Count work items matching a Lucene query.
#[cmd(view = scalar)]
pub struct Count {
    #[flatten]
    pub search: QueryArgs,
}

impl Run for Count {
    type Output = u32;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx.polarion.items().count(&self.search.query(cx)).await?)
    }
}

/// Links of a work item in both directions.
#[cmd(view = links)]
pub struct Links {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

/// A work item's links: `outgoing` from it, `incoming` from other items (each link's `item` is
/// the other end).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ItemLinks {
    pub outgoing: Vec<polarion::Link>,
    pub incoming: Vec<polarion::Link>,
}

impl Run for Links {
    type Output = ItemLinks;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let item = cx.polarion.items().get(&self.item.resolve(cx)?).await?;
        let incoming = match item.reference() {
            Some(r) => cx.polarion.items().back_links(&r).await?,
            None => Vec::new(),
        };
        Ok(ItemLinks {
            outgoing: item.links,
            incoming,
        })
    }
}

/// Links from other work items to this one.
#[cmd(view = object)]
pub struct BackLinks {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for BackLinks {
    type Output = Vec<polarion::Link>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .back_links(&self.item.resolve(cx)?)
            .await?)
    }
}

/// The change history of a work item.
#[cmd(view = table(CHANGE_COLUMNS))]
pub struct History {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for History {
    type Output = Vec<polarion::Change>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx.polarion.items().history(&self.item.resolve(cx)?).await?)
    }
}

/// Repository revisions in which a work item changed.
#[cmd(view = lines)]
pub struct Revisions {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for Revisions {
    type Output = Vec<String>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .revisions(&self.item.resolve(cx)?)
            .await?)
    }
}

/// Workflow actions available now.
#[cmd(view = table(ACTION_COLUMNS))]
pub struct Actions {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for Actions {
    type Output = Vec<polarion::WorkflowAction>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx.polarion.items().actions(&self.item.resolve(cx)?).await?)
    }
}

/// Workflow actions not available now, with the reason.
#[cmd(view = table(ACTION_COLUMNS))]
pub struct UnavailableActions {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for UnavailableActions {
    type Output = Vec<polarion::WorkflowAction>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .unavailable_actions(&self.item.resolve(cx)?)
            .await?)
    }
}

/// The workflow action performed on creation.
#[cmd(view = object)]
pub struct InitialAction {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for InitialAction {
    type Output = Option<polarion::WorkflowAction>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .initial_action(&self.item.resolve(cx)?)
            .await?)
    }
}

/// Users that may be assigned.
#[cmd(view = table(USER_COLUMNS))]
pub struct AllowedAssignees {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for AllowedAssignees {
    type Output = Vec<polarion::User>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .allowed_assignees(&self.item.resolve(cx)?)
            .await?)
    }
}

/// Users that may approve.
#[cmd(view = table(USER_COLUMNS))]
pub struct AllowedApprovers {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for AllowedApprovers {
    type Output = Vec<polarion::User>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .allowed_approvers(&self.item.resolve(cx)?)
            .await?)
    }
}

/// Options a field of this work item can take.
#[cmd(view = table(OPTION_COLUMNS))]
pub struct FieldOptions {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Field key, e.g. `status` or a custom field id
    pub key: String,
}

impl Run for FieldOptions {
    type Output = Vec<polarion::EnumOption>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .field_options(&self.item.resolve(cx)?, &self.key)
            .await?)
    }
}

/// Options of a dependent field, filtered by the controlling option.
#[cmd(view = table(OPTION_COLUMNS))]
pub struct FilteredFieldOptions {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Field key, e.g. `status` or a custom field id
    pub key: String,
    /// Option id of the controlling field
    pub filter: Option<String>,
}

impl Run for FilteredFieldOptions {
    type Output = Vec<polarion::EnumOption>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let filter = self.filter;
        Ok(cx
            .polarion
            .items()
            .filtered_field_options(&self.item.resolve(cx)?, &self.key, filter.as_deref())
            .await?)
    }
}

/// One option of a field.
#[cmd(view = object)]
pub struct FieldOption {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Field key, e.g. `status` or a custom field id
    pub key: String,
    /// Option id
    pub option: String,
}

impl Run for FieldOption {
    type Output = polarion::EnumOption;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .field_option(&self.item.resolve(cx)?, &self.key, &self.option)
            .await?)
    }
}

/// Ids of the options of a field available now.
#[cmd(view = lines)]
pub struct AvailableOptionIds {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Field key, e.g. `status` or a custom field id
    pub key: String,
}

impl Run for AvailableOptionIds {
    type Output = Vec<String>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .available_option_ids(&self.item.resolve(cx)?, &self.key)
            .await?)
    }
}

/// Options of an enumeration (by enum id) this work item can use.
#[cmd(view = table(OPTION_COLUMNS))]
pub struct EnumOptions {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Enumeration id
    pub enum_id: String,
}

impl Run for EnumOptions {
    type Output = Vec<polarion::EnumOption>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .enum_options(&self.item.resolve(cx)?, &self.enum_id)
            .await?)
    }
}

/// One option of an enumeration (by enum id)
#[cmd(view = object)]
pub struct EnumOption {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Enumeration id
    pub enum_id: String,
    /// Option id
    pub option: String,
}

impl Run for EnumOption {
    type Output = polarion::EnumOption;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .enum_option(&self.item.resolve(cx)?, &self.enum_id, &self.option)
            .await?)
    }
}

/// Ids of the options of an enumeration available now.
#[cmd(view = lines)]
pub struct AvailableEnumOptionIds {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Enumeration id
    pub enum_id: String,
}

impl Run for AvailableEnumOptionIds {
    type Output = Vec<String>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .available_enum_option_ids(&self.item.resolve(cx)?, &self.enum_id)
            .await?)
    }
}

/// The value of one custom field.
#[cmd(view = object)]
pub struct CustomField {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Field key, e.g. `status` or a custom field id
    pub key: String,
}

impl Run for CustomField {
    type Output = Option<polarion::FieldValue>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .custom_field(&self.item.resolve(cx)?, &self.key)
            .await?)
    }
}

/// Keys of the custom fields defined for a work item.
#[cmd(view = lines)]
pub struct CustomFieldKeys {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for CustomFieldKeys {
    type Output = Vec<String>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .custom_field_keys(&self.item.resolve(cx)?)
            .await?)
    }
}

/// Download an attachment.
#[cmd(view = bytes)]
pub struct Attachment {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Attachment id
    pub attachment: String,
}

impl Run for Attachment {
    type Output = Download;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Download(
            cx.polarion
                .items()
                .attachment(&self.item.resolve(cx)?, &self.attachment)
                .await?,
        ))
    }
}

/// The title in a language.
#[cmd(view = scalar)]
pub struct LocalizedTitle {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Language id (default language if omitted)
    pub language: Option<String>,
}

impl Run for LocalizedTitle {
    type Output = String;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let language = self.language;
        Ok(cx
            .polarion
            .items()
            .localized_title(&self.item.resolve(cx)?, language.as_deref())
            .await?)
    }
}

/// The description in a language.
#[cmd(view = object)]
pub struct LocalizedDescription {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Language id (default language if omitted)
    pub language: Option<String>,
}

impl Run for LocalizedDescription {
    type Output = polarion::Text;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let language = self.language;
        Ok(cx
            .polarion
            .items()
            .localized_description(&self.item.resolve(cx)?, language.as_deref())
            .await?)
    }
}

/// A work item's description as Markdown, with its mermaid diagrams as code blocks.
///
/// Mermaid diagrams written by `set-description-markdown` come back as mermaid code blocks.
/// Formatting Markdown cannot express (colors, fonts, alignment, merged cells, ...) stays inline
/// HTML, so writing the Markdown back keeps it, unless `drop-html` is set.
#[cmd(view = text)]
pub struct DescriptionMarkdown {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Drop formatting Markdown cannot express (colors, fonts, merged cells, ...) instead of keeping it as inline HTML
    pub drop_html: bool,
    /// Id prefixes whose work item links are read as plain ids, e.g. `MP` (default: the work item's own; `*`: any; `none`: no link)
    pub id_prefixes: Vec<String>,
}

impl DescriptionMarkdown {
    fn options(&self, cx: &Context<'_>) -> Result<MarkdownReadOptions> {
        read_options(cx, self.drop_html, &self.id_prefixes)
    }
}

/// The options of the Markdown reads: the diagrams of the context's languages become their
/// fenced blocks, as mermaid's do.
fn read_options(
    cx: &Context<'_>,
    drop_html: bool,
    id_prefixes: &[String],
) -> Result<MarkdownReadOptions> {
    Ok(MarkdownReadOptions {
        raw_html: if drop_html {
            RawHtml::Drop
        } else {
            RawHtml::Keep
        },
        work_items: work_item_ids(id_prefixes)?,
        diagrams: cx.renderers.kinds().clone(),
    })
}

impl Run for DescriptionMarkdown {
    type Output = String;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let options = self.options(cx)?;
        Ok(cx
            .polarion
            .items()
            .description_markdown(&self.item.resolve(cx)?, &options)
            .await?)
    }
}

/// Save a work item's description as a Markdown file, with the images it shows next to it.
///
/// Writes `<dir>/<ID>.md` and the image attachments the description shows as
/// `<dir>/<ID>/<attachment id>` (characters other than letters, digits, `.`, `_` and `-` as
/// `_`); the Markdown names them by these relative paths. Existing files are replaced. Mermaid
/// diagrams become code blocks, not files. `set-description-markdown --file <dir>/<ID>.md`
/// writes the file back: unchanged images are recognized and not uploaded again. An image the
/// server does not return keeps its `workitemimg:` source and is named in `warnings`.
#[cmd(view = object)]
pub struct ExportDescription {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// The folder to write to (created if missing)
    pub dir: PathArg,
    /// Drop formatting Markdown cannot express (colors, fonts, merged cells, ...) instead of keeping it as inline HTML
    pub drop_html: bool,
    /// Id prefixes whose work item links are read as plain ids, e.g. `MP` (default: the work item's own; `*`: any; `none`: no link)
    pub id_prefixes: Vec<String>,
}

/// The files `export-description` wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExportedDescription {
    /// The Markdown file.
    pub markdown: String,
    /// The image files, in the order the description shows them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    /// Images that were not saved.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Run for ExportDescription {
    type Output = ExportedDescription;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let options = read_options(cx, self.drop_html, &self.id_prefixes)?;
        let item = self.item.resolve(cx)?;
        // Before the server is asked: a folder that cannot be written to fails the command.
        cx.files.check(self.dir.path())?;
        // The folder of the images is named after the work item, as the Markdown file is.
        let name = export_name(item.id.as_deref());
        let export = cx
            .polarion
            .items()
            .description_markdown_export(&item, &options, &name)
            .await?;
        let dir = self.dir.path();
        let shown = |path: &std::path::Path| path.display().to_string();
        let mut images = Vec::with_capacity(export.images.len());
        for image in &export.images {
            // Segment by segment: the separators of the platform.
            let path = image.path.split('/').fold(dir.to_owned(), |p, s| p.join(s));
            cx.files.write(&path, &image.data)?;
            images.push(shown(&path));
        }
        let markdown = dir.join(format!("{name}.md"));
        cx.files.write(&markdown, export.markdown.as_bytes())?;
        Ok(ExportedDescription {
            markdown: shown(&markdown),
            images,
            warnings: export.warnings,
        })
    }
}

/// The name of an exported description: the work item's id when it is a plain file name (letters,
/// digits, `.`, `_`, `-`; a reference by URI has none), else `description`.
fn export_name(id: Option<&str>) -> String {
    id.filter(|id| {
        !id.is_empty()
            && !id.starts_with('.')
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    })
    .unwrap_or("description")
    .to_owned()
}

/// The Markdown of a write and the images it shows from local files: the text of `markdown`
/// (no images), or the content of `file` with the images it names by relative paths.
fn markdown_input(
    cx: &Context<'_>,
    markdown: Option<TextArg>,
    file: Option<&PathArg>,
) -> Result<(String, Vec<polarion::LocalImage>)> {
    match (markdown, file) {
        (Some(TextArg(text)), None) => Ok((text, Vec::new())),
        (None, Some(file)) => {
            let text = crate::files::read_text(&cx.files, file.path())?;
            let images = crate::files::local_images(&cx.files, file.path(), &text)?;
            Ok((text, images))
        }
        (Some(_), Some(_)) => Err(CommandError::invalid(
            "give either `markdown` or `file`, not both",
        )),
        (None, None) => Err(CommandError::invalid(
            "give the Markdown: `markdown` (the text) or `file` (a Markdown file)",
        )),
    }
}

/// `id-prefixes` as the library's option: none, the work item's own prefix (`None`); `*`, any
/// id; `none`, no id. Anything else must be a prefix the conversion recognizes (`MP`, `MY_PROJ`):
/// an uppercase letter, then uppercase letters, digits or `_`.
fn work_item_ids(prefixes: &[String]) -> Result<Option<WorkItemIds>> {
    let prefixes: Vec<&str> = prefixes
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect();
    if prefixes.is_empty() {
        return Ok(None);
    }
    if prefixes.contains(&"*") {
        return Ok(Some(WorkItemIds::Any));
    }
    if prefixes.contains(&"none") {
        if prefixes.len() > 1 {
            return Err(CommandError::invalid(
                "id-prefixes: `none` cannot be combined with prefixes",
            ));
        }
        return Ok(Some(WorkItemIds::Off));
    }
    for prefix in &prefixes {
        let mut bytes = prefix.bytes();
        let valid = bytes.next().is_some_and(|b| b.is_ascii_uppercase())
            && prefix.len() > 1
            && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        if !valid {
            return Err(CommandError::invalid(format!(
                "id-prefixes: `{prefix}` is not a work item id prefix (an uppercase letter, then \
                 uppercase letters, digits or `_`, e.g. `MP` for MP-42; `*`: any id; `none`: no \
                 link)"
            )));
        }
    }
    Ok(Some(WorkItemIds::Prefixes(
        prefixes.into_iter().map(str::to_owned).collect(),
    )))
}

/// The options of the Markdown writes; fenced code is highlighted, with the context's grammars
/// (loaded now if they were not), and the diagrams of the context's languages are rendered by
/// their renderers.
fn write_options(
    cx: &Context<'_>,
    id_prefixes: &[String],
    keep_orphans: bool,
    allow_unrendered: bool,
) -> Result<MarkdownWriteOptions> {
    Ok(MarkdownWriteOptions {
        work_items: work_item_ids(id_prefixes)?,
        keep_orphans,
        allow_unrendered,
        syntaxes: cx.markdown.syntaxes()?,
        diagrams: cx.renderers.renderers().clone(),
        ..MarkdownWriteOptions::default()
    })
}

/// Whether a comment is in a resolved thread.
#[cmd(view = scalar)]
pub struct CommentResolved {
    /// Comment URI
    #[positional]
    pub comment: String,
}

impl Run for CommentResolved {
    type Output = bool;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .is_comment_resolved(&self.comment)
            .await?)
    }
}

/// Source code resources linked to a work item.
#[cmd(view = object)]
pub struct LinkedResources {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for LinkedResources {
    type Output = Vec<polarion::soap::types::LinkedResource>;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .linked_resources(&self.item.resolve(cx)?)
            .await?)
    }
}

/// Create a work item (optionally inside a document, under a parent); fields a workflow requires
/// at creation (categories, assignees, links, ...) are written in the same transaction
#[cmd(write, view = object)]
pub struct Create {
    /// Project id (default: POLARION_PROJECT or -p)
    pub project: Option<String>,
    /// Work item type id, e.g. `requirement`
    pub r#type: String,
    /// Title
    pub title: String,
    /// Description
    pub description: Option<RichText>,
    /// Priority id
    pub priority: Option<String>,
    /// Severity id
    pub severity: Option<String>,
    /// Due date (YYYY-MM-DD)
    pub due_date: Option<String>,
    /// Initial estimate, e.g. `2d`
    pub initial_estimate: Option<String>,
    /// Remaining estimate
    pub remaining_estimate: Option<String>,
    /// Custom field values by key (typed by the field definitions)
    pub custom_fields: Option<JsonObject>,
    /// Create inside this document
    pub document: Option<DocumentArg>,
    /// Parent work item inside the document
    pub parent: Option<ItemArg>,
    /// Category ids. This and the following fields are written right after the create, in the
    /// same transaction: give here what the project's workflow requires at creation
    pub categories: Vec<String>,
    /// Assignee user ids
    pub assignees: Vec<String>,
    /// User ids to request approvals from
    pub approvees: Vec<String>,
    /// Hyperlinks: ROLE=URL or {role, url}
    pub hyperlinks: Vec<HyperlinkArg>,
    /// Links to other work items: ROLE=ITEM, ROLE=ITEM@REVISION or {role, item, revision, suspect}
    pub links: Vec<LinkArg>,
    /// Planning constraints: CONSTRAINT=DATE or {constraint, date}
    pub planning_constraints: Vec<ConstraintArg>,
    /// Plans to add the work item to: URI, ID or PROJECT/ID
    pub planned_in: Vec<PlanArg>,
    /// Test steps: [[cell, ...], ...]; cells are text or {type, content}
    pub test_steps: Option<StepRows>,
    /// Links to work items on other servers: ROLE=URL or {role, url}
    pub external_links: Vec<HyperlinkArg>,
    /// Links to OSLC resources: ROLE=LABEL=URL or {role, label, url}
    pub oslc_links: Vec<OslcLinkArg>,
    /// Source repository revisions: REVISION, REPOSITORY=REVISION or {repository, revision}
    pub linked_revisions: Vec<RevisionArg>,
}

/// A new work item: its reference and URI.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Created {
    pub item: polarion::ItemRef,
    pub uri: String,
}

impl Run for Create {
    type Output = Created;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let project = cx.project(self.project.as_deref())?;
        let kind = self.r#type;
        let custom = self.custom_fields.unwrap_or_default().0;
        let definitions = if custom.is_empty() {
            Vec::new()
        } else {
            cx.polarion.schema().custom_fields(&project, &kind).await?
        };
        let mut new = NewWorkItem::new(&project, &kind, self.title);
        new.description = self.description.map(polarion::Text::from);
        new.priority = self.priority;
        new.severity = self.severity;
        new.due_date = self.due_date;
        new.initial_estimate = self.initial_estimate;
        new.remaining_estimate = self.remaining_estimate;
        new.custom_fields = crate::values::custom_values(&custom, &definitions)?
            .into_iter()
            .filter_map(|(k, v)| Some((k, v?)))
            .collect();
        new.categories = self.categories;
        new.assignees = self.assignees;
        new.approvees = self.approvees;
        new.hyperlinks = self
            .hyperlinks
            .into_iter()
            .map(|h| polarion::NewHyperlink {
                role: h.role,
                url: h.url,
            })
            .collect();
        new.links = self
            .links
            .iter()
            .map(|l| l.resolve(cx))
            .collect::<Result<_>>()?;
        new.planning_constraints = self
            .planning_constraints
            .into_iter()
            .map(|c| polarion::NewPlanningConstraint {
                constraint: c.constraint,
                date: c.date,
            })
            .collect();
        for plan in &self.planned_in {
            new.planned_in.push(plan.resolve(cx).await?);
        }
        new.test_steps = self.test_steps.map_or_else(Vec::new, |rows| {
            rows.0
                .into_iter()
                .map(|row| row.into_iter().map(polarion::Text::from).collect())
                .collect()
        });
        new.external_links = self
            .external_links
            .into_iter()
            .map(|h| polarion::NewExternalLink {
                role: h.role,
                url: h.url,
            })
            .collect();
        new.oslc_links = self
            .oslc_links
            .into_iter()
            .map(|o| polarion::NewOslcLink {
                role: o.role,
                url: o.url,
                label: o.label,
            })
            .collect();
        new.linked_revisions = self
            .linked_revisions
            .into_iter()
            .map(|r| polarion::NewLinkedRevision {
                repository: r.repository,
                revision: r.revision,
            })
            .collect();
        let created = match &self.document {
            Some(document) => {
                let parent = self.parent.as_ref().map(|i| i.resolve(cx)).transpose()?;
                cx.polarion
                    .items()
                    .create_in_document(&new, &document.resolve(cx)?, parent.as_ref())
                    .await?
            }
            None => cx.polarion.items().create(&new).await?,
        };
        Ok(Created {
            uri: created.uri.clone(),
            item: created,
        })
    }
}

/// Change fields of a work item (status changes go through `transition`)
#[cmd(write, view = done)]
pub struct Update {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Title
    pub title: Option<String>,
    /// Description
    pub description: Option<RichText>,
    /// Priority id
    pub priority: Option<String>,
    /// Severity id
    pub severity: Option<String>,
    /// Resolution id
    pub resolution: Option<String>,
    /// Due date (YYYY-MM-DD)
    pub due_date: Option<String>,
    /// Initial estimate
    pub initial_estimate: Option<String>,
    /// Remaining estimate
    pub remaining_estimate: Option<String>,
    /// Time spent
    pub time_spent: Option<String>,
    /// Custom field values by key; null clears a field
    pub custom_fields: Option<JsonObject>,
    /// Standard field keys to clear
    pub clear: Vec<String>,
}

impl Run for Update {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let item = self.item.resolve(cx)?;
        let definitions = if self.custom_fields.clone().unwrap_or_default().0.is_empty() {
            Vec::new()
        } else {
            cx.polarion.schema().custom_fields_of(&item).await?
        };
        let update = WorkItemUpdate {
            title: self.title,
            description: self.description.map(polarion::Text::from),
            priority: self.priority,
            severity: self.severity,
            resolution: self.resolution,
            due_date: self.due_date,
            initial_estimate: self.initial_estimate,
            remaining_estimate: self.remaining_estimate,
            time_spent: self.time_spent,
            custom_fields: crate::values::custom_values(
                &self.custom_fields.clone().unwrap_or_default().0,
                &definitions,
            )?,
            clear: self.clear,
        };
        cx.polarion.items().update(&item, &update).await?;
        Ok(Done)
    }
}

/// Replace the description with Markdown (mermaid diagrams become SVG attachments).
///
/// With `file`, the Markdown is read from that file, and the images it names by relative paths
/// (`![](img/a.png)`, PNG, JPEG, GIF, WebP or SVG, in the file's folder or below it) are attached
/// to the work item and shown inline; an image the work item already has an attachment with the
/// same content for is not uploaded again. Image attachments are never deleted.
///
/// Each mermaid code block is rendered to SVG, attached as `mermaid-<hash>.svg` and shown as an
/// image; a diagram that already has its attachment is not uploaded again. A diagram that cannot
/// be rendered fails the command before anything is written, unless `allow-unrendered` is set.
/// Afterwards the diagram attachments only the old description showed are deleted, unless
/// `keep-orphans` is set. Ids with the work item's own prefix, such as `MP-1`, become links.
#[cmd(write, view = object)]
pub struct SetDescriptionMarkdown {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// The new description: the Markdown text itself
    pub markdown: Option<TextArg>,
    /// A Markdown file to read the new description from instead; its relative images are attached
    pub file: Option<PathArg>,
    /// Keep the diagram attachments the old description showed and the new one does not
    pub keep_orphans: bool,
    /// Write a mermaid diagram that cannot be rendered as a code block, with a warning, instead of failing
    pub allow_unrendered: bool,
    /// Id prefixes whose ids become work item links, e.g. `MP` (default: the work item's own; `*`: any; `none`: no link)
    pub id_prefixes: Vec<String>,
}

impl Run for SetDescriptionMarkdown {
    type Output = polarion::MarkdownUpdate;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let mut options = write_options(
            cx,
            &self.id_prefixes,
            self.keep_orphans,
            self.allow_unrendered,
        )?;
        let item = self.item.resolve(cx)?;
        let (markdown, images) = markdown_input(cx, self.markdown, self.file.as_ref())?;
        options.images = images;
        Ok(cx
            .polarion
            .items()
            .set_description_markdown(&item, &markdown, &options)
            .await?)
    }
}

/// Append Markdown to the description as a new paragraph.
///
/// As `set-description-markdown`, except that no attachment is deleted. A `text/plain`
/// description is converted to HTML first. The description is read, extended and written back:
/// a change someone makes in between is lost. `file` reads the Markdown from a file and attaches
/// its relative images, as for `set-description-markdown`.
#[cmd(write, view = object)]
pub struct AppendDescriptionMarkdown {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// The Markdown to append: the text itself
    pub markdown: Option<TextArg>,
    /// A Markdown file to read the text from instead; its relative images are attached
    pub file: Option<PathArg>,
    /// Write a mermaid diagram that cannot be rendered as a code block, with a warning, instead of failing
    pub allow_unrendered: bool,
    /// Id prefixes whose ids become work item links, e.g. `MP` (default: the work item's own; `*`: any; `none`: no link)
    pub id_prefixes: Vec<String>,
}

impl Run for AppendDescriptionMarkdown {
    type Output = polarion::MarkdownUpdate;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let mut options = write_options(cx, &self.id_prefixes, false, self.allow_unrendered)?;
        let item = self.item.resolve(cx)?;
        let (markdown, images) = markdown_input(cx, self.markdown, self.file.as_ref())?;
        options.images = images;
        Ok(cx
            .polarion
            .items()
            .append_description_markdown(&item, &markdown, &options)
            .await?)
    }
}

/// Set (or with null clear) one custom field.
#[cmd(write, view = done)]
pub struct SetCustomField {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Field key, e.g. `status` or a custom field id
    pub key: String,
    /// The value (typed by the field definition); null or absent clears
    pub value: Option<JsonValue>,
}

impl Run for SetCustomField {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let item = self.item.resolve(cx)?;
        let key = self.key;
        let value = match self.value {
            None => None,
            Some(JsonValue(raw)) => {
                let definition = cx.polarion.schema().custom_field_of(&item, &key).await?;
                polarion::FieldValue::coerce(&raw, &definition)?
            }
        };
        cx.polarion
            .items()
            .set_custom_field(&item, &key, value.as_ref())
            .await?;
        Ok(Done)
    }
}

/// Clear fields by key.
#[cmd(write, view = done)]
pub struct ClearFields {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Field keys
    pub fields: Vec<String>,
}

impl Run for ClearFields {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .clear_fields(&self.item.resolve(cx)?, &self.fields)
            .await?;
        Ok(Done)
    }
}

/// Delete a work item.
#[cmd(write, view = done)]
pub struct Delete {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for Delete {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion.items().delete(&self.item.resolve(cx)?).await?;
        Ok(Done)
    }
}

/// Move a work item into (or within) a document.
#[cmd(write, view = done)]
pub struct MoveToDocument {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Target document
    pub document: DocumentArg,
    /// Parent work item (top level if omitted)
    pub parent: Option<ItemArg>,
    /// Position among the parent's children (end if omitted)
    pub position: Option<u32>,
    /// Keep the position in the document flow
    pub retain_flow: bool,
}

impl Run for MoveToDocument {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let parent = self.parent.as_ref().map(|i| i.resolve(cx)).transpose()?;
        cx.polarion
            .items()
            .move_to_document(
                &self.item.resolve(cx)?,
                &self.document.resolve(cx)?,
                parent.as_ref(),
                self.position,
                self.retain_flow,
            )
            .await?;
        Ok(Done)
    }
}

/// Perform a workflow action by id (see `actions`)
#[cmd(write, view = done)]
pub struct PerformAction {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Action id
    pub action: i32,
}

impl Run for PerformAction {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .perform_action(&self.item.resolve(cx)?, self.action)
            .await?;
        Ok(Done)
    }
}

/// Move a work item to a status via the matching workflow action.
#[cmd(write, view = object)]
pub struct Transition {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Target status id
    pub status: String,
}

impl Run for Transition {
    type Output = polarion::WorkflowAction;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .transition(&self.item.resolve(cx)?, &self.status)
            .await?)
    }
}

/// Reset the workflow to the initial status.
#[cmd(write, view = done)]
pub struct ResetWorkflow {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for ResetWorkflow {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .reset_workflow(&self.item.resolve(cx)?)
            .await?;
        Ok(Done)
    }
}

/// Comment on a work item; returns the comment URI.
#[cmd(write, view = scalar)]
pub struct AddComment {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Text: a string (plain text) or {type: text/html, content}
    pub text: RichText,
    /// Title
    pub title: Option<String>,
}

impl Run for AddComment {
    type Output = String;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let title = self.title;
        Ok(cx
            .polarion
            .items()
            .add_comment(
                &self.item.resolve(cx)?,
                title.as_deref(),
                &polarion::Text::from(self.text),
            )
            .await?)
    }
}

/// Comment visible only to some users or roles.
#[cmd(write, view = scalar)]
pub struct AddRestrictedComment {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Text: a string (plain text) or {type: text/html, content}
    pub text: RichText,
    /// Title
    pub title: String,
    /// User ids or roles
    pub visible_to: Vec<String>,
}

impl Run for AddRestrictedComment {
    type Output = String;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .add_restricted_comment(
                &self.item.resolve(cx)?,
                &self.title,
                &polarion::Text::from(self.text),
                &self.visible_to,
            )
            .await?)
    }
}

/// Reply to a comment.
#[cmd(write, view = scalar)]
pub struct ReplyToComment {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Comment URI
    pub comment: String,
    /// Text: a string (plain text) or {type: text/html, content}
    pub text: RichText,
}

impl Run for ReplyToComment {
    type Output = String;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(cx
            .polarion
            .items()
            .reply_to_comment(
                &self.item.resolve(cx)?,
                &self.comment,
                &polarion::Text::from(self.text),
            )
            .await?)
    }
}

/// Mark a comment resolved or unresolved.
#[cmd(write, view = done)]
pub struct SetCommentResolved {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Comment URI
    pub comment: String,
    /// Resolved
    pub resolved: bool,
}

impl Run for SetCommentResolved {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .set_comment_resolved(&self.item.resolve(cx)?, &self.comment, self.resolved)
            .await?;
        Ok(Done)
    }
}

/// Replace the tags of a comment.
#[cmd(write, view = done)]
pub struct SetCommentTags {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Comment URI
    pub comment: String,
    /// Tag ids
    pub tags: Vec<String>,
}

impl Run for SetCommentTags {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let tags = self.tags;
        let tags: Vec<&str> = tags.iter().map(String::as_str).collect();
        cx.polarion
            .items()
            .set_comment_tags(&self.item.resolve(cx)?, &self.comment, &tags)
            .await?;
        Ok(Done)
    }
}

/// Link to another work item.
#[cmd(write, view = done)]
pub struct AddLink {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Link role id, e.g. `parent`, `relates_to`
    pub role: String,
    /// The linked work item
    pub target: ItemArg,
}

impl Run for AddLink {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .add_link(
                    &self.item.resolve(cx)?,
                    &self.role,
                    &self.target.resolve(cx)?,
                )
                .await?,
        ))
    }
}

/// Remove a link.
#[cmd(write, view = done)]
pub struct RemoveLink {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Link role id, e.g. `parent`, `relates_to`
    pub role: String,
    /// The linked work item
    pub target: ItemArg,
}

impl Run for RemoveLink {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .remove_link(
                    &self.item.resolve(cx)?,
                    &self.role,
                    &self.target.resolve(cx)?,
                )
                .await?,
        ))
    }
}

/// Link to another work item pinned to a revision, optionally suspect.
#[cmd(write, view = done)]
pub struct AddLinkAtRevision {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Link role id, e.g. `parent`, `relates_to`
    pub role: String,
    /// The linked work item
    pub target: ItemArg,
    /// Revision (HEAD if omitted)
    pub revision: Option<String>,
    /// Mark suspect
    pub suspect: bool,
}

impl Run for AddLinkAtRevision {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let revision = self.revision;
        Ok(Changed::from(
            cx.polarion
                .items()
                .add_link_at_revision(
                    &self.item.resolve(cx)?,
                    &self.role,
                    &self.target.resolve(cx)?,
                    revision.as_deref(),
                    self.suspect,
                )
                .await?,
        ))
    }
}

/// Add a hyperlink.
#[cmd(write, view = done)]
pub struct AddHyperlink {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// URL
    pub url: String,
    /// Link role id, e.g. `parent`, `relates_to`
    pub role: String,
}

impl Run for AddHyperlink {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .add_hyperlink(&self.item.resolve(cx)?, &self.url, &self.role)
                .await?,
        ))
    }
}

/// Remove a hyperlink.
#[cmd(write, view = done)]
pub struct RemoveHyperlink {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// URL
    pub url: String,
}

impl Run for RemoveHyperlink {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .remove_hyperlink(&self.item.resolve(cx)?, &self.url)
                .await?,
        ))
    }
}

/// Link a work item on another server (OSLC) by URL.
#[cmd(write, view = done)]
pub struct AddExternalLink {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// URL
    pub url: String,
    /// Link role id, e.g. `parent`, `relates_to`
    pub role: String,
}

impl Run for AddExternalLink {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .add_external_link(&self.item.resolve(cx)?, &self.url, &self.role)
                .await?,
        ))
    }
}

/// Remove an external link.
#[cmd(write, view = done)]
pub struct RemoveExternalLink {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// URL
    pub url: String,
    /// Link role id, e.g. `parent`, `relates_to`
    pub role: String,
}

impl Run for RemoveExternalLink {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .remove_external_link(&self.item.resolve(cx)?, &self.url, &self.role)
                .await?,
        ))
    }
}

/// Link an OSLC resource with a label.
#[cmd(write, view = done)]
pub struct AddOslcLink {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// URL
    pub url: String,
    /// Link role id, e.g. `parent`, `relates_to`
    pub role: String,
    /// Label
    pub label: String,
}

impl Run for AddOslcLink {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .add_oslc_link(&self.item.resolve(cx)?, &self.url, &self.role, &self.label)
                .await?,
        ))
    }
}

/// Link a repository revision.
#[cmd(write, view = done)]
pub struct AddLinkedRevision {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Revision
    pub revision: String,
    /// Repository (default repository if omitted)
    pub repository: Option<String>,
}

impl Run for AddLinkedRevision {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let repository = self.repository;
        Ok(Changed::from(
            cx.polarion
                .items()
                .add_linked_revision(
                    &self.item.resolve(cx)?,
                    repository.as_deref(),
                    &self.revision,
                )
                .await?,
        ))
    }
}

/// Unlink a repository revision.
#[cmd(write, view = done)]
pub struct RemoveLinkedRevision {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Revision
    pub revision: String,
    /// Repository
    pub repository: Option<String>,
}

impl Run for RemoveLinkedRevision {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let repository = self.repository;
        Ok(Changed::from(
            cx.polarion
                .items()
                .remove_linked_revision(
                    &self.item.resolve(cx)?,
                    repository.as_deref(),
                    &self.revision,
                )
                .await?,
        ))
    }
}

/// Add a planning constraint.
#[cmd(write, view = done)]
pub struct AddPlanningConstraint {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Date
    pub date: String,
    /// Constraint id
    pub constraint: String,
}

impl Run for AddPlanningConstraint {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .add_planning_constraint(&self.item.resolve(cx)?, &self.date, &self.constraint)
                .await?,
        ))
    }
}

/// Remove a planning constraint.
#[cmd(write, view = done)]
pub struct RemovePlanningConstraint {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Date
    pub date: String,
    /// Constraint id
    pub constraint: String,
}

impl Run for RemovePlanningConstraint {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .remove_planning_constraint(&self.item.resolve(cx)?, &self.date, &self.constraint)
                .await?,
        ))
    }
}

/// Assign a user.
#[cmd(write, view = done)]
pub struct AddAssignee {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// User id
    pub user: String,
}

impl Run for AddAssignee {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .add_assignee(&self.item.resolve(cx)?, &self.user)
                .await?,
        ))
    }
}

/// Unassign a user.
#[cmd(write, view = done)]
pub struct RemoveAssignee {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// User id
    pub user: String,
}

impl Run for RemoveAssignee {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .remove_assignee(&self.item.resolve(cx)?, &self.user)
                .await?,
        ))
    }
}

/// Add a category.
#[cmd(write, view = done)]
pub struct AddCategory {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Category id
    pub category: String,
}

impl Run for AddCategory {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .add_category(&self.item.resolve(cx)?, &self.category)
                .await?,
        ))
    }
}

/// Remove a category.
#[cmd(write, view = done)]
pub struct RemoveCategory {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Category id
    pub category: String,
}

impl Run for RemoveCategory {
    type Output = Changed;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        Ok(Changed::from(
            cx.polarion
                .items()
                .remove_category(&self.item.resolve(cx)?, &self.category)
                .await?,
        ))
    }
}

/// Request an approval from a user.
#[cmd(write, view = done)]
pub struct AddApprovee {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// User id
    pub user: String,
}

impl Run for AddApprovee {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .add_approvee(&self.item.resolve(cx)?, &self.user)
            .await?;
        Ok(Done)
    }
}

/// Remove an approver.
#[cmd(write, view = done)]
pub struct RemoveApprovee {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// User id
    pub user: String,
}

impl Run for RemoveApprovee {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .remove_approvee(&self.item.resolve(cx)?, &self.user)
            .await?;
        Ok(Done)
    }
}

/// Set a user's approval status.
#[cmd(write, view = done)]
pub struct SetApproval {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// User id
    pub user: String,
    /// e.g. `approved`, `disapproved`, `waiting`
    pub status: String,
}

impl Run for SetApproval {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .set_approval(&self.item.resolve(cx)?, &self.user, &self.status)
            .await?;
        Ok(Done)
    }
}

/// Attach a file.
#[cmd(write, view = done)]
pub struct AddAttachment {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// File name
    pub file_name: String,
    /// Title
    pub title: String,
    /// Content
    pub data: Data,
}

impl Run for AddAttachment {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .add_attachment(
                &self.item.resolve(cx)?,
                &self.file_name,
                &self.title,
                &self.data.0,
            )
            .await?;
        Ok(Done)
    }
}

/// Change an attachment's file name, title or content.
#[cmd(write, view = done)]
pub struct UpdateAttachment {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Attachment id
    pub attachment: String,
    /// File name
    pub file_name: Option<String>,
    /// Title
    pub title: Option<String>,
    /// Content
    pub data: Option<Data>,
}

impl Run for UpdateAttachment {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let (file_name, title, data) = (self.file_name, self.title, self.data.map(|d| d.0));
        cx.polarion
            .items()
            .update_attachment(
                &self.item.resolve(cx)?,
                &self.attachment,
                file_name.as_deref(),
                title.as_deref(),
                data.as_deref(),
            )
            .await?;
        Ok(Done)
    }
}

/// Delete an attachment.
#[cmd(write, view = done)]
pub struct DeleteAttachment {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Attachment id
    pub attachment: String,
}

impl Run for DeleteAttachment {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .delete_attachment(&self.item.resolve(cx)?, &self.attachment)
            .await?;
        Ok(Done)
    }
}

/// Book time.
#[cmd(write, view = done)]
pub struct AddWorkRecord {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// User id
    pub user: String,
    /// Date (YYYY-MM-DD)
    pub date: String,
    /// Duration, e.g. `2h`
    pub time_spent: String,
    /// Work record type id (needed with a comment)
    pub r#type: Option<String>,
    /// Comment
    pub comment: Option<String>,
}

impl Run for AddWorkRecord {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let record = NewWorkRecord {
            user: self.user,
            date: self.date,
            time_spent: self.time_spent,
            kind: self.r#type,
            comment: self.comment,
        };
        cx.polarion
            .items()
            .add_work_record(&self.item.resolve(cx)?, &record)
            .await?;
        Ok(Done)
    }
}

/// Delete a work record.
#[cmd(write, view = done)]
pub struct DeleteWorkRecord {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Work record URI
    pub record: String,
}

impl Run for DeleteWorkRecord {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .delete_work_record(&self.item.resolve(cx)?, &self.record)
            .await?;
        Ok(Done)
    }
}

/// Set the title in a language.
#[cmd(write, view = done)]
pub struct SetLocalizedTitle {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Language id (default language if omitted)
    pub language: Option<String>,
    /// Title (clears if omitted)
    pub title: Option<String>,
}

impl Run for SetLocalizedTitle {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let (language, title) = (self.language, self.title);
        cx.polarion
            .items()
            .set_localized_title(
                &self.item.resolve(cx)?,
                language.as_deref(),
                title.as_deref(),
            )
            .await?;
        Ok(Done)
    }
}

/// Set the description in a language.
#[cmd(write, view = done)]
pub struct SetLocalizedDescription {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
    /// Language id (default language if omitted)
    pub language: Option<String>,
    /// Description (clears if omitted)
    pub description: Option<RichText>,
}

impl Run for SetLocalizedDescription {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        let (language, description) = (self.language, self.description.map(polarion::Text::from));
        cx.polarion
            .items()
            .set_localized_description(
                &self.item.resolve(cx)?,
                language.as_deref(),
                description.as_ref(),
            )
            .await?;
        Ok(Done)
    }
}

/// Mark links to the work item suspect.
#[cmd(write, view = done)]
pub struct AutoSuspect {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for AutoSuspect {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .auto_suspect(&self.item.resolve(cx)?)
            .await?;
        Ok(Done)
    }
}

/// Assign by the project's rules.
#[cmd(write, view = done)]
pub struct AutoAssign {
    /// Work item: ID (in the default project), PROJECT/ID, or URI
    #[positional]
    pub item: ItemArg,
}

impl Run for AutoAssign {
    type Output = Done;

    async fn run(self, cx: &Context<'_>) -> Result<Self::Output> {
        cx.polarion
            .items()
            .auto_assign(&self.item.resolve(cx)?)
            .await?;
        Ok(Done)
    }
}

// ---- reads

// ---- writes

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn id_prefixes_choose_the_linked_ids() {
        let ids = |list: &[&str]| work_item_ids(&strings(list)).map_err(|e| e.message);
        assert_eq!(ids(&[]), Ok(None));
        assert_eq!(ids(&[" ", ""]), Ok(None));
        assert_eq!(
            ids(&["MP", " OP ", "MY_PROJ2"]),
            Ok(Some(WorkItemIds::Prefixes(strings(&[
                "MP", "OP", "MY_PROJ2"
            ]))))
        );
        assert_eq!(ids(&["MP", "*"]), Ok(Some(WorkItemIds::Any)));
        assert_eq!(ids(&["none"]), Ok(Some(WorkItemIds::Off)));
        assert!(
            ids(&["none", "MP"])
                .unwrap_err()
                .contains("cannot be combined")
        );
        // Prefixes the conversion would never find refuse the command instead of linking nothing.
        for bad in ["mp", "Mp", "MP-", "M", "1P", "M P", "MP,", "_MP"] {
            let e = ids(&["OP", bad]).unwrap_err();
            assert!(
                e.starts_with(&format!(
                    "id-prefixes: `{bad}` is not a work item id prefix"
                )),
                "{bad}: {e}"
            );
        }
    }

    #[test]
    fn markdown_options_come_from_the_arguments() {
        let polarion =
            polarion::Polarion::builder("http://localhost:9", polarion::Auth::Token("t".into()))
                .build()
                .unwrap();
        let cx = Context::new(&polarion, None);
        let read: DescriptionMarkdown = crate::parse_as(json!({"item": "P-1"})).unwrap();
        assert_eq!(read.options(&cx).unwrap(), MarkdownReadOptions::default());
        let read: DescriptionMarkdown =
            crate::parse_as(json!({"item": "P-1", "drop-html": true, "id-prefixes": "MP, OP"}))
                .unwrap();
        assert_eq!(
            read.options(&cx).unwrap(),
            MarkdownReadOptions {
                raw_html: RawHtml::Drop,
                work_items: Some(WorkItemIds::Prefixes(strings(&["MP", "OP"]))),
                ..MarkdownReadOptions::default()
            }
        );
        let read: DescriptionMarkdown =
            crate::parse_as(json!({"item": "P-1", "id-prefixes": "mp"})).unwrap();
        assert!(read.options(&cx).is_err());

        assert_eq!(
            write_options(&cx, &[], false, false).unwrap(),
            MarkdownWriteOptions::default()
        );
        assert!(write_options(&cx, &strings(&["mp"]), false, false).is_err());
        assert_eq!(
            write_options(&cx, &strings(&["*"]), true, true).unwrap(),
            MarkdownWriteOptions {
                work_items: Some(WorkItemIds::Any),
                highlight: true,
                syntaxes: polarion::polarion_markdown::Syntaxes::default(),
                keep_orphans: true,
                allow_unrendered: true,
                images: Vec::new(),
                diagrams: polarion::Renderers::default(),
            }
        );

        // The context's grammars, loaded by the first write that needs them; a grammar that
        // does not load fails the write, not the context.
        let d2 = std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../polarion-markdown/tests/fixtures/syntaxes/d2.sublime-syntax"
        ));
        let settings = crate::MarkdownSettings::new(vec![d2]);
        let options = write_options(&cx.with_markdown(&settings), &[], false, false).unwrap();
        assert_eq!(options.syntaxes.custom_languages(), ["d2", "d2lang"]);
        assert_eq!(options.syntaxes, settings.syntaxes().unwrap());
        let broken = crate::MarkdownSettings::new(vec!["no-such.sublime-syntax".into()]);
        let e = write_options(&cx.with_markdown(&broken), &[], false, false).unwrap_err();
        assert_eq!(e.code, "config");

        // The context's renderers: their languages are read back and rendered, by the same
        // renderer.
        let exe = std::env::current_exe().unwrap();
        let renderers = crate::RendererSettings::from_toml(
            &format!("[renderers.d2]\ncommand = '{}'\n", exe.display()),
            exe.parent().unwrap(),
        )
        .unwrap();
        let cx = cx.with_renderers(&renderers);
        let read: DescriptionMarkdown = crate::parse_as(json!({"item": "P-1"})).unwrap();
        let options = read.options(&cx).unwrap();
        assert_eq!(&options.diagrams, renderers.kinds());
        assert_eq!(options.diagrams.languages().collect::<Vec<_>>(), ["d2"]);
        let options = write_options(&cx, &[], false, false).unwrap();
        assert_eq!(&options.diagrams, renderers.renderers());
        assert!(options.diagrams.renderer.is_some());
        assert!(format!("{cx:?}").contains(r#"renderers: ["d2"]"#), "{cx:?}");
    }

    #[test]
    fn the_markdown_of_a_write_is_text_or_a_file() {
        let polarion =
            polarion::Polarion::builder("http://localhost:9", polarion::Auth::Token("t".into()))
                .build()
                .unwrap();
        let cx = Context::new(&polarion, None);
        let text = || Some(TextArg("# T".into()));
        let file = PathArg("d.md".into());
        assert_eq!(
            markdown_input(&cx, text(), None).unwrap(),
            ("# T".to_owned(), Vec::new())
        );
        for (markdown, file, why) in [
            (text(), Some(&file), "not both"),
            (None, None, "give the Markdown"),
            // A context has no local files unless it is given some.
            (None, Some(&file), "not available"),
        ] {
            let e = markdown_input(&cx, markdown, file).unwrap_err();
            assert_eq!(e.code, "invalid");
            assert!(e.message.contains(why), "{}", e.message);
        }
    }

    #[test]
    fn exports_are_named_after_plain_ids() {
        assert_eq!(export_name(Some("MP-12")), "MP-12");
        assert_eq!(export_name(Some("a_b.c")), "a_b.c");
        for id in [
            None,
            Some(""),
            Some(".."),
            Some("a/b"),
            Some("a\\b"),
            Some("ä"),
        ] {
            assert_eq!(export_name(id), "description", "{id:?}");
        }
    }
}
