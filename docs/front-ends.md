# Front ends (`polarion-cli`, `polarion-mcp`)

There is one binary, `polarion` (crate `polarion-cli`). Its commands are the command line; its command `mcp` runs
the MCP server, which is the library crate `polarion-mcp`. Its command `script` and the server's tool
`polarion_script` run Python scripts that call the commands, in workers that are this binary again
(`polarion script-worker`, dispatched in `main` before anything else): see [Scripts](scripting.md). Both front ends are thin. They turn their input into an
`AnyCommand`, connect with the settings from the environment and the global options (`polarion_commands::Config`),
run the command, and present the serialized result. Neither contains Polarion logic: the command tree and the tools
come from the catalog (see [Commands](commands.md)).

## CLI

```mermaid
flowchart LR
    argv["argv"] --> clap["Opts::parse()<br/>cli.rs"]
    clap -- "polarion commands AREA" --> list["list: AREAS + CATALOG<br/>--json adds input and output schemas"]
    clap -- "polarion mcp" --> server["polarion_mcp::run(Global::config(), --http, --config)<br/>the MCP server, below"]
    clap -- "polarion AREA COMMAND ..." --> cmd["Top::Run(Cli) → AnyCommand::from"]
    cmd --> rend["RendererSettings::load(--renderers or POLARION_RENDERERS)<br/>the renderer file, its programs found"]
    rend --> connect["Global::config() → Config::connect()<br/>env, overridden by options;<br/>write targets → restrict_writes"]
    rend -. "a renderer file that does not load,<br/>a program that is not found" .-> cfgerr
    connect -. "a write target that<br/>does not resolve" .-> cfgerr(["config error, exit 1,<br/>nothing sent"])
    connect --> run["AnyCommand::run(Context)<br/>with_files, with_markdown, with_renderers"]
    run --> logout["Polarion::logout()<br/>every run ends its session"]
    logout --> value["serde_json::to_value(AnyOutput)"]
    value -- "--json" --> json["render::json<br/>pretty on a terminal, one line when piped"]
    value -- "default" --> text["render::text(value, Entry::view)"]
    value -- "View::Bytes with --out" --> file["write the decoded bytes"]
    value -- "View::Text with --out" --> textfile["write the text as printed"]
```

- **The command tree:** [`cli.rs`](../crates/polarion-cli/src/cli.rs) has three top-level variants. `Top::Commands`
  lists commands, `Top::Mcp` is the server, and `Top::Run` flattens the generated `polarion_commands::Cli` tree into
  the top level, so `polarion items get MP-42` is the `ItemsCli::Get` variant. `main` is not async: it parses first,
  hands `mcp` to the server (which builds its own multi-threaded runtime) and runs every other command on a
  current-thread runtime. No area may be called `mcp` or `commands` (a test in `cli.rs` checks it).
- **Boolean settings** (`POLARION_INSECURE`, `POLARION_ALLOW_GLOBAL_WRITES`) are parsed by `flag` in `cli.rs` for
  every command, the server included: yes and no words, empty is no, anything else is a usage error. Global options (`--url`, `-p`, `--json`, `--out`,
  `--write-projects`, ...) are in `Global` and override the environment.
- **Write targets:** `POLARION_WRITE_TARGETS` restricts writes to the objects it lists (set, even empty, it wins
  over `POLARION_WRITE_PROJECTS` and `POLARION_ALLOW_GLOBAL_WRITES`; never any creates). `Config::from_env` reads
  it (clap does not), splits it with `split_targets` (`\,` is a comma inside a name) and resolves entries without
  a project in `POLARION_PROJECT` from the environment (`Config::write_targets_project`), so `-p` changes the
  default project of the commands but never what may be written. `--write-targets` overrides the variable and is
  resolved in the project of `-p`. `Config::connect` resolves the entries (`Config::resolve_write_targets`,
  `WriteTarget::parse`: `PREFIX-NUMBER`, `PROJECT/ID`, `doc:`, `run:`, URIs; anything else is a `config` error
  before anything is sent) and passes their URIs to `PolarionBuilder::restrict_writes`, never a create budget (see
  [the write guard](library.md#the-write-guard)). An empty `-p` or `POLARION_PROJECT` is no project, and a
  `POLARION_WRITE_TARGETS` that is not Unicode is a `config` error.
- **Renderer file:** `--renderers` (or `POLARION_RENDERERS`, read by `Config::from_env` only, not by clap, which
  would refuse an empty path: an empty variable is no file; `Config::renderers` keeps the path) is loaded by `run` in `main.rs` before it connects, for every command but
  `polarion commands` (`RendererSettings::load`, [`renderers.rs`](../crates/polarion-commands/src/renderers.rs)):
  a file that does not parse, a value out of range or a program that is not found is a `config` error before
  anything is sent, so a broken file stops every command, reads included. The commands get it through
  `Context::with_renderers`: the Markdown reads take its kinds (`MarkdownReadOptions::diagrams`), the writes its
  `Renderers`. The grammars, by contrast, are read by the first Markdown write.
- **Output:** JSON output is the library's serde form, unchanged. Text output in
  [`render.rs`](../crates/polarion-cli/src/render.rs) follows the command's `View`:
  - `Table(columns)`: a table with the given columns
  - `Object`: an indented `key: value` tree
  - `Lines`, `Links`, `Scalar`: one value per line, outgoing and incoming links, a single value on one line
  - `Text`: the string as it is (Markdown), ending with one line break, or the file written with `--out`; empty
    text is printed as nothing, without the "no results" note
  - `Bytes`: a size summary, or the file written with `--out`
  - `Done`: nothing, or whether something changed

  Rich text is shown with its HTML tags stripped. A list of texts that contain commas (warnings) gets one `- `
  line per item instead of one comma-separated line.
- **Text arguments:** `TextArg` options (`--markdown`) take the text, `@FILE`, `@-` or `@@...`, and values that
  start with `-` (a Markdown list) are the value, not an option.
- **Errors:** errors go to stderr, as `{"error": {"code", "message"}}` with `--json`. The exit code comes from
  `CommandError::exit_code`: 1 error, 2 usage error, 3 not found.

## MCP server

### Startup

```mermaid
flowchart LR
    main["polarion mcp<br/>Top::Mcp in polarion-cli"] --> cfg["Global::config()<br/>connection and write settings:<br/>env, overridden by options"]
    cfg --> args["polarion_mcp::run (lib.rs)<br/>--http, --config<br/>or POLARION_MCP_HTTP, POLARION_MCP_CONFIG"]
    args --> wt
    wt["Config::resolve_write_targets()<br/>POLARION_WRITE_TARGETS in POLARION_PROJECT"]
    wt --> sel["Selection::load(…, Config::writes_enabled())<br/>config.rs: which tools"]
    sel --> ex["Exchange::from_env()<br/>files.rs: POLARION_MCP_FILES"]
    ex --> gr["grammars() (lib.rs)<br/>POLARION_SYNTAXES loaded (MarkdownSettings);<br/>refused inside or around POLARION_MCP_FILES"]
    gr --> rn["renderers() (lib.rs)<br/>POLARION_RENDERERS, else the config file's renderers:<br/>RendererSettings::load; the file and its programs<br/>refused inside or around POLARION_MCP_FILES"]
    rn --> new["PolarionMcp::new<br/>tools built once, Polarion client created<br/>(logs in on the first call)"]
    new -- "default" --> stdio["stdio::run<br/>rmcp over stdin and stdout,<br/>multi-threaded runtime"]
    new -- "--http ADDR" --> http["http::run<br/>Streamable HTTP at /mcp"]
    sel -. "bad config" .-> exit(["exit 1 with a message"])
    ex -. "not a directory" .-> exit
    wt -. "an entry that does not resolve" .-> exit
    gr -. "a grammar does not load" .-> exit
    rn -. "the renderer file does not load,<br/>a program is not found" .-> exit
```

`polarion mcp` refuses `--json` and `--out` (exit 2): the server's results go to its client. The grammars of
`POLARION_SYNTAXES` (or `--syntaxes`) are loaded before anything is served, so a broken one stops the server with a
message naming the file instead of failing the first Markdown write; the CLI loads them at its first Markdown
write. A grammar path inside the exchange folder, or one that contains it, is refused: clients write files there.
The renderer file is loaded at startup too (`renderers` in `lib.rs`): `POLARION_RENDERERS` or `--renderers`,
else the config file's `renderers` key, a relative path resolved against the config file's folder
(`Selection::renderers`); a file that does not load, or a program that is not found, stops the server. The file
and every program it runs must not be inside the exchange folder, nor contain it, so a client cannot plant a
renderer or its configuration.
`run` and the help text `HELP` are all that `polarion-mcp` exports. In stdio mode standard output carries the protocol only; every
message of the server goes to standard error, with the prefix `polarion mcp:`, what a renderer printed when it
failed with `stderr = "hide"` included (`renderers` sets it with `RendererSettings::log_as`; the CLI keeps the
default `polarion:`).

`PolarionMcp` is an rmcp `ServerHandler` whose tools are built at run time from the catalog (no `#[tool]` macros),
in [`server.rs`](../crates/polarion-mcp/src/server.rs). Its state (tools, client, settings) sits behind an `Arc`,
so the clones rmcp makes, one per HTTP request, share it.

### Which tools exist

[`config.rs`](../crates/polarion-mcp/src/config.rs) resolves the optional TOML file and `POLARION_MCP_TOOLS` into
a `Selection`:

```mermaid
flowchart TD
    file["config file<br/>tools, disable, output_schemas,<br/>require_guides"] --> load["Selection::load"]
    env["POLARION_MCP_TOOLS<br/>replaces the file's tools"] --> load
    genv["POLARION_MCP_REQUIRE_GUIDES<br/>replaces the file's require_guides"] --> load
    writes["Config::writes_enabled()<br/>write projects, global writes<br/>or write targets"] --> load
    load --> t["tools selectors<br/>default: default"]
    load --> d["disable selectors"]
    load --> o["output_schemas<br/>default: true"]
    load --> g["require_guides<br/>default: write; none when<br/>polarion_guide is disabled"]
    t & d --> select["select() per selector:<br/>default → the CURATED and CURATED_WRITES commands<br/>all → every command<br/>with a dot → command names, e.g. items.*<br/>otherwise → tool names, e.g. get_work_item"]
    select -- "a selector matches nothing" --> fail(["startup error"])
    select --> sel["Selection<br/>tools: selected minus disabled,<br/>CURATED_WRITES only with writes enabled<br/>disabled: command names<br/>generic: the generic tools not disabled"]
    sel --> list["tools/list order:<br/>1. curated reads, in CURATED order<br/>2. curated writes, in CURATED_WRITES order<br/>3. polarion_guide, polarion_commands, polarion_describe, polarion_call<br/>4. the other selected commands, in catalog order<br/>SESSION_BOUND commands left out over HTTP"]
    sel --> refuse["disabled commands: refused by<br/>polarion_call and polarion_describe,<br/>not listed by polarion_commands"]
```

- **Local files:** commands that take a path (`file` of the Markdown writes, `dir` of
  `items.export-description`) use the `LocalFiles` of their `Context`
  ([`files.rs`](../crates/polarion-commands/src/files.rs)): `Refused` unless the front end sets it. The CLI sets
  `Unrestricted`; the MCP server sets `Within(exchange folder)` when `POLARION_MCP_FILES` is set, so paths are
  relative to that folder and cannot leave it.
- **Tool names:** each command gets at most one tool. The 25 everyday reads in `CURATED` and the 19 everyday
  writes in `CURATED_WRITES` keep their names (`get_work_item`, `create_work_item`), also under `all`; every
  other command is `area_command` (`items_add_hyperlink`). A selector matches a command by either name. Both
  tables are grouped by area, so the list reads by area:

  | Area | Curated reads (`CURATED`) | Curated writes (`CURATED_WRITES`) |
  |---|---|---|
  | Work items | `get_work_item`, `query_work_items`, `count_work_items`, `work_item_links`, `work_item_history`, `get_work_item_description_markdown` | `create_work_item`, `update_work_item`, `set_work_item_description_markdown`, `append_work_item_description_markdown`, `add_work_item_comment`, `add_work_item_link`, `remove_work_item_link`, `add_work_item_attachment` |
  | Documents | `list_documents`, `get_document`, `document_work_items`, `search_documents`, `export_document_pdf` | `create_document`, `update_document`, `add_document_comment` |
  | Schema | `custom_fields`, `field_options` | |
  | Test runs | `search_test_runs`, `get_test_run`, `test_case_steps`, `test_run_records`, `test_run_report` | `create_test_run`, `update_test_run`, `add_test_record`, `set_test_steps` |
  | Plans | `search_plans`, `get_plan`, `plan_statistics` | `create_plan`, `update_plan`, `add_plan_items`, `remove_plan_items` |
  | Wiki | `query_wiki_pages`, `get_wiki_page` | |
  | Project, user | `get_project`, `get_user` | |

- **Curated writes:** the tools in `CURATED_WRITES` are listed exactly when the selection contains them
  (`default`, `all`, or by either name) and writes are enabled (`Config::writes_enabled`, passed to
  `Selection::load`). On a read-only server they have no tool at all, not even a generic one; `polarion_call`
  still reaches them, and the library refuses them. With writes enabled but some areas out of reach (global
  writes alone, or write targets of other kinds only), they are all listed and the library refuses those it
  cannot write; the instructions say which. Like every write tool they carry `readOnlyHint: false` and the
  "Modifies data" note of their command. The default list is 29 tools on a read-only server (25 reads, 4
  generic) and 48 with writes enabled (25 reads, 19 writes, 4 generic).
- **Disabled means disabled:** a disabled command is gone from every tool, so `disable` works as a deny list, not
  just a shorter tool list.

### Calling a tool

```mermaid
flowchart TD
    req["tools/call name, arguments"] --> kind{"which tool?"}
    kind -- "unknown name" --> bad(["JSON-RPC error: unknown tool"])
    kind -- "a command tool" --> exec["execute(command, args, structured = output_schemas)"]
    kind -- "polarion_call" --> look["command(name):<br/>unknown or disabled → tool error"]
    look --> exec2["execute(command, args, structured = false)"]
    kind -- "polarion_describe" --> look2["command(name)"] --> desc["description, write flag,<br/>input and output schema"]
    kind -- "polarion_commands" --> lc["areas, or one area's<br/>enabled commands"]
    kind -- "polarion_guide" --> guide["guide(): Read::mark(area),<br/>Guide::text + project_section"]
    kind -- "polarion_script" --> script["script(): scripts guide not read → guideRequired;<br/>SCRIPT_SLOTS; run_script (see Scripts)"]
    script -- "each call of the script" --> host["ScriptHost::call: command(name), among the tools' commands,<br/>then invoke(): admit, files::prepare, run; save_as → files::save"]
    host --> admit
    exec & exec2 --> admit["admit(): SESSION_BOUND over HTTP → refused;<br/>required_guide() not read → guideRequired"]
    admit --> prep["files::prepare<br/>data-file → base64, take out save_as"]
    prep --> run["run(): Entry::parse → AnyCommand::run(Context),<br/>CPU_BOUND commands inside block_in_place"]
    run --> v{"View::Bytes?"}
    v -- yes --> present["files::present:<br/>image block, text block,<br/>saved file, or size and type"]
    v -- no --> textres["text block: compact JSON<br/>+ structuredContent when structured"]
    run -- "error" --> err(["tool error: error (code): message"])
    admit -- "refused, nothing sent" --> err
```

- **Errors:** failures of a command, including refused writes, are tool results with `isError`, so the agent can
  read and react to them. Only an unknown tool name is a protocol error.
- **Busy commands:** rmcp handles each request in a task of its own. The Markdown writes (`CPU_BOUND`) render
  mermaid diagrams on the calling thread, for up to seconds, and wait for the programs of the renderer file
  synchronously, up to its `per_write` budget; on the multi-threaded runtimes of both transports they run inside
  `tokio::task::block_in_place`, so the runtime moves its other tasks (other requests, pings, cancellations) to
  another thread meanwhile. A render holds one of the renderer file's `concurrency` slots (`Slots` in
  `renderers.rs`), process-wide. `run()` matches them by command name, so this holds for their
  curated tools and `polarion_call` alike.
- **Instructions:** the `initialize` instructions describe the generic tools that are listed, name the curated
  write tools that are listed, by area (`write_tool_instructions`), and name the Markdown commands only as far as
  they are offered: not disabled, reachable by a tool of their own or `polarion_call`, and the writes only when
  work items may be written (`markdown_instructions`, which with the writes also lists the fence names of the custom
  grammars, `Syntaxes::custom_languages`, and the languages of the renderer file with their format, "Code blocks of
  d2 (SVG) become image attachments as well, rendered by programs of this server"; a read-only server names them
  among the diagrams that come back as code blocks). Both decide what may be written with `writable(kinds)`:
  each curated write changes one kind of object and may name others (`Kind::needed`: work item, document, test
  run or plan by its area, but `set_test_steps` writes a test case, a work item; `add_test_record` also names
  its test case and `add_plan_items`/`remove_plan_items` their work items), and kinds may be written with write
  projects, or when a write target of each kind exists (`Kind::of_target`; a URI by its object marker, so a plan
  target is its URI, `…${Plan}ID`). Global writes alone reach none of them. With write targets, creates are
  refused too (`tool_writable`: the library creates nothing in restricted mode). The refused tools are named: a
  whole area as "the document write tools" when all its listed tools are refused and one of them changes the
  area's own kind, otherwise single tools by name (`set_test_steps` alone with a test run as the only target;
  with targets of every kind, just the creates). A write target of the right kind is necessary, not enough:
  every object a write names must be a target too, which the sentence on the targets says.
- **Write targets:** `PolarionMcp::new` resolves `POLARION_WRITE_TARGETS` once, in `POLARION_PROJECT`, and builds
  the one client with them, so a command's `project` argument cannot move them; an entry that does not resolve
  stops the server at startup (`run` in `lib.rs`). The instructions and the startup line of the HTTP
  transport (`access`) name the targets (`write_scope`), what is refused even for them (creates, deletes of whole
  objects, workflow actions, status and resolution changes, the body of a document with work items), that every
  object a write names must be a target, and that the server's own reactions (suspect links, notifications) are not
  prevented. Without a work item among the targets, the Markdown sentence offers only the read; the sentence
  on the curated write tools names those whose kind no target has (`writable`).
- **Files:** bytes never reach the agent as base64. [`files.rs`](../crates/polarion-mcp/src/files.rs) sniffs the
  type from the first bytes: images up to 4 MB become image blocks, UTF-8 text up to 100 KB a text block,
  anything else a size-and-type summary (so a PDF from `export_document_pdf` comes back as its size and type).
  With an exchange folder (`POLARION_MCP_FILES`), `save_as` writes the file there, and every byte argument `x` gets an `x-file` alternative that reads one. Only plain file names are
  accepted: no paths, no `..`, no symbolic links.

### Guides

[`guides.rs`](../crates/polarion-mcp/src/guides.rs) embeds one Markdown guide per area from
[`crates/polarion-mcp/guides/`](../crates/polarion-mcp/guides) (`include_str!`): `overview` (the tools, references,
results, write scope and restricted mode, errors), `queries` (the Lucene syntax, sorting, limits, fields),
`work-items`, `documents`, `tests`, `plans` and `wiki`. They state what this repository knows about Polarion (the
code, these docs, the live-suite findings in the README), nothing more.

```mermaid
flowchart TD
    call["polarion_guide(area, project?)"] --> parse{"Guide::parse(area)"}
    parse -- "unknown area or argument" --> bad(["tool error (invalid)"])
    parse --> mark["Read::mark(guide)<br/>an AtomicU8 bit per guide, per process"]
    mark --> text["Guide::text()<br/>the embedded Markdown"]
    mark --> sect["project_section(polarion, project, guide)<br/>project: the argument, else POLARION_PROJECT"]
    sect -- "no project" --> noproj["a note: pass project"]
    sect --> types["schema().field_options(project, type)"]
    types -- "fails" --> note["one note line, no error"]
    types --> rest["field_options(status); for queries and work-items<br/>enum_options(workitem-link-role); for work-items<br/>custom_field_keys per type (at most 12 types)"]
    rest -- "a read fails" --> line["that line: could not be read (...)"]
    text & noproj & note & rest --> out(["text: guide + ## Project section<br/>+ functions(guide): for scripts, Scripts::functions"])
    res["resources/list, resources/read<br/>polarion://guide/AREA, text/markdown"] --> static(["guide_text(guide) only"])
```

- **Project section:** hidden options are left out, lists stop after 40 entries and custom field keys after 30
  per type. The reads are the library's schema reads, through the server's one client, so they go to the same
  server as everything else and are never writes. A failing read gives a note line instead of an error.
- **Resources:** the server announces the resources capability; `resources/list` names the seven guides (eight where `polarion_script` is offered: `scripts`)
  (`polarion://guide/<area>`, `text/markdown`, with their size) and `resources/read` returns the static text,
  without the project section. The `scripts` guide ends with the functions scripts can call on this server
  (`Scripts::functions`, built once by `polarion_script::function_list` from the tools selection): in the tool's
  text after the project section, in the resource (`guide_text`) after the static text. Reading a resource does not count as reading the guide for the gate.
- **The gate:** `require_guides` (config file) or `POLARION_MCP_REQUIRE_GUIDES` (wins over the file) is
  `RequireGuides::Write` (default), `All` or `None`. `admit()` (in `execute`, so for curated tools, generic tools and
  `polarion_call` alike, by the command called) refuses a command whose guide was not read yet:

  | `require_guides` | refused until the area's guide was read |
  |---|---|
  | `write` | commands with the catalog's write flag, when anything may be written (`write_scope` is not read-only); on a read-only server the library refuses the writes anyway |
  | `all` | every command |
  | `none` | nothing |

  `Guide::of_area` maps the command areas: `items` → `work-items`, `documents`, `tests`, `plans` and `wiki` by name,
  every other area → `overview`; `queries` is never required. The refusal is a tool error
  `error (guideRequired): ...` naming the area, sent before anything reaches Polarion. The gate comes on top of the
  library's write guard, which checks every write that passes it. `polarion_commands` and `polarion_describe` are
  never gated.
- **State:** the guides read are kept in `Shared::read`, once per server process. Over stdio that is one client.
  Over HTTP the server is stateless and all clients share one Polarion session, so all clients share the guides
  read too: once one client read an area's guide, every client passes the gate for it (the instructions say "on
  this server (by any of its clients)").
- **Without the tool:** disabling `polarion_guide` turns the default gate off; asking for `write` or `all` with the
  tool disabled stops the server at startup. A `require_guides` value other than `write`, `all` or `none` stops
  it too.
- **Instructions:** `guide_instructions` asks the agent to read `polarion_guide(area)` before using an area's tools
  and says what is refused until then; with the gate off (or nothing to write) it is a hint.

### Output schemas

Command tools declare an `outputSchema` from `Entry::output_schema()`, unless the command returns nothing
(`View::Done`) or bytes (`View::Bytes`), or `output_schemas = false`:

```mermaid
flowchart LR
    os["Entry::output_schema()"] --> obj{"root type: object?"}
    obj -- yes --> asis["outputSchema as is<br/>structuredContent = the result"]
    obj -- "no: list, number, flag, optional" --> wrap["outputSchema = object with one property result<br/>$defs moved to the wrapper's root<br/>structuredContent = {result: value}"]
```

MCP 2025-06-18 and 2025-11-25 require an object at the root of `outputSchema` and of `structuredContent`, and
clients built for them reject anything else. So non-object results are wrapped for every protocol version.
`polarion_call` returns text only, since its result type depends on the command; `polarion_describe` shows the raw
output schema instead.

### HTTP

```mermaid
flowchart LR
    client["MCP client"] -- "POST /mcp + Authorization: Bearer token<br/>or POST /mcp/&lt;token&gt;" --> auth{"authorize middleware<br/>(around the Router)<br/>token_in_path, constant_time_eq"}
    auth -- "missing or wrong" --> r401(["401, WWW-Authenticate: Bearer"])
    auth -- "ok; /mcp/&lt;token&gt; rewritten to /mcp" --> router["axum Router"]
    router --> svc["rmcp StreamableHttpService<br/>Host and Origin validation,<br/>32 MiB body limit,<br/>stateless, JSON replies"]
    svc --> h["PolarionMcp clone<br/>shared tools and client"]
    h --> pol[("one Polarion session<br/>for all clients")]
```

- **Access:** [`http.rs`](../crates/polarion-mcp/src/http.rs) puts a token check (`POLARION_MCP_AUTH_TOKEN`, at
  least 16 characters, compared in constant time) in front of rmcp's service. The token comes as `Authorization:
  Bearer` on `/mcp`, or as the path segment of `/mcp/<token>` (percent-decoded; for clients that cannot set
  headers), which `authorize` rewrites to `/mcp`, query kept, before the router sees it: the middleware wraps the
  router (`Layer::layer`), it is not a route layer. `POLARION_MCP_ALLOW_UNAUTHENTICATED` (refused together with a
  token) lets every request to `/mcp` through (`Settings::auth_token` is `None`).
  rmcp checks `Host` against `POLARION_MCP_ALLOWED_HOSTS` (default: localhost names) and refuses browser `Origin`s
  that are not in `POLARION_MCP_ALLOWED_ORIGINS`, which protects against DNS rebinding.
- **Stateless:** no `Mcp-Session-Id` and no server-initiated streams; every POST gets a JSON reply. That keeps the
  server free of per-client state; the guides read for the gate are kept per process, for all clients
  together (see [Guides](#guides)).
- **One identity:** all clients act as the server's Polarion account and share its session. Transactions would
  mix clients' changes, and a session check could log the shared session in again, so `SESSION_BOUND` commands
  (`session.begin-transaction`, `commit`, `rollback`, `check`) are left out of the tool list and refused by
  `admit()` over HTTP. Commands of several writes (a create with categories or links, an update of several fields,
  the uploads of a Markdown description, its update and deletes) are not affected: the library runs them as one
  transaction in a Polarion session of their own (`Polarion::atomic`, see
  [Library](library.md#writes-of-several-requests)).
- **Diagram renderers** run over HTTP too, for every client: one process, so the renderer file's `concurrency`
  bounds the renders of all clients together, and each write stays within `per_write`, `max_diagrams` and
  `max_write_bytes`. Their sources come from the clients (see [Security](markdown.md#security)).
- **Shutdown:** Ctrl-C or SIGTERM cancels rmcp's token, axum shuts down gracefully, and `PolarionMcp::shutdown`
  ends the Polarion session. Over stdio, the session ends when stdin closes.
