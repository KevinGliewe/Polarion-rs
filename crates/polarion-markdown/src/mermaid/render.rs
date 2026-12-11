//! Rendering with merman (feature `mermaid`): our size limits before rendering, merman's own
//! limits and a deadline while it runs, the renderer on a thread of its own, the sanitizer for
//! what a diagram source could smuggle into the SVG (mermaid's rules, [`crate::diagram`]), a fixed
//! size for the image, and a check that the result is well-formed XML.

use super::MermaidError;

#[cfg(not(feature = "mermaid"))]
pub(super) fn render_svg(source: &str) -> Result<String, MermaidError> {
    let _ = source;
    Err(MermaidError::Disabled)
}

#[cfg(feature = "mermaid")]
pub(super) use enabled::render_svg;

#[cfg(feature = "mermaid")]
mod enabled {
    use std::any::Any;
    use std::thread;
    use std::time::Duration;

    use merman::svg::SvgPipeline;
    use merman::{
        OperationControl, RenderError, RenderOutput, RenderRequest, Renderer, SvgRequest,
    };

    use super::MermaidError;
    use crate::diagram::{self, Item, Markup, Rules, css_load, sanitize, xml_chars};

    /// Sources longer than this many bytes are not rendered.
    const MAX_BYTES: usize = 50_000;
    /// Sources with more lines than this are not rendered.
    const MAX_LINES: usize = 1_000;
    /// A render that takes longer is given up. The renderer has limits of its own (500 flowchart
    /// edges, 32,000 items in a diagram, 256 levels in a directive), which refuse what would take
    /// long in milliseconds; this is the backstop for what they miss. A typical diagram takes
    /// milliseconds, a flowchart at the edge limit less than a second (optimized build).
    const DEADLINE: Duration = Duration::from_secs(20);
    /// The stack of the thread the renderer runs on, reserved and committed as it is used. A
    /// stack overflow aborts the process, which `catch_unwind` cannot prevent, and the stack of
    /// the calling thread may be small (1 MiB for the main thread on Windows, less for a worker
    /// of an async runtime). 499 nested C4 boundaries render in 1 MiB; this is the reserve for
    /// nesting nobody measured.
    const STACK_SIZE: usize = 64 << 20;

    pub(in crate::mermaid) fn render_svg(source: &str) -> Result<String, MermaidError> {
        check_limits(source)?;
        let svg = render_on_own_thread(source)?;
        let svg = fixed_size(&sanitize(&xml_chars(svg), Rules::Mermaid));
        if let Some(what) = css_load(&svg) {
            return Err(MermaidError::Invalid(format!(
                "the diagram's styles would load a resource ({what}); a style can only refer to \
                 the diagram itself"
            )));
        }
        let svg = diagram::embed_mermaid(&svg, source);
        // The renderer escapes what it writes; this is the check that it did, since browsers do
        // not display an SVG that is not well-formed at all.
        diagram::check_well_formed(&svg).map_err(|why| {
            MermaidError::Invalid(format!(
                "the renderer wrote an SVG that is not well-formed XML ({why})"
            ))
        })?;
        Ok(svg)
    }

    fn check_limits(source: &str) -> Result<(), MermaidError> {
        if source.len() > MAX_BYTES {
            return Err(MermaidError::TooLarge(format!(
                "the diagram has {} bytes, more than the limit of {MAX_BYTES}",
                source.len()
            )));
        }
        let lines = source.lines().count();
        if lines > MAX_LINES {
            return Err(MermaidError::TooLarge(format!(
                "the diagram has {lines} lines, more than the limit of {MAX_LINES}"
            )));
        }
        Ok(())
    }

    /// [`render_raw`] on a thread with a [`STACK_SIZE`] stack; a panic becomes
    /// [`MermaidError::Panicked`]. `render_raw` holds no state of ours, and the renderer keeps
    /// none between renders (text is measured from built-in font metrics, without a cache).
    fn render_on_own_thread(source: &str) -> Result<String, MermaidError> {
        thread::scope(|scope| {
            thread::Builder::new()
                .name("mermaid-render".to_owned())
                .stack_size(STACK_SIZE)
                .spawn_scoped(scope, || render_raw(source))
                .map_err(|err| {
                    MermaidError::Panicked(format!(
                        "no thread could be started to render on: {err}"
                    ))
                })?
                .join()
                .unwrap_or_else(|payload| Err(MermaidError::Panicked(panic_message(&*payload))))
        })
    }

    /// The renderer's SVG, before [`xml_chars`], [`sanitize`] and [`fixed_size`].
    ///
    /// - `SvgRequest::default()` is merman's deterministic environment: text is measured from
    ///   built-in metrics (no system fonts are read), and neither the clock nor the time zone is
    ///   used (a gantt chart gets no "today" line), so a source always gives the same SVG.
    /// - `SvgPipeline::resvg_safe()` writes labels as SVG text. Mermaid's default, HTML in a
    ///   `foreignObject`, is not drawn where an SVG is shown as an image by something other
    ///   than a browser (Polarion's PDF and Word export), and is HTML we would have to vet.
    fn render_raw(source: &str) -> Result<String, MermaidError> {
        // The deadline runs from here, on the render thread.
        let control = OperationControl::new().with_deadline(DEADLINE);
        let request = SvgRequest {
            pipeline: Some(SvgPipeline::resvg_safe()),
            ..SvgRequest::default()
        };
        match Renderer::new().render(RenderRequest::svg(source, control, request)) {
            Ok(RenderOutput::Svg(Some(svg))) => Ok(svg.into_parts().0.trim_end().to_owned()),
            Ok(_) | Err(RenderError::NoDiagram) => Err(MermaidError::Invalid(
                "no mermaid diagram: the first line must name the kind (flowchart, \
                 sequenceDiagram, gantt, ...)"
                    .to_owned(),
            )),
            Err(RenderError::Cancelled(_)) => Err(MermaidError::TooLarge(format!(
                "rendering the diagram took longer than {} s",
                DEADLINE.as_secs()
            ))),
            Err(limit @ RenderError::ResourceLimitExceeded(_)) => {
                Err(MermaidError::TooLarge(limit.to_string()))
            }
            Err(other) => Err(classify(other.to_string())),
        }
    }

    /// The error for what the renderer refuses with a message: its limits on the size of a
    /// diagram, which it reports like syntax errors, are [`MermaidError::TooLarge`].
    fn classify(message: String) -> MermaidError {
        if message.contains("limit exceeded") || message.contains("exceeds") {
            MermaidError::TooLarge(message)
        } else {
            MermaidError::Invalid(message)
        }
    }

    fn panic_message(payload: &(dyn Any + Send)) -> String {
        payload
            .downcast_ref::<&str>()
            .map(|message| (*message).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "the renderer panicked".to_owned())
    }

    /// The SVG with a size of its own: the root's `width="100%"` (mermaid sizes a diagram to its
    /// container, up to the `max-width` in its `style`) becomes the width of the `viewBox`, and
    /// the height is added. An image without a size is drawn at the viewer's default (300 × 150
    /// in a browser) or as wide as the page; with one, it is drawn as large as it was laid out.
    /// Anything unexpected in the root tag leaves it as it is.
    fn fixed_size(svg: &str) -> String {
        let Some(Item::Start(root)) = Markup::new(svg).next() else {
            return svg.to_owned();
        };
        let size = root.attr(svg, "viewBox").and_then(|view_box| {
            let numbers: Vec<f64> = view_box
                .split([' ', ','])
                .filter(|part| !part.is_empty())
                .map(|part| part.parse().ok())
                .collect::<Option<_>>()?;
            match numbers[..] {
                [_, _, width, height] if width > 0.0 && height > 0.0 => Some((width, height)),
                _ => None,
            }
        });
        let width = root
            .attrs
            .iter()
            .find(|attr| attr.name == "width")
            .and_then(|attr| attr.value);
        let has_height = root.attrs.iter().any(|attr| attr.name == "height");
        let (Some((width, height)), Some((from, to))) = (size, width) else {
            return svg.to_owned();
        };
        if &svg[from..to] != "100%" {
            return svg.to_owned();
        }
        // After the value's closing quote. Some kinds (journey) come with a height of their own.
        let after = to + 1;
        let height = if has_height {
            String::new()
        } else {
            format!(" height=\"{height}\"")
        };
        format!(
            "{}{width}{}{height}{}",
            &svg[..from],
            &svg[to..after],
            &svg[after..]
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn sizes() {
            assert_eq!(
                fixed_size(
                    "<svg id=\"m\" width=\"100%\" viewBox=\"4 4 168 152.5\" style=\"max-width:168px\"><g/></svg>"
                ),
                "<svg id=\"m\" width=\"168\" height=\"152.5\" viewBox=\"4 4 168 152.5\" style=\"max-width:168px\"><g/></svg>"
            );
            assert_eq!(
                fixed_size("<svg width=\"100%\" height=\"5\" viewBox=\"0 0 2 1\"/>"),
                "<svg width=\"2\" height=\"5\" viewBox=\"0 0 2 1\"/>"
            );
            // Left alone: a size of its own, no view box, one that is no size.
            for svg in [
                "<svg width=\"10\" viewBox=\"0 0 1 1\"/>",
                "<svg width=\"100%\"/>",
                "<svg width=\"100%\" viewBox=\"0 0 0 1\"/>",
                "<svg width=\"100%\" viewBox=\"a b c d\"/>",
                "no markup",
            ] {
                assert_eq!(fixed_size(svg), svg);
            }
        }

        /// Every element and attribute of these renders is the renderer's own: the sanitizer
        /// changes nothing, and the result is well-formed XML.
        #[test]
        fn sanitize_keeps_what_the_renderer_writes() {
            for source in [
                "flowchart TD\n  A[Start] --> B{Is it?}\n  B -->|Yes| C[OK]\n  C --> D[Rethink]\n  D --> B\n  B ---->|No| E[End]",
                "flowchart LR\n  subgraph one\n    a1-->a2\n  end\n  one --> b1\n  click a1 \"https://example.com/?a=1&b=2\" \"tip <x>\" _blank\n  click b1 href \"#anchor\"",
                "flowchart LR\n  A[rect] --> B(round) --> C([stadium]) --> D[[sub]] --> E[(db)] --> F((circle)) --> G>flag] --> H{rhombus} --> I{{hex}} --> J[/para/] --> K[\\alt\\]",
                "flowchart LR\n  A-->B\n  style A fill:#f9f,stroke:#333,stroke-width:4px\n  classDef c fill:#bbf\n  class B c\n  linkStyle 0 stroke:#ff3",
                "sequenceDiagram\n  participant Alice\n  Alice->>+Bob: Hello\n  Bob-->>-Alice: Hi\n  Note right of Bob: thinking\n  loop Every minute\n    Bob->>Alice: ping\n  end",
                "classDiagram\n  Animal <|-- Duck\n  Animal : +int age\n  Duck : +swim()",
                "stateDiagram-v2\n  [*] --> Still\n  Still --> Moving\n  Moving --> [*]",
                "erDiagram\n  CUSTOMER ||--o{ ORDER : places\n  ORDER ||--|{ LINE-ITEM : contains",
                "pie title Pets\n  \"Dogs\" : 386\n  \"Cats\" : 85",
                "gantt\n  title A Gantt\n  dateFormat YYYY-MM-DD\n  section S\n  Task :a1, 2024-01-01, 30d\n  Other :after a1, 20d",
                "journey\n  title My day\n  section Go to work\n    Make tea: 5: Me",
                "timeline\n  title History\n  2002 : LinkedIn\n  2004 : Facebook : Google",
                "mindmap\n  root((mindmap))\n    Origins\n      Long history\n    Research",
                "gitGraph\n  commit\n  branch develop\n  checkout develop\n  commit\n  checkout main\n  merge develop",
                "quadrantChart\n  title Reach\n  x-axis Low --> High\n  y-axis Low --> High\n  Campaign A: [0.3, 0.6]",
                "xychart-beta\n  title Sales\n  x-axis [jan, feb, mar]\n  y-axis Revenue 0 --> 100\n  bar [10, 50, 30]\n  line [10, 50, 30]",
                "sankey-beta\nA,B,10\nA,C,5",
                "C4Context\n  title System Context\n  Person(customer, \"Customer\", \"A customer\")\n  System(sys, \"System\", \"The system\")\n  Rel(customer, sys, \"Uses\")",
                "requirementDiagram\n  requirement r {\n    id: 1\n    text: the text.\n    risk: high\n    verifymethod: test\n  }\n  element e {\n    type: simulation\n  }\n  e - satisfies -> r",
                "block-beta\n  columns 3\n  a b c",
                "packet-beta\n  0-15: \"Source Port\"\n  16-31: \"Destination Port\"",
                "kanban\n  Todo\n    [Create Documentation]\n  Done\n    [Write tests]",
                "architecture-beta\n  group api(cloud)[API]\n  service db(database)[Database] in api\n  service server(server)[Server] in api\n  db:L -- R:server",
                "radar-beta\n  axis A, B, C\n  curve c1{1, 2, 3}",
                "treemap-beta\n\"Root\"\n    \"A\": 10\n    \"B\": 20",
                "zenuml\n  Alice->Bob: hi",
                "graph TD\n  A[\"x < y & z\"] --> B[\"line<br>break\"]\n  B --> C[Grüße 日本語 🎉]",
            ] {
                let svg = render_raw(source).unwrap_or_else(|e| panic!("{source:?}: {e}"));
                assert_eq!(sanitize(&svg, Rules::Mermaid), svg, "{source:?}");
                assert_eq!(xml_chars(svg.clone()), svg, "{source:?}");
                assert_eq!(css_load(&svg), None, "{source:?}");
                assert_ne!(fixed_size(&svg), svg, "{source:?}");
                let embedded = diagram::embed_mermaid(&svg, source);
                assert_eq!(diagram::check_well_formed(&embedded), Ok(()), "{source:?}");
            }
        }

        /// Random flowcharts of ids, shapes, labels with markup characters and edge kinds come
        /// out well-formed: the check does not refuse what the renderer writes on its own.
        #[test]
        fn random_flowcharts_are_well_formed() {
            let shapes = [
                ("[", "]"),
                ("(", ")"),
                ("{", "}"),
                ("([", "])"),
                ("[[", "]]"),
                ("((", "))"),
                ("{{", "}}"),
                ("[(", ")]"),
            ];
            let words = ["a & b", "x < y", "it's", "Grüße", "#quot;", "a<br>b"];
            let arrows = ["-->", "---", "-.->", "==>", "--o", "--x", "<-->"];
            let mut state = 0x9E37_79B9_7F4A_7C15_u64;
            let mut next = |bound: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state % bound as u64) as usize
            };
            for _ in 0..12 {
                let mut source = String::from(["flowchart TD", "flowchart LR"][next(2)]);
                for _ in 0..1 + next(8) {
                    let (open, close) = shapes[next(shapes.len())];
                    let word = words[next(words.len())];
                    let arrow = arrows[next(arrows.len())];
                    let from = next(6);
                    let to = next(6);
                    source.push_str(&format!("\n  n{from}{open}\"{word}\"{close} {arrow} n{to}"));
                }
                let svg = render_raw(&source).unwrap_or_else(|e| panic!("{source:?}: {e}"));
                let embedded =
                    diagram::embed_mermaid(&sanitize(&xml_chars(svg), Rules::Mermaid), &source);
                assert_eq!(diagram::check_well_formed(&embedded), Ok(()), "{source:?}");
            }
        }
    }
}
