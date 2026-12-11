//! The diagram source inside an SVG's `<metadata>`, right after the root start tag.
//!
//! Two elements, found by string search ([`source_of`]), so reading also works when the rest of the
//! SVG is not well-formed XML:
//! - `<source xmlns="urn:polarion-rs:diagram" language="LANG" version="1">SOURCE</source>`, the
//!   element of every language but mermaid ([`super::NAMESPACE`]);
//! - `<mermaid xmlns="urn:polarion-rs:mermaid" version="1">SOURCE</mermaid>`, mermaid's, which it
//!   keeps writing ([`crate::mermaid::NAMESPACE`]): a new element would change every mermaid
//!   diagram's SVG, and so its [`crate::mermaid::PROFILE`].
//!
//! The embedding happens after sanitizing, which removes every `metadata` element a renderer
//! wrote, so the first element of ours is the one embedded here.

use super::xml::{self, Item, Markup, StartTag, escape_text};
use super::{DiagramSource, MERMAID, NAMESPACE, is_diagram_language};
use crate::mermaid::NAMESPACE as MERMAID_NAMESPACE;

/// The `version` attribute of both elements: the embedding format. A new format of the
/// `<mermaid>` element needs a new version and a new [`crate::mermaid::PROFILE`], one of the
/// `<source>` element a new version and a new [`super::PROFILE`].
const VERSION: &str = "1";

/// The SVG with `source` embedded in a `<metadata>` element right after the root start tag (a
/// self-closing root `<svg …/>` becomes `<svg …>…</svg>`): the `<mermaid>` element for
/// [`MERMAID`], the `<source>` element naming `language` for any other language.
///
/// The source is escaped (`&`, `<`, `>`, and a carriage return as `&#13;`); characters XML 1.0 does
/// not allow (C0 controls other than tab and line breaks, U+FFFE, U+FFFF) become U+FFFD, so only a
/// source without them comes back unchanged from [`source_of`]. An input without a complete root
/// start tag is returned unchanged.
pub fn embed_source(svg: &str, language: &str, source: &str) -> String {
    if language == MERMAID {
        return embed_mermaid(svg, source);
    }
    let metadata = format!(
        "<metadata><source xmlns=\"{NAMESPACE}\" language=\"{}\" version=\"{VERSION}\">{}</source></metadata>",
        escape_text(language).replace('"', "&quot;"),
        escape_text(source)
    );
    embed(svg, &metadata)
}

/// [`embed_source`] with mermaid's `<mermaid>` element.
pub(crate) fn embed_mermaid(svg: &str, source: &str) -> String {
    let metadata = format!(
        "<metadata><mermaid xmlns=\"{MERMAID_NAMESPACE}\" version=\"{VERSION}\">{}</mermaid></metadata>",
        escape_text(source)
    );
    embed(svg, &metadata)
}

/// The SVG with `metadata` inserted right after the root start tag.
fn embed(svg: &str, metadata: &str) -> String {
    let Some(root) = Markup::new(svg).find_map(|item| match item {
        Item::Start(tag) => Some(tag),
        _ => None,
    }) else {
        return svg.to_owned();
    };
    if !root.closed {
        return svg.to_owned();
    }
    let mut out = String::with_capacity(svg.len() + metadata.len() + root.name.len() + 3);
    if root.self_closing {
        // `<svg …/>`: the tag without its `/>`, then `>`.
        out.push_str(&svg[..root.end - 2]);
        out.push('>');
        out.push_str(metadata);
        out.push_str("</");
        out.push_str(root.name);
        out.push('>');
    } else {
        out.push_str(&svg[..root.end]);
        out.push_str(metadata);
    }
    out.push_str(&svg[root.end..]);
    out
}

/// The mermaid source embedded by [`embed_mermaid`], if the SVG has one: the content of the first
/// `<mermaid xmlns="urn:polarion-rs:mermaid" version="1">` element, unescaped (`&lt;` `&gt;`
/// `&amp;` `&quot;` `&apos;` `&#N;` `&#xN;`, CDATA sections).
pub(crate) fn mermaid_source_of(svg: &str) -> Option<String> {
    let tag = first_own(svg, Element::Mermaid)?;
    text_of(svg, &tag, Element::Mermaid)
}

/// The source embedded by [`embed_source`], if the SVG has one, and its language: the first
/// element of ours, `<source>` or `<mermaid>` (as [`MERMAID`]), its content unescaped as by
/// [`crate::mermaid::source_of`]. A `<source>` element must name `mermaid` or a language a kind
/// may have ([`super::DiagramKind::new`]), else it is not ours.
pub fn source_of(svg: &str) -> Option<DiagramSource> {
    let mermaid = first_own(svg, Element::Mermaid);
    let generic = first_own(svg, Element::Source);
    let (tag, element) = match (mermaid, generic) {
        (Some(m), Some(g)) if g.start < m.start => (g, Element::Source),
        (Some(m), _) => (m, Element::Mermaid),
        (None, Some(g)) => (g, Element::Source),
        (None, None) => return None,
    };
    let language = match element {
        Element::Mermaid => MERMAID.to_owned(),
        Element::Source => tag.attr(svg, "language")?.into_owned(),
    };
    Some(DiagramSource {
        language,
        source: text_of(svg, &tag, element)?,
    })
}

/// The two elements a source is embedded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Element {
    Mermaid,
    Source,
}

impl Element {
    fn name(self) -> &'static str {
        match self {
            Element::Mermaid => "mermaid",
            Element::Source => "source",
        }
    }

    fn namespace(self) -> &'static str {
        match self {
            Element::Mermaid => MERMAID_NAMESPACE,
            Element::Source => NAMESPACE,
        }
    }
}

/// The start tag of the first element of ours with this name: complete, in our namespace, of our
/// version and, for `<source>`, naming a language.
fn first_own(svg: &str, element: Element) -> Option<StartTag<'_>> {
    let name = element.name();
    let open = format!("<{name}");
    let mut from = 0;
    while let Some(found) = svg[from..].find(&open) {
        let start = from + found;
        from = start + 1;
        let tag = xml::parse_start_tag(svg, start);
        let ours = tag.name == name
            && tag.closed
            && tag.attr(svg, "xmlns").as_deref() == Some(element.namespace())
            && tag.attr(svg, "version").as_deref() == Some(VERSION)
            && (element == Element::Mermaid
                || tag
                    .attr(svg, "language")
                    .is_some_and(|lang| is_diagram_language(&lang)));
        if ours {
            return Some(tag);
        }
    }
    None
}

/// The text of an element of ours: empty when it is self-closing.
fn text_of(svg: &str, tag: &StartTag<'_>, element: Element) -> Option<String> {
    if tag.self_closing {
        return Some(String::new());
    }
    xml::element_text(svg, tag.end, element.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"><rect/></svg>";

    #[test]
    fn the_generic_element_names_the_language() {
        let svg = embed_source(SVG, "d2", "a -> b: \"<x>\" & y\r\nz");
        assert_eq!(
            svg,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"><metadata><source \
             xmlns=\"urn:polarion-rs:diagram\" language=\"d2\" version=\"1\">a -&gt; b: \
             \"&lt;x&gt;\" &amp; y&#13;\nz</source></metadata><rect/></svg>"
        );
        assert_eq!(
            source_of(&svg),
            Some(DiagramSource::new("d2", "a -> b: \"<x>\" & y\r\nz"))
        );
        assert_eq!(xml::check_well_formed(&svg), Ok(()));
        // Mermaid keeps its own element, byte for byte.
        assert_eq!(
            embed_source(SVG, MERMAID, "graph TD"),
            embed_mermaid(SVG, "graph TD")
        );
        assert_eq!(
            source_of(&embed_mermaid(SVG, "graph TD")),
            Some(DiagramSource::mermaid("graph TD"))
        );
        assert_eq!(mermaid_source_of(&svg), None);
    }

    #[test]
    fn the_first_element_of_ours_wins() {
        let source = |language: &str, text: &str| {
            format!(
                "<source xmlns=\"{NAMESPACE}\" language=\"{language}\" version=\"1\">{text}</source>"
            )
        };
        let mermaid = format!("<mermaid xmlns=\"{MERMAID_NAMESPACE}\" version=\"1\">m</mermaid>");
        let first = |svg: String| source_of(&svg).map(|s| (s.language, s.source));
        let pair = |l: &str, s: &str| Some((l.to_owned(), s.to_owned()));
        assert_eq!(
            first(format!("{mermaid}{}", source("d2", "x"))),
            pair("mermaid", "m")
        );
        assert_eq!(
            first(format!("{}{mermaid}", source("d2", "x"))),
            pair("d2", "x")
        );
        // Not ours: another namespace or version, no language or one that is no fence name.
        for other in [
            "<source xmlns=\"urn:other\" language=\"d2\" version=\"1\">o</source>".to_owned(),
            format!("<source xmlns=\"{NAMESPACE}\" language=\"d2\" version=\"2\">o</source>"),
            format!("<source xmlns=\"{NAMESPACE}\" version=\"1\">o</source>"),
            source("D 2", "o"),
            source("", "o"),
            source("math", "o"),
            format!("<sources xmlns=\"{NAMESPACE}\" language=\"d2\" version=\"1\">o</sources>"),
        ] {
            assert_eq!(
                first(format!("{other}{}", source("dot", "y"))),
                pair("dot", "y")
            );
            assert_eq!(source_of(&other), None, "{other}");
        }
        assert_eq!(
            first(source("mermaid", "via the generic element")),
            pair("mermaid", "via the generic element")
        );
        assert_eq!(
            first(format!(
                "<source xmlns=\"{NAMESPACE}\" language=\"d2\" version=\"1\"/>"
            )),
            pair("d2", "")
        );
        // Ours, but holding markup: nothing.
        assert_eq!(first(source("d2", "a<b/>c")), None);
        assert_eq!(
            first(source("d2", "a<![CDATA[<b>]]>c")),
            pair("d2", "a<b>c")
        );
    }
}
