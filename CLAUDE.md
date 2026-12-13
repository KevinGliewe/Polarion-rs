# Polarion-rs

Rust workspace: `crates/polarion-soap` (generated SOAP client),
`crates/polarion` (hand-written library on top of `polarion-soap`), `crates/polarion-markdown` (pure Markdown ↔
Polarion rich text conversion, mermaid diagrams as SVG, custom highlighting grammars, other diagram languages' images),
`crates/polarion-commands` (every library method
as a typed command DTO; macros in `crates/polarion-commands-derive`), `crates/polarion-script` (Python scripts in
Monty, run in a worker process, calling the catalog), `crates/polarion-cli` (the one binary,
`polarion`) and `crates/polarion-mcp` (the MCP server, a library that `polarion mcp` runs), both built from the
command catalog, `xtask` (code generators).
The repository is English only: code, comments, docs and commit messages.

- Never edit `crates/polarion-soap/src/generated/*` or `crates/polarion-soap/tests/spec_examples.rs` by hand. Change
  the generator (`xtask/src/soap/`) and run `cargo xtask codegen`.
- Hand-written SOAP runtime: `client.rs` (envelope, session incl. renewal after expiry, faults, read-only allowlist,
  write filter; after a renewal a write is repeated only after a SOAP fault and through the filter again), `xml.rs` (XML helpers), `error.rs`.
  WSDL quirks are handled in `xtask/src/soap/emit.rs`: params documented as accepting null become `Option`
  (`nullable_params`), plus `NILLABLE_PARAMS`/`OPTIONAL_PARAMS` overrides; `READ_PREFIXES`/`OTHER_READS` decide what
  read-only clients allow; subtype elements (e.g. `EnumCustomFieldType.enumId`) are decoded into the base struct.
- JSON Schemas of results (feature `schemars` in `polarion-soap` and `polarion`) must match what `Serialize`
  writes: the SOAP generator emits them next to the `Serialize` impls; library types derive them; a type with a
  hand-written `Serialize` (`ItemRef`, `DocumentRef`, `Download`) needs a hand-written schema
  (`polarion-commands/tests/output_schemas.rs` validates real values against them).
- `polarion`: one handle per area (`items.rs`, `documents.rs`, `schema.rs`, `tests_mgmt.rs`, `plans.rs`, `wiki.rs`,
  `baselines.rs`, `revisions.rs`, `activities.rs`, `folders.rs`, `projects.rs`, `security.rs`, `builds.rs`), domain types in
  `model.rs` (serde, camelCase, empty fields skipped), write inputs and JSON coercion in `write.rs`, SOAP ↔ domain
  mappings in `convert.rs`, URI parsing/building in `uri.rs`, restricted mode's SOAP write filter in `restricted.rs`.
  `Polarion::new` is read-only; keep it that way.
  **Every method that modifies data must call a write guard before sending anything:** a target guard
  (`check_write_target` for the URI that is sent, `check_write_targets` when it names further objects,
  `check_write_owned` for comments and work records via `uri::owner_of`, `check_create` for creates), or
  `check_unbounded_write` followed by the project check (`check_write`, `check_write_uri`, `check_global_write`,
  `check_write_scope`); field writes also `check_field_keys`. Restricted mode (`restrict_writes`/`allow_creates`)
  is fail-closed: the project checks (and `check_any_write`) always refuse there, `check_unbounded_write` refuses,
  and `build()` installs the SOAP write filter (`restricted::Filter`, `ClientBuilder::write_filter`), which also
  covers `Polarion::soap()` (tests in `tests/items_write.rs`, `tests/areas.rs`, `tests/write_targets.rs`).
  A new SOAP write operation must be classified in `tests/write_targets.rs`: allowed (in `OPERATIONS` in
  `restricted.rs` and in `ALLOWED`, same class) or `NEVER` with a reason; `every_write_operation_is_classified` fails
  otherwise.
  Markdown descriptions (`markdown.rs`, feature `markdown`): the guard comes first; every new diagram is rendered, then
  uploaded, before `updateWorkItem`; pruning deletes only this work item's diagram attachments the old description showed
  (for a configured language, only those with its kind's title). Languages other than mermaid are rendered through the
  `DiagramRenderer` trait (`Renderers`, `RenderLimits` per write, a deadline per render); the library runs no programs.
  A library operation of more than one SOAP write sends them through `Polarion::atomic` (`atomic.rs`): one transaction
  in a Polarion session of its own (`own_session`, a `transaction_only` SOAP client sharing the write policy and filter),
  run in a spawned task; guards, conversions and reads come first, on the client. Fields a create request cannot carry
  (`NewWorkItem` follow-ups, `NewDocument`/`NewTestRun`/`NewPlan` fields) are written that way; in restricted mode the
  session may write to what it created (`grant_created`), nothing else.
  `tests/coverage.rs` fails when a SOAP operation is neither called by the library nor listed in its `EXCLUDED` with a
  reason; new operations from a newer WSDL must be exposed or excluded there. Writes are verified against wiremock only; keep the
  "Not yet verified" list in README.md current.
- `polarion-commands`: one module per area (mirroring the library handles); every command is a DTO struct with
  `#[cmd(write?, view = ...)]` and a hand-written `impl Run` (`type Output` is the typed result; it must implement
  `JsonSchema` describing its serialized form, which becomes the MCP output schema). The name comes
  from the type name (kebab-case), the summary and help from doc comments; `#[positional]` and `#[flatten]` mark
  fields, a field named `project` is the default-project override. Every DTO must be listed in `registry!` in
  `lib.rs`, which generates `AnyCommand`/`AnyOutput`, the catalog (`Entry`) and the clap tree (feature `cli`).
  Typed argument types (`ItemArg`, `DocumentArg`, `RichText`, `TextArg`, `FieldSelection`, `Data`, `QueryArgs`, ...) are in
  `arg.rs`; fixed value sets become enums. Only runtime-typed values (custom fields, test parameters) stay JSON
  (`JsonObject`/`JsonValue`, typed in `values.rs`). JSON parsing (unknown keys refused, lenient scalars) is
  `parse_as` in `command.rs`. The macros live in `crates/polarion-commands-derive`. `tests/coverage.rs` fails when a
  public library method has no command: **a new library method needs a command**. Write commands set `write` and
  rely on the library's guard. The operator's Markdown settings live on the `Context`: `syntaxes.rs` (custom grammars
  from `POLARION_SYNTAXES`/`--syntaxes`, loaded at the first Markdown write) and `renderers.rs` (the renderer file from
  `POLARION_RENDERERS`/`--renderers`/the MCP config's `renderers`: `ProcessRenderer` runs a configured program without a
  shell, in a temp dir with a cleared environment, killing its process tree on timeout; shared fake renderer for tests
  in `tests/support/`). Only the operator names these files and programs, never Markdown or tool arguments; the MCP
  server refuses them inside the exchange folder. Child processes (renderers, script workers) use `process.rs`
  (`child_env`, `isolate`, `kill_group`).
- `polarion-script` (`docs/scripting.md`): Monty `=1.7.0` (salsa pinned `=0.28.5` for `monty-type-checking`; the
  workspace's MSRV, 1.98, is Monty's). Monty runs only in the worker, `polarion script-worker`: the binary itself,
  dispatched in `main` before clap or any setting, with `polarion_script::Allocator` as the binary's global allocator
  (the memory limit). The worker has no credentials and no client; it reaches Polarion only through `Call` frames
  (`protocol.rs`) that the parent (`run_script` in `host.rs`) checks again (the worker is not trusted: catalog,
  `EXCLUDED_AREAS`, the run's commands, the call and write budgets) before the front end's `Host` runs them.
  `api.rs`/`stubs.rs` derive the modules and `.pyi` stubs from the catalog (positional parameters from the clap
  tree); `mapping.rs` converts JSON iteratively with a depth cap. The CLI reaches every command but `session`'s,
  local files only in `--files DIR`; the MCP tool `polarion_script` is opt-in (`[scripts]`, `POLARION_MCP_SCRIPTS`),
  stdio only, needs the `scripts` guide (which ends with `function_list`: the functions of this server) and reaches only `Selection::tools`, each call through `invoke` (`admit`,
  `files::prepare`, `run`). Tests: `polarion-cli/tests/script.rs` (the built binary as the worker), `mcp.rs`.
- `polarion-cli` and `polarion-mcp` contain no Polarion logic: the clap tree (`cli.rs`) and the MCP tools
  (`server.rs`) are generated from the catalog. `polarion mcp` and `polarion script` (`script.rs`) are the
  hand-written `Top::Mcp` and `Top::Script` in `cli.rs`; the
  non-async `main` hands it to `polarion_mcp::run` (`lib.rs`; `run` and `HELP` are the crate's whole public API; `run` gets the script worker's path),
  which builds its own runtime, so it must stay outside the CLI's. The server writes nothing but the protocol to
  standard output. CLI text output in `render.rs` (table columns come from the
  command's `View`); JSON output is the library's serde form, don't reshape it. The MCP server is an
  `rmcp` `ServerHandler` (`server.rs`) whose tools are built at runtime from the catalog (no `#[tool]` macros),
  served over stdio (`stdio.rs`) or rmcp's Streamable HTTP service behind a token check (`http.rs`: bearer header or
  `/mcp/<token>`, rewritten to `/mcp` before routing; `POLARION_MCP_ALLOW_UNAUTHENTICATED` turns it off;
  stateless, JSON replies, rmcp's Host/Origin checks); which tools are offered is `config.rs` (`--config`/`POLARION_MCP_CONFIG`
  TOML file plus `POLARION_MCP_TOOLS`: `tools` and `disable` selectors, `output_schemas`; its `CURATED` table holds
  the curated read tools and `CURATED_WRITES` the curated write tools (both grouped by area), which are listed only when
  `Config::writes_enabled()` (read-only, they get no tool at all; the instructions name those
  the write scope cannot reach, `tool_writable` in `server.rs`); a command with a curated tool never gets an
  `area_command` one; a disabled command is refused by every tool, `polarion_call` included). Per-area guides for
  agents are Markdown in `crates/polarion-mcp/guides/` (embedded by `guides.rs`; only facts this repository backs):
  `polarion_guide` returns one plus a section read from the project, and they are MCP resources
  (`polarion://guide/<area>`). The gate `require_guides` (config file, `POLARION_MCP_REQUIRE_GUIDES`; `write` by
  default, `all`, `none`) refuses an area's writes (or all its commands) with `guideRequired` until its guide was read
  in this process (`admit()` in `server.rs`, before anything is sent, on top of the library's write guard). Byte results
  are shown as image/text blocks or saved to the opt-in exchange folder (`files.rs`, `POLARION_MCP_FILES`:
  `save_as`, `<param>-file`, plain file names only). Over HTTP all clients share one Polarion
  session, so commands that need a session of their own (transactions, `SESSION_BOUND`) are refused there. End-to-end tests (`polarion-cli/tests/cli.rs`,
  and for the server `polarion-cli/tests/mcp.rs`, `mcp_http.rs`) spawn the binary against wiremock.
- `polarion-markdown`: both directions stay inverse. A change in `emit/` (Markdown → HTML) needs the matching rule in
  `reverse/` (HTML → Markdown) and updated fixtures and golden files (`UPDATE_GOLDEN=1`); `docs/markdown.md` is the spec.
  Hand-built comrak trees must pass `validate()`: never an empty `Code` (the writer panics), missing escapes go in as
  `Raw` (a hand-built `Escaped` writes nothing). A change to the default theme or the SVG embedding needs a new
  `mermaid::PROFILE` (it is part of every diagram's hash and attachment name); for configured languages that is
  `diagram::PROFILE` (`diagram/`: `DiagramKind` naming and hashing, source embedding in SVG `<metadata>` and the PNG
  `iTXt` chunk, `sanitize_svg` with `SvgPolicy`). Custom `.sublime-syntax` grammars are `syntaxes.rs` (`Syntaxes`,
  feature `custom-syntaxes`; refused at load: include cycles, unresolved includes/embeds, the names `math`/`mermaid`);
  highlighting has a per-document time and size budget in `highlight.rs`.
- Architecture docs are in `docs/` (Markdown with Mermaid diagrams; README.md covers usage). The diagrams name real
  functions, types and files: when you change a mechanism a page shows, update the page in the same change.
- Releases: a semver tag runs `.github/workflows/release.yml` (`docs/releasing.md`): the GitHub release as a draft (an existing
  one is only added to), `polarion` for every target as a bare file `polarion-rs-<target>` (no version in the name:
  `releases/latest/download/` must keep working), `finalize` publishing the complete draft, then `cargo publish`
  per crate. A new
  published crate must be added to the publish loop there (dependencies first); its version is the workspace's.
  `.github/workflows/docker.yml` pushes the images `polarion-cli` and `polarion-mcp` (`Dockerfile` targets `cli`,
  `mcp`; scenario profiles in `docker/profiles/<image>/`, selected by `POLARION_PROFILE`, applied by
  `docker/entrypoint.sh`) to Docker Hub; `docker/check-images.sh` checks built images.
  `release.yml` calls `ci.yml` (`workflow_call`) and publishes only when it passed. Actions in `release.yml`,
  `docker.yml` and `scheduled.yml` are pinned to commits (`.github/dependabot.yml` moves the pins);
  `scheduled.yml` checks advisories and licenses monthly (`deny.toml`: a new dependency license must be added to
  its allow-list).
- Before pushing: `cargo xtask codegen --check && cargo fmt --all --check && cargo clippy --workspace --all-targets && cargo test --workspace && cargo test -p polarion-markdown --no-default-features && cargo test -p polarion-markdown && cargo check -p polarion` (CI also runs the last three: the conversion without mermaid and highlighting, the conversion alone with its default features, the library without markdown).
- Live tests: a real server, production included, is written to only by the live suite
  (`crates/polarion/tests/live.rs`, the CLI's and the MCP server's `tests/live.rs`, the bootstrap
  `crates/polarion/examples/live_fixtures.rs`, sharing `crates/polarion/tests/live_support.rs`), only to its fixtures,
  through a client in restricted mode (`restrict_writes` with the fixtures' URIs), after its gate (`docs/testing.md`);
  never point anything else that writes at such a server. The tiers are `#[ignore]` and the bootstrap is an example,
  so `cargo test` never contacts a server.
