//! Work item descriptions as Markdown: the write guard, the diagram attachments (rendered,
//! uploaded, reused, deleted; mermaid's and those of kinds, rendered by an in-test
//! `FakeRenderer`), reading diagrams back, and the requests each call sends.

mod common;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use common::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polarion::polarion_markdown::diagram::{self, DiagramFormat, png};
use polarion::polarion_markdown::{
    self as md, DiagramKind, DiagramKinds, DiagramSource, DiagramSources, RawHtml, ToHtmlOptions,
    ToMarkdownOptions, WorkItemIds, mermaid,
};
use polarion::{
    Auth, DiagramAttachment, DiagramRenderer, Error, ItemRef, MarkdownReadOptions, MarkdownUpdate,
    MarkdownWriteOptions, Polarion, RenderError, RenderLimits, Renderers,
};
use serde_json::json;
use wiremock::matchers::{body_string_contains, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A diagram and its file name (pinned by the conversion's tests).
const SIMPLE: &str = "graph TD\n    A-->B";
const FILE: &str = "mermaid-744d43fa10d8c687.svg";
/// File names of other diagrams.
const OLD: &str = "mermaid-0123456789abcdef.svg";
const OTHER: &str = "mermaid-1111111111111111.svg";
const STRAY: &str = "mermaid-fedcba9876543210.svg";
const GONE: &str = "mermaid-00000000ffffffff.svg";
/// An SVG without an embedded source.
const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
/// The style of code blocks.
const PRE: &str = "margin-left: 40px; font-family: 'Courier New', Courier, monospace;";

fn sandbox(id: &str) -> ItemRef {
    ItemRef::new("Sandbox", id)
}

fn fence(source: &str) -> String {
    format!("```mermaid\n{source}\n```\n")
}

/// The image of a diagram attachment, as the conversion writes it.
fn diagram_img(id: &str) -> String {
    format!(
        r#"<img src="workitemimg:{id}" title="{}" style="max-width: 650px;"/>"#,
        md::attachment_file_name(id)
    )
}

/// A work item link, as the conversion writes it.
fn link(id: &str) -> String {
    format!(
        r#"<span class="polarion-rte-link" data-type="workItem" id="fake" data-item-id="{id}" data-option-id="long"></span>"#
    )
}

fn set_options() -> MarkdownWriteOptions {
    MarkdownWriteOptions::default()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#13;", "\r")
        .replace("&amp;", "&")
}

/// The answer to a read (`operation`: `getWorkItemByIdsWithFields`, ...) of the work item, with a
/// description (`(type, content)`) and attachments (`(id, file name)`, titled `t`).
fn answer(
    operation: &str,
    item: &ItemRef,
    description: Option<(&str, &str)>,
    attachments: &[(&str, &str)],
) -> String {
    let titled: Vec<(&str, &str, &str)> = attachments
        .iter()
        .map(|&(id, file_name)| (id, file_name, "t"))
        .collect();
    titled_answer(operation, item, description, &titled)
}

/// [`answer`] with attachments `(id, file name, title)`.
fn titled_answer(
    operation: &str,
    item: &ItemRef,
    description: Option<(&str, &str)>,
    attachments: &[(&str, &str, &str)],
) -> String {
    let mut fields = String::new();
    if let Some(id) = &item.id {
        fields += &format!("<id>{id}</id>");
    }
    if let Some((kind, content)) = description {
        fields += &format!(
            "<description><type>{kind}</type><content>{}</content></description>",
            escape(content)
        );
    }
    if !attachments.is_empty() {
        fields += "<attachments>";
        for (id, file_name, title) in attachments {
            fields += &format!(
                "<Attachment><fileName>{}</fileName><id>{}</id><title>{}</title></Attachment>",
                escape(file_name),
                escape(id),
                escape(title)
            );
        }
        fields += "</attachments>";
    }
    format!(
        r#"<{operation}Response><{operation}Return uri="{}">{fields}</{operation}Return></{operation}Response>"#,
        escape(&item.uri)
    )
}

fn work_item(
    item: &ItemRef,
    description: Option<(&str, &str)>,
    attachments: &[(&str, &str)],
) -> String {
    answer("getWorkItemByIdsWithFields", item, description, attachments)
}

/// Answer the `n`-th read of the work item (counting from 1) with `body`.
async fn read(server: &MockServer, n: u8, body: String) {
    Mock::given(path(TRACKER))
        .and(body_string_contains("getWorkItemByIdsWithFields>"))
        .respond_with(xml(&body))
        .up_to_n_times(1)
        .with_priority(n)
        .expect(1)
        .mount(server)
        .await;
}

/// Answer `getAttachment` of one attachment.
async fn attachment(server: &MockServer, id: &str, response: ResponseTemplate) {
    Mock::given(path(TRACKER))
        .and(body_string_contains("getAttachment>"))
        .and(body_string_contains(format!(
            "attachmentId>{}<",
            escape(id)
        )))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

fn content(data: impl AsRef<[u8]>) -> ResponseTemplate {
    xml(&format!(
        "<getAttachmentResponse><getAttachmentReturn>{}</getAttachmentReturn></getAttachmentResponse>",
        BASE64.encode(data)
    ))
}

fn fault(message: &str) -> ResponseTemplate {
    ResponseTemplate::new(500).set_body_raw(
        envelope(
            "",
            &format!(
                "<soapenv:Fault><faultcode>soapenv:Server.userException</faultcode><faultstring>{message}</faultstring></soapenv:Fault>"
            ),
        ),
        "text/xml",
    )
}

/// After a fault the client asks whether the session is still valid: it is.
async fn session_is_valid(server: &MockServer, times: u64) {
    Mock::given(path(SESSION))
        .and(body_string_contains("hasSubject>"))
        .respond_with(xml(
            "<hasSubjectResponse><hasSubjectReturn>true</hasSubjectReturn></hasSubjectResponse>",
        ))
        .expect(times)
        .mount(server)
        .await;
}

/// The SOAP operations received, in order, logins left out.
async fn operations(server: &MockServer) -> Vec<String> {
    const BODY: &str = "<soapenv:Body><";
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let body = String::from_utf8_lossy(&r.body);
            let start = body.find(BODY).expect("a SOAP body") + BODY.len();
            let tag = &body[start..];
            let name = &tag[..tag.find(['>', ' ', '/']).unwrap()];
            name.rsplit(':').next().unwrap().to_owned()
        })
        .filter(|op| op != "logInWithToken")
        .collect()
}

/// The text of the first `<qname>` element of a request body, unescaped.
fn element(body: &str, qname: &str) -> String {
    let open = format!("<{qname}>");
    let start = body
        .find(&open)
        .unwrap_or_else(|| panic!("no {open} in {body}"))
        + open.len();
    let end = start + body[start..].find(&format!("</{qname}>")).unwrap();
    unescape(&body[start..end])
}

/// The fields a read asks for.
fn keys(body: &str) -> Vec<String> {
    body.match_indices("<trackeri:keys>")
        .map(|(i, open)| {
            let rest = &body[i + open.len()..];
            rest[..rest.find('<').unwrap()].to_owned()
        })
        .collect()
}

/// The description an `updateWorkItem` of `item` sends, `(type, content)`; nothing else may be
/// sent.
fn sent(item: &ItemRef, body: &str) -> (String, String) {
    let open = format!(r#"<trackeri:content uri="{}">"#, escape(&item.uri));
    let start = body.find(&open).unwrap_or_else(|| panic!("{body}")) + open.len();
    let fields = &body[start..body.find("</trackeri:content>").unwrap()];
    assert!(
        fields.starts_with("<trackert:description>") && fields.ends_with("</trackert:description>"),
        "only the description is written: {fields}"
    );
    (
        element(fields, "types:type"),
        element(fields, "types:content"),
    )
}

/// The description `updateWorkItem` sent, the request expected to be the only update.
async fn written(server: &MockServer, item: &ItemRef) -> String {
    let updates = bodies(server, "updateWorkItem").await;
    assert_eq!(updates.len(), 1);
    let (kind, content) = sent(item, &updates[0]);
    assert_eq!(kind, "text/html");
    content
}

fn refused(result: polarion::Result<MarkdownUpdate>, project: Option<&str>) {
    match result {
        Err(Error::WriteNotAllowed {
            operation,
            project: p,
            ..
        }) => {
            assert_eq!(operation, "updateWorkItem");
            assert_eq!(p.as_deref(), project);
        }
        other => panic!("expected WriteNotAllowed, got {other:?}"),
    }
}

/// The result of a diagram; the language is the one of its file name.
fn diagram(file_name: &str, attachment: Option<&str>, uploaded: bool) -> DiagramAttachment {
    DiagramAttachment {
        file_name: file_name.to_owned(),
        language: file_name[..file_name.rfind('-').unwrap()].to_owned(),
        attachment: attachment.map(str::to_owned),
        uploaded,
    }
}

#[tokio::test]
async fn writes_are_refused_before_anything_is_sent() {
    let server = session_server().await;
    let (reader, writer) = (reader(&server), writer(&server));
    let options = set_options();
    let markdown = format!("Text\n\n{}", fence(SIMPLE));
    for (polarion, item, project) in [
        (&reader, sandbox("SB-1"), Some("Sandbox")),
        (&writer, ItemRef::new("Prod", "PR-1"), Some("Prod")),
        (&writer, ItemRef::from_uri("not a polarion uri"), None),
    ] {
        let items = polarion.items();
        refused(
            items
                .set_description_markdown(&item, &markdown, &options)
                .await,
            project,
        );
        refused(
            items
                .append_description_markdown(&item, &markdown, &options)
                .await,
            project,
        );
        // The guard comes before the shortcut for blank Markdown.
        refused(
            items
                .append_description_markdown(&item, " \n", &options)
                .await,
            project,
        );
    }
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "nothing may be sent, not even a login"
    );
}

#[tokio::test]
async fn a_new_diagram_is_rendered_uploaded_and_shown() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let id = format!("1-{FILE}");
    read(&server, 1, work_item(&item, None, &[])).await;
    read(&server, 2, work_item(&item, None, &[(&id, FILE)])).await;
    expect(
        &server,
        TRACKER,
        &["createAttachment>"],
        "<createAttachmentResponse/>",
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;

    let markdown = format!("Flow:\n\n{}", fence(SIMPLE));
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &markdown, &set_options())
        .await
        .unwrap();

    assert_eq!(
        update,
        MarkdownUpdate {
            updated: true,
            diagrams: vec![diagram(FILE, Some(&id), true)],
            ..MarkdownUpdate::default()
        }
    );
    assert_eq!(
        serde_json::to_value(&update).unwrap(),
        json!({"updated": true, "diagrams": [{"fileName": FILE, "language": "mermaid", "attachment": id, "uploaded": true}]})
    );
    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "createAttachment",
            "getWorkItemByIdsWithFields",
            "updateWorkItem"
        ]
    );
    // One upload, then one update: single writes, both on the client's session.
    let sessions: Vec<String> = log(&server)
        .await
        .into_iter()
        .filter(|(_, o)| o != "logInWithToken")
        .map(|(s, _)| s)
        .collect();
    assert_eq!(sessions, ["-1", "-1", "-1", "-1"]);

    let reads = bodies(&server, "getWorkItemByIdsWithFields").await;
    assert_eq!(element(&reads[0], "trackeri:projectId"), "Sandbox");
    assert_eq!(element(&reads[0], "trackeri:workitemId"), "SB-1");
    assert_eq!(keys(&reads[0]), ["id", "description", "attachments"]);
    // The attachments again, for the id of the new one.
    assert_eq!(keys(&reads[1]), ["attachments"]);

    let created = bodies(&server, "createAttachment").await;
    assert_eq!(element(&created[0], "trackeri:workitemURI"), item.uri);
    assert_eq!(element(&created[0], "trackeri:fileName"), FILE);
    assert_eq!(element(&created[0], "trackeri:title"), "Mermaid diagram");
    let data = BASE64
        .decode(element(&created[0], "trackeri:data"))
        .unwrap();
    let svg = String::from_utf8(data).unwrap();
    assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"), "{svg}");
    assert_eq!(mermaid::source_of(&svg).as_deref(), Some(SIMPLE));

    assert_eq!(
        written(&server, &item).await,
        format!("Flow:<br/><br/>{}", diagram_img(&id))
    );
}

/// Several uploads, then the update and a delete: two transactions, each in a session of its
/// own. Polarion lists an attachment uploaded in a transaction only once it is committed, so the
/// ids of the new attachments are read between them, on the client's session.
#[tokio::test]
async fn new_diagrams_are_uploaded_before_the_transaction_that_shows_them() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let second = "graph TD
    C-->D";
    let second_file = mermaid::diagram(second).file_name;
    let (old, first_id, second_id) = (
        format!("2-{OLD}"),
        format!("3-{FILE}"),
        format!("4-{second_file}"),
    );
    read(
        &server,
        1,
        work_item(
            &item,
            Some(("text/html", &diagram_img(&old))),
            &[(&old, OLD)],
        ),
    )
    .await;
    read(
        &server,
        2,
        work_item(
            &item,
            None,
            &[(&old, OLD), (&first_id, FILE), (&second_id, &second_file)],
        ),
    )
    .await;
    Mock::given(path(TRACKER))
        .and(body_string_contains("createAttachment>"))
        .respond_with(xml("<createAttachmentResponse/>"))
        .expect(2)
        .mount(&server)
        .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["deleteAttachment>", &format!("id>{old}<")],
        "<deleteAttachmentResponse/>",
    )
    .await;

    let markdown = format!(
        "{}
{}",
        fence(SIMPLE),
        fence(second)
    );
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &markdown, &set_options())
        .await
        .unwrap();

    assert!(update.updated);
    assert_eq!(
        update.diagrams,
        [
            diagram(FILE, Some(&first_id), true),
            diagram(&second_file, Some(&second_id), true)
        ]
    );
    assert_eq!(update.deleted, [old]);
    let requests: Vec<(String, String)> = log(&server)
        .await
        .into_iter()
        .filter(|(_, o)| o != "logInWithToken")
        .collect();
    assert_eq!(
        requests,
        [
            ("-1", "getWorkItemByIdsWithFields"),
            ("-2", "beginTransaction"),
            ("-2", "createAttachment"),
            ("-2", "createAttachment"),
            ("-2", "endTransaction"),
            ("-2", "endSession"),
            ("-1", "getWorkItemByIdsWithFields"),
            ("-3", "beginTransaction"),
            ("-3", "updateWorkItem"),
            ("-3", "deleteAttachment"),
            ("-3", "endTransaction"),
            ("-3", "endSession"),
        ]
        .map(|(s, o)| (s.to_owned(), o.to_owned()))
    );
    assert_eq!(
        written(&server, &item).await,
        format!(
            "{}<br/><br/>{}",
            diagram_img(&first_id),
            diagram_img(&second_id)
        )
    );
}

#[tokio::test]
async fn an_upload_missing_from_the_attachments_fails() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    read(&server, 1, work_item(&item, None, &[])).await;
    read(
        &server,
        2,
        work_item(&item, None, &[("1-spec.png", "spec.png")]),
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["createAttachment>"],
        "<createAttachmentResponse/>",
    )
    .await;

    let err = writer(&server)
        .items()
        .set_description_markdown(&item, &fence(SIMPLE), &set_options())
        .await
        .unwrap_err();

    assert!(
        matches!(&err, Error::Invalid(m) if m.contains(FILE) && m.contains("Sandbox/SB-1")),
        "{err:?}"
    );
    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "createAttachment",
            "getWorkItemByIdsWithFields"
        ]
    );
}

#[tokio::test]
async fn highlighting_can_be_turned_off() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    Mock::given(path(TRACKER))
        .and(body_string_contains("getWorkItemByIdsWithFields>"))
        .respond_with(xml(&work_item(&item, None, &[])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path(TRACKER))
        .and(body_string_contains("updateWorkItem>"))
        .respond_with(xml("<updateWorkItemResponse/>"))
        .expect(2)
        .mount(&server)
        .await;

    let markdown = "```rust\nfn main() {}\n```\n";
    let polarion = writer(&server);
    for highlight in [true, false] {
        let options = MarkdownWriteOptions {
            highlight,
            ..set_options()
        };
        polarion
            .items()
            .set_description_markdown(&item, markdown, &options)
            .await
            .unwrap();
    }

    let html = |highlight| {
        let options = ToHtmlOptions {
            work_items: WorkItemIds::Prefixes(vec!["SB".into()]),
            highlight,
            ..ToHtmlOptions::default()
        };
        md::to_html(markdown, &options)
    };
    let updates = bodies(&server, "updateWorkItem").await;
    assert_eq!(sent(&item, &updates[0]).1, html(true));
    assert_eq!(
        sent(&item, &updates[1]).1,
        format!(r#"<pre class="language-rust" style="{PRE}">fn main() {{}}</pre>"#)
    );
    #[cfg(feature = "highlight")]
    assert_ne!(html(true), html(false));
}

/// Code in a language of a custom grammar is highlighted with it; `highlight: false` still
/// turns highlighting off.
#[cfg(feature = "custom-syntaxes")]
#[tokio::test]
async fn custom_grammars_highlight_their_languages() {
    use polarion::polarion_markdown::Syntaxes;

    let server = session_server().await;
    let item = sandbox("SB-1");
    Mock::given(path(TRACKER))
        .and(body_string_contains("getWorkItemByIdsWithFields>"))
        .respond_with(xml(&work_item(&item, None, &[])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path(TRACKER))
        .and(body_string_contains("updateWorkItem>"))
        .respond_with(xml("<updateWorkItemResponse/>"))
        .expect(2)
        .mount(&server)
        .await;

    let syntaxes = Syntaxes::with_sublime_syntaxes([(
        "d2.sublime-syntax",
        include_str!("../../polarion-markdown/tests/fixtures/syntaxes/d2.sublime-syntax"),
    )])
    .unwrap();
    let markdown = "```d2\n# shapes\na -> b\n```\n";
    let polarion = writer(&server);
    for highlight in [true, false] {
        let options = MarkdownWriteOptions {
            highlight,
            syntaxes: syntaxes.clone(),
            ..set_options()
        };
        polarion
            .items()
            .set_description_markdown(&item, markdown, &options)
            .await
            .unwrap();
    }

    let updates = bodies(&server, "updateWorkItem").await;
    let highlighted = sent(&item, &updates[0]).1;
    assert_eq!(
        highlighted,
        md::to_html(
            markdown,
            &ToHtmlOptions {
                work_items: WorkItemIds::Prefixes(vec!["SB".into()]),
                syntaxes,
                ..ToHtmlOptions::default()
            }
        )
    );
    assert!(
        highlighted.starts_with(&format!(
            r#"<pre class="language-d2" style="{PRE}"><span style=""#
        )),
        "{highlighted}"
    );
    assert_eq!(
        sent(&item, &updates[1]).1,
        format!(
            r#"<pre class="language-d2" style="{PRE}"># shapes{}a -&gt; b</pre>"#,
            "\n"
        )
    );
}

#[tokio::test]
async fn an_existing_diagram_attachment_is_reused() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let id = format!("7-{FILE}");
    read(
        &server,
        1,
        work_item(&item, Some(("text/html", "<b>old</b>")), &[(&id, FILE)]),
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;

    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &fence(SIMPLE), &set_options())
        .await
        .unwrap();

    assert_eq!(
        update,
        MarkdownUpdate {
            updated: true,
            diagrams: vec![diagram(FILE, Some(&id), false)],
            ..MarkdownUpdate::default()
        }
    );
    assert_eq!(
        serde_json::to_value(&update).unwrap(),
        json!({"updated": true, "diagrams": [{"fileName": FILE, "language": "mermaid", "attachment": id}]})
    );
    assert_eq!(
        operations(&server).await,
        ["getWorkItemByIdsWithFields", "updateWorkItem"]
    );
    assert_eq!(written(&server, &item).await, diagram_img(&id));
}

/// A description showing the current diagram, two old ones, an image and a deleted attachment;
/// the work item also has a diagram attachment no description shows.
async fn description_with_old_diagrams(server: &MockServer, item: &ItemRef) {
    let (current, old, other) = (
        format!("1-{FILE}"),
        format!("2-{OLD}"),
        format!("4-{OTHER}"),
    );
    let html = [
        diagram_img(&current),
        diagram_img(&old),
        diagram_img(&other),
        r#"<img src="workitemimg:3-spec.png"/>"#.to_owned(),
        diagram_img(&format!("9-{GONE}")),
    ]
    .join("<br/><br/>");
    let stray = format!("5-{STRAY}");
    read(
        server,
        1,
        work_item(
            item,
            Some(("text/html", &html)),
            &[
                (&current, FILE),
                (&old, OLD),
                ("3-spec.png", "spec.png"),
                (&other, OTHER),
                (&stray, STRAY),
            ],
        ),
    )
    .await;
    expect(
        server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;
}

#[tokio::test]
async fn diagram_attachments_only_the_old_description_showed_are_deleted() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    description_with_old_diagrams(&server, &item).await;
    let (old, other) = (format!("2-{OLD}"), format!("4-{OTHER}"));
    expect(
        &server,
        TRACKER,
        &["deleteAttachment>", &format!("id>{old}<")],
        "<deleteAttachmentResponse/>",
    )
    .await;
    Mock::given(path(TRACKER))
        .and(body_string_contains("deleteAttachment>"))
        .and(body_string_contains(format!("id>{other}<")))
        .respond_with(fault("locked"))
        .expect(1)
        .mount(&server)
        .await;
    session_is_valid(&server, 1).await;

    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &fence(SIMPLE), &set_options())
        .await
        .unwrap();

    assert!(update.updated);
    assert_eq!(
        update.diagrams,
        [diagram(FILE, Some(&format!("1-{FILE}")), false)]
    );
    // Not the image, nor the diagram attachment no description showed, nor the one that is gone.
    assert_eq!(update.deleted, std::slice::from_ref(&old));
    assert_eq!(update.warnings.len(), 1);
    assert!(
        update.warnings[0].starts_with(&format!(
            "the diagram attachment {other} is no longer shown but could not be deleted: "
        )) && update.warnings[0].contains("locked")
            && update.warnings[0]
                .ends_with("(later writes do not delete it either; delete it by hand)"),
        "{:?}",
        update.warnings
    );
    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "beginTransaction",
            "updateWorkItem",
            "deleteAttachment",
            "deleteAttachment",
            "hasSubject",
            "endTransaction",
            "endSession"
        ]
    );
    let deletes = bodies(&server, "deleteAttachment").await;
    for (body, id) in deletes.iter().zip([&old, &other]) {
        assert_eq!(element(body, "trackeri:workitemURI"), item.uri);
        assert_eq!(&element(body, "trackeri:id"), id);
    }
    assert_eq!(
        written(&server, &item).await,
        diagram_img(&format!("1-{FILE}"))
    );
}

#[tokio::test]
async fn keep_orphans_deletes_nothing() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    description_with_old_diagrams(&server, &item).await;

    let options = MarkdownWriteOptions {
        keep_orphans: true,
        ..set_options()
    };
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &fence(SIMPLE), &options)
        .await
        .unwrap();

    assert!(update.updated && update.deleted.is_empty() && update.warnings.is_empty());
    assert_eq!(
        operations(&server).await,
        ["getWorkItemByIdsWithFields", "updateWorkItem"]
    );
}

#[tokio::test]
async fn of_several_attachments_of_a_diagram_the_shown_one_is_reused() {
    let (first, newest) = (format!("1-{FILE}"), format!("4-{FILE}"));
    for (old, shown) in [
        // The attachment the old description shows, although there is a newer one.
        (format!("Old<br/><br/>{}", diagram_img(&first)), &first),
        // None shown: the newest.
        ("<b>old</b>".to_owned(), &newest),
    ] {
        let server = session_server().await;
        let item = sandbox("SB-1");
        read(
            &server,
            1,
            work_item(
                &item,
                Some(("text/html", &old)),
                &[(&newest, FILE), (&first, FILE)],
            ),
        )
        .await;
        expect(
            &server,
            TRACKER,
            &["updateWorkItem>"],
            "<updateWorkItemResponse/>",
        )
        .await;

        let markdown = format!("New\n\n{}", fence(SIMPLE));
        let update = writer(&server)
            .items()
            .set_description_markdown(&item, &markdown, &set_options())
            .await
            .unwrap();

        assert_eq!(update.diagrams, [diagram(FILE, Some(shown), false)]);
        assert!(update.deleted.is_empty(), "{update:?}");
        assert_eq!(
            operations(&server).await,
            ["getWorkItemByIdsWithFields", "updateWorkItem"]
        );
        assert_eq!(
            written(&server, &item).await,
            format!("New<br/><br/>{}", diagram_img(shown))
        );
    }
}

#[tokio::test]
async fn appending_keeps_the_description() {
    let old_diagram = format!("2-{OLD}");
    let html = format!("{}<br/><br/><b>old</b>", diagram_img(&old_diagram));
    for (description, expected) in [
        (
            ("text/html", html.as_str()),
            format!(r#"{html}<br/><br/><span style="font-weight: bold;">new</span>"#),
        ),
        // A text/plain description becomes HTML.
        (
            ("text/plain", "line 1\nline 2 & more"),
            r#"line 1<br/>line 2 &amp; more<br/><br/><span style="font-weight: bold;">new</span>"#
                .to_owned(),
        ),
        // The line breaks at its ends are no extra empty lines.
        (
            ("text/plain", "\nline 1\nline 2\n\n"),
            r#"line 1<br/>line 2<br/><br/><span style="font-weight: bold;">new</span>"#.to_owned(),
        ),
    ] {
        let server = session_server().await;
        let item = sandbox("SB-1");
        read(
            &server,
            1,
            work_item(&item, Some(description), &[(&old_diagram, OLD)]),
        )
        .await;
        expect(
            &server,
            TRACKER,
            &["updateWorkItem>"],
            "<updateWorkItemResponse/>",
        )
        .await;

        let update = writer(&server)
            .items()
            .append_description_markdown(&item, "**new**", &set_options())
            .await
            .unwrap();

        assert_eq!(
            update,
            MarkdownUpdate {
                updated: true,
                ..MarkdownUpdate::default()
            }
        );
        // Nothing is deleted.
        assert_eq!(
            operations(&server).await,
            ["getWorkItemByIdsWithFields", "updateWorkItem"]
        );
        assert_eq!(written(&server, &item).await, expected);
    }
}

#[tokio::test]
async fn appending_blank_markdown_sends_nothing() {
    let server = session_server().await;
    let update = writer(&server)
        .items()
        .append_description_markdown(&sandbox("SB-1"), " \n\t\n", &set_options())
        .await
        .unwrap();
    assert_eq!(update, MarkdownUpdate::default());
    assert_eq!(
        serde_json::to_value(&update).unwrap(),
        json!({"updated": false})
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_diagram_that_cannot_be_rendered_fails_before_anything_is_written() {
    let bad = "this is not a diagram";
    let markdown = format!("{}\n{}", fence(SIMPLE), fence(bad));
    let item = sandbox("SB-1");

    let refusing = session_server().await;
    read(
        &refusing,
        1,
        work_item(&item, Some(("text/html", "<b>old</b>")), &[]),
    )
    .await;
    // An empty block and a repeated one before it: the message names the failing diagram by its
    // first line, not by a number that would count neither.
    let with_others = format!("```mermaid\n```\n\n{}\n{markdown}", fence(SIMPLE));
    let err = writer(&refusing)
        .items()
        .set_description_markdown(&item, &with_others, &set_options())
        .await
        .unwrap_err();
    match &err {
        Error::Invalid(message) => {
            assert!(
                message.starts_with(&format!("mermaid diagram ({bad}) could not be rendered: "))
                    && message.contains("No Mermaid diagram type detected")
                    && message.ends_with("; allow-unrendered writes it as a code block"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
    // The first diagram rendered, but is not uploaded either.
    assert_eq!(operations(&refusing).await, ["getWorkItemByIdsWithFields"]);

    // Allowed: the diagram is a code block, with a warning.
    let server = session_server().await;
    let id = format!("1-{FILE}");
    read(&server, 1, work_item(&item, None, &[])).await;
    read(&server, 2, work_item(&item, None, &[(&id, FILE)])).await;
    expect(
        &server,
        TRACKER,
        &["createAttachment>", &format!("fileName>{FILE}<")],
        "<createAttachmentResponse/>",
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;
    let options = MarkdownWriteOptions {
        allow_unrendered: true,
        ..set_options()
    };
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &markdown, &options)
        .await
        .unwrap();

    let bad_file = mermaid::diagram(bad).file_name;
    assert!(update.updated);
    assert_eq!(
        update.diagrams,
        [
            diagram(FILE, Some(&id), true),
            diagram(&bad_file, None, false)
        ]
    );
    assert_eq!(update.warnings.len(), 1);
    assert!(
        update.warnings[0].starts_with(&format!(
            "mermaid diagram ({bad}) could not be rendered and is written as a code block: "
        )),
        "{:?}",
        update.warnings
    );
    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "createAttachment",
            "getWorkItemByIdsWithFields",
            "updateWorkItem"
        ]
    );
    assert_eq!(
        written(&server, &item).await,
        format!(
            r#"{}<br/><br/><pre class="language-mermaid" style="{PRE}">{bad}</pre>"#,
            diagram_img(&id)
        )
    );
}

#[tokio::test]
async fn an_unchanged_description_is_not_written() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let id = format!("1-{FILE}");
    let html = format!(
        r#"<span style="font-weight: bold;">same</span><br/><br/>{}"#,
        diagram_img(&id)
    );
    read(
        &server,
        1,
        work_item(&item, Some(("text/html", &html)), &[(&id, FILE)]),
    )
    .await;

    let markdown = format!("**same**\n\n{}", fence(SIMPLE));
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &markdown, &set_options())
        .await
        .unwrap();

    assert_eq!(
        update,
        MarkdownUpdate {
            updated: false,
            diagrams: vec![diagram(FILE, Some(&id), false)],
            ..MarkdownUpdate::default()
        }
    );
    assert_eq!(
        serde_json::to_value(&update).unwrap(),
        json!({"updated": false, "diagrams": [{"fileName": FILE, "language": "mermaid", "attachment": id}]})
    );
    assert_eq!(operations(&server).await, ["getWorkItemByIdsWithFields"]);
}

#[tokio::test]
async fn ids_with_the_work_items_own_prefix_become_links() {
    let server = session_server().await;
    let polarion = Polarion::builder(&base_url(&server), Auth::Token("t".into()))
        .allow_writes(["MyProject"])
        .build()
        .unwrap();
    let item = ItemRef::new("MyProject", "MP-42");
    // Without the id in the reference, the id the server returns counts.
    let by_uri = ItemRef {
        id: None,
        ..item.clone()
    };
    Mock::given(path(TRACKER))
        .and(body_string_contains("getWorkItemByIdsWithFields>"))
        .respond_with(xml(&work_item(&item, None, &[])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path(TRACKER))
        .and(body_string_contains("getWorkItemByUriWithFields>"))
        .respond_with(xml(&answer("getWorkItemByUriWithFields", &item, None, &[])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path(TRACKER))
        .and(body_string_contains("updateWorkItem>"))
        .respond_with(xml("<updateWorkItemResponse/>"))
        .expect(3)
        .mount(&server)
        .await;

    let markdown = "See MP-1 and UTF-8.";
    let any = MarkdownWriteOptions {
        work_items: Some(WorkItemIds::Any),
        ..set_options()
    };
    let items = polarion.items();
    for (target, options) in [
        (&item, set_options()),
        (&by_uri, set_options()),
        (&item, any),
    ] {
        let update = items
            .set_description_markdown(target, markdown, &options)
            .await
            .unwrap();
        assert!(update.updated);
    }

    let updates = bodies(&server, "updateWorkItem").await;
    let own = format!("See {} and UTF-8.", link("MP-1"));
    assert_eq!(sent(&item, &updates[0]).1, own);
    assert_eq!(sent(&item, &updates[1]).1, own);
    assert_eq!(
        sent(&item, &updates[2]).1,
        format!("See {} and {}.", link("MP-1"), link("UTF-8"))
    );
    // Text only: one write each, on the client's session.
    assert!(
        log(&server)
            .await
            .iter()
            .all(|(s, o)| s == "-1" || (s.is_empty() && o == "logInWithToken")),
        "{:?}",
        log(&server).await
    );
}

#[tokio::test]
async fn diagrams_are_read_back_from_their_svg() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let (with_source, failing, without_source) = (
        format!("1-{FILE}"),
        format!("2-{OLD}"),
        format!("4-{OTHER}"),
    );
    let html = [
        diagram_img(&with_source),
        diagram_img(&failing),
        diagram_img(&without_source),
        // Shown, but not an attachment (any more).
        diagram_img(&format!("9-{GONE}")),
        r#"<img src="workitemimg:3-spec.png"/>"#.to_owned(),
        format!("See {} and {}.", link("SB-2"), link("OT-9")),
    ]
    .join("<br/><br/>");
    let stray = format!("5-{STRAY}");
    read(
        &server,
        1,
        work_item(
            &item,
            Some(("text/html", &html)),
            &[
                (&with_source, FILE),
                (&failing, OLD),
                ("3-spec.png", "spec.png"),
                (&without_source, OTHER),
                (&stray, STRAY),
            ],
        ),
    )
    .await;
    attachment(
        &server,
        &with_source,
        content(mermaid::embed_source(SVG, SIMPLE)),
    )
    .await;
    attachment(&server, &failing, fault("unknown operation")).await;
    attachment(&server, &without_source, content(SVG)).await;
    session_is_valid(&server, 1).await;

    let markdown = reader(&server)
        .items()
        .description_markdown(&item, &MarkdownReadOptions::default())
        .await
        .unwrap();

    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "getAttachment",
            "getAttachment",
            "hasSubject",
            "getAttachment"
        ]
    );
    let reads = bodies(&server, "getWorkItemByIdsWithFields").await;
    assert_eq!(keys(&reads[0]), ["id", "description", "attachments"]);
    for body in bodies(&server, "getAttachment").await {
        assert_eq!(element(&body, "trackeri:workitemURI"), item.uri);
    }

    // Links to ids of the work item's own prefix are read as plain ids, the others stay HTML.
    let options = ToMarkdownOptions {
        raw_html: RawHtml::Keep,
        work_items: WorkItemIds::Prefixes(vec!["SB".into()]),
    };
    let sources = DiagramSources::from([(with_source.clone(), DiagramSource::mermaid(SIMPLE))]);
    assert_eq!(
        markdown,
        md::to_markdown_with_diagrams(&html, &options, &sources)
    );
    let any = ToMarkdownOptions {
        work_items: WorkItemIds::Any,
        ..options
    };
    assert_ne!(
        markdown,
        md::to_markdown_with_diagrams(&html, &any, &sources)
    );
    assert!(
        markdown.contains(&format!("```mermaid\n{SIMPLE}\n```")),
        "{markdown}"
    );
    for kept in [&failing, &without_source] {
        assert!(
            markdown.contains(&format!("workitemimg:{kept}")),
            "{markdown}"
        );
    }
}

#[tokio::test]
async fn read_options_are_passed_on() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let html = format!(
        r#"<span style="color: #FF0000;">Red</span> {}"#,
        link("SB-2")
    );
    read(
        &server,
        1,
        work_item(&item, Some(("text/html", &html)), &[]),
    )
    .await;

    let options = MarkdownReadOptions {
        raw_html: RawHtml::Drop,
        work_items: Some(WorkItemIds::Off),
        ..MarkdownReadOptions::default()
    };
    let markdown = reader(&server)
        .items()
        .description_markdown(&item, &options)
        .await
        .unwrap();

    let convert = |raw_html, work_items| {
        md::to_markdown_with_diagrams(
            &html,
            &ToMarkdownOptions {
                raw_html,
                work_items,
            },
            &DiagramSources::new(),
        )
    };
    assert_eq!(markdown, convert(RawHtml::Drop, WorkItemIds::Off));
    // The options matter for this description.
    let own = WorkItemIds::Prefixes(vec!["SB".into()]);
    assert_ne!(markdown, convert(RawHtml::Keep, WorkItemIds::Off));
    assert_ne!(markdown, convert(RawHtml::Drop, own));
    assert_eq!(operations(&server).await, ["getWorkItemByIdsWithFields"]);
}

#[tokio::test]
async fn a_plain_text_description_is_read_as_text() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let plain = "Plain & simple\n<b>not bold</b>";
    read(
        &server,
        1,
        work_item(&item, Some(("text/plain", plain)), &[]),
    )
    .await;

    let markdown = reader(&server)
        .items()
        .description_markdown(&item, &MarkdownReadOptions::default())
        .await
        .unwrap();

    let options = ToMarkdownOptions {
        raw_html: RawHtml::Keep,
        work_items: WorkItemIds::Prefixes(vec!["SB".into()]),
    };
    assert_eq!(
        markdown,
        md::to_markdown_with_diagrams(&md::text_to_html(plain), &options, &DiagramSources::new())
    );
    assert_eq!(operations(&server).await, ["getWorkItemByIdsWithFields"]);
}

#[tokio::test]
async fn other_errors_reading_a_diagram_fail_the_read() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let id = format!("1-{FILE}");
    read(
        &server,
        1,
        work_item(
            &item,
            Some(("text/html", &diagram_img(&id))),
            &[(&id, FILE)],
        ),
    )
    .await;
    attachment(
        &server,
        &id,
        ResponseTemplate::new(503).set_body_string("unavailable"),
    )
    .await;
    session_is_valid(&server, 1).await;

    let err = reader(&server)
        .items()
        .description_markdown(&item, &MarkdownReadOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Soap(polarion::soap::Error::Status { .. })),
        "{err:?}"
    );
}

#[tokio::test]
async fn line_breaks_at_the_end_of_a_plain_text_description_are_not_read() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    read(
        &server,
        1,
        work_item(&item, Some(("text/plain", "line 1\nline 2\n\n")), &[]),
    )
    .await;

    let markdown = reader(&server)
        .items()
        .description_markdown(&item, &MarkdownReadOptions::default())
        .await
        .unwrap();

    let options = ToMarkdownOptions {
        raw_html: RawHtml::Keep,
        work_items: WorkItemIds::Prefixes(vec!["SB".into()]),
    };
    assert_eq!(
        markdown,
        md::to_markdown_with_diagrams(
            &md::text_to_html("line 1\nline 2"),
            &options,
            &DiagramSources::new()
        )
    );
    assert!(!markdown.contains("<br"), "{markdown:?}");
}

#[tokio::test]
async fn a_server_without_get_attachment_is_asked_once() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let ids = [
        format!("1-{FILE}"),
        format!("2-{OLD}"),
        format!("4-{OTHER}"),
    ];
    let html = ids
        .iter()
        .map(|id| diagram_img(id))
        .collect::<Vec<_>>()
        .join("<br/><br/>");
    let listed: Vec<(&str, &str)> = ids
        .iter()
        .map(|id| (id.as_str(), md::attachment_file_name(id)))
        .collect();
    read(
        &server,
        1,
        work_item(&item, Some(("text/html", &html)), &listed),
    )
    .await;
    Mock::given(path(TRACKER))
        .and(body_string_contains("getAttachment>"))
        .respond_with(fault("No such operation 'getAttachment'"))
        .expect(1)
        .mount(&server)
        .await;
    session_is_valid(&server, 1).await;

    let markdown = reader(&server)
        .items()
        .description_markdown(&item, &MarkdownReadOptions::default())
        .await
        .unwrap();

    assert_eq!(
        operations(&server).await,
        ["getWorkItemByIdsWithFields", "getAttachment", "hasSubject"]
    );
    for id in &ids {
        assert!(
            markdown.contains(&format!("workitemimg:{id}")),
            "{markdown}"
        );
    }
}

/// The same diagram uploaded to two work items first has the same attachment id on both.
#[tokio::test]
async fn another_work_items_diagram_is_not_this_ones() {
    let item = sandbox("SB-1");
    let (theirs, own_old, own_newest) =
        (format!("1-{FILE}"), format!("2-{OLD}"), format!("3-{FILE}"));
    let html = format!(
        r#"<img src="/polarion/wi-attachment/Sandbox/SB-2/{theirs}"/><br/><br/><img src="https://polarion.example.com/polarion/wi-attachment/Sandbox/SB-1/{own_old}?revision=2"/>"#
    );
    let listed = [
        (theirs.as_str(), FILE),
        (own_old.as_str(), OLD),
        (own_newest.as_str(), FILE),
    ];

    // Writing: SB-1's `1-…` is neither preferred nor deleted; its own old diagram is deleted.
    let server = session_server().await;
    read(
        &server,
        1,
        work_item(&item, Some(("text/html", &html)), &listed),
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["deleteAttachment>", &format!("id>{own_old}<")],
        "<deleteAttachmentResponse/>",
    )
    .await;
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &fence(SIMPLE), &set_options())
        .await
        .unwrap();
    assert_eq!(update.diagrams, [diagram(FILE, Some(&own_newest), false)]);
    assert_eq!(update.deleted, std::slice::from_ref(&own_old));
    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "beginTransaction",
            "updateWorkItem",
            "deleteAttachment",
            "endTransaction",
            "endSession"
        ]
    );

    // Reading: only the work item's own diagram is fetched.
    let server = common::session_server().await;
    read(
        &server,
        1,
        work_item(&item, Some(("text/html", &html)), &listed),
    )
    .await;
    attachment(
        &server,
        &own_old,
        content(mermaid::embed_source(SVG, "graph LR\n    X-->Y")),
    )
    .await;
    let markdown = reader(&server)
        .items()
        .description_markdown(&item, &MarkdownReadOptions::default())
        .await
        .unwrap();
    assert_eq!(
        operations(&server).await,
        ["getWorkItemByIdsWithFields", "getAttachment"]
    );
    assert!(markdown.contains("```mermaid\ngraph LR"), "{markdown}");
    assert!(markdown.contains(&format!("SB-2/{theirs}")), "{markdown}");
}

/// The commands run these futures on multi-threaded runtimes.
#[test]
fn the_futures_are_send() {
    fn send<T: Send>(_: &T) {}
    let polarion = Polarion::new("http://localhost/polarion", Auth::Token("t".into())).unwrap();
    let items = polarion.items();
    let item = sandbox("SB-1");
    let options = set_options();
    send(&items.description_markdown(&item, &MarkdownReadOptions::default()));
    send(&items.set_description_markdown(&item, "x", &options));
    send(&items.append_description_markdown(&item, "x", &options));
    let hooks = with_renderer(FakeRenderer::new(|_, s| Ok(fake_svg(s))));
    send(&items.set_description_markdown(&item, "x", &hooks));
}

// ------------------------------------------------------------------ images

fn local(url: &str, file_name: &str, data: &str) -> polarion::LocalImage {
    polarion::LocalImage {
        url: url.to_owned(),
        file_name: file_name.to_owned(),
        data: data.as_bytes().to_vec(),
    }
}

fn image(url: &str, attachment: &str, uploaded: bool) -> polarion::ImageAttachment {
    polarion::ImageAttachment {
        url: url.to_owned(),
        attachment: attachment.to_owned(),
        uploaded,
    }
}

#[tokio::test]
async fn a_new_image_is_uploaded_and_shown() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    read(&server, 1, work_item(&item, None, &[])).await;
    read(&server, 2, work_item(&item, None, &[("1-a.png", "a.png")])).await;
    expect(
        &server,
        TRACKER,
        &["createAttachment>"],
        "<createAttachmentResponse/>",
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;

    let options = MarkdownWriteOptions {
        images: vec![local("img/a.png", "a.png", "PNG1")],
        ..set_options()
    };
    // The same image twice, and one that is not given: only the given one is rewritten.
    let markdown = "Shot: ![s](img/a.png) ![](img/a.png) ![](other.png)";
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, markdown, &options)
        .await
        .unwrap();

    assert_eq!(
        update,
        MarkdownUpdate {
            updated: true,
            images: vec![image("img/a.png", "1-a.png", true)],
            ..MarkdownUpdate::default()
        }
    );
    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "createAttachment",
            "getWorkItemByIdsWithFields",
            "updateWorkItem"
        ]
    );
    let created = bodies(&server, "createAttachment").await;
    assert_eq!(created.len(), 1);
    assert_eq!(element(&created[0], "trackeri:fileName"), "a.png");
    assert_eq!(element(&created[0], "trackeri:title"), "a.png");
    assert_eq!(
        BASE64
            .decode(element(&created[0], "trackeri:data"))
            .unwrap(),
        b"PNG1"
    );
    assert_eq!(
        written(&server, &item).await,
        concat!(
            r#"Shot: <img src="workitemimg:1-a.png" alt="s" style="max-width: 650px;"/> "#,
            r#"<img src="workitemimg:1-a.png" style="max-width: 650px;"/> "#,
            r#"<img src="other.png" style="max-width: 650px;"/>"#,
        )
    );
}

#[tokio::test]
async fn an_attachment_with_the_same_content_is_reused() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    read(
        &server,
        1,
        work_item(&item, None, &[("4-b.png", "b.png"), ("3-a.png", "a.png")]),
    )
    .await;
    // Asked first, and nothing after it: its id is the file name (an exported image).
    attachment(&server, "3-a.png", content("PNG1")).await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;

    let options = MarkdownWriteOptions {
        images: vec![local("SB-1/3-a.png", "3-a.png", "PNG1")],
        ..set_options()
    };
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, "![](SB-1/3-a.png)", &options)
        .await
        .unwrap();

    assert_eq!(update.images, [image("SB-1/3-a.png", "3-a.png", false)]);
    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "getAttachment",
            "updateWorkItem"
        ]
    );
    assert_eq!(
        written(&server, &item).await,
        r#"<img src="workitemimg:3-a.png" style="max-width: 650px;"/>"#
    );
}

#[tokio::test]
async fn a_changed_image_is_uploaded_and_no_image_attachment_is_deleted() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let old = r#"<img src="workitemimg:3-a.png" style="max-width: 650px;"/>"#;
    read(
        &server,
        1,
        work_item(&item, Some(("text/html", old)), &[("3-a.png", "a.png")]),
    )
    .await;
    attachment(&server, "3-a.png", content("PNG1")).await;
    read(
        &server,
        2,
        work_item(&item, None, &[("3-a.png", "a.png"), ("5-a.png", "a.png")]),
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["createAttachment>"],
        "<createAttachmentResponse/>",
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;

    let options = MarkdownWriteOptions {
        images: vec![local("SB-1/3-a.png", "3-a.png", "PNG2")],
        ..set_options()
    };
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, "![](SB-1/3-a.png)", &options)
        .await
        .unwrap();

    // Uploaded under the file name of the attachment, not its id; the old one stays.
    assert_eq!(update.images, [image("SB-1/3-a.png", "5-a.png", true)]);
    assert!(update.deleted.is_empty());
    let created = bodies(&server, "createAttachment").await;
    assert_eq!(element(&created[0], "trackeri:fileName"), "a.png");
    assert!(bodies(&server, "deleteAttachment").await.is_empty());
    assert_eq!(
        written(&server, &item).await,
        r#"<img src="workitemimg:5-a.png" style="max-width: 650px;"/>"#
    );
}

#[tokio::test]
async fn two_different_images_with_one_file_name_are_refused_before_any_write() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    read(&server, 1, work_item(&item, None, &[])).await;

    let options = MarkdownWriteOptions {
        images: vec![
            local("a/x.png", "x.png", "PNG1"),
            local("b/x.png", "x.png", "PNG2"),
        ],
        ..set_options()
    };
    let result = writer(&server)
        .items()
        .set_description_markdown(&item, "![](a/x.png) ![](b/x.png)", &options)
        .await;
    assert!(
        matches!(&result, Err(Error::Invalid(m)) if m.contains("x.png")),
        "{result:?}"
    );
    assert_eq!(operations(&server).await, ["getWorkItemByIdsWithFields"]);

    // A read-only client sends nothing at all.
    let before = server.received_requests().await.unwrap().len();
    refused(
        reader(&server)
            .items()
            .set_description_markdown(&item, "![](a/x.png)", &options)
            .await,
        Some("Sandbox"),
    );
    assert_eq!(server.received_requests().await.unwrap().len(), before);
}

#[tokio::test]
async fn a_description_is_exported_with_its_images() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let html = concat!(
        r#"Text <img src="workitemimg:1-a%20b.png" title="a b.png" style="max-width: 650px;"/> "#,
        r#"<img src="workitemimg:1-a%20b.png" style="width: 10px;"> "#,
        r#"<img src="workitemimg:3-c.png" style="max-width: 650px;"/> "#,
        r#"<img src="workitemimg:9-gone.png" style="max-width: 650px;"/> "#,
        r#"<img src="https://example.com/x.png" style="max-width: 650px;"/>"#,
    );
    read(
        &server,
        1,
        work_item(
            &item,
            Some(("text/html", html)),
            &[("1-a b.png", "a b.png"), ("3-c.png", "c.png")],
        ),
    )
    .await;
    attachment(&server, "1-a b.png", content("PNG1")).await;
    attachment(&server, "3-c.png", fault("boom")).await;

    let export = reader(&server)
        .items()
        .description_markdown_export(&item, &MarkdownReadOptions::default(), "SB-1")
        .await
        .unwrap();

    assert_eq!(export.id.as_deref(), Some("SB-1"));
    assert_eq!(
        export.images,
        [polarion::ExportedImage {
            path: "SB-1/1-a_b.png".into(),
            attachment: "1-a b.png".into(),
            data: b"PNG1".to_vec(),
        }]
    );
    assert_eq!(export.warnings.len(), 1, "{:?}", export.warnings);
    assert!(
        export.warnings[0].contains("3-c.png"),
        "{:?}",
        export.warnings
    );
    assert_eq!(
        export.markdown,
        concat!(
            "Text ![](SB-1/1-a_b.png \"a b.png\") ",
            "<img src=\"SB-1/1-a_b.png\" style=\"width: 10px;\"/> ",
            "![](workitemimg:3-c.png) ![](workitemimg:9-gone.png) ![](https://example.com/x.png)",
        )
    );
    assert_eq!(
        md::image_urls(&export.markdown),
        [
            "SB-1/1-a_b.png",
            "workitemimg:3-c.png",
            "workitemimg:9-gone.png",
            "https://example.com/x.png"
        ]
    );
}

// ------------------------------------------------------------------ renderers

/// What [`FakeRenderer`] returns for a kind and a source.
type RenderFn = dyn Fn(&DiagramKind, &str) -> Result<Vec<u8>, RenderError> + Send + Sync;

/// A [`DiagramRenderer`] in the test, no process: it records each call (language, source and
/// the time left until the deadline) and answers with its function.
struct FakeRenderer {
    render: Box<RenderFn>,
    calls: Mutex<Vec<(String, String, Duration)>>,
}

impl std::fmt::Debug for FakeRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FakeRenderer")
    }
}

impl FakeRenderer {
    fn new(
        render: impl Fn(&DiagramKind, &str) -> Result<Vec<u8>, RenderError> + Send + Sync + 'static,
    ) -> Arc<FakeRenderer> {
        Arc::new(FakeRenderer {
            render: Box::new(render),
            calls: Mutex::default(),
        })
    }

    /// An SVG for a `d2` kind, a PNG for a `dot` kind.
    fn images() -> Arc<FakeRenderer> {
        FakeRenderer::new(|kind, source| match kind.format() {
            DiagramFormat::Svg => Ok(fake_svg(source)),
            DiagramFormat::Png => Ok(fake_png(3, 2)),
        })
    }

    /// The languages and sources rendered, in order.
    fn rendered(&self) -> Vec<(String, String)> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .map(|(l, s, _)| (l.clone(), s.clone()))
            .collect()
    }
}

impl DiagramRenderer for FakeRenderer {
    fn render(
        &self,
        kind: &DiagramKind,
        source: &str,
        deadline: Instant,
    ) -> Result<Vec<u8>, RenderError> {
        self.calls.lock().unwrap().push((
            kind.language().to_owned(),
            source.to_owned(),
            deadline.saturating_duration_since(Instant::now()),
        ));
        (self.render)(kind, source)
    }
}

/// An SVG as a renderer could write it: an XML declaration, a comment, the source as text.
fn fake_svg(source: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0"?><!-- fake --><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><text>{}</text></svg>"#,
        escape(source)
    )
    .into_bytes()
}

/// An SVG with what the sanitizer removes: script, an event handler, a remote link and fill,
/// and a spoofed source element.
fn evil_svg() -> Vec<u8> {
    concat!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)">"#,
        r#"<metadata><source xmlns="urn:polarion-rs:diagram" language="d2" version="1">spoofed</source></metadata>"#,
        r#"<script>alert(2)</script><a href="https://evil.example/"><rect width="1" fill="url(https://evil.example/f)"/></a></svg>"#,
    )
    .as_bytes()
    .to_vec()
}

/// A PNG of `width` × `height` pixels (the image data is not decoded), with its CRCs.
fn fake_png(width: u32, height: u32) -> Vec<u8> {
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

/// `d2`: SVG, titled `D2 diagram`.
fn d2() -> DiagramKind {
    DiagramKind::new("d2", DiagramFormat::Svg, "1")
        .unwrap()
        .with_title("D2 diagram")
        .unwrap()
}

/// `dot`: PNG, the default title (`dot diagram`).
fn dot() -> DiagramKind {
    DiagramKind::new("dot", DiagramFormat::Png, "").unwrap()
}

fn kinds() -> DiagramKinds {
    [d2(), dot()].into_iter().collect()
}

fn with_renderer(renderer: Arc<FakeRenderer>) -> MarkdownWriteOptions {
    MarkdownWriteOptions {
        diagrams: Renderers::new(kinds(), renderer),
        ..set_options()
    }
}

fn with_limits(renderer: Arc<FakeRenderer>, limits: RenderLimits) -> MarkdownWriteOptions {
    let mut options = with_renderer(renderer);
    options.diagrams.limits = limits;
    options
}

fn block(language: &str, source: &str) -> String {
    format!("```{language}\n{source}\n```\n")
}

fn file_of(kind: &DiagramKind, source: &str) -> String {
    kind.diagram(source).file_name
}

const D2: &str = "a -> b: <x>";
const DOT: &str = "digraph { a -> b }";

#[tokio::test]
async fn a_refused_write_renders_nothing() {
    let server = session_server().await;
    let renderer = FakeRenderer::images();
    let options = with_renderer(renderer.clone());
    let result = reader(&server)
        .items()
        .set_description_markdown(&sandbox("SB-1"), &block("d2", D2), &options)
        .await;
    refused(result, Some("Sandbox"));
    assert!(renderer.rendered().is_empty());
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// Mermaid, an SVG kind and a PNG kind in one write: each rendered by its renderer, checked,
/// with its source embedded, uploaded under its kind's title, then shown.
#[tokio::test]
async fn diagrams_of_kinds_are_rendered_checked_uploaded_and_shown() {
    let server = session_server().await;
    let item = sandbox("SB-1");
    let (d2_file, dot_file) = (file_of(&d2(), D2), file_of(&dot(), DOT));
    let evil = "evil -> svg";
    let evil_file = file_of(&d2(), evil);
    let ids = [
        format!("1-{FILE}"),
        format!("2-{d2_file}"),
        format!("3-{dot_file}"),
        format!("4-{evil_file}"),
    ];
    read(&server, 1, work_item(&item, None, &[])).await;
    let listed: Vec<(&str, &str)> = ids
        .iter()
        .map(|id| (id.as_str(), md::attachment_file_name(id)))
        .collect();
    read(&server, 2, work_item(&item, None, &listed)).await;
    Mock::given(path(TRACKER))
        .and(body_string_contains("createAttachment>"))
        .respond_with(xml("<createAttachmentResponse/>"))
        .expect(4)
        .mount(&server)
        .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;

    let renderer = FakeRenderer::new(move |kind, source| match kind.format() {
        DiagramFormat::Svg if source == evil => Ok(evil_svg()),
        DiagramFormat::Svg => Ok(fake_svg(source)),
        DiagramFormat::Png => Ok(fake_png(3, 2)),
    });
    // The fence name is matched ignoring case; the source is normalized.
    let markdown = format!(
        "{}\n{}\n{}\n{}",
        fence(SIMPLE),
        block("D2", &format!("{D2}  \n")),
        block("dot", DOT),
        block("d2", evil)
    );
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &markdown, &with_renderer(renderer.clone()))
        .await
        .unwrap();

    assert_eq!(
        renderer.rendered(),
        [("d2", D2), ("dot", DOT), ("d2", evil)].map(|(l, s)| (l.to_owned(), s.to_owned()))
    );
    for (_, _, left) in renderer.calls.lock().unwrap().iter() {
        assert!(
            *left <= Duration::from_secs(60) && !left.is_zero(),
            "{left:?}"
        );
    }
    assert_eq!(
        update,
        MarkdownUpdate {
            updated: true,
            diagrams: vec![
                diagram(FILE, Some(&ids[0]), true),
                diagram(&d2_file, Some(&ids[1]), true),
                diagram(&dot_file, Some(&ids[2]), true),
                diagram(&evil_file, Some(&ids[3]), true),
            ],
            ..MarkdownUpdate::default()
        }
    );
    assert_eq!(
        serde_json::to_value(&update.diagrams[2]).unwrap(),
        json!({"fileName": dot_file, "language": "dot", "attachment": ids[2], "uploaded": true})
    );
    assert!(dot_file.ends_with(".png") && d2_file.starts_with("d2-"));

    let created = bodies(&server, "createAttachment").await;
    let uploaded: Vec<(String, String, Vec<u8>)> = created
        .iter()
        .map(|body| {
            (
                element(body, "trackeri:fileName"),
                element(body, "trackeri:title"),
                BASE64.decode(element(body, "trackeri:data")).unwrap(),
            )
        })
        .collect();
    let names: Vec<(&str, &str)> = uploaded
        .iter()
        .map(|(f, t, _)| (f.as_str(), t.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            (FILE, "Mermaid diagram"),
            (d2_file.as_str(), "D2 diagram"),
            (dot_file.as_str(), "dot diagram"),
            (evil_file.as_str(), "D2 diagram"),
        ]
    );
    // The SVG: sanitized (the declaration and comment gone), the source embedded, well-formed.
    let svg = String::from_utf8(uploaded[1].2.clone()).unwrap();
    assert!(svg.starts_with("<svg ") && !svg.contains("fake"), "{svg}");
    assert_eq!(
        diagram::source_of_attachment(svg.as_bytes()),
        Some(DiagramSource::new("d2", D2))
    );
    assert_eq!(diagram::check_well_formed(&svg), Ok(()));
    // The PNG: the renderer's, with the source in an iTXt chunk.
    let png_data = &uploaded[2].2;
    assert_eq!(
        png::source_of(png_data),
        Some(DiagramSource::new("dot", DOT))
    );
    assert_eq!(png::strip_source(png_data).unwrap(), fake_png(3, 2));
    // What the renderer smuggled in is gone; the source is ours.
    let cleaned = String::from_utf8(uploaded[3].2.clone()).unwrap();
    for gone in ["alert", "onload", "evil.example", "spoofed", "<script"] {
        assert!(!cleaned.contains(gone), "{gone}: {cleaned}");
    }
    assert_eq!(
        diagram::source_of_attachment(cleaned.as_bytes()),
        Some(DiagramSource::new("d2", evil))
    );

    // Several uploads: one transaction in a session of its own, then the update.
    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "beginTransaction",
            "createAttachment",
            "createAttachment",
            "createAttachment",
            "createAttachment",
            "endTransaction",
            "endSession",
            "getWorkItemByIdsWithFields",
            "updateWorkItem"
        ]
    );
    assert_eq!(
        written(&server, &item).await,
        ids.iter()
            .map(|id| diagram_img(id))
            .collect::<Vec<_>>()
            .join("<br/><br/>")
    );
}

/// Every diagram is rendered before the first upload: one that fails stops the write before
/// anything is sent, unless `allow_unrendered` writes it as a code block.
#[tokio::test]
async fn a_failed_render_fails_the_write_before_any_upload() {
    let item = sandbox("SB-1");
    let bad = "this fails";
    let renderer = || {
        FakeRenderer::new(move |_, source| {
            if source == bad {
                Err(RenderError::Timeout(
                    "the renderer did not finish within 20 s".into(),
                ))
            } else {
                Ok(fake_svg(source))
            }
        })
    };
    // The failing diagram comes second: the first is rendered, but not uploaded.
    let markdown = format!("{}\n{}", block("d2", D2), block("d2", bad));

    let server = session_server().await;
    read(&server, 1, work_item(&item, None, &[])).await;
    let failing = renderer();
    let err = writer(&server)
        .items()
        .set_description_markdown(&item, &markdown, &with_renderer(failing.clone()))
        .await
        .unwrap_err();
    match &err {
        Error::Invalid(message) => assert_eq!(
            message,
            "d2 diagram (this fails) could not be rendered: the renderer did not finish within \
             20 s; allow-unrendered writes it as a code block"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(failing.rendered().len(), 2);
    assert_eq!(operations(&server).await, ["getWorkItemByIdsWithFields"]);

    // Allowed: a code block, with a warning.
    let server = session_server().await;
    let d2_file = file_of(&d2(), D2);
    let id = format!("1-{d2_file}");
    read(&server, 1, work_item(&item, None, &[])).await;
    read(&server, 2, work_item(&item, None, &[(&id, &d2_file)])).await;
    expect(
        &server,
        TRACKER,
        &["createAttachment>", &format!("fileName>{d2_file}<")],
        "<createAttachmentResponse/>",
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;
    let options = MarkdownWriteOptions {
        allow_unrendered: true,
        ..with_renderer(renderer())
    };
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &markdown, &options)
        .await
        .unwrap();
    assert_eq!(
        update.diagrams,
        [
            diagram(&d2_file, Some(&id), true),
            diagram(&file_of(&d2(), bad), None, false)
        ]
    );
    assert_eq!(
        update.warnings,
        [
            "d2 diagram (this fails) could not be rendered and is written as a code block: the \
          renderer did not finish within 20 s"
        ]
    );
    let html = written(&server, &item).await;
    assert!(
        html.starts_with(&diagram_img(&id)) && html.contains("language-d2") && html.contains(bad),
        "{html}"
    );
}

/// The limits of a write: how many diagrams it renders and how long they may take.
#[tokio::test]
async fn renders_stop_at_the_limits_of_a_write() {
    let item = sandbox("SB-1");
    let (first, second) = ("x -> y", "y -> z");
    let markdown = format!("{}\n{}", block("d2", first), block("d2", second));
    let first_file = file_of(&d2(), first);
    let id = format!("1-{first_file}");

    // At most one diagram; or a renderer slower than the time budget: the first is rendered,
    // the second is not.
    let slow = || {
        FakeRenderer::new(|_, source| {
            std::thread::sleep(Duration::from_millis(30));
            Ok(fake_svg(source))
        })
    };
    for (renderer, limits, why) in [
        (
            FakeRenderer::images(),
            RenderLimits {
                max_diagrams: 1,
                ..RenderLimits::default()
            },
            "a write renders at most 1 diagrams",
        ),
        (
            slow(),
            RenderLimits {
                per_write: Duration::from_millis(10),
                ..RenderLimits::default()
            },
            "the diagrams of a write may take at most 0.01 s to render in all",
        ),
    ] {
        let server = session_server().await;
        read(&server, 1, work_item(&item, None, &[])).await;
        read(&server, 2, work_item(&item, None, &[(&id, &first_file)])).await;
        expect(
            &server,
            TRACKER,
            &["createAttachment>"],
            "<createAttachmentResponse/>",
        )
        .await;
        expect(
            &server,
            TRACKER,
            &["updateWorkItem>"],
            "<updateWorkItemResponse/>",
        )
        .await;
        let options = MarkdownWriteOptions {
            allow_unrendered: true,
            ..with_limits(renderer.clone(), limits)
        };
        let update = writer(&server)
            .items()
            .set_description_markdown(&item, &markdown, &options)
            .await
            .unwrap();
        assert_eq!(renderer.rendered(), [("d2".to_owned(), first.to_owned())]);
        assert_eq!(
            update.diagrams,
            [
                diagram(&first_file, Some(&id), true),
                diagram(&file_of(&d2(), second), None, false)
            ]
        );
        assert_eq!(
            update.warnings,
            [format!(
                "d2 diagram ({second}) could not be rendered and is written as a code block: {why}"
            )]
        );
    }

    // No time at all: nothing is rendered, and without `allow_unrendered` nothing written.
    let server = session_server().await;
    read(&server, 1, work_item(&item, None, &[])).await;
    let renderer = FakeRenderer::images();
    let none = RenderLimits {
        per_write: Duration::ZERO,
        ..RenderLimits::default()
    };
    let err = writer(&server)
        .items()
        .set_description_markdown(&item, &markdown, &with_limits(renderer.clone(), none))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Invalid(m) if m.contains("at most 0 s")),
        "{err:?}"
    );
    assert!(renderer.rendered().is_empty());
    assert_eq!(operations(&server).await, ["getWorkItemByIdsWithFields"]);
}

/// A kind's attachment is reused only when it has the kind's title: an upload that merely has
/// such a name was neither rendered nor sanitized here.
#[tokio::test]
async fn a_kinds_attachment_is_reused_only_with_its_title() {
    let item = sandbox("SB-1");
    let d2_file = file_of(&d2(), D2);
    let (planted, rendered) = (format!("1-{d2_file}"), format!("2-{d2_file}"));

    // Its title: shown from it, nothing rendered.
    let server = session_server().await;
    read(
        &server,
        1,
        titled_answer(
            "getWorkItemByIdsWithFields",
            &item,
            None,
            &[(&planted, &d2_file, "D2 diagram")],
        ),
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;
    let renderer = FakeRenderer::images();
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &block("d2", D2), &with_renderer(renderer.clone()))
        .await
        .unwrap();
    assert_eq!(update.diagrams, [diagram(&d2_file, Some(&planted), false)]);
    assert!(renderer.rendered().is_empty());
    assert_eq!(written(&server, &item).await, diagram_img(&planted));

    // Another title: rendered and uploaded; the planted one is neither shown nor deleted.
    let server = session_server().await;
    let planted_html = diagram_img(&planted);
    read(
        &server,
        1,
        titled_answer(
            "getWorkItemByIdsWithFields",
            &item,
            Some(("text/html", &planted_html)),
            &[(&planted, &d2_file, "someone's upload")],
        ),
    )
    .await;
    read(
        &server,
        2,
        titled_answer(
            "getWorkItemByIdsWithFields",
            &item,
            None,
            &[
                (&planted, &d2_file, "someone's upload"),
                (&rendered, &d2_file, "D2 diagram"),
            ],
        ),
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["createAttachment>"],
        "<createAttachmentResponse/>",
    )
    .await;
    expect(
        &server,
        TRACKER,
        &["updateWorkItem>"],
        "<updateWorkItemResponse/>",
    )
    .await;
    let renderer = FakeRenderer::images();
    let update = writer(&server)
        .items()
        .set_description_markdown(&item, &block("d2", D2), &with_renderer(renderer.clone()))
        .await
        .unwrap();
    assert_eq!(update.diagrams, [diagram(&d2_file, Some(&rendered), true)]);
    assert!(update.deleted.is_empty(), "{update:?}");
    assert_eq!(renderer.rendered().len(), 1);
    assert_eq!(
        operations(&server).await,
        [
            "getWorkItemByIdsWithFields",
            "createAttachment",
            "getWorkItemByIdsWithFields",
            "updateWorkItem"
        ]
    );
    assert_eq!(written(&server, &item).await, diagram_img(&rendered));
}

/// A kind's attachments the old description showed are deleted when they have its title; with
/// another title, or without the kind, they are left alone.
#[tokio::test]
async fn orphans_of_kinds_are_deleted_only_with_their_title() {
    let item = sandbox("SB-1");
    let (d2_old, d2_foreign, dot_old) = (
        "3-d2-0123456789abcdef.svg",
        "4-d2-1111111111111111.svg",
        "5-dot-2222222222222222.png",
    );
    let html = [d2_old, d2_foreign, dot_old]
        .map(diagram_img)
        .join("<br/><br/>");
    let listed = [
        (d2_old, md::attachment_file_name(d2_old), "D2 diagram"),
        (d2_foreign, md::attachment_file_name(d2_foreign), "t"),
        (dot_old, md::attachment_file_name(dot_old), "dot diagram"),
    ];
    for (options, deleted) in [
        (with_renderer(FakeRenderer::images()), vec![d2_old, dot_old]),
        (set_options(), vec![]),
    ] {
        let server = session_server().await;
        read(
            &server,
            1,
            titled_answer(
                "getWorkItemByIdsWithFields",
                &item,
                Some(("text/html", &html)),
                &listed,
            ),
        )
        .await;
        expect(
            &server,
            TRACKER,
            &["updateWorkItem>"],
            "<updateWorkItemResponse/>",
        )
        .await;
        for id in &deleted {
            expect(
                &server,
                TRACKER,
                &["deleteAttachment>", &format!("id>{id}<")],
                "<deleteAttachmentResponse/>",
            )
            .await;
        }
        let update = writer(&server)
            .items()
            .set_description_markdown(&item, "New", &options)
            .await
            .unwrap();
        assert_eq!(update.deleted, deleted);
        assert_eq!(
            bodies(&server, "deleteAttachment").await.len(),
            deleted.len()
        );
    }
}

/// Reading: a kind's attachment becomes its fenced block again, from the SVG's or the PNG's
/// source, when the embedded language is the one of its file name. Without the kinds, they
/// stay images and are not fetched.
#[tokio::test]
async fn diagrams_of_kinds_are_read_back_with_their_language() {
    let item = sandbox("SB-1");
    let svg = String::from_utf8(fake_svg("x")).unwrap();
    let d2_svg = diagram::embed_source(&svg, "d2", D2);
    let dot_png = png::embed_source(&fake_png(1, 1), "dot", DOT).unwrap();
    // Named as d2's, but its source says dot.
    let mismatch = diagram::embed_source(&svg, "dot", DOT);
    let (d2_id, dot_id, mismatch_id, mermaid_id) = (
        format!("1-{}", file_of(&d2(), D2)),
        format!("2-{}", file_of(&dot(), DOT)),
        "3-d2-0123456789abcdef.svg".to_owned(),
        format!("4-{FILE}"),
    );
    let ids = [&d2_id, &dot_id, &mismatch_id, &mermaid_id];
    let html = ids.map(|id| diagram_img(id)).join("<br/><br/>");
    let listed: Vec<(&str, &str)> = ids
        .iter()
        .map(|id| (id.as_str(), md::attachment_file_name(id)))
        .collect();

    let server = session_server().await;
    read(
        &server,
        1,
        work_item(&item, Some(("text/html", &html)), &listed),
    )
    .await;
    attachment(&server, &d2_id, content(&d2_svg)).await;
    attachment(&server, &dot_id, content(&dot_png)).await;
    attachment(&server, &mismatch_id, content(&mismatch)).await;
    attachment(
        &server,
        &mermaid_id,
        content(mermaid::embed_source(SVG, SIMPLE)),
    )
    .await;
    let options = MarkdownReadOptions {
        diagrams: kinds(),
        ..MarkdownReadOptions::default()
    };
    let markdown = reader(&server)
        .items()
        .description_markdown(&item, &options)
        .await
        .unwrap();
    assert_eq!(
        markdown,
        format!(
            "{}\n{}\n![](workitemimg:{mismatch_id} \"{}\")\n\n{}",
            block("d2", D2),
            block("dot", DOT),
            md::attachment_file_name(&mismatch_id),
            fence(SIMPLE).trim_end()
        )
    );

    // Without the kinds only mermaid's is a diagram.
    let server = session_server().await;
    read(
        &server,
        1,
        work_item(&item, Some(("text/html", &html)), &listed),
    )
    .await;
    attachment(
        &server,
        &mermaid_id,
        content(mermaid::embed_source(SVG, SIMPLE)),
    )
    .await;
    let markdown = reader(&server)
        .items()
        .description_markdown(&item, &MarkdownReadOptions::default())
        .await
        .unwrap();
    assert_eq!(
        operations(&server).await,
        ["getWorkItemByIdsWithFields", "getAttachment"]
    );
    for id in [&d2_id, &dot_id, &mismatch_id] {
        assert!(
            markdown.contains(&format!("workitemimg:{id}")),
            "{markdown}"
        );
    }
    assert!(markdown.contains("```mermaid"), "{markdown}");
}

/// Exporting: a kind's diagram is a fenced block, not an image file; without the kind, it is
/// exported as an image.
#[tokio::test]
async fn exports_leave_out_the_diagrams_of_kinds() {
    let item = sandbox("SB-1");
    let d2_svg = diagram::embed_source(&String::from_utf8(fake_svg("x")).unwrap(), "d2", D2);
    let id = format!("1-{}", file_of(&d2(), D2));
    let html = diagram_img(&id);
    for (kinds, images) in [(kinds(), 0), (DiagramKinds::new(), 1)] {
        let server = session_server().await;
        read(
            &server,
            1,
            work_item(
                &item,
                Some(("text/html", &html)),
                &[(&id, md::attachment_file_name(&id))],
            ),
        )
        .await;
        attachment(&server, &id, content(&d2_svg)).await;
        let options = MarkdownReadOptions {
            diagrams: kinds,
            ..MarkdownReadOptions::default()
        };
        let export = reader(&server)
            .items()
            .description_markdown_export(&item, &options, "SB-1")
            .await
            .unwrap();
        assert_eq!(export.images.len(), images, "{export:?}");
        if images == 0 {
            assert_eq!(export.markdown, block("d2", D2).trim_end());
        } else {
            assert_eq!(export.images[0].data, d2_svg.as_bytes());
            assert!(
                export.markdown.starts_with(&format!("![](SB-1/{id} ")),
                "{}",
                export.markdown
            );
        }
    }
}
