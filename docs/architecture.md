# Architecture

## Crate layers

```mermaid
flowchart TB
    subgraph front["Front ends: no Polarion logic"]
        cli["polarion-cli<br/>the polarion binary"]
        mcp["polarion-mcp<br/>MCP server, stdio or HTTP<br/>(library, run by polarion mcp)"]
    end
    commands["polarion-commands<br/>one typed command per library method;<br/>the renderer file's process runner"]
    script["polarion-script<br/>Python scripts (Monty) in a worker process;<br/>the catalog as Python modules"]
    derive["polarion-commands-derive<br/>cmd, cmd_args, registry! macros"]
    lib["polarion<br/>area handles, domain types, write guard"]
    md["polarion-markdown<br/>Markdown and Polarion HTML, mermaid to SVG,<br/>diagram naming, sanitizing, embedding; no I/O"]
    soap["polarion-soap<br/>SOAP client, generated from the WSDLs"]
    xtask["xtask<br/>code generators"]
    server[("Polarion server<br/>/ws/services")]

    cli --> commands
    cli -- "polarion mcp" --> mcp
    mcp --> commands
    cli -- "polarion script" --> script
    mcp -- "polarion_script" --> script
    script --> commands
    derive -. "expands into" .-> commands
    commands --> lib
    lib --> soap
    lib -- "feature markdown" --> md
    soap --> server
    xtask -. "generates" .-> soap
    tools[["diagram programs<br/>d2, dot, ... (renderer file)"]]
    commands -. "runs, ProcessRenderer" .-> tools
```

Every arrow is a Cargo dependency (the front ends also use `polarion` types directly). Dependencies only point
down. There is one binary, `polarion`: its command `mcp` hands over to `polarion_mcp::run`, and it is also the
worker of Python scripts (`polarion script-worker`, see [Scripts](scripting.md)). `polarion-markdown` is pure conversion; `polarion` uses it
behind its `markdown` feature (which `polarion-commands` turns on, with `mermaid`, `highlight` and `custom-syntaxes`)
for descriptions as Markdown. Neither runs a program: the diagrams of languages other than mermaid are rendered by
the `DiagramRenderer` the caller passes in, which in `polarion-commands` runs the programs of the operator's
renderer file as processes (the arrow to them is no Cargo dependency).

| Crate | Hand-written | Generated |
|---|---|---|
| [`polarion-soap`](../crates/polarion-soap) | `client.rs` (envelope, session, faults, read-only mode, write filter), `xml.rs`, `error.rs` | `src/generated/` (types, services), `tests/spec_examples.rs` |
| [`polarion`](../crates/polarion) | everything | nothing |
| [`polarion-markdown`](../crates/polarion-markdown) | everything | nothing |
| [`polarion-commands`](../crates/polarion-commands) | the DTOs and their `impl Run` | serde, schemas, clap and the catalog, by the macros |
| [`polarion-script`](../crates/polarion-script) | everything | the Python modules and their stubs, at run time, from the catalog |
| [`polarion-cli`](../crates/polarion-cli), [`polarion-mcp`](../crates/polarion-mcp) | the front-end plumbing | the commands and tools, at compile or run time, from the catalog |

## Why SOAP is the backbone

Polarion protects its REST API with its own role permissions. By default only `admin` and `project_admin` have them,
so ordinary users get `403 Forbidden` on every REST endpoint, even for projects they can open in the UI. The SOAP web
services follow the normal project permissions instead. The 2410 REST API also lacks things SOAP has: document
listing, SQL queries, baselines, wiki pages.

So the library, and everything above it, is built on `polarion-soap`. Every one of the 302 SOAP operations is
reachable through a library method, and every library method through a command (see [Testing](testing.md#the-coverage-chain)).

## Where things live

| Concern | Where |
|---|---|
| SOAP envelope, session, renewal after expiry, faults | [`polarion-soap/src/client.rs`](../crates/polarion-soap/src/client.rs) |
| XML encoding and decoding of every SOAP type | generated [`types.rs`](../crates/polarion-soap/src/generated/types.rs), helpers in [`xml.rs`](../crates/polarion-soap/src/xml.rs) |
| Which SOAP operations count as reads | `READ_PREFIXES`/`OTHER_READS` in [`xtask/src/soap/emit.rs`](../xtask/src/soap/emit.rs) |
| Domain types (`WorkItem`, `Document`, ...) | [`polarion/src/model.rs`](../crates/polarion/src/model.rs) |
| SOAP types to domain types | [`polarion/src/convert.rs`](../crates/polarion/src/convert.rs) |
| Write inputs, typing of custom field JSON | [`polarion/src/write.rs`](../crates/polarion/src/write.rs) |
| Work item and document references, URIs | [`polarion/src/uri.rs`](../crates/polarion/src/uri.rs) |
| The write guard (`check_write`, the target guards of restricted mode) | [`polarion/src/client.rs`](../crates/polarion/src/client.rs) |
| The SOAP write filter of restricted mode | [`polarion/src/restricted.rs`](../crates/polarion/src/restricted.rs) |
| Descriptions as Markdown: diagram attachments, read and write sequences | [`polarion/src/markdown.rs`](../crates/polarion/src/markdown.rs), see [Markdown](markdown.md) |
| Markdown ↔ Polarion HTML, mermaid hashing and rendering | [`polarion-markdown/src/`](../crates/polarion-markdown/src) (`emit/`, `reverse/`, `mermaid/`) |
| Diagrams of configured languages: kinds, names and hashes, source embedding (SVG, PNG `iTXt`), the SVG sanitizer | [`polarion-markdown/src/diagram/`](../crates/polarion-markdown/src/diagram) (`mod.rs`, `embed.rs`, `png.rs`, `sanitize.rs`, `xml.rs`) |
| The renderer trait, the render loop and its limits, checking a renderer's image | `DiagramRenderer`, `RenderLimits`, `finish` in [`polarion/src/markdown.rs`](../crates/polarion/src/markdown.rs) |
| The renderer file and its process runner (`RendererSettings`, `ProcessRenderer`) | [`polarion-commands/src/renderers.rs`](../crates/polarion-commands/src/renderers.rs) |
| Child processes: cleared environment, process groups, killing them (renderers, script workers) | [`polarion-commands/src/process.rs`](../crates/polarion-commands/src/process.rs) |
| Python scripts: the worker, its protocol, the modules and stubs, the limits | [`polarion-script/src/`](../crates/polarion-script/src), see [Scripts](scripting.md) |
| Commands, one module per area | [`polarion-commands/src/`](../crates/polarion-commands/src) (`items.rs`, `documents.rs`, ...) |
| Argument types, result types | [`arg.rs`](../crates/polarion-commands/src/arg.rs), [`output.rs`](../crates/polarion-commands/src/output.rs) |
| JSON arguments to a typed command | `parse_as` in [`command.rs`](../crates/polarion-commands/src/command.rs) |
| Connection settings from the environment | [`polarion-commands/src/config.rs`](../crates/polarion-commands/src/config.rs) |
| Command line, text output | [`polarion-cli/src/cli.rs`](../crates/polarion-cli/src/cli.rs), [`render.rs`](../crates/polarion-cli/src/render.rs) |
| MCP tools and dispatch | [`polarion-mcp/src/server.rs`](../crates/polarion-mcp/src/server.rs) |
| Which MCP tools are offered | [`polarion-mcp/src/config.rs`](../crates/polarion-mcp/src/config.rs) |
| Files over MCP (images, exchange folder) | [`polarion-mcp/src/files.rs`](../crates/polarion-mcp/src/files.rs) |
| MCP over HTTP (bearer token, Host/Origin checks) | [`polarion-mcp/src/http.rs`](../crates/polarion-mcp/src/http.rs) |
| `polarion script`, `polarion_script` | [`polarion-cli/src/script.rs`](../crates/polarion-cli/src/script.rs), `PolarionMcp::script` in [`server.rs`](../crates/polarion-mcp/src/server.rs) |

## One call from end to end

An agent asks the MCP server (stdio) for work item `MP-42`, with `POLARION_PROJECT=MP` as the default project:

```mermaid
sequenceDiagram
    autonumber
    participant A as MCP client
    participant S as polarion mcp<br/>PolarionMcp
    participant C as polarion-commands<br/>items::Get
    participant L as polarion<br/>WorkItems
    participant P as polarion-soap<br/>Client
    participant T as Polarion<br/>TrackerWebService

    A->>S: tools/call get_work_item {"item": "MP-42"}
    S->>S: files::prepare (exchange-folder arguments)
    S->>C: Entry::parse → parse_as checks and types the JSON
    C-->>S: AnyCommand::ItemsGet(Get)
    S->>C: AnyCommand::run(Context): the command's future, boxed (command::boxed)
    C->>C: ItemArg::resolve → ItemRef MP/MP-42
    C->>L: items().get(ItemRef)
    L->>P: tracker().get_work_item_by_id("MP", "MP-42")
    opt first call of the process
        P->>T: SessionWebService logInWithToken
    end
    P->>T: getWorkItemById, sessionID header
    T-->>P: SOAP response
    P-->>L: soap::types::WorkItem
    L-->>C: model::WorkItem (convert.rs)
    C-->>S: AnyOutput::ItemsGet(WorkItem)
    S-->>A: text block (JSON) + structuredContent
```

The CLI takes the same path from `AnyCommand::run` down. Its `AnyCommand` comes from clap instead of JSON, and its
result is printed instead of returned (see [Front ends](front-ends.md)).

## Design rules

- **Front ends hold no Polarion logic.** The CLI's command tree and the MCP tools are generated from the command
  catalog. A new library method gets a command, and with it a CLI subcommand and an MCP command (see
  [Commands](commands.md)).
- **Types inside, serialization at the boundary.** Commands, arguments and results are Rust types. JSON (or YAML,
  or command-line arguments) only appears where data leaves or enters the process, and that code is generated.
  Only values whose type is known at run time stay JSON: custom fields, test parameters.
- **Read-only unless told otherwise.** `Polarion::new` writes nothing. Writes are allowed per project, or globally,
  or in restricted mode only to listed objects, and are checked twice: by the library's write guard, and by the SOAP
  client, which is read-only when nothing may be written and checks every write request with the write filter in
  restricted mode (see [Library](library.md#the-write-guard)).
- **The whole API, provably.** Coverage tests fail when a SOAP operation has no library method, or a library method
  has no command (see [Testing](testing.md)).
