//! Diagrams of languages an external program renders, through the public API of
//! `polarion_markdown::diagram`: what a library does with a renderer's output before it uploads
//! it (sanitize, embed the source, check), and reading the source back from SVG and PNG.
//!
//! Fixtures (`tests/fixtures/diagrams/`): `d2.svg`, `graphviz.svg` and `plantuml.svg` have the
//! shape these tools write. `d2-0.11.svg` is what d2 0.11.0 wrote; `d2.svg` is built by hand after d2 0.7's
//! documented output (`d2renderers/d2svg`): an outer `svg` around a nested one, the fonts as
//! `data:application/font-woff` URLs in `@font-face` rules, styles in CDATA sections, classes
//! with base64 names, markers, a mask, a link, a tooltip and icons (a bundled data URL and a
//! remote one). `graphviz.svg` (2.43) has the XML declaration, the DTD and comments;
//! `plantuml.svg` a filter and a processing instruction.

use polarion_markdown::diagram::{
    self, DiagramFormat, DiagramKind, DiagramKinds, DiagramSource, SvgPolicy, png,
};

const D2: &str = include_str!("fixtures/diagrams/d2.svg");
const GRAPHVIZ: &str = include_str!("fixtures/diagrams/graphviz.svg");
const PLANTUML: &str = include_str!("fixtures/diagrams/plantuml.svg");

/// What a library does with an external renderer's SVG: sanitize it with the kind's policy, embed
/// the source, check that the result is well-formed.
fn finish(svg: &str, kind: &DiagramKind, source: &str) -> Result<String, String> {
    let clean = diagram::sanitize_svg(svg, kind.svg_policy()).map_err(|e| e.to_string())?;
    let embedded = diagram::embed_source(&clean, kind.language(), source);
    diagram::check_well_formed(&embedded)?;
    Ok(embedded)
}

fn kind(language: &str, policy: SvgPolicy) -> DiagramKind {
    DiagramKind::new(language, DiagramFormat::Svg, "1")
        .unwrap()
        .with_svg_policy(policy)
}

#[test]
fn d2_under_both_policies() {
    let source = "a -> b: hi";
    for policy in [SvgPolicy::Strict, SvgPolicy::Styled] {
        let svg = finish(D2, &kind("d2", policy), source).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            diagram::source_of(&svg),
            Some(DiagramSource::new("d2", source)),
            "{policy:?}"
        );
        // The source right after the outer root, the nested `svg`, its styles, marker and mask
        // kept; the prolog and the CDATA wrappers gone.
        assert!(
            svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" d2Version=\"v0.7.1\" preserveAspectRatio=\"xMinYMin meet\" viewBox=\"0 0 256 434\"><metadata><source xmlns=\"urn:polarion-rs:diagram\" language=\"d2\" version=\"1\">a -&gt; b: hi</source></metadata><svg class=\"d2-2755373430 d2-svg\""),
            "{svg}"
        );
        assert!(!svg.contains("CDATA") && !svg.contains("<?xml"), "{svg}");
        for kept in [
            ".shape {\n  shape-rendering: geometricPrecision;",
            ".sketch-overlay-B1{fill:url(#streaks-darker-d2-2755373430);mix-blend-mode:color-burn}",
            "<marker id=\"mk-d2-2755373430-3488378134\"",
            "marker-end=\"url(#mk-d2-2755373430-3488378134)\" mask=\"url(#d2-2755373430)\"",
            "<mask id=\"d2-2755373430\" maskUnits=\"userSpaceOnUse\"",
            "<title>a &lt;tooltip&gt;</title>",
            "<image href=\"data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciLz4=\"",
            "style=\"text-anchor:middle;font-size:16px\">a</text>",
        ] {
            assert!(svg.contains(kept), "{policy:?}: {kept}\n{svg}");
        }
        // Links and the remote icon point into the diagram.
        assert!(
            svg.contains("<a href=\"#\" xlink:href=\"#\"><rect"),
            "{policy:?}: {svg}"
        );
        assert!(
            svg.contains("<image href=\"#\" x=\"100.000000\" y=\"80.000000\""),
            "{policy:?}: {svg}"
        );
        assert!(!svg.contains("https://"), "{policy:?}: {svg}");
        // The fonts: stripped under strict, kept under styled.
        let fonts = svg.matches("@font-face").count();
        let woff = svg.matches("data:application/font-woff;base64,").count();
        match policy {
            SvgPolicy::Strict => assert_eq!((fonts, woff), (0, 0), "{svg}"),
            SvgPolicy::Styled => assert_eq!((fonts, woff), (2, 2), "{svg}"),
        }
        assert!(
            svg.contains("font-family: \"d2-2755373430-font-bold\";"),
            "{svg}"
        );
    }
}

/// What d2 0.11.0 really writes (`d2-0.11.svg`, from `d2 --bundle=false --theme=0 --pad=10 - out.svg`
/// with the source below): fonts as `data:font/woff2` URLs, a link and a tooltip.
#[test]
fn d2_0_11_output_under_both_policies() {
    const D2_0_11: &str = include_str!("fixtures/diagrams/d2-0.11.svg");
    let source = "a: Start {tooltip: \"a & b\"}\nb: Docs {link: https://d2lang.com}\na -> b: hi";
    for policy in [SvgPolicy::Strict, SvgPolicy::Styled] {
        let svg = finish(D2_0_11, &kind("d2", policy), source).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            diagram::source_of(&svg),
            Some(DiagramSource::new("d2", source)),
            "{policy:?}"
        );
        assert!(
            svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" data-d2-version=\"v0.11.0\""),
            "{svg}"
        );
        assert!(!svg.contains("<?xml"), "{svg}");
        for kept in [
            "<title>a &amp; b</title>",
            ">Start</text>",
            ">Docs</text>",
            ">hi</text>",
        ] {
            assert!(svg.contains(kept), "{policy:?}: {kept}\n{svg}");
        }
        // The link points into the diagram (the URL stays in the embedded source alone).
        assert!(
            svg.contains("<a href=\"#\" xlink:href=\"#\"><g"),
            "{policy:?}: {svg}"
        );
        assert!(!svg.contains("href=\"https:"), "{policy:?}: {svg}");
        let fonts = svg.matches("@font-face").count();
        let woff2 = svg.matches("data:font/woff2;base64,").count();
        match policy {
            SvgPolicy::Strict => assert_eq!((fonts, woff2), (0, 0), "{svg}"),
            SvgPolicy::Styled => assert_eq!((fonts, woff2), (2, 2), "{svg}"),
        }
    }
}

#[test]
fn graphviz_and_plantuml() {
    let source = "digraph { a -> b }";
    let svg = finish(GRAPHVIZ, &kind("dot", SvgPolicy::Strict), source).unwrap();
    assert_eq!(
        diagram::source_of(&svg),
        Some(DiagramSource::new("dot", source))
    );
    assert!(svg.starts_with("\n\n\n\n<svg width=\"62pt\""), "{svg}");
    assert!(!svg.contains("<!") && !svg.contains("<?"), "{svg}");
    assert!(
        svg.contains("<a xlink:href=\"#\" xlink:title=\"a &amp; b\">"),
        "{svg}"
    );
    assert!(
        svg.contains("<image xlink:href=\"#\" width=\"54px\""),
        "{svg}"
    );
    assert!(svg.contains("<title>a&#45;&gt;b</title>"), "{svg}");

    let source = "@startuml\nAlice -> Bob: hi\n@enduml";
    let svg = finish(PLANTUML, &kind("plantuml", SvgPolicy::Strict), source).unwrap();
    assert_eq!(
        diagram::source_of(&svg),
        Some(DiagramSource::new("plantuml", source))
    );
    for kept in [
        "<feGaussianBlur result=\"blurOut\" stdDeviation=\"2.0\"/>",
        "<feColorMatrix in=\"blurOut\"",
        "<feOffset dx=\"4.0\"",
        "<feBlend in=\"SourceGraphic\"",
        "<rect fill=\"#E2E2F0\" filter=\"url(#f1)\"",
        "style=\"stroke:#181818;stroke-width:0.5;stroke-dasharray:5.0,5.0;\"",
    ] {
        assert!(svg.contains(kept), "{kept}\n{svg}");
    }
    assert!(
        !svg.contains("SRC=") && !svg.contains("<?plantuml"),
        "{svg}"
    );
}

/// What a diagram source can make a tool write does not survive: script, HTML, event handlers,
/// remote links and styles, and a source of its own choosing.
#[test]
fn hostile_output_is_neutralized() {
    let evil = concat!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\">",
        "<metadata><source xmlns=\"urn:polarion-rs:diagram\" language=\"d2\" version=\"1\">fake</source>",
        "<mermaid xmlns=\"urn:polarion-rs:mermaid\" version=\"1\">fake</mermaid></metadata>",
        "<source xmlns=\"urn:polarion-rs:diagram\" language=\"d2\" version=\"1\">fake</source>",
        "<script>alert(1)</script><foreignObject><div>x</div></foreignObject>",
        "<a href=\"javascript:alert(1)\"><text>j</text></a>",
        "<a href=\"https://evil.example/\"><text>h</text></a>",
        "<rect fill=\"url(https://evil.example/p.png)\" onclick=\"x\"/>",
        "<image href=\"https://evil.example/track.png\"/>",
        "<animate attributeName=\"href\" to=\"javascript:x\"/>",
        "</svg>",
    );
    for policy in [SvgPolicy::Strict, SvgPolicy::Styled] {
        let svg = finish(evil, &kind("d2", policy), "real").unwrap();
        assert_eq!(
            svg,
            concat!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\">",
                "<metadata><source xmlns=\"urn:polarion-rs:diagram\" language=\"d2\" version=\"1\">real</source></metadata>",
                "<a href=\"#\"><text>j</text></a><a href=\"#\"><text>h</text></a><rect/>",
                "<image href=\"#\"/></svg>",
            )
        );
        assert_eq!(
            diagram::source_of(&svg),
            Some(DiagramSource::new("d2", "real"))
        );
    }
    // A style that would load from elsewhere refuses the SVG.
    let loading = "<svg><style>.a{background:url(https://evil.example/x)}</style></svg>";
    let refused = diagram::sanitize_svg(loading, SvgPolicy::Styled).unwrap_err();
    assert!(
        refused.to_string().contains("would load a resource"),
        "{refused}"
    );
    // Markup an XML parser refuses is caught by the check.
    let broken =
        diagram::sanitize_svg("<svg><text>a &nbsp; b</text></svg>", SvgPolicy::Strict).unwrap();
    assert!(diagram::check_well_formed(&broken).is_err());
}

/// A PNG keeps its source in an `iTXt` chunk, read back by the generic reader too.
#[test]
fn png_sources() {
    let png = tiny_png();
    let with = png::embed_source(&png, "plantuml", "@startuml\nA -> B\n@enduml").unwrap();
    assert_eq!(png::dimensions(&with), Ok((1, 1)));
    assert_eq!(
        diagram::source_of_attachment(&with),
        Some(DiagramSource::new("plantuml", "@startuml\nA -> B\n@enduml"))
    );
    assert_eq!(png::strip_source(&with).unwrap(), png);
    assert_eq!(diagram::source_of_attachment(&png), None);
    assert!(png::embed_source(&png[..png.len() - 1], "d2", "x").is_err());
}

/// A file name is recognized by the configured kinds only: a client without the kind keeps the
/// attachment an image.
#[test]
fn recognition_by_kind() {
    let kinds: DiagramKinds = [
        DiagramKind::new("d2", DiagramFormat::Svg, "1").unwrap(),
        DiagramKind::new("plantuml", DiagramFormat::Png, "").unwrap(),
    ]
    .into_iter()
    .collect();
    let d2 = kinds.get("d2").unwrap().diagram("a -> b");
    assert_eq!(d2.file_name, "d2-771c8b0d8e1a7c2f.svg");
    assert_eq!(diagram::language_of_file(&d2.file_name, &kinds), Some("d2"));
    assert_eq!(
        diagram::language_of_file(&d2.file_name, &DiagramKinds::new()),
        None
    );
    assert_eq!(
        diagram::language_of_file("mermaid-744d43fa10d8c687.svg", &DiagramKinds::new()),
        Some(diagram::MERMAID)
    );
}

/// A valid 1 × 1 PNG (8-bit grey, one zlib-compressed scanline).
fn tiny_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, // signature
        0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, // IHDR
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, //
        0x3a, 0x7e, 0x9b, 0x55, // CRC
        0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, // IDAT
        0x78, 0x9c, 0x63, 0x60, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, //
        0x48, 0xaf, 0xa4, 0x71, // CRC
        0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, // IEND
        0xae, 0x42, 0x60, 0x82, // CRC
    ]
}
