//! The MCP server behind `polarion mcp`: access to Siemens Polarion ALM for AI agents, over
//! stdio (default) or Streamable HTTP (`--http ADDR`).
//!
//! This crate has no binary of its own: the `polarion` command (crate `polarion-cli`) parses
//! the command line and calls [`run`]. Nothing else here is public.
//!
//! Configuration comes from the environment, as for the other `polarion` commands (which also
//! take it as options, and so does `polarion mcp`):
//! `POLARION_URL`, `POLARION_TOKEN` (or `POLARION_USER` and `POLARION_PASSWORD`),
//! `POLARION_PROJECT`, `POLARION_INSECURE`, and for writes `POLARION_WRITE_PROJECTS` /
//! `POLARION_ALLOW_GLOBAL_WRITES` (read-only without them) or `POLARION_WRITE_TARGETS` (only
//! the objects it names; set, even empty, it overrides the other two), `POLARION_SYNTAXES`
//! (grammars for highlighting code in Markdown, loaded at startup) and `POLARION_RENDERERS` (the
//! renderer file: diagram languages besides mermaid and their programs, loaded at startup).
//! Which tools are offered, and which commands need their area's guide first, comes from the
//! optional config file (`--config FILE` or `POLARION_MCP_CONFIG`, which may also name the
//! renderer file), `POLARION_MCP_TOOLS` and `POLARION_MCP_REQUIRE_GUIDES`; whether Python
//! scripts are offered (`polarion_script`, stdio only) from its `[scripts]` table and
//! `POLARION_MCP_SCRIPTS`.

mod config;
mod files;
mod guides;
mod http;
mod server;
mod stdio;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use polarion_commands::{Config, MarkdownSettings, RendererSettings};

use crate::config::Selection;
use crate::server::{PolarionMcp, Transport};

/// The help of `polarion mcp` below its options: the config file and the environment.
pub const HELP: &str = "\
The config file (TOML, optional) chooses the tools and may name the renderer file; every key is
optional:
  tools = [\"default\", \"documents.*\"]   commands with a tool of their own (default: \"default\",
                                       the everyday reads, and the everyday writes (work items,
                                       documents, test runs, plans) when writes are enabled;
                                       \"all\": every command; without writes, those writes get
                                       no tool at all)
  disable = [\"*.delete\", \"wiki.*\"]     commands switched off everywhere (polarion_call too),
                                       or generic tools (polarion_call, ...) to leave out
  output_schemas = false               no outputSchema / structuredContent (smaller tool list)
  require_guides = \"write\"             commands refused until polarion_guide was called for their
                                       area (once per server process): \"write\" (default) the
                                       writes, when writes are enabled; \"all\" every command;
                                       \"none\" none. Areas: items -> work-items, documents, tests,
                                       plans, wiki; the others -> overview
  renderers = \"renderers.toml\"         the renderer file (below), relative to this file's folder;
                                       POLARION_RENDERERS and --renderers win
  [scripts]                            polarion_script: Python scripts (Monty, in a worker
  enabled = true                       process) that call the commands with a tool here; stdio
                                       only, after polarion_guide scripts (unless require_guides
                                       is \"none\"); at most 2 at once. Limits (defaults):
  timeout = 300                          seconds in all
  interpreter_time = 10                  seconds of interpreter time
  max_calls = 1000, max_writes = 50      calls (imports and sleeps count too), write calls
  max_memory = 256                       MiB
  max_print = 1048576, max_result = 1048576, max_source = 100000   bytes
  type_check = false                     run without the type check
Selectors are command names (items.get), tool names (get_work_item) or `default`/`all`;
`*` is a wildcard. The guides are also resources: polarion://guide/<area>.

Environment (the connection also as options, see `polarion --help`):
  POLARION_URL, POLARION_TOKEN (or POLARION_USER + POLARION_PASSWORD), POLARION_PROJECT,
  POLARION_INSECURE, POLARION_WRITE_PROJECTS, POLARION_ALLOW_GLOBAL_WRITES
  POLARION_WRITE_TARGETS=TARGETS  only these objects may be written (set, even empty, it
                                  overrides the two above): ID, PROJECT/ID, doc:SPACE/NAME,
                                  doc:PROJECT/SPACE/NAME, run:ID, run:PROJECT/ID or a URI,
                                  comma-separated (\\, for a comma in a name). Refused even for
                                  them: creates, deletes of whole objects, workflow actions,
                                  status and resolution changes, the body of a document that
                                  holds work items. Allowed: their attachments, work records
                                  and test records, deleting those included. Every object a
                                  write names (link targets, test cases, defects, plan items)
                                  must be a target too. Not prevented: what the server does in
                                  response (suspect links on work items that link to a target,
                                  notifications)
  POLARION_MCP_CONFIG=FILE        same as --config FILE
  POLARION_MCP_TOOLS=SELECTORS    the config file's `tools`, comma-separated (e.g. all); wins
                                  over the file
  POLARION_MCP_REQUIRE_GUIDES=X   the config file's `require_guides` (write, all, none); wins
                                  over the file
  POLARION_MCP_SCRIPTS=1          offer polarion_script (the config file's [scripts] enabled;
                                  wins over the file; its limits still apply)
  POLARION_MCP_FILES=DIR          exchange folder: attachments and PDFs saved there (save_as),
                                  uploads read from there (data-file)
  POLARION_SYNTAXES=PATHS         .sublime-syntax grammars for highlighting fenced code in the
                                  Markdown writes (also --syntaxes): folders (their
                                  *.sublime-syntax files) and files, a path list (; on Windows,
                                  : elsewhere); loaded at startup, a broken one stops the
                                  server; neither inside the exchange folder nor containing it
  POLARION_RENDERERS=FILE         the renderer file (TOML, also --renderers): diagram languages
                                  besides mermaid and the programs that render them, e.g.
                                  [renderers.d2] command = \"d2\", args = [\"--bundle=false\",
                                  \"-\", \"{output}\"], output = \"file\", svg = \"styled\". Loaded
                                  at startup: an unknown key or a program that is not found stops
                                  the server; neither the file nor its programs inside the
                                  exchange folder nor containing it. The programs run for every
                                  client (HTTP too) with this process's rights on the sources the
                                  clients write: harden them (README, Diagram renderers)

  POLARION_MCP_HTTP=ADDR          same as --http ADDR
  POLARION_MCP_AUTH_TOKEN         HTTP: required token for clients (16+ characters), sent as
                                  Authorization: Bearer <token>, or in the URL: /mcp/<token>
  POLARION_MCP_ALLOW_UNAUTHENTICATED=1
                                  HTTP: no token (instead of POLARION_MCP_AUTH_TOKEN); every
                                  client that reaches the port acts as the Polarion account
  POLARION_MCP_ALLOWED_ORIGINS    HTTP: browser origins allowed to connect, with scheme and port
                                  (comma-separated, e.g. http://localhost:3000; default: none)
  POLARION_MCP_ALLOWED_HOSTS      HTTP: Host names the server answers to (comma-separated;
                                  default: localhost, 127.0.0.1, ::1); behind a proxy, its name";

/// Run the server until its client disconnects (stdio) or the process is told to stop (HTTP).
///
/// `config` is the connection as the command line resolved it. `http` is `--http ADDR` and
/// `config_file` is `--config FILE`; without them `POLARION_MCP_HTTP` and `POLARION_MCP_CONFIG`
/// apply. Everything else comes from the environment (see [`HELP`]). Must not be called inside
/// a tokio runtime: it builds its own. Diagnostics go to standard error; in stdio mode standard
/// output carries the protocol only.
///
/// `script_worker` is the program `polarion_script` starts for each script (`polarion
/// script-worker`, the binary that calls this); without it the tool is not offered.
///
/// The exit code is 0 after a clean end and 1 when the configuration is refused or serving
/// fails.
pub fn run(
    config: Config,
    http: Option<String>,
    config_file: Option<PathBuf>,
    script_worker: Option<PathBuf>,
) -> ExitCode {
    let http_addr = http.or_else(|| {
        std::env::var("POLARION_MCP_HTTP")
            .ok()
            .filter(|v| !v.trim().is_empty())
    });
    let config_file = config_file.or_else(|| {
        std::env::var_os("POLARION_MCP_CONFIG")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });
    // A write allowlist that does not parse is not served at all.
    if let Err(e) = config.resolve_write_targets() {
        eprintln!("polarion mcp: {e}");
        return ExitCode::FAILURE;
    }
    let tools = std::env::var("POLARION_MCP_TOOLS")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let guides = std::env::var("POLARION_MCP_REQUIRE_GUIDES")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let scripts = std::env::var("POLARION_MCP_SCRIPTS")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let selection = match Selection::load_with_scripts(
        config_file.as_deref(),
        tools.as_deref(),
        guides.as_deref(),
        scripts.as_deref(),
        config.writes_enabled(),
    ) {
        Ok(selection) => selection,
        Err(message) => {
            eprintln!("polarion mcp: {message}");
            return ExitCode::FAILURE;
        }
    };
    let exchange = match files::Exchange::from_env() {
        Ok(exchange) => exchange,
        Err(message) => {
            eprintln!("polarion mcp: {message}");
            return ExitCode::FAILURE;
        }
    };
    let markdown = match grammars(&config, exchange.as_ref()) {
        Ok(markdown) => markdown,
        Err(message) => {
            eprintln!("polarion mcp: {message}");
            return ExitCode::FAILURE;
        }
    };
    let renderers = match renderers(&config, selection.renderers.as_deref(), exchange.as_ref()) {
        Ok(renderers) => renderers,
        Err(message) => {
            eprintln!("polarion mcp: {message}");
            return ExitCode::FAILURE;
        }
    };
    let Some(addr) = http_addr else {
        return match stdio::run(PolarionMcp::new(
            config,
            selection,
            Transport::Stdio,
            exchange,
            markdown,
            renderers,
            script_worker,
        )) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("polarion mcp: {message}");
                ExitCode::FAILURE
            }
        };
    };
    let settings = match http::Settings::from_env() {
        Ok(settings) => settings,
        Err(message) => {
            eprintln!("polarion mcp: {message}");
            return ExitCode::FAILURE;
        }
    };
    if selection.scripts {
        eprintln!(
            "polarion mcp: polarion_script is not offered over HTTP (all clients share one \
             Polarion session)"
        );
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    // Renderers run over HTTP too, bounded by the renderer file's limits: one process, so its
    // `concurrency` holds for all clients together.
    let server = PolarionMcp::new(
        config,
        selection,
        Transport::Http,
        exchange,
        markdown,
        renderers,
        None,
    );
    match runtime.block_on(http::run(&addr, server, settings)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("polarion mcp: cannot serve on {addr}: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The grammars of `POLARION_SYNTAXES`, loaded now: a broken one stops the server before it
/// serves anything, not at the first Markdown write. A path inside the exchange folder, or one
/// that contains it, is refused: clients write files there, and must not plant grammars.
fn grammars(
    config: &Config,
    exchange: Option<&files::Exchange>,
) -> Result<MarkdownSettings, String> {
    if let Some(exchange) = exchange {
        for path in &config.syntaxes {
            // A path that does not resolve is reported by the load below.
            if let Ok(path) = path.canonicalize()
                && (path.starts_with(exchange.dir()) || exchange.dir().starts_with(&path))
            {
                return Err(format!(
                    "POLARION_SYNTAXES: {} is inside the exchange folder POLARION_MCP_FILES ({}) \
                     or contains it; keep the grammars where clients cannot write",
                    path.display(),
                    exchange.dir().display()
                ));
            }
        }
    }
    let markdown = MarkdownSettings::new(config.syntaxes.clone());
    markdown.syntaxes().map_err(|e| e.message)?;
    Ok(markdown)
}

/// The renderer file of `POLARION_RENDERERS` (or `--renderers`), else the config file's
/// `renderers`, loaded now: a broken one stops the server before it serves anything. The file
/// and the programs it runs must not be inside the exchange folder (and the file must not contain
/// it): clients write files there, and must not plant a renderer or its configuration.
fn renderers(
    config: &Config,
    from_config_file: Option<&Path>,
    exchange: Option<&files::Exchange>,
) -> Result<RendererSettings, String> {
    let Some(file) = config.renderers.as_deref().or(from_config_file) else {
        return Ok(RendererSettings::none());
    };
    let inside = |path: &Path| {
        exchange.is_some_and(|exchange| {
            // A path that does not resolve is reported by the load.
            path.canonicalize().is_ok_and(|path| {
                path.starts_with(exchange.dir()) || exchange.dir().starts_with(&path)
            })
        })
    };
    let refused = |what: &str, path: &Path| {
        format!(
            "renderer file {}: {what} {} is inside the exchange folder POLARION_MCP_FILES ({}) or \
             contains it; keep renderers where clients cannot write",
            file.display(),
            path.display(),
            exchange
                .map(|e| e.dir().display().to_string())
                .unwrap_or_default()
        )
    };
    if inside(file) {
        return Err(refused("the file", file));
    }
    let settings = RendererSettings::load(file).map_err(|e| e.message)?;
    if let Some(program) = settings.programs().iter().find(|p| inside(p)) {
        return Err(refused("the program", program));
    }
    // What a failed renderer printed is logged as every other message of the server is.
    settings.log_as("polarion mcp");
    Ok(settings)
}
