# Markdown descriptions (`polarion-markdown`, `polarion/src/markdown.rs`)

Work item descriptions are Polarion rich text: the inline-styled HTML of its rich text editor (RTE). Two layers
read and write them as Markdown:

- [`polarion-markdown`](../crates/polarion-markdown) converts, without I/O: Markdown to RTE HTML and back, mermaid
  diagrams to SVG and back; for diagrams of other languages it names, sanitizes and embeds what an external
  program rendered.
- [`polarion/src/markdown.rs`](../crates/polarion/src/markdown.rs) (feature `markdown`) adds the requests:
  `WorkItems::description_markdown`, `set_description_markdown` and `append_description_markdown`, which keep each
  diagram as an image attachment of the work item (mermaid's as SVG, those of the languages the caller configured
  as SVG or PNG from its `DiagramRenderer`), and `description_markdown_export`, which also returns the images a
  description shows.
- [`polarion-commands/src/renderers.rs`](../crates/polarion-commands/src/renderers.rs) is the commands'
  `DiagramRenderer`: the programs of a renderer file, run as processes.

The commands `items.description-markdown`, `items.set-description-markdown`,
`items.append-description-markdown` and `items.export-description` (and the MCP tool
`get_work_item_description_markdown`) call these methods.

## Markdown to HTML

```mermaid
flowchart LR
    md["Markdown"] --> parse["parse.rs<br/>comrak, GFM plus extensions"]
    parse --> ast["comrak AST"]
    ast --> emit["emit/ (mod.rs, inline.rs)<br/>an emitter over the AST"]
    styles["styles.rs<br/>Polarion style strings,<br/>block separators"] --> emit
    ids["ids.rs<br/>PREFIX-123 detector"] --> emit
    hl["highlight.rs<br/>syntect (feature highlight)"] --> emit
    htmlrs["html.rs<br/>escaping, dangerous_url,<br/>sanitize_raw_html, xml_safe"] --> emit
    diag["DiagramAttachments<br/>file name → attachment id"] --> emit
    kinds["DiagramKinds (ToHtmlOptions::diagrams)<br/>languages besides mermaid"] --> emit
    emit --> html["RTE HTML<br/>XML-safe, no p wrappers"]
```

`to_html(markdown, &ToHtmlOptions)` (or `to_html_with_diagrams` with known diagram attachments):

- Blocks are not wrapped in `<p>`. Two blocks of one container are separated as the RTE writes them
  (`styles::separator`, table below): two `<br/>`s after a paragraph or heading, one after a div, table, list,
  `<pre>` or `<hr/>`. Inside a list item there are none next to such a box, and there are none just inside a raw
  HTML wrapper.
- Headings are bold sized spans (22, 18, 14, 12, 11 and 10.5 pt, so all six levels come back), tables use
  Polarion's table class and styles, code blocks are a `<pre class="language-LANG">` (indented, Courier New).
  With the feature `highlight` and `ToHtmlOptions::highlight` (default on), code that names its language gets
  syntect's inline-styled spans (theme InspiredGitHub). Each document can spend 64 KiB of code and one second on
  highlighting. Code beyond that, code with a line longer than 512 bytes (256 bytes for a custom grammar), unknown
  languages and mermaid blocks stay plain; only documents that hit the time limit can come out differently on
  another machine. Images are limited to 650 px.
- Custom grammars (feature `custom-syntaxes`): `ToHtmlOptions::syntaxes` holds syntect's defaults plus the
  `.sublime-syntax` grammars `Syntaxes::with_sublime_syntaxes` loaded (from names and texts: the crate reads no
  file). A custom grammar wins the fence names it lists (its file extensions, its name when that is one word,
  case-insensitive), built-in ones included, but never `math` or `mermaid`; an alias (`c#`, `shell`, ...) always
  means a built-in grammar, and built-in languages come out byte for byte as without custom grammars. The loader
  refuses a file syntect cannot load, contexts that `include` each other in a cycle (syntect would match them
  forever), a reference (`include`, `push`, `set`, `embed`, `with_prototype`) to a context or syntax that is not
  loaded, and two grammars claiming one fence name; each error names the file. What stays exposed: the time limit
  is checked before each line, so within one line only fancy-regex's backtracking limit bounds a grammar, which is
  what the lower line limit is for. A grammar comes from the operator, the code it highlights may not.
- `PREFIX-123` ids become work item link spans as `ToHtmlOptions::work_items` says: `WorkItemIds::Any`,
  `Prefixes([...])` or `Off`. An id is an uppercase letter, at least one more uppercase letter, digit or `_`, a
  hyphen and digits, standing on its own (`ids.rs` is the one detector both directions use). `PROJ\-1` is not a link.
- `$…$` and `` $`…`$ `` are inline formula spans, while `$$…$$` and ```` ```math ```` blocks are display formulas
  (`data-inline="false"`). Task list items get ☐ / ☑. Alerts (`> [!NOTE]`, or a `:::note` directive) are styled
  blocks, and a directive of another name becomes a plain `<div>`. Footnotes follow a rule as `<sup>[n]</sup>`
  paragraphs, and a description list becomes bold terms with indented details.
- A diagram block (mermaid, or a language of `ToHtmlOptions::diagrams`, see [Diagrams](#diagrams)) whose file name
  is in `DiagramAttachments` becomes `<img src="workitemimg:ID" title="FILE NAME">`; the others stay code blocks,
  `<pre class="language-…">`, highlighted unless they are mermaid's.
- Nesting deeper than 64 levels is written as escaped text.

| Markdown | Polarion HTML |
|---|---|
| `**x**`, `*x*`, `~~x~~`, `++x++`, `==x==` | a span with `font-weight: bold;`, `font-style: italic;`, `text-decoration: line-through;`, `text-decoration: underline;`, `background-color: #FFFF00;` |
| `^x^`, `~x~` | `<sup>`, `<sub>` |
| `` `x` `` | a span with `font-family: 'Courier New', Courier, monospace;` |
| `# …` to `###### …` | a bold span of 22, 18, 14, 12, 11, 10.5 pt |
| fenced code | `<pre class="language-X" style="margin-left: 40px; font-family: …">` (syntect spans with `highlight`) |
| `> quote` | `<div style="margin-left: 40px;">` |
| `> [!NOTE]` … | a div with a colored left border and a bold colored title span |
| table | `<table id="polarion_wiki macro name=table" class="polarion-Document-table">`, `th`/`td` styles with `text-align` |
| `- [ ]`, `- [x]` | `☐ `, `☑ ` prefixes |
| `[t](u)`, `![a](u)` | `<a href target="_top" class="descriptionLink">`, `<img style="max-width: 650px;">` |
| `MP-1` | `<span class="polarion-rte-link" data-type="workItem" … data-item-id="MP-1" data-option-id="long">` |
| `$x$`, `$$x$$` | `<span data-source="x" class="polarion-rte-formula">` (`data-inline="false"` for display) |
| `---` | `<hr/>` |

Separators (`styles::separator_breaks`, used by both directions; nothing before the first block of a container
or after the last):

| Between two blocks of one container | `<br/>`s |
|---|---|
| after a raw opening tag, before a raw closing tag | 0 |
| inside `<li>`: two text blocks | 2 |
| inside `<li>`: a box, opening or closing tag involved | 0 |
| after a text block (paragraph, heading, diagram image) | 2 |
| after a box (div, table, list, pre, hr, alert) or a raw closing tag | 1 |

## HTML to Markdown

```mermaid
flowchart LR
    html["RTE HTML"] --> walk["reverse/walk.rs<br/>scraper DOM → blocks and styled atoms<br/>(css.rs styles, raw.rs kept HTML)"]
    walk --> lines["reverse/lines.rs<br/>paragraphs, line breaks, headings,<br/>separators absorbed"]
    lines --> build["reverse/build.rs<br/>a valid comrak tree<br/>(escape.rs: missing escapes)"]
    build --> check["reverse/check.rs<br/>blocks converted back, 64 per parse<br/>(a chunk that differs: block by block);<br/>differs → built conservatively;<br/>still differs → kept as HTML (keep mode)"]
    check --> fmt["comrak CommonMark writer"]
    fmt --> md["Markdown"]
```

`to_markdown(html, &ToMarkdownOptions)` (or `to_markdown_with_diagrams` with known diagram sources):

- Formatting Markdown cannot express (colors, other fonts and sizes, alignment, merged cells, ...) is kept as HTML
  with `RawHtml::Keep` (the default). That HTML is inline spans around the text, HTML blocks for tables, styled
  paragraphs and other block elements, and `<div …>`/`</div>` lines around the blocks of a styled div. Converting
  back restores the formatting, at the cost of verbose Markdown. `RawHtml::Drop` leaves that formatting out and
  keeps the text. A few things stay HTML in both modes because Markdown cannot hold them exactly: formulas (see
  below), links and images whose URL has a space, superscript in link text, emphasis whose delimiters would not
  work where they stand, line breaks in table cells (`<br/>`), and blocks the self-check rebuilt conservatively.
  For example, `Plain <span style="color: #FF0000;">red</span> text` stays as it is with `RawHtml::Keep` (writing
  it back restores the color) and becomes `Plain red text` with `RawHtml::Drop`.
- **Line breaks:** one `<br>` is a line break, written as a hard break (`\` at the line end); two or more end the
  paragraph. Around each block exactly the separator of the table above is absorbed. Extra `<br>`s become raw
  `<br/>` in keep mode and are dropped in drop mode. A single `<br>` ending a container is invisible and dropped.
  Whitespace collapses as in a browser; `&nbsp;` is kept.
- **Headings:** a line whose text is all at least 14pt, or more than 10pt and bold, is a heading. The level comes
  from its smallest size: ≥22 → 1, ≥18 → 2, ≥14 → 3, ≥12 → 4, ≥11 → 5, >10 → 6. `<h1>`–`<h6>` count as their
  heading's size. Table cells hold no headings.
- **Work item links** become the bare id where `work_items` would link it again. This covers a link span
  (`data-option-id="long"`, no scope or revision) and an anchor to `…workitem?id=ID` whose text is the id or that
  has no text. Where the id would not be linked again, keep mode keeps the span as HTML and drop mode writes the id
  as text; an anchor stays a Markdown link. Other Polarion link spans (short, pages, other projects, ...) stay HTML
  in keep mode. In drop mode they become their id, name, label or URL as text, or a link when they name only a
  `data-url`. Use the same `WorkItemIds` in both directions.
- **Escaping:** text is escaped so that it reads back as text. comrak's writer escapes Markdown characters
  (`snake\_case`, `\*`, `\#`, ...). `escape.rs` adds the escapes comrak lacks: `$` and `^`, runs of `=` or `+`, the
  `&` of `&#`, `www\.` and `https\://` outside link text, and a `|` that starts a line outside tables. Outside link
  text it also escapes the hyphen of every id-shaped token (`UTF\-8`, `PROJ\-1`) whatever `work_items` says, so
  plain text never becomes a work item link.
- **Formulas:** a formula span becomes `$…$`. Where `$…$` cannot hold it exactly (spaces at its edges, an unescaped
  `$`, a digit right after it, ...) it becomes `` $`…`$ ``. A display formula becomes `$$…$$`, or a fenced math
  block (```` ```math ````) when it is alone in its paragraph and has a line break or cannot be written `$$…$$`.
  Anything else stays the raw span in both modes: a line break in an inline formula, a display formula that is not
  alone and cannot be written `$$…$$`, a formula with a `|` in a table cell.
- **Tables** become GFM tables when the first row is all `th` and the others all `td`, no cell is merged, no row is
  wider than the header, the cells hold inline content only, only the forward direction's table and cell styles
  are used, and each column's cells share the header's alignment. Otherwise keep mode writes the table as an HTML
  block. Drop mode writes a GFM table with merged cells expanded into empty ones (up to 100,000 cells) and block
  content flattened to lines, the first row as the header. A `<br>` in a cell is a raw `<br/>`.
- **Lists:** `ul` and `ol` (with `start`); a `☐`, `☑` or `☒` prefix, or a checkbox `<input>`, makes a task item. A
  list is tight only when every item is a paragraph followed by nothing but lists; otherwise it is loose.
- **Code:** `pre` becomes a fenced code block. The language comes from a `language-x` or `lang-x` class, or from
  `data-lang`/`data-language`, on the `pre` or its `code`; highlighting spans are dropped. Older shapes read as
  code too: a monospace element with `<br>`s alone in an indent div, and a highlighter's wrapper div around a `pre`.
- **Diagrams:** an image of an attachment listed in `DiagramSources` becomes a fenced block of the language stored
  with its source (`DiagramSource`: ```` ```mermaid ````, ```` ```d2 ````, …), a mermaid.ink image a mermaid block;
  not inside a table cell or a link.
- **Self-check** (`check.rs`): the Markdown is parsed again and converted back (highlighting off) and compared with
  the HTML the built blocks stand for, 64 top-level blocks per parse; a chunk that differs is checked block by
  block. A block that differs is rebuilt conservatively: emphasis, links, superscript, subscript, images and linked
  ids as HTML, all ASCII punctuation escaped, lists loose. If that still differs, keep mode writes the block's
  intended HTML as an HTML block (lossless) and drop mode keeps the conservative version. A final check of the
  whole document backs this up. The result has no trailing newline.
- **Limits:** before parsing, tags nested deeper than 512 levels are left out and their text stays (parsing deep
  nesting takes quadratic time). Elements deeper than 64 levels become their text. Markdown nesting beyond 40 is
  flattened into the surrounding paragraphs; a quote level or an alert counts one, a list level two, a table
  three. Raw HTML nested deeper than 256 levels is written as its text. `colspan` and `rowspan` count at most 1000.

The conversion back is lossless on what the forward direction writes: the Markdown it gives converts to the same
HTML again, and canonical Markdown (as `to_markdown` writes it, see below) comes back unchanged. A change in
`emit/` needs the matching rule in `reverse/`, and both share the strings and the separator table in `styles.rs`.

## Diagrams

A fenced block is a diagram when its language (the first word of the info string, in any case) is `mermaid`, or
a language the caller configured: a `DiagramKind` in `DiagramKinds` (`ToHtmlOptions::diagrams`,
`MarkdownWriteOptions::diagrams`, `MarkdownReadOptions::diagrams`). Each diagram is an image attachment named
after a hash of its source, which carries the source, so reading turns it back into the block. Mermaid is
rendered by this crate; the other languages by an external program the caller supplies (`DiagramRenderer`), whose
output the [`diagram`](../crates/polarion-markdown/src/diagram/mod.rs) module makes safe. The module is always
compiled and does no I/O; only merman needs the feature `mermaid`.

### Mermaid, built in

- **Names:** `mermaid::diagrams(markdown)` lists a document's mermaid blocks in order, each once
  (`diagram::diagrams(markdown, &kinds)` lists the kinds' too). It skips empty blocks and blocks nested so deep
  that they are written as text. A diagram's file name is `mermaid-<hash>.svg`. The hash is the first 8 bytes of
  SHA-256 over `mermaid::PROFILE` (`polarion-markdown/mermaid/2`), a line break and the normalized source, in hex.
  Normalizing makes line endings `\n`, replaces characters XML does not allow (a form feed by a space, the others
  by U+FFFD), strips trailing spaces and tabs, and drops the empty lines around the source. An unchanged diagram
  keeps its name, so it is neither rendered nor uploaded again. `PROFILE` changes only with the default theme or
  the embedding format, not with the renderer version, so an upgrade does not re-upload existing diagrams.
- **Metadata:** the SVG carries its source in
  `<metadata><mermaid xmlns="urn:polarion-rs:mermaid" version="1">SOURCE</mermaid></metadata>`; `source_of` finds
  it, which is how reading restores the block. Mermaid keeps this element, so configured languages, which have an
  element of their own (below), changed neither its SVG nor its `PROFILE`.
- **Rendering** (`mermaid::render_svg`, feature `mermaid`): the renderer is
  [merman](https://crates.io/crates/merman), which follows mermaid.js in syntax, layout and SVG structure.
  - **Limits:** a source of more than 50,000 bytes or 1,000 lines is refused before anything is parsed. The
    renderer has limits of its own (500 edges in a flowchart, also from `&` lists; 32,000 items in a diagram; 256
    levels in a directive), and a render that takes longer than 20 s is given up. All of these fail with
    `MermaidError::TooLarge`.
  - **Not built in:** formulas (`$$…$$`, merman's `math` feature) are refused with `MermaidError::Invalid`. A
    diagram that asks for the ELK layout gets the default one.
  - **Labels** are SVG text (`SvgPipeline::resvg_safe`), not HTML in a `foreignObject`, which only a browser
    draws.
  - **Size:** mermaid sizes a diagram to its container (`width="100%"`). An attached image has none, so the root
    gets the width and height of its `viewBox` (`fixed_size`).
  - **Nothing runs or loads:** the renderer drops script, event handlers and dangerous links and escapes what it
    writes. The sanitizer ([`diagram/sanitize.rs`](../crates/polarion-markdown/src/diagram/sanitize.rs), with
    mermaid's rules, `Rules::Mermaid`) does not rely on it: `javascript:` and similar links point to `#`; event
    handler attributes, comments and every element the renderer does not write itself (`script`,
    `foreignObject`, HTML, animation, …) are removed. A style that would load a resource (`@import`, a `url(…)`
    that is not a reference into the diagram) fails with `MermaidError::Invalid` (`css_load`). The result must be
    well-formed XML, else `MermaidError::Invalid`.
  - **Thread:** the renderer runs on a thread of its own with a 64 MiB stack, and a panic becomes
    `MermaidError::Panicked` (the panic hook still prints it).
  - **Theme:** a `%%{init: {"theme": …}}%%` directive picks it.
- **No side effects:** a source always gives the same SVG. Text is measured from built-in metrics (the fonts of
  the machine are not read, and there is no cache), and neither the clock nor the time zone is used, so a gantt
  chart gets no "today" line. Rendering is synchronous: milliseconds for a typical diagram, less than a second
  for a flowchart at the edge limit.
- **Profile:** `PROFILE` is `polarion-markdown/mermaid/2` since the renderer changed (from mermaid-rs-renderer,
  which drew gantt charts with numeric or formatted dates wrong). Diagrams written before have other file names:
  the next write of such a description renders and uploads them again and prunes the old attachments.
- **Older descriptions:** an image of a `https://mermaid.ink/img/…` or `…/svg/…` URL carries its source in base64,
  either plain text or the live editor's JSON. Reading turns it into a mermaid block too (`decode_mermaid_ink`),
  but not a compressed `pako:` payload.

### Configured languages

- **Kinds:** `DiagramKind::new(language, format, revision)`, with `with_svg_policy` and `with_title`. The language
  is lowercased and must match `[a-z0-9][a-z0-9_-]{0,31}`: such names stay as they are in `workitemimg:` URLs
  (nothing is percent-encoded), so the attachment ids a description shows can be compared as they are. `mermaid`
  and `math` are reserved (`diagram::RESERVED`). The format is `DiagramFormat::Svg` or `Png`, the revision at most
  64 bytes without control characters, the title (default `<language> diagram`) 1 to 200 characters.
  `DiagramKinds` holds them by language; a fence name matches ignoring ASCII case.
- **Names:** `<language>-<hash>.<svg|png>`. The hash (`DiagramKind::hash`) is the first 8 bytes of SHA-256 over
  `diagram::PROFILE` (`polarion-markdown/diagram/1`), the language, the format (`svg`, `png`), the revision and the
  normalized source (normalized as mermaid's), each followed by a line break but the source, in hex. The program
  and its version are left out, as mermaid's renderer is: an upgrade renders nothing again, and the first image
  of a source is reused until the revision changes. The SVG policy and the title are not part of it either.
- **Recognition** depends on the configured kinds everywhere: in `emit/` (`code_block`, `reached_diagrams`),
  `diagram::diagrams`, `refs::diagram_refs_with(html, &kinds)` and the library's reads, writes and pruning.
  `diagram::language_of_file(name, &kinds)` is `mermaid` for `mermaid-<hash>.svg` and a kind's language for
  `<language>-<16 lowercase hex>.svg` or `.png`, either extension, so a kind whose format changed still recognizes
  its old attachments (and reads their source from either embedding). Without its kind, such an attachment is an
  ordinary image: it is read as an image, written back as one, and never deleted, so a client without the kind
  never loses the picture.
- **SVG embedding:** `diagram::embed_source(svg, language, source)` writes
  `<metadata><source xmlns="urn:polarion-rs:diagram" language="LANG" version="1">SOURCE</source></metadata>` right
  after the root start tag; `diagram::source_of` reads it, and mermaid's element as `mermaid`. It runs after the
  sanitizer, which removes every `metadata` element a program wrote, so a source cannot spoof another one.
- **PNG embedding** ([`diagram/png.rs`](../crates/polarion-markdown/src/diagram/png.rs)): one `iTXt` chunk with the
  keyword `polarion-rs:diagram` (`png::KEYWORD`), uncompressed, without language tag and translated keyword, and the
  text `<language>\n<source>` in UTF-8, right before `IEND` (`png::embed_source`). Text chunks with that keyword the
  program wrote (`tEXt`, `zTXt`, `iTXt`) are removed first (`png::strip_source` removes ours). A chunk walker with
  CRC-32, no dependencies, checks the structure on the way: the signature; every chunk complete, at most 2^31 - 1
  bytes, a type of four ASCII letters, a matching CRC; `IHDR` (13 bytes) first, `IEND` (empty) last and once.
  `png::dimensions` reads the size from `IHDR`; no pixel is decoded.
- **Reading back:** `diagram::source_of_attachment(bytes)` reads a PNG's chunk (by its signature) or an SVG's
  element, with its language (`DiagramSource { language, source }`, the value type of `DiagramSources`);
  `to_markdown_with_diagrams` writes it as a block of that language. `walk.rs` turns the image into
  `Block::Diagram(language, source)`, `build.rs` into the fenced block, and the self-check (`check.rs`) treats it
  as code.
- **Sanitizing** (`diagram::sanitize_svg(svg, SvgPolicy)`, for an SVG of a program; mermaid's rules stay as they
  were):
  - characters XML does not allow become U+FFFD; the root element must be `svg`;
  - kept elements: mermaid's, plus `radialGradient`, `pattern`, `mask`, `desc`, `textPath` and the filter
    primitives `feGaussianBlur`, `feOffset`, `feFlood`, `feComposite`, `feMerge`, `feMergeNode`,
    `feColorMatrix`, `feBlend`; everything else (`script`, `foreignObject`, animation, HTML, `metadata`, …) is
    removed with its content;
  - event handler attributes, comments, processing instructions (the XML declaration) and declarations (the DTD)
    are removed; a CDATA section becomes its text, escaped;
  - every URL attribute (`href`, `xlink:href`, `src`, `xml:base`, `action`, `formaction`) that is not a fragment
    (`#id`) or a PNG, GIF, JPEG or WebP data URL (in `<image>` also `data:image/svg+xml`) points to `#`, http(s)
    included;
  - an attribute whose CSS would load something (`fill="url(https://…)"`, `image-set(…)`, …) is removed;
  - in `<style>`, comments are removed and `@font-face` rules stripped (`SvgPolicy::Strict`, the default) or
    kept when their sources are font data URLs (`SvgPolicy::Styled`: `font/woff`, `font/woff2`, `font/ttf`,
    `font/otf`, `application/font-woff`, `application/font-woff2`, `application/x-font-woff`,
    `application/font-sfnt`, `application/x-font-ttf`, `application/vnd.ms-opentype`; d2 writes
    `data:application/font-woff;base64,…`); anything else that would load a resource (`@import`, a `url(…)` that is
    not a fragment, `image-set(`, `-webkit-image-set(`, `cross-fade(`, `element(`, `src(`, `image(`, `attr(`)
    refuses the SVG (`UnsafeSvg`).

  The result, with the source embedded, must be well-formed (`diagram::check_well_formed`). Mermaid's own
  `fixed_size` is not applied: a program sizes its SVG itself. What this costs: links in a diagram lead nowhere,
  remote images and icons disappear, labels a tool writes as HTML in a `foreignObject` are gone, and under
  `strict` the text falls back to the viewer's fonts. The fixtures in `tests/fixtures/diagrams/` have the shape of
  d2 0.7 (built by hand from its documented output), Graphviz 2.43 and PlantUML output; `d2-0.11.svg` is what
  d2 0.11.0 wrote (fonts as `data:font/woff2` URLs, a link, a tooltip).

### Renderers

The library runs no program and reads no file; it renders a configured language through the
`polarion::DiagramRenderer` the caller gives in `MarkdownWriteOptions::diagrams` (`Renderers { kinds, renderer,
limits }`). The commands' renderer is a process runner, configured by the renderer file (`POLARION_RENDERERS`,
`--renderers`, or the MCP config file's `renderers`; see the [README](../README.md#diagram-renderers) for its keys):
[`polarion-commands/src/renderers.rs`](../crates/polarion-commands/src/renderers.rs).

```mermaid
flowchart TD
    wm["WorkItems::write_markdown<br/>a diagram of a kind without an attachment"] --> rd["render(renderers, kind, diagram, budget)"]
    rd --> adm{"Budget::admit:<br/>max_diagrams, max_write_bytes,<br/>per_write left?"}
    adm -- no --> un(["RenderError → unrendered():<br/>Error::Invalid, or a code block and<br/>a warning with allow_unrendered"])
    adm -- yes --> tr["DiagramRenderer::render(kind, source, deadline)"]
    tr --> pr["ProcessRenderer::render:<br/>max_source_bytes, Slots::acquire until the deadline<br/>(concurrency, process-wide)"]
    pr --> run["Program::run: a tempfile folder (polarion-render-…) as working directory,<br/>Command with env_clear and the renderer's variables,<br/>stdin, stdout, stderr piped; isolate()"]
    run --> pipes["a thread per pipe (read_pipe):<br/>stdout (output = stdout) up to max_output_bytes,<br/>stderr up to 4 KiB; out.svg / out.png (output = file)<br/>checked against max_output_bytes every POLL (10 ms)"]
    pipes --> wait{"exit before the timeout<br/>and the deadline?"}
    wait -- "no, or stdout or the file overflows" --> kill["kill_tree: kill -s KILL -- -PGID (Unix: /bin/kill,<br/>else the kill built into /bin/sh), taskkill /T /F /PID<br/>(Windows), else Child::kill; at most GRACE (500 ms)<br/>for the pipes, then left behind"]
    kill --> err(["Timeout or TooLarge"])
    wait -- "exit code ≠ 0" --> failed(["Failed { code, stderr }:<br/>stderr only with stderr = show,<br/>else to this process's standard error"])
    wait -- "exit code 0" --> img["the image: stdout, or out.svg / out.png"]
    img --> size{"max_output_bytes,<br/>max_write_bytes"}
    size -- over --> un
    size --> fin["finish(kind, source, bytes)"]
    fin -- SVG --> svg["sanitize_svg(policy) → embed_source → check_well_formed"]
    fin -- PNG --> png["png::dimensions ≤ 16384 × 16384 → png::embed_source"]
    svg & png -- "refused" --> unsafe(["Unsafe"])
    svg & png --> up(["an Upload, titled with the kind's title"])
    err & failed & unsafe --> un
```

- **The trait:** `render(&self, kind, source, deadline) -> Result<Vec<u8>, RenderError>`, synchronous, `Send + Sync
  + Debug`; it returns the image as the program wrote it, and the library sanitizes or checks it and embeds the
  source itself (`finish`), so a renderer cannot skip that. `RenderError` (`#[non_exhaustive]`) is `Invalid`,
  `TooLarge`, `Timeout`, `Unavailable` (no renderer, the program cannot start), `Failed { code, stderr }` or
  `Unsafe`; `MermaidError` maps into it. `Renderers` compares its renderer by pointer (`Arc::ptr_eq`), so
  `MarkdownWriteOptions` stays `Eq`.
- **The limits of one write** (`RenderLimits`, checked by `Budget::admit` before each render, the sizes also
  after it): `per_write` (default 60 s; the deadline the renderer gets, waiting for a slot included),
  `max_diagrams` (50 renders), `max_output_bytes` (10 MiB per image), `max_write_bytes` (32 MiB in all, because
  every image is held until the uploads). Past one, the diagram and every one after it follow the `unrendered`
  rule. Diagrams that have an attachment are not rendered and do not count.
- **The process runner** (`ProcessRenderer`): one `Program` per language, resolved once at load
  (`RendererSettings::load`; a program that is not found is a `config` error, so the front end does not start).
  Each render gets a fresh temporary folder (the `tempfile` crate), deleted afterwards (after a kill, a few tries
  within the grace period: Windows keeps the folder of a process until it ended). The source goes to standard
  input or `source.<language>` there, the image comes from standard output or `out.<svg|png>`, each held to the
  renderer's `max_output_bytes` while it runs (standard output as it comes, the file's size every `POLL`, 10 ms;
  other files the program writes are not limited); `{input}` and `{output}` are whole arguments, and the source
  never goes into the command line; there is no shell. The environment is cleared and gets `SYSTEM_VARS` (`PATH`, `HOME`, `TMPDIR`, `LANG`, `LC_ALL`, `LC_CTYPE`; on Windows
  `PATH`, `PATHEXT`, `SYSTEMROOT`, `SYSTEMDRIVE`, `WINDIR`, `COMSPEC`, `TEMP`, `TMP`, `USERPROFILE`,
  `LOCALAPPDATA`), then `inherit_env` (never `POLARION_*`), then `env`: the token, the password and
  `POLARION_MCP_AUTH_TOKEN` are not in the program's environment (but see [Security](#security): it can read
  this process's).
- **Timeouts and the process tree:** the end is the renderer's `timeout` or the write's deadline, whichever comes
  first, and does not wait for the pipes to end. On Unix the program runs in a process group of its own (std's
  `process_group(0)`) and the group is killed with `kill -s KILL -- -PGID`: the program `/bin/kill` (or
  `/usr/bin/kill`), else the `kill` built into `/bin/sh` (`Killer`), which POSIX requires and slim images keep
  (`debian:bookworm-slim`, the official images' base, has no `kill` program: it comes with `procps`). A renderer
  file does not load on a system with none of them (`check_killer`), so the group kill never falls back unnoticed.
  On Windows the tree is killed with `taskkill /T /F /PID` (by parent ids, so only while the renderer runs), and
  the program gets `CREATE_NO_WINDOW` so no console opens under a GUI host; `Child::kill` is the fallback. Both
  without unsafe code and without further dependencies. The environment and the process tree are
  [`polarion-commands/src/process.rs`](../crates/polarion-commands/src/process.rs), which the script workers use
  too ([Scripting](scripting.md)). A process that left the group (or a Windows grandchild of
  a renderer that already ended) may keep a pipe open: the reader threads get at most `GRACE` (500 ms), then they
  are left behind and the render is a `Timeout`.
- **Concurrency:** `Slots` (a `Mutex` and a `Condvar`), `concurrency` renders at the same time in the process, all
  writes and (over HTTP) all clients together; waiting counts against the write's deadline. Within one write the
  renders run one after another.
- **Standard error:** kept up to 4 KiB. With `stderr = "hide"` (default) the error says only that the renderer
  failed and its exit code; what it printed goes to the process's own standard error (`eprintln!`, as
  `<prefix>: the <language> renderer failed (<exit status>); it printed: …`, the prefix `polarion` or what the
  front end sets with `RendererSettings::log_as`, `polarion mcp` in the server), never to standard output, which
  carries the MCP protocol over stdio. `stderr = "show"` puts it in the error, which goes to whoever wrote the
  Markdown.
- **Blocking:** the render runs on the calling thread inside the async write. The CLI has a current-thread runtime
  and one command; the MCP server runs the Markdown writes (`CPU_BOUND`) inside `block_in_place`, so its other
  requests are answered meanwhile (see [Front ends](front-ends.md#calling-a-tool)).

## Setting a description

`set_description_markdown(item, markdown, &MarkdownWriteOptions)`, with a diagram the work item has no attachment
for yet:

```mermaid
sequenceDiagram
    autonumber
    participant C as caller
    participant W as WorkItems::write_markdown
    participant R as polarion-markdown
    participant D as DiagramRenderer
    participant T as TrackerWebService

    C->>W: set_description_markdown(item, markdown, options)
    W->>W: writable("updateWorkItem", item): refused → WriteNotAllowed, nothing sent
    W->>R: diagram::diagrams(markdown, kinds): mermaid's and the kinds' blocks
    W->>T: getWorkItemByIdsWithFields [id, description, attachments]<br/>(getWorkItemByUriWithFields for a URI)
    W->>W: existing(): a listed attachment per diagram, of its name and (a kind's) its title<br/>(the one the old description shows, else the newest)
    loop each diagram without one, all before the first write
        alt mermaid
            W->>R: mermaid::render_svg
        else a kind's
            W->>W: render(): Budget::admit (RenderLimits)
            W->>D: render(kind, source, deadline)
            D-->>W: the image as the program wrote it
            W->>W: finish(kind, source, image)
            W->>R: SVG: diagram::sanitize_svg, embed_source, check_well_formed<br/>PNG: png::dimensions, png::embed_source
        end
        Note over W: a failure → Error::Invalid, nothing written<br/>(allow_unrendered: a code block and a warning)
    end
    W->>T: createAttachment mermaid-HASH.svg "Mermaid diagram",<br/>LANG-HASH.svg|png with the kind's title
    W->>T: getWorkItemByIdsWithFields [attachments]: the new ids
    W->>R: Plan::content: to_html_with_images (append: append_html(old, new))
    alt the HTML differs from the old description
        W->>T: updateWorkItem description, text/html
    end
    opt set, unless keep_orphans
        W->>T: deleteAttachment for each own diagram attachment (own_diagrams: a kind's with its title)<br/>the old description showed (own_diagram_refs) and the new HTML does not reference
    end
    W-->>C: MarkdownUpdate {updated, diagrams (file name, language, attachment), deleted, warnings}
```

A work item given by URI alone is read with `getWorkItemByUriWithFields` instead of `getWorkItemByIdsWithFields`.

- **Guard first:** the write check runs before any request, so a refused write sends nothing (not even the read).
- **Render before writing:** every new diagram is rendered before the first upload. A diagram that cannot be
  rendered fails the call with `Error::Invalid` naming it by its language and first line, unless
  `allow_unrendered` writes it as a code block with a warning. Without the feature `mermaid` new mermaid diagrams
  are code blocks, with a warning; a kind without a renderer (`Renderers::renderer` is `None`) cannot render a
  new diagram (`RenderError::Unavailable`), but shows the ones that have their attachment.
- **A kind's attachments need its title:** a listed attachment is reused for a kind's diagram, and deleted as an
  orphan, only when its title is the kind's (`existing`, `own_diagrams`, `titled`), so an upload that merely has
  such a file name is neither shown as a diagram nor deleted. Mermaid's are recognized by their name alone, as
  before. After the operator changes a kind's title, its older attachments are no longer reused or deleted.
- **Ids:** `createAttachment` returns nothing, and attachment ids are `<counter>-<file name>`, so the attachments
  are read again and the highest counter of each uploaded name is taken. An upload missing from that list fails
  the call.
- **Links:** `work_items: None` links the ids with the work item's own prefix (`MP` for `MP-42`), so `UTF-8` and
  other projects' ids stay text. The prefix comes from the id in the reference, else from the id the server
  returned. When neither is `PREFIX-<digits>`, every id is linked.
- **Unchanged:** a description that already is this HTML is not written (`updated: false`). A `text/plain`
  description is compared after its conversion (`text_to_html`), without the line breaks at its start and the
  white space at its end.
- **Pruning** (set only): only the work item's own diagram attachments (mermaid's, and the configured kinds' with
  their title) the old description showed count: `workitemimg:` images and `/wi-attachment/` URLs of this work
  item, not the attachment of another work item that has the same id (the same diagram uploaded to two work items
  first gets the same id on both). Of those, only the ones still among the attachments read at the start are
  deleted. Whether the new HTML still shows one counts every
  reference in it, URLs of other work items included, so pruning errs toward deleting too little. A failed delete
  is a warning, because the description is written by then.
- **Not atomic:** a diagram uploaded by a call that failed later is not deleted, but the next call that writes the
  same diagram shows it again. An attachment whose delete failed, or that a lost reply to `updateWorkItem` left
  behind, is no longer shown by any description, so later calls do not delete it either: it has to be deleted by
  hand (the warning says so).

`append_description_markdown` does the same without deleting anything: blank Markdown changes nothing and sends
nothing, a `text/plain` description is converted first, and the new HTML follows the old as a new paragraph. The
description is read, extended and written back, so a change someone makes in between is lost.

## Images from files

`MarkdownWriteOptions::images` names images of the Markdown (`LocalImage`: the source as
`polarion_markdown::image_urls` returns it, a file name, the bytes). Each is shown from an attachment of the work
item: `to_html_with_images` writes `src="workitemimg:ID"` for a Markdown image and for an `<img>` in raw HTML
alike. Images not named there are written as they are.

```mermaid
sequenceDiagram
    autonumber
    participant C as command (files.rs)
    participant W as WorkItems::write_markdown
    participant T as TrackerWebService

    C->>C: local_images: image_urls(markdown), read each relative path
    C->>W: set_description_markdown(item, markdown, options with images)
    W->>T: getWorkItemByIdsWithFields [id, description, attachments]
    loop each image (same_content)
        W->>T: getAttachment of the attachments with the same length
        alt one has the same bytes
            W->>W: reuse its id
        else
            W->>W: upload under upload_name
        end
    end
    W->>T: createAttachment (diagrams and new images, one transaction when several)
    W->>T: getWorkItemByIdsWithFields [attachments]
    W->>T: updateWorkItem (to_html_with_images)
```

- **Reuse:** an attachment is reused when its bytes are the image's. Only attachments of the same length are
  fetched; the one whose id is the image's file name is asked first (an exported image), then those with its file
  name. A SOAP fault means "cannot be compared", and the image is uploaded.
- **Upload:** under the image's file name, titled with it. When the file name is the id of a listed attachment (an
  exported image that was changed), the attachment's file name is used, so `3-shot.png` is uploaded as `shot.png`.
- **Refused before any write:** two images that would be attached under one file name with different bytes.
- **Never deleted:** image attachments cannot be told from attachments someone uploaded by hand. Pruning stays
  limited to diagram attachments.
- **Which images:** the commands pass the images whose source is a relative path, read from the folder of the
  Markdown file (`local_images` in [`files.rs`](../crates/polarion-commands/src/files.rs)): `--file` on
  `items set-description-markdown` and `items append-description-markdown`.

## Exporting a description

`WorkItems::description_markdown_export(item, options, image_dir)` reads the description as
`description_markdown` does and also fetches the images it shows: every `<img>` of an attachment of this work item
(`workitemimg:ID`, or a `/wi-attachment/` URL of this work item) that is listed and did not become a diagram
block (mermaid's, or a kind's of `MarkdownReadOptions::diagrams`). `to_markdown_with_images` writes each as `<image_dir>/<file name>`, the file name being the attachment id
with everything but `A-Z a-z 0-9 . _ -` replaced by `_`. An image the server answers with a fault for keeps its
source and is named in the warnings; on a server without `getAttachment` the remaining images are not asked for.

`items export-description ITEM --dir DIR` writes `DIR/ID.md` and `DIR/ID/<file name>`. Written back with `--file`,
the images are found again by their content, so nothing is uploaded. The description is still written when its
HTML differs from what the Markdown converts to (attributes of Polarion's editor such as `data-lastmodified`).

## Reading a description

```mermaid
sequenceDiagram
    autonumber
    participant C as caller
    participant W as WorkItems::description_markdown
    participant T as TrackerWebService
    participant R as polarion-markdown

    C->>W: description_markdown(item, options)
    W->>T: getWorkItemByIdsWithFields [id, description, attachments]<br/>(getWorkItemByUriWithFields for a URI)
    loop diagram_sources: each listed diagram attachment the description shows<br/>(own_diagram_refs with MarkdownReadOptions::diagrams)
        W->>T: getAttachment
        alt the image carries a source of the file name's language
            W->>R: diagram::source_of_attachment (SVG metadata or PNG iTXt)
            W->>W: DiagramSources[id] = DiagramSource {language, source}
        else no source, another language, or a SOAP fault
            W->>W: the diagram stays an image ("No such operation": stop asking)
        end
    end
    W->>R: to_markdown_with_diagrams(html, options, sources)
    W-->>C: Markdown
```

`getAttachment` needs Polarion 3.20.1 or later. On an older server the first fault says the operation is unknown,
and the remaining diagrams are not asked for. Only mermaid's attachments and those named as a kind of
`MarkdownReadOptions::diagrams` are fetched; an attachment of a language the reader has not configured stays an
image (and `description_markdown_export` exports it as one). Errors other than faults fail the read. `MarkdownReadOptions::work_items`
has the same default as writing (the work item's own prefix, else any id), so a description read and written back
keeps its links.

## Security

- Link and image URLs are checked: a link to a `javascript:`, `vbscript:`, `file:` or `data:` URL (other than a
  PNG, GIF, JPEG or WebP image) is written as its text, and such an image as its alt text.
- Files are read and written by the commands only, through the `LocalFiles` of their context: none by default,
  any path on the command line, only the exchange folder over MCP (links leading out of it are refused). An image
  of a Markdown file must be a relative path without `..`, a PNG, JPEG, GIF, WebP or SVG file by name and content,
  and at most 20 MB; otherwise the command fails before it sends anything. Exported files are named by the
  work item id and the attachment ids with unsafe characters replaced, never by a path the server chose.
- Raw HTML in Markdown passes a sanitizer. Event handler (`on…`) and `srcdoc` attributes are removed, and so are
  attributes with a dangerous URL, styles with `expression(`, `javascript:` and the like, and SVG animations that
  set such values. `<script>`, `<style>`, `<iframe>`, `<object>`, `<embed>`, `<base>`, `<link>`, `<meta>` and the
  other filtered tags are written as text (`&lt;script>`), as GitHub's tag filter does. Comments are dropped, and
  clean tags stay byte-identical.
- SVGs are sanitized after rendering (see [Diagrams](#diagrams)), so a diagram source cannot add markup or script
  to the SVG: an attachment URL opened on its own would run script in Polarion's origin. A program's SVG passes
  stricter rules than mermaid's (links and resources only into the diagram), and a PNG is checked for its chunk
  structure and size only (it runs nothing).
- **Diagram renderers** (renderer files, [Renderers](#renderers)) are not a sandbox. The operator names the file
  and the programs (never the Markdown, a command argument or a tool argument, and over MCP neither may be inside
  the exchange folder); the diagram source, though, comes from whoever writes the Markdown, over MCP the agent.
  What the runner does: a fresh temporary folder as working directory, the source on standard input or in a file
  there and never on the command line, no shell, a cleared environment (the program's own environment holds no
  credentials), timeouts, size limits and a concurrency cap, the process tree killed, the output sanitized or
  checked. What it cannot stop:
  - **File reads:** tools read the files a source names, with the rights of the CLI or the server: d2 imports
    (`@file`, `...@file`), PlantUML `!include` and its variants, Graphviz `image=` and `shapefile=`. What they read
    can end up in the uploaded image, readable to everyone who can read the work item.
  - **The credentials of the CLI or the server:** a program runs as the same user, so on Linux it can read
    `/proc/<pid>/environ` of the process that started it, which holds `POLARION_TOKEN` or `POLARION_PASSWORD`
    (and `POLARION_MCP_AUTH_TOKEN`). In the official images the server is PID 1 (`docker/entrypoint.sh` ends with
    `exec`), so a source only needs `/proc/1/environ`, e.g. PlantUML's `!include /proc/1/environ`. A container
    keeps the rest of the host out, not this file; clearing the program's environment does not either.
  - **Requests to other hosts (SSRF):** d2's `--bundle` (on by default) fetches the images and icons a source
    names, PlantUML's `!includeurl` fetches URLs: the machine running the renderer sends requests to any URL,
    intranet and cloud metadata addresses included, and the answer can end up in the image.
  - **Error messages:** tools quote their input and the files they read when they fail. With `stderr = "hide"`
    (the default) the error the writer sees names only the language, the exit code and that the program failed;
    what it printed goes to the standard error of the CLI or the server only. `stderr = "show"` hands it to the
    writer.

  So harden each tool: `--bundle=false` for d2, `PLANTUML_SECURITY_PROFILE=SANDBOX` for PlantUML, `SERVER_NAME`
  for Graphviz (the samples in [`examples/renderers/`](../examples/renderers) do). For a server that renders for
  others (over HTTP, all its clients) that hardening is mandatory, not advice: a tool that can read files a source
  names can read the server's credentials. Run such a server in a container without mounts it does not need whose
  network reaches the Polarion server only, and, for a tool that cannot be kept from reading files, run the tool
  as another user (a wrapper that changes the user, or a renderer that sends the source to a sidecar container).
- **Name squatting:** a write reuses an attachment that has a diagram's file name (and, for a kind, its title)
  without rendering or sanitizing it again; the title check keeps accidental look-alikes out, not a deliberate one.
  Whoever may add attachments to a work item can upload an unsanitized file under such a name and title, which a
  later write of that diagram then shows; such a person can attach and link any file anyway.
- **Known gap:** SVG images that the commands attach from local files (`--file`, `local_images` in
  [`files.rs`](../crates/polarion-commands/src/files.rs)) are uploaded as they are, not sanitized. They come from
  the user's own files, or over MCP from the exchange folder, which the clients fill.

## Lossy and unsupported

- Converting back writes canonical Markdown. Other spellings of a construct come back in one form: setext and
  closed headings as `#`, `__`/`_` as `**`/`*`, `*` and `+` bullets as `-`, `1)` as `1.` with consecutive numbers,
  indented and `~~~` code as backtick fences, `***` as `-----`, reference links and bare URLs inline, soft line
  breaks and trailing double spaces as `\` hard breaks, entities decoded, unneeded escapes and raw `<b>`/`<i>`
  replaced by Markdown, a one-line ```` ```math ```` block as `$$…$$`, short table rows padded.
- The Markdown syntax of these is not restored: footnotes (a superscript `^\[1\]^` and the notes at the end),
  definition lists (a bold term and a quote), loose lists of single paragraphs (they come back tight), `:--`
  alignment markers, `:::` directives (`:::note` comes back as `> [!NOTE]`, others lose their wrapper), formatting
  inside headings and image alternative text, the info after a code fence's language, HTML comments,
  `data-lastmodified` attributes. Custom alert titles (`> [!WARNING] Heads up`) come back as they were.
- Spacing around headings: Polarion's editor and templates often follow a heading span with a single `<br/>`.
  Converting back makes it a Markdown heading, which converting to HTML again separates from the next block by
  a paragraph break (`<br/><br/>`), so such a description gains a blank line after each heading (and before one
  that followed a line of text). In keep mode this is the one visible difference the live read tier accepts.
- Not supported (comrak has no such extension): grid tables, abbreviations, citations, figures, footers, media
  links, `a.`/`i.` lists, generic attributes.
- Front matter is off: a leading `---` block is an ordinary thematic break and text.
