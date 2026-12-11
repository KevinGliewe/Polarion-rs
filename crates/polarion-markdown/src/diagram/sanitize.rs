//! The SVG sanitizer: what a diagram source could smuggle into a rendered SVG removed, everything
//! else kept byte for byte. Always compiled, no dependencies.
//!
//! Three rule sets ([`Rules`]): mermaid's, for what this crate's renderer writes (exactly as
//! before external renderers existed, so mermaid diagrams keep their bytes and file names), and
//! the two [`SvgPolicy`]s of external renderers, which trust less: links only into the diagram,
//! styles only referring to it.

use super::SvgPolicy;
use super::xml::{self, Item, Markup, StartTag, reference, unescape};
use crate::html::{css_unescape, dangerous_url, xml_allows};

/// Why an external renderer's SVG is refused ([`sanitize_svg`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UnsafeSvg(String);

/// The rules of [`sanitize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rules {
    /// What merman writes: its elements, dangerous links to `#`, styles checked by [`css_load`].
    Mermaid,
    /// [`SvgPolicy::Strict`].
    Strict,
    /// [`SvgPolicy::Styled`].
    Styled,
}

impl From<SvgPolicy> for Rules {
    fn from(policy: SvgPolicy) -> Rules {
        match policy {
            SvgPolicy::Strict => Rules::Strict,
            SvgPolicy::Styled => Rules::Styled,
        }
    }
}

impl Rules {
    fn external(self) -> bool {
        self != Rules::Mermaid
    }

    fn allows(self, element: &str) -> bool {
        ELEMENTS.contains(&element) || (self.external() && EXTERNAL_ELEMENTS.contains(&element))
    }

    fn text_only(self, element: &str) -> bool {
        TEXT_ONLY.contains(&element) || (self.external() && element == "desc")
    }
}

/// An external renderer's SVG made safe to show from Polarion's origin, or why it cannot be:
///
/// - characters XML does not allow become U+FFFD;
/// - elements other than SVG's drawing elements (no `script`, `foreignObject`, animation, HTML,
///   `metadata`) are removed with their content, as are event handler attributes, comments,
///   processing instructions and declarations (the DTD); a CDATA section becomes its text,
///   escaped;
/// - every link and resource URL (`href`, `xlink:href`, `src`, `xml:base`, …) that is not a
///   fragment (`#id`) or a PNG, GIF, JPEG or WebP data URL (also SVG, in `<image>`) points to
///   `#`, so nothing is fetched from elsewhere, http(s) included;
/// - an attribute whose CSS would load something (`fill="url(https://…)"`, `image-set(`, …) is
///   removed;
/// - in `<style>` elements, comments are removed and `@font-face` rules stripped
///   ([`SvgPolicy::Strict`]) or kept when their sources are font data URLs
///   ([`SvgPolicy::Styled`]); what else would load a resource (`@import`, a `url(…)` that is not
///   a fragment, `image-set(`, `cross-fade(`, `element(`, `src(`, `image(`, `attr(`) refuses the
///   SVG;
/// - the root element must be `svg`.
///
/// The result is not checked for well-formedness: embed the source first
/// ([`super::embed_source`]), then [`super::check_well_formed`].
pub fn sanitize_svg(svg: &str, policy: SvgPolicy) -> Result<String, UnsafeSvg> {
    let rules = Rules::from(policy);
    let svg = sanitize(&xml_chars(svg.to_owned()), rules);
    match Markup::new(&svg).find_map(|item| match item {
        Item::Start(tag) => Some(tag.name),
        _ => None,
    }) {
        Some("svg") => {}
        Some(other) => {
            return Err(UnsafeSvg(format!(
                "not an SVG: the root element is `{other}`"
            )));
        }
        None => return Err(UnsafeSvg("not an SVG: there is no element".to_owned())),
    }
    clean_styles(&svg, rules)
}

/// The SVG with the characters XML does not allow (C0 controls other than tab and line
/// breaks, U+FFFE, U+FFFF) replaced by U+FFFD, as [`super::embed_source`] replaces them in the
/// source. The renderer drops them from labels as far as known (a label pasted from an office
/// document can hold a vertical tab, its soft line break); this makes sure of it.
pub(crate) fn xml_chars(svg: String) -> String {
    if svg.chars().all(xml_allows) {
        return svg;
    }
    svg.chars()
        .map(|c| if xml_allows(c) { c } else { '\u{FFFD}' })
        .collect()
}

/// What in the styles of the SVG would make a viewer load something: `@import`, or a
/// `url(…)` that is not a reference into the document (`url(#id)`). Looked for in `style`
/// elements and `style` attributes, where the renderer writes values from the source (the
/// theme variables and CSS of a directive, `classDef`, `style`). It keeps these out as far
/// as known; this is the check that it did (mermaid's rules).
#[cfg_attr(not(feature = "mermaid"), allow(dead_code))]
pub(crate) fn css_load(svg: &str) -> Option<String> {
    let mut style_from = None;
    for item in Markup::new(svg) {
        match item {
            Item::Start(tag) => {
                for attr in &tag.attrs {
                    if let Some((from, to)) = attr.value
                        && attr.name.eq_ignore_ascii_case("style")
                        && let Some(found) = css_load_in(&unescape(&svg[from..to]))
                    {
                        return Some(found);
                    }
                }
                if tag.name == "style" && !tag.self_closing {
                    style_from = Some(tag.end);
                }
            }
            Item::End {
                start,
                name: "style",
                ..
            } => {
                if let Some(from) = style_from.take()
                    && let Some(found) = css_load_in(&unescape(&svg[from..start]))
                {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

/// [`css_load`] for one piece of CSS: the `@import` or `url(` it finds, shortened.
#[cfg_attr(not(feature = "mermaid"), allow(dead_code))]
fn css_load_in(css: &str) -> Option<String> {
    // CSS escapes (`u\72l(`) and comments (`@im/**/port`) could hide either from the search
    // below; the renderer writes neither.
    if css.contains('\\') || css.contains("/*") {
        return Some("a CSS escape or comment".to_owned());
    }
    let lower = css.to_ascii_lowercase();
    if lower.contains("@import") {
        return Some("`@import`".to_owned());
    }
    for (at, _) in lower.match_indices("url(") {
        let target = lower[at + 4..].trim_start_matches([' ', '\t', '\n', '\r', '"', '\'']);
        if !target.starts_with('#') {
            let shown: String = css[at..].chars().take(40).collect();
            return Some(format!("`{shown}`"));
        }
    }
    None
}

/// The elements merman writes with `SvgPipeline::resvg_safe` (as of 0.10.0, exact names);
/// [`sanitize`] removes all others under mermaid's rules. None of these runs script or loads a
/// document: no `script`, no `foreignObject` (HTML), no animation. A renderer upgrade that writes
/// a new element needs it here; the test `sanitize_keeps_what_the_renderer_writes` notices.
const ELEMENTS: &[&str] = &[
    "a",
    "circle",
    "clipPath",
    "defs",
    "ellipse",
    "feDropShadow",
    "filter",
    "g",
    "image",
    "line",
    "linearGradient",
    "marker",
    "path",
    "polygon",
    "polyline",
    "rect",
    "stop",
    "style",
    "svg",
    "symbol",
    "text",
    "title",
    "tspan",
    "use",
];

/// The elements external renderers may write besides [`ELEMENTS`] (d2, Graphviz, PlantUML):
/// gradients, patterns, masks, descriptions, text on paths and the filter primitives that only
/// compute pixels (no `feImage`, which loads one).
const EXTERNAL_ELEMENTS: &[&str] = &[
    "radialGradient",
    "pattern",
    "mask",
    "desc",
    "textPath",
    "feGaussianBlur",
    "feOffset",
    "feFlood",
    "feComposite",
    "feMerge",
    "feMergeNode",
    "feColorMatrix",
    "feBlend",
];

/// Elements that hold only text: an HTML parser reads the content of an SVG `title` (and
/// `desc`, under the external rules) as HTML, where a `style` holds raw text, so markup inside
/// them would mean something else to it than to an XML parser.
const TEXT_ONLY: &[&str] = &["style", "title"];

/// Attributes (local names, any case) holding a URL that is followed or loaded: `href` (also
/// `xlink:href`), `xml:base`, and HTML's `src`, `action` and `formaction`.
const URL_ATTRIBUTES: &[&str] = &["href", "base", "src", "action", "formaction"];

/// The SVG with what a diagram source could smuggle into it removed, everything else kept
/// byte for byte. merman escapes what it writes and drops scripts, event handlers and
/// dangerous links itself, as far as known; this does not rely on it. So:
/// - a link to a dangerous URL ([`dangerous_url`]; `click` and `link` directives) points to
///   `#` (external rules: every URL but a fragment or an image data URL, [`allowed_url`]);
/// - event handler attributes (`on…`) are removed (external rules: also attributes whose CSS
///   would load something, [`external_load`]);
/// - elements the renderer does not write ([`ELEMENTS`]: no `script`, `foreignObject`,
///   animation or HTML) are removed with their content, as are elements inside `title` and
///   `style` ([`TEXT_ONLY`]) and stray end tags;
/// - comments, CDATA sections, processing instructions and declarations are removed: the
///   renderer writes none, and an HTML parser ends some of them earlier than an XML parser
///   (external rules: a CDATA section becomes its text, escaped, as d2 writes its styles in
///   one).
pub(crate) fn sanitize(svg: &str, rules: Rules) -> String {
    let mut out = String::with_capacity(svg.len());
    let mut copied = 0;
    // Inside a removed element: its name and how many elements of that name are open.
    let mut removing: Option<(&str, usize)> = None;
    // Inside a `title` or `style` element: its name.
    let mut text_only: Option<&str> = None;
    for item in Markup::new(svg) {
        if let Some((name, depth)) = &mut removing {
            match item {
                Item::Start(tag) if !tag.self_closing && tag.name.eq_ignore_ascii_case(name) => {
                    *depth += 1;
                }
                Item::End {
                    end, name: closed, ..
                } if closed.eq_ignore_ascii_case(name) => {
                    *depth -= 1;
                    if *depth == 0 {
                        removing = None;
                        copied = end;
                    }
                }
                _ => {}
            }
            continue;
        }
        match item {
            Item::Text => {}
            Item::Special { start, end } => {
                out.push_str(&svg[copied..start]);
                if rules.external()
                    && let Some(cdata) = svg[start..end].strip_prefix("<![CDATA[")
                {
                    out.push_str(&xml::escape_text(
                        cdata.strip_suffix("]]>").unwrap_or(cdata),
                    ));
                }
                copied = end;
            }
            Item::End { start, end, name } => {
                if text_only.is_some_and(|open| open == name) {
                    text_only = None;
                } else if text_only.is_some() || !rules.allows(name) {
                    out.push_str(&svg[copied..start]);
                    copied = end;
                }
            }
            Item::Start(tag) => {
                if text_only.is_some() || !rules.allows(tag.name) {
                    out.push_str(&svg[copied..tag.start]);
                    copied = tag.end;
                    if tag.closed && !tag.self_closing {
                        removing = Some((tag.name, 1));
                    }
                    continue;
                }
                if let Some(clean) = clean_tag(svg, &tag, rules) {
                    out.push_str(&svg[copied..tag.start]);
                    out.push_str(&clean);
                    copied = tag.end;
                }
                if !tag.self_closing && rules.text_only(tag.name) {
                    text_only = Some(tag.name);
                }
            }
        }
    }
    // An unterminated removed element extends to the end.
    if removing.is_none() {
        out.push_str(&svg[copied..]);
    }
    out
}

/// The tag without event handler attributes and with dangerous URLs replaced by `#` (external
/// rules: also without attributes whose CSS would load something); `None` when it needs
/// neither.
fn clean_tag(svg: &str, tag: &StartTag<'_>, rules: Rules) -> Option<String> {
    let mut clean = String::new();
    let mut at = tag.start;
    for attr in &tag.attrs {
        let name = local_name(attr.name);
        let url = URL_ATTRIBUTES
            .iter()
            .any(|url| name.eq_ignore_ascii_case(url));
        if name
            .get(..2)
            .is_some_and(|on| on.eq_ignore_ascii_case("on"))
        {
            clean.push_str(&svg[at..attr.start]);
            at = attr.end;
        } else if let Some((from, to)) = attr.value
            && url
            && match rules {
                Rules::Mermaid => dangerous_value(&svg[from..to]),
                Rules::Strict | Rules::Styled => !allowed_url(&svg[from..to], tag.name),
            }
        {
            clean.push_str(&svg[at..from]);
            clean.push('#');
            at = to;
        } else if let Some((from, to)) = attr.value
            && !url
            && rules.external()
            && external_load(&unescape(&svg[from..to])).is_some()
        {
            clean.push_str(&svg[at..attr.start]);
            at = attr.end;
        }
    }
    if at == tag.start {
        return None;
    }
    clean.push_str(&svg[at..tag.end]);
    Some(clean)
}

/// `xlink:href` → `href`.
fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Whether an attribute value (still escaped) is a dangerous URL, also to an HTML parser: a
/// value with a reference XML does not define (`&colon;`, `&#106` without its `;`, a bare `&`)
/// counts as dangerous, since the renderer escapes every `&` it writes.
fn dangerous_value(raw: &str) -> bool {
    has_undefined_reference(raw) || dangerous_url(&unescape(raw))
}

fn has_undefined_reference(raw: &str) -> bool {
    raw.match_indices('&')
        .any(|(at, _)| reference(&raw[at..]).is_none())
}

/// Whether a URL attribute value (still escaped) of an `element` may stay under the external
/// rules: a fragment (`#id`), or a data URL of a PNG, GIF, JPEG or WebP image, or of an SVG in
/// an `<image>` (which runs no script there). Leading and trailing spaces and control
/// characters, and tabs and line breaks anywhere, are ignored, as browsers ignore them; a value
/// with a reference XML does not define is not allowed.
fn allowed_url(raw: &str, element: &str) -> bool {
    if has_undefined_reference(raw) {
        return false;
    }
    let url: String = unescape(raw)
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    if url.starts_with('#') {
        return true;
    }
    let lower = url.to_ascii_lowercase();
    let Some(data) = lower.strip_prefix("data:") else {
        return false;
    };
    let Some(end) = data.find([';', ',']) else {
        return false;
    };
    match &data[..end] {
        "image/png" | "image/gif" | "image/jpeg" | "image/webp" => true,
        "image/svg+xml" => element == "image",
        _ => false,
    }
}

/// CSS functions that load a resource without `url(` (or might: `attr()` can make a URL of an
/// attribute), looked for in [`flat`] CSS.
const LOADING_FUNCTIONS: [&str; 6] = [
    "image-set(",
    "cross-fade(",
    "element(",
    "src(",
    "image(",
    "attr(",
];

/// The MIME types of font data URLs [`SvgPolicy::Styled`] keeps in `@font-face` rules.
const FONT_TYPES: [&str; 10] = [
    "font/woff",
    "font/woff2",
    "font/ttf",
    "font/otf",
    "application/font-woff",
    "application/font-woff2",
    "application/x-font-woff",
    "application/font-sfnt",
    "application/x-font-ttf",
    "application/vnd.ms-opentype",
];

/// CSS as the checks read it: escapes decoded, whitespace and control characters removed,
/// lowercase. So `u\72l(`, `URL (` and `url( "x")` all read as `url(`; what is no function to a
/// browser (`url (`) reads as one too, which only refuses more.
fn flat(css: &str) -> String {
    let mut out = css_unescape(css).into_owned();
    out.retain(|c| !c.is_whitespace() && !c.is_control());
    out.to_lowercase()
}

/// What in CSS would load a resource under the external rules, shortened: `@import`, a
/// [`LOADING_FUNCTIONS`] call, or a `url(` that is not a fragment (with `fonts`, one of a font
/// data URL is allowed too). Comments are not removed: a `url(` behind one counts.
fn external_load(css: &str) -> Option<String> {
    loads(&flat(css), false)
}

/// [`external_load`] of [`flat`] CSS.
fn loads(flat: &str, fonts: bool) -> Option<String> {
    if flat.contains("@import") {
        return Some("`@import`".to_owned());
    }
    if let Some(function) = LOADING_FUNCTIONS.iter().find(|f| flat.contains(*f)) {
        return Some(format!("`{function}`"));
    }
    for (at, _) in flat.match_indices("url(") {
        let target = flat[at + 4..].trim_start_matches(['"', '\'']);
        if target.starts_with('#') || (fonts && font_data(target)) {
            continue;
        }
        let shown: String = flat[at..].chars().take(40).collect();
        return Some(format!("`{shown}`"));
    }
    None
}

/// Whether a (flat) URL is a data URL of a font type [`SvgPolicy::Styled`] keeps.
fn font_data(url: &str) -> bool {
    url.strip_prefix("data:")
        .and_then(|data| data.find([';', ',']).map(|end| &data[..end]))
        .is_some_and(|mime| FONT_TYPES.contains(&mime))
}

/// The `<style>` elements of a sanitized SVG under the external rules: comments removed,
/// `@font-face` rules stripped or kept ([`clean_css`]); a style that would still load a resource
/// refuses the SVG.
fn clean_styles(svg: &str, rules: Rules) -> Result<String, UnsafeSvg> {
    let mut out = String::with_capacity(svg.len());
    let mut copied = 0;
    let mut style_from = None;
    for item in Markup::new(svg) {
        match item {
            Item::Start(tag) if tag.name == "style" && !tag.self_closing => {
                style_from = Some(tag.end);
            }
            Item::End {
                start,
                name: "style",
                ..
            } => {
                let Some(from) = style_from.take() else {
                    continue;
                };
                let css = unescape(&svg[from..start]);
                let clean = clean_css(&css, rules).map_err(|what| {
                    UnsafeSvg(format!(
                        "the diagram's styles would load a resource ({what}); a style can only \
                         refer to the diagram itself"
                    ))
                })?;
                if clean != css {
                    out.push_str(&svg[copied..from]);
                    out.push_str(&xml::escape_text(&clean));
                    copied = start;
                }
            }
            _ => {}
        }
    }
    out.push_str(&svg[copied..]);
    Ok(out)
}

/// The CSS of a `<style>` element under the external rules: comments removed (the result is
/// what is checked and what is kept, so a comment cannot hide anything), `@font-face` rules
/// stripped (strict) or kept when [`loads`] allows them with font data URLs (styled, the others
/// stripped); the error names what the rest would load.
fn clean_css(css: &str, rules: Rules) -> Result<String, String> {
    let css = strip_comments(css);
    let mut out = String::with_capacity(css.len());
    // The CSS without the kept `@font-face` rules: what must load nothing.
    let mut rest = String::with_capacity(css.len());
    let mut copied = 0;
    let mut from = 0;
    while let Some(found) = find_ignoring_case(&css[from..], "@font-face") {
        let at = from + found;
        let after = at + "@font-face".len();
        let open = after + css[after..].len() - css[after..].trim_start().len();
        if !css[open..].starts_with('{') {
            from = after;
            continue;
        }
        let end = block_end(&css, open);
        let rule = &css[at..end];
        out.push_str(&css[copied..at]);
        rest.push_str(&css[copied..at]);
        if rules == Rules::Styled && loads(&flat(rule), true).is_none() {
            out.push_str(rule);
        }
        copied = end;
        from = end;
    }
    out.push_str(&css[copied..]);
    rest.push_str(&css[copied..]);
    match loads(&flat(&rest), false) {
        Some(what) => Err(what),
        None => Ok(out),
    }
}

/// CSS without its comments; `/*` in a string is no comment, an unterminated comment runs to
/// the end.
fn strip_comments(css: &str) -> String {
    let b = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut copied = 0;
    let mut quote = None;
    let mut i = 0;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(_), b'\\') => i += 1,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, c @ (b'"' | b'\'')) => quote = Some(c),
            (None, b'\\') => i += 1,
            (None, b'/') if b.get(i + 1) == Some(&b'*') => {
                out.push_str(&css[copied..i]);
                let end = css[i + 2..].find("*/").map_or(b.len(), |at| i + 2 + at + 2);
                copied = end;
                i = end;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out.push_str(&css[copied.min(b.len())..]);
    out
}

/// The offset after the `}` that closes the block whose `{` is at `open` (quotes and nested
/// blocks respected; the end of the CSS when it does not close).
fn block_end(css: &str, open: usize) -> usize {
    let b = css.as_bytes();
    let mut depth = 0usize;
    let mut quote = None;
    let mut i = open;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(_), b'\\') | (None, b'\\') => i += 1,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, c @ (b'"' | b'\'')) => quote = Some(c),
            (None, b'{') => depth += 1,
            (None, b'}') => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    b.len()
}

/// The offset of the first ASCII-case-insensitive occurrence of `needle` (ASCII) in `haystack`.
fn find_ignoring_case(haystack: &str, needle: &str) -> Option<usize> {
    haystack
        .as_bytes()
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mermaid(svg: &str) -> String {
        sanitize(svg, Rules::Mermaid)
    }

    #[test]
    fn dangerous_values() {
        assert!(dangerous_value("&#106;avascript:x"));
        assert!(dangerous_value("&#x6A;avascript:x"));
        assert!(dangerous_value("java&#9;script:x"));
        assert!(dangerous_value("javascript&#58;x"));
        assert!(dangerous_value("javascript&colon;x"));
        assert!(dangerous_value("&#106avascript:x"));
        assert!(dangerous_value("a & b"));
        assert!(!dangerous_value(
            "https://example.com/?a=1&amp;b=2&#38;c=&lt;3&gt;"
        ));
        assert!(!dangerous_value("javascript&amp;#58;x"));
    }

    #[test]
    fn style_loads() {
        for clean in [
            "<svg><style>#m .a{fill:url(#grad);marker-end:url( '#arrow' )}</style><g style=\"filter:url(&quot;#shadow&quot;)\"/><text>see url(https://x) and @import</text></svg>",
            "<svg><style/></svg>",
        ] {
            assert_eq!(css_load(clean), None, "{clean}");
        }
        for (loading, what) in [
            (
                "<svg><style>@import url(https://x/a.css);</style></svg>",
                "`@import`",
            ),
            (
                "<svg><style>.a{fill:URL(https://x/a.png)}</style></svg>",
                "`URL(https://x/a.png)}`",
            ),
            (
                "<svg><g style=\"background:url(&#34;//x/a.png&#34;)\"/></svg>",
                "`url(\"//x/a.png\")`",
            ),
            (
                "<svg><style>.a{fill:u\\72l(https://x)}</style></svg>",
                "a CSS escape or comment",
            ),
            (
                "<svg><style>@im/**/port 'x';</style></svg>",
                "a CSS escape or comment",
            ),
        ] {
            assert_eq!(css_load(loading).as_deref(), Some(what), "{loading}");
        }
    }

    #[test]
    fn sanitize_keeps_clean_markup() {
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><a href=\"https://x/?a&amp;b\" xlink:href=\"#n\" target=\"_blank\"><title>tip &lt;b&gt;</title><rect fill=\"red\" orient=\"auto\"/></a><image xlink:href=\"data:image/png;base64,AA==\"/><style>.a>.b{fill:red}</style><text>on=\"x\" &lt;script&gt;</text></svg>";
        assert_eq!(mermaid(svg), svg);
    }

    #[test]
    fn sanitize_neutralizes_links() {
        assert_eq!(
            mermaid(
                "<a href=\"javascript:alert(1)\" xlink:href='JAVASCRIPT:x' x:href=java&#9;script:y>t</a>"
            ),
            "<a href=\"#\" xlink:href='#' x:href=#>t</a>"
        );
        assert_eq!(
            mermaid("<g xml:base=\"javascript:x//\"><a href=\"y\">t</a></g>"),
            "<g xml:base=\"#\"><a href=\"y\">t</a></g>"
        );
    }

    #[test]
    fn sanitize_removes_event_handlers() {
        assert_eq!(
            mermaid(
                "<rect fill=\"red\" onmouseover=\"alert(1)\" stroke=\"b\" ONload='x' svg:onclick=\"y\"/>"
            ),
            "<rect fill=\"red\" stroke=\"b\"/>"
        );
        // `/` separates attributes; an unquoted value runs to whitespace or `>`.
        assert_eq!(mermaid("<rect/onclick=\"x\"/><g onload=y>"), "<rect/><g>");
    }

    #[test]
    fn sanitize_removes_elements_the_renderer_does_not_write() {
        assert_eq!(
            mermaid(
                "<g><script>alert(1)<script>x</script></script><svg:Script/>a<foreignObject><div onclick=\"x\">h</div></foreignObject>b<set attributeName=\"href\" to=\"javascript:x\"/>c<svg:a href=\"x\">d</svg:a>e<Rect/></g>"
            ),
            "<g>abce</g>"
        );
        assert_eq!(mermaid("<g><script>never closed<rect/>"), "<g>");
        // HTML: a `p` would end the SVG for an HTML parser; `_x` is no tag to one, so the
        // `img` in its attribute would be markup.
        assert_eq!(
            mermaid(
                "<g><p/><_x a=\"<img src=x onerror=alert(1)>\"/><b>bold<i>i</i></b></p></br><P>x</P><rect/></g>"
            ),
            "<g><rect/></g>"
        );
        // Under mermaid's rules, the external renderers' elements go too.
        assert_eq!(
            mermaid("<g><mask id=\"m\"><rect/></mask><desc>d</desc><rect mask=\"url(#m)\"/></g>"),
            "<g><rect mask=\"url(#m)\"/></g>"
        );
    }

    #[test]
    fn sanitize_keeps_title_and_style_text_only() {
        // An HTML parser reads a `title`'s content as HTML (and a `style`'s as raw text there),
        // which would end the `style` inside the attribute and make the `img` markup.
        assert_eq!(
            mermaid(
                "<a><title>tip<style><a title=\"</style><img src=x onerror=alert(1)>\"></a></style></rect></title><rect/></a>"
            ),
            "<a><title>tip</title><rect/></a>"
        );
        assert_eq!(
            mermaid(
                "<style>.a{}<title><b>x</b></title>.b{}</style><title><title>t</title><rect/></title><g/>"
            ),
            "<style>.a{}.b{}</style><title></title><g/>"
        );
    }

    #[test]
    fn sanitize_removes_comments_and_declarations() {
        assert_eq!(
            mermaid(
                "<?xml version=\"1.0\"?><!DOCTYPE svg><svg><!--><rect onclick=x>--><![CDATA[><img onerror=x>]]><?pi x?>t</svg>"
            ),
            "<svg>t</svg>"
        );
    }

    fn strict(svg: &str) -> Result<String, UnsafeSvg> {
        sanitize_svg(svg, SvgPolicy::Strict)
    }

    fn styled(svg: &str) -> Result<String, UnsafeSvg> {
        sanitize_svg(svg, SvgPolicy::Styled)
    }

    #[test]
    fn external_links_point_into_the_diagram() {
        assert_eq!(
            strict(
                "<svg><a href=\"https://example.com/\" xlink:href=\"http://x\"><rect/></a><use href=\"other.svg#a\"/><use href=\" #a\"/><a href=\"\">e</a><g xml:base=\"https://x/\"/></svg>"
            )
            .unwrap(),
            "<svg><a href=\"#\" xlink:href=\"#\"><rect/></a><use href=\"#\"/><use href=\" #a\"/><a href=\"#\">e</a><g xml:base=\"#\"/></svg>"
        );
        // Image data URLs stay; SVG ones only in `<image>`; others and odd references go.
        assert_eq!(
            strict(
                "<svg><image href=\"data:image/png;base64,AA==\"/><image href=\"DATA:image/svg+xml;base64,PHN2Zy8+\"/><a href=\"data:image/svg+xml,x\">s</a><image href=\"data:text/html,x\"/><image href=\"data:image/png\"/><image href=\"&#35;a&colon;\"/><a href=\"java&#9;script:x\">j</a><image href=\"&#35;a\"/></svg>"
            )
            .unwrap(),
            "<svg><image href=\"data:image/png;base64,AA==\"/><image href=\"DATA:image/svg+xml;base64,PHN2Zy8+\"/><a href=\"#\">s</a><image href=\"#\"/><image href=\"#\"/><image href=\"#\"/><a href=\"#\">j</a><image href=\"&#35;a\"/></svg>"
        );
    }

    #[test]
    fn external_attributes_that_would_load_are_removed() {
        assert_eq!(
            strict(
                "<svg><rect fill=\"url(https://x/p.png)\" stroke=\"red\"/><rect fill=\"url(#g)\" filter=\"URL( 'http://x' )\" mask=\"u\\72l(#m)\"/><path style=\"fill:red\" clip-path=\"url(&quot;//x&quot;)\"/><g style=\"background:image-set('a.png' 1x)\" cursor=\"-webkit-image-set(x)\"/><text style=\"font:x;src(a)\" class=\"a\">t</text><g style=\"x:cross-fade(a,b);y:element(#e)\"/><g style=\"x:image('a.png')\" data-u=\"attr(href url)\"/></svg>"
            )
            .unwrap(),
            "<svg><rect stroke=\"red\"/><rect fill=\"url(#g)\" mask=\"u\\72l(#m)\"/><path style=\"fill:red\"/><g/><text class=\"a\">t</text><g/><g/></svg>"
        );
        // An escape that hides a `url(` to elsewhere is read through.
        assert_eq!(
            strict("<svg><rect fill=\"u\\72l(https://x)\"/></svg>").unwrap(),
            "<svg><rect/></svg>"
        );
    }

    #[test]
    fn external_elements() {
        assert_eq!(
            strict(
                "<svg><defs><radialGradient id=\"r\"><stop/></radialGradient><pattern id=\"p\"><rect/></pattern><mask id=\"m\"><rect/></mask><filter id=\"f\"><feGaussianBlur/><feOffset/><feFlood/><feComposite/><feMerge><feMergeNode/></feMerge><feColorMatrix/><feBlend/><feImage href=\"x.png\"/><feTurbulence/></filter></defs><desc>d<b>x</b></desc><text><textPath href=\"#p\">t</textPath></text><foreignObject><div>h</div></foreignObject><script>x</script><animate/><metadata><source xmlns=\"urn:polarion-rs:diagram\" language=\"d2\" version=\"1\">fake</source></metadata><switch><rect/></switch></svg>"
            )
            .unwrap(),
            "<svg><defs><radialGradient id=\"r\"><stop/></radialGradient><pattern id=\"p\"><rect/></pattern><mask id=\"m\"><rect/></mask><filter id=\"f\"><feGaussianBlur/><feOffset/><feFlood/><feComposite/><feMerge><feMergeNode/></feMerge><feColorMatrix/><feBlend/></filter></defs><desc>d</desc><text><textPath href=\"#p\">t</textPath></text></svg>"
        );
    }

    #[test]
    fn external_prolog_comments_and_cdata() {
        assert_eq!(
            strict(
                "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\"\n \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\">\n<!-- Generated by graphviz -->\n<svg><!-- a --><text><![CDATA[a < b & ]]]]><![CDATA[>]]></text><style><![CDATA[.a > .b {fill:red}]]></style></svg>"
            )
            .unwrap(),
            "\n\n\n<svg><text>a &lt; b &amp; ]]&gt;</text><style>.a &gt; .b {fill:red}</style></svg>"
        );
    }

    #[test]
    fn external_style_elements() {
        let font = "@font-face { font-family: f; src: url(\"data:application/font-woff;base64,d09GRg==\") format(\"woff\"); }";
        let svg = format!(
            "<svg><style>/* fonts */{font}\n.a{{fill:url(#g)}} /* \"x\" */</style><rect/></svg>"
        );
        // Strict strips the font, styled keeps it; both drop the comments.
        assert_eq!(
            strict(&svg).unwrap(),
            "<svg><style>\n.a{fill:url(#g)} </style><rect/></svg>"
        );
        assert_eq!(
            styled(&svg).unwrap(),
            format!("<svg><style>{font}\n.a{{fill:url(#g)}} </style><rect/></svg>")
        );
        // Other font types, and every other kind of source, are stripped in styled too.
        for other in [
            "@FONT-FACE{src:url(data:font/woff2;base64,AA==)}",
            "@font-face{src:url('data:application/vnd.ms-opentype,AA')}",
            "@font-face{src:url(data:font/ttf;base64,AA),url(data:font/otf;base64,AA)}",
        ] {
            let svg = format!("<svg><style>{other}</style></svg>");
            assert_eq!(styled(&svg).unwrap(), svg, "{other}");
            assert_eq!(
                strict(&svg).unwrap(),
                "<svg><style></style></svg>",
                "{other}"
            );
        }
        for stripped in [
            "@font-face{src:url(https://x/f.woff)}",
            "@font-face{src:url(data:font/woff,AA),url(https://x/f.woff)}",
            "@font-face{src:url(data:image/png;base64,AA)}",
            "@font-face{src:local(x);src:src(\"x\")}",
            "@font-face { font-family: \"a}b\"; src: url(//x) }",
        ] {
            assert_eq!(
                styled(&format!("<svg><style>{stripped}.b{{}}</style></svg>")).unwrap(),
                "<svg><style>.b{}</style></svg>",
                "{stripped}"
            );
        }
        // What else would load refuses the SVG, also behind an escape or in a comment's place.
        for loading in [
            ".a{background:url(https://x/a.png)}",
            "@import 'a.css';",
            "@import url(#x);",
            ".a{fill:u\\72l(https://x)}",
            ".a{background:image-set('a.png' 1x)}",
            ".a{background:-webkit-image-set('a.png' 1x)}",
            ".a{background:cross-fade(url(#a), url(#b))}",
            ".a{background:-moz-element(#e)}",
            ".a{background:src('a.png')}",
            ".a{background:image('a.png')}",
            ".a{content:attr(href url)}",
            "@font-fac\\65{src:url(data:font/woff,AA)}",
        ] {
            for result in [
                strict(&format!("<svg><style>{loading}</style></svg>")),
                styled(&format!("<svg><style>{loading}</style></svg>")),
            ] {
                let found = result.expect_err(loading);
                assert!(
                    found.0.contains("would load a resource"),
                    "{loading}: {found}"
                );
            }
        }
        // What is checked is what is kept: a comment cannot hide a load from the check and
        // keep it in the SVG.
        assert_eq!(
            strict("<svg><style>.a{fill:url(#a/*);background:url(http://x);*/)}</style></svg>")
                .unwrap(),
            "<svg><style>.a{fill:url(#a)}</style></svg>"
        );
        // A comment inside a string is no comment.
        assert_eq!(
            strict("<svg><style>.a::after{content:\"/*\"} .b{fill:red}</style></svg>").unwrap(),
            "<svg><style>.a::after{content:\"/*\"} .b{fill:red}</style></svg>"
        );
    }

    #[test]
    fn external_roots() {
        assert!(strict("<svg/>").is_ok());
        for (svg, why) in [
            ("", "there is no element"),
            ("text only", "there is no element"),
            ("<script>x</script>", "there is no element"),
            // HTML goes with its content.
            ("<html><svg/></html>", "there is no element"),
            ("<g/>", "the root element is `g`"),
        ] {
            let found = strict(svg).expect_err(svg);
            assert!(found.0.contains(why), "{svg}: {found}");
        }
    }

    #[test]
    fn external_rules_replace_characters_xml_does_not_allow() {
        assert_eq!(
            strict("<svg><text>a\u{b}b\u{0}</text></svg>").unwrap(),
            "<svg><text>a\u{FFFD}b\u{FFFD}</text></svg>"
        );
    }

    #[test]
    fn comments_out_of_css() {
        assert_eq!(strip_comments("a/* x */b/*c"), "ab");
        assert_eq!(strip_comments("'/*' \"\\\"/*\" /**/c"), "'/*' \"\\\"/*\" c");
        assert_eq!(strip_comments("a\\/* b */"), "a\\/* b */");
        assert_eq!(block_end("{a{b}'}'}c", 0), 9);
        assert_eq!(block_end("{open", 0), 5);
    }
}
