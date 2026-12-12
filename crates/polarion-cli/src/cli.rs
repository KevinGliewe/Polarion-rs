//! The command line: global options plus `polarion <area> <command> [args]`, the command tree
//! generated from the command DTOs (`polarion_commands::Cli`), and the hand-written commands
//! `commands`, `mcp` and `script`.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{ArgAction, Args, Parser, Subcommand};
use polarion_commands::{Config, split_list, split_paths, split_targets};

const AFTER_HELP: &str = "\
Configuration comes from the environment (or the global options):
  POLARION_URL, POLARION_PROJECT, POLARION_INSECURE
  POLARION_TOKEN, or POLARION_USER and POLARION_PASSWORD (environment only)
  POLARION_WRITE_PROJECTS        projects that may be written (default: read-only)
  POLARION_ALLOW_GLOBAL_WRITES   writes not tied to a project (users, global folders)
  POLARION_WRITE_TARGETS         only these objects may be written (set, even empty, it
                                 overrides the two above): ID, PROJECT/ID, doc:SPACE/NAME,
                                 doc:PROJECT/SPACE/NAME, run:ID, run:PROJECT/ID or a URI,
                                 comma-separated (\\, for a comma in a name); entries without
                                 a project are in POLARION_PROJECT (-p does not move them)
  POLARION_SYNTAXES              .sublime-syntax grammars for highlighting fenced code in the
                                 Markdown writes: folders (their *.sublime-syntax files) and
                                 files, a path list (; on Windows, : elsewhere); read by the
                                 first Markdown write, which fails if one does not load
  POLARION_RENDERERS             the renderer file (TOML): diagram languages besides mermaid
                                 and the programs that render them; loaded at the start of
                                 every command, which fails if it does not load or a program
                                 is not found
Write targets: refused even for them are creates, deletes of whole objects, workflow actions,
status and resolution changes, and the body of a document that holds work items. Allowed are
their attachments, work records and test records, deleting those included. Every object a write
names (link targets, test cases, defects, plan items) must be a target too. What the server does
in response (suspect links on work items that link to a target, notifications) is not prevented.

Work items are ID (in the default project), PROJECT/ID or a URI; documents SPACE/NAME,
PROJECT/SPACE/NAME or a URI. Text arguments such as --markdown also take @FILE (a file's
content) or @- (standard input); @@ stands for a literal @. `polarion commands` lists every
command; `polarion mcp` serves them to AI agents (`polarion mcp --help`).
Exit codes: 0 success, 1 error, 2 usage error, 3 not found.";

/// Command-line access to Siemens Polarion ALM (read-only unless writes are enabled)
#[derive(Debug, Parser)]
#[command(
    name = "polarion",
    version,
    after_help = AFTER_HELP,
    subcommand_required = true,
    arg_required_else_help = true
)]
pub struct Opts {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Top,
}

/// Options shared by every command.
#[derive(Debug, Args)]
#[command(next_help_heading = "Global options")]
pub struct Global {
    /// Polarion base URL, e.g. https://polarion.example.com/polarion
    #[arg(long, value_name = "URL", env = "POLARION_URL", global = true)]
    pub url: Option<String>,
    /// Project (default for ids without a project)
    #[arg(
        short = 'p',
        long,
        value_name = "PROJECT",
        env = "POLARION_PROJECT",
        global = true
    )]
    pub project: Option<String>,
    /// Accept invalid TLS certificates (test servers only)
    #[arg(long, env = "POLARION_INSECURE", action = ArgAction::SetTrue,
        value_parser = flag, global = true)]
    pub insecure: bool,
    /// Comma-separated projects that may be written (default: read-only)
    #[arg(
        long,
        value_name = "PROJECTS",
        env = "POLARION_WRITE_PROJECTS",
        global = true
    )]
    pub write_projects: Option<String>,
    /// Allow writes not tied to a project (users, global folders, ...)
    #[arg(long, env = "POLARION_ALLOW_GLOBAL_WRITES", action = ArgAction::SetTrue,
        value_parser = flag, global = true)]
    pub allow_global_writes: bool,
    /// Comma-separated objects that may be written, and nothing else (even empty: no writes;
    /// overrides --write-projects and POLARION_WRITE_TARGETS): ID, PROJECT/ID, doc:SPACE/NAME,
    /// doc:PROJECT/SPACE/NAME, run:ID, run:PROJECT/ID or a URI; entries without a project are
    /// in the project of -p
    // Not read from POLARION_WRITE_TARGETS by clap: the environment's targets are resolved in
    // POLARION_PROJECT as it is in the environment (`Config::from_env`), never in a -p.
    #[arg(long, value_name = "TARGETS", global = true)]
    pub write_targets: Option<String>,
    /// .sublime-syntax grammars for highlighting fenced code in Markdown: folders (their
    /// *.sublime-syntax files) and files, as a path list (`;` on Windows, `:` elsewhere)
    #[arg(long, value_name = "PATHS", env = "POLARION_SYNTAXES", global = true)]
    pub syntaxes: Option<OsString>,
    /// The renderer file (TOML): diagram languages besides mermaid and the programs that render
    /// them; loaded at the start, a broken one stops the command [env: POLARION_RENDERERS]
    // Not read from POLARION_RENDERERS by clap, which would refuse an empty path: an empty
    // variable is "not set" (`Config::from_env`), as `-e POLARION_RENDERERS=` passes it on.
    #[arg(long, value_name = "FILE", global = true)]
    pub renderers: Option<PathBuf>,
    /// Print JSON (pretty on a terminal, compact otherwise)
    #[arg(long, global = true)]
    pub json: bool,
    /// Write binary results (attachments, PDF) and text results (Markdown) to FILE
    #[arg(long, value_name = "FILE", global = true)]
    pub out: Option<String>,
}

// Parsed once per run: the size of the command variant does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum Top {
    /// List the commands (of one area)
    Commands {
        /// Area, e.g. items
        area: Option<String>,
    },
    /// Run the MCP server for AI agents (stdio, or Streamable HTTP with --http)
    ///
    /// Speaks MCP on standard input and output by default; with --http ADDR it serves Streamable
    /// HTTP at http://ADDR/mcp instead. The connection and the write settings are the global
    /// options and their environment variables; --json and --out do not apply.
    // `version`: `polarion mcp --version` works as `polarion --version` does.
    #[command(version, after_long_help = polarion_mcp::HELP)]
    Mcp(McpArgs),
    /// Run a Python script that calls the commands
    ///
    /// The script runs in Monty (a Python subset) in a worker process with no files, no
    /// environment and no network: it reaches Polarion only through the commands, with
    /// `call("items.get", {"item": "X"})`, `try_call(...)` or the modules
    /// (`from polarion import items; items.get("X")`; `--stubs` prints their types). It is
    /// type-checked against them before it runs. Writes need the write settings, as for every
    /// command. print() goes to standard output as it comes; the value of the last expression is
    /// printed as JSON at the end (to FILE with --out).
    #[command(after_long_help = SCRIPT_HELP)]
    Script(ScriptArgs),
    #[command(flatten)]
    Run(polarion_commands::Cli),
}

/// The options of `polarion mcp`.
#[derive(Debug, Args)]
pub struct McpArgs {
    /// Serve Streamable HTTP at http://ADDR/mcp instead of stdio, e.g. 127.0.0.1:8787
    /// [env: POLARION_MCP_HTTP]
    // The environment is read by `polarion_mcp::run`, not by clap: a blank value means "not
    // set" there, and clap would refuse an empty path.
    #[arg(long, value_name = "ADDR")]
    pub http: Option<String>,
    /// The tools to offer, as a TOML file (see below) [env: POLARION_MCP_CONFIG]
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
}

/// The options of `polarion script`.
#[derive(Debug, Args)]
pub struct ScriptArgs {
    /// The script, or - for standard input
    #[arg(value_name = "FILE", required_unless_present = "stubs")]
    pub file: Option<PathBuf>,
    /// A global the script can read, as NAME=JSON (repeatable), e.g. --input ids='["A-1"]'
    #[arg(long = "input", value_name = "NAME=JSON")]
    pub inputs: Vec<String>,
    /// The only folder file arguments (save-as, *-file) may use; without it they are refused
    #[arg(long, value_name = "DIR")]
    pub files: Option<PathBuf>,
    /// Stop the script after SECS seconds; 0: never [default: 600]
    #[arg(long, value_name = "SECS")]
    pub timeout: Option<u64>,
    /// The most calls the script may make [default: 10000]
    #[arg(long, value_name = "N")]
    pub max_calls: Option<u32>,
    /// The most write calls the script may make [default: 50]
    #[arg(long, value_name = "N")]
    pub max_writes: Option<u32>,
    /// Run without the type check
    #[arg(long)]
    pub no_type_check: bool,
    /// Print the type stubs (.pyi) of the polarion modules and exit
    #[arg(long, conflicts_with_all = ["file", "inputs"])]
    pub stubs: bool,
}

const SCRIPT_HELP: &str = "\
Limits: 60 s of interpreter time, 256 MiB of memory, 10 s of sleep; --timeout, --max-calls and
--max-writes set the others. A script is not a transaction: when it fails, the writes it made
stay. Exit code: 0; 1 for a script error, a type error or a limit; for an exception from a
command the script did not catch, the command's code (3: not found).";

/// A boolean option's value from the environment: empty is "not set", as it is for
/// `Config::from_env`. Anything that is not a clear yes or no is a usage error, not a silent
/// "off" (or "on") for a setting that decides about writes or certificate checks.
fn flag(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "false" | "no" | "off" | "n" | "f" => Ok(false),
        "1" | "true" | "yes" | "on" | "y" | "t" => Ok(true),
        _ => Err("expected 1, true, yes or on (or 0, false, no, off)".to_owned()),
    }
}

impl Global {
    /// The connection settings: the environment, overridden by the options (clap already
    /// merged the environment into them, except for the write targets and the renderer file).
    pub fn config(&self) -> Config {
        let mut config = Config::from_env();
        config.url = self.url.clone().or(config.url);
        // An empty -p (or POLARION_PROJECT, which clap passes on as it is) is no project.
        let project = self.project.clone().filter(|p| !p.trim().is_empty());
        config.project = project.or(config.project);
        config.insecure = self.insecure;
        if let Some(projects) = &self.write_projects {
            config.write_projects = split_list(projects);
        }
        config.global_writes = self.allow_global_writes;
        // Set, even empty, restricts writes, resolved in the project of the command line.
        // Without the option the environment decides (also when it is set but empty), resolved
        // in POLARION_PROJECT from the environment (`Config::from_env`): -p cannot move them.
        if let Some(targets) = &self.write_targets {
            config.write_targets = Some(split_targets(targets));
            config.write_targets_project = config.project.clone();
        }
        if let Some(syntaxes) = &self.syntaxes {
            config.syntaxes = split_paths(syntaxes);
        }
        if let Some(renderers) = &self.renderers {
            config.renderers = Some(renderers.clone());
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use polarion_commands::AnyCommand;
    use serde_json::{Value, json};

    use super::*;

    fn args(argv: &[&str]) -> Value {
        let opts = Opts::try_parse_from([&["polarion"], argv].concat()).unwrap();
        let Top::Run(cli) = opts.command else {
            panic!("expected a command")
        };
        serde_json::to_value(AnyCommand::from(cli)).unwrap()["args"].clone()
    }

    #[test]
    fn tree_is_consistent() {
        Opts::command().debug_assert();
    }

    #[test]
    fn the_server_is_a_command_with_the_global_options() {
        let opts = Opts::try_parse_from([
            "polarion",
            "mcp",
            "--http=127.0.0.1:0",
            "--config",
            "tools.toml",
            "-p",
            "P",
        ])
        .unwrap();
        assert_eq!(opts.global.project.as_deref(), Some("P"));
        let Top::Mcp(args) = opts.command else {
            panic!("expected mcp")
        };
        assert_eq!(args.http.as_deref(), Some("127.0.0.1:0"));
        assert_eq!(args.config, Some(PathBuf::from("tools.toml")));
        // No area of the catalog takes the name of a hand-written command.
        for entry in polarion_commands::catalog() {
            assert!(
                !["mcp", "commands", "script", polarion_script::WORKER_ARG].contains(&entry.area),
                "{}",
                entry.area
            );
        }
    }

    #[test]
    fn grammars_are_a_path_list() {
        let list = std::env::join_paths(["a", "b/c.sublime-syntax"]).unwrap();
        let opts = Opts::try_parse_from([
            OsString::from("polarion"),
            OsString::from("--syntaxes"),
            list,
            OsString::from("commands"),
        ])
        .unwrap();
        assert_eq!(
            opts.global.config().syntaxes,
            [PathBuf::from("a"), PathBuf::from("b/c.sublime-syntax")]
        );
    }

    #[test]
    fn the_renderer_file_is_a_global_option() {
        let opts = Opts::try_parse_from([
            "polarion",
            "items",
            "get",
            "P-1",
            "--renderers",
            "renderers.toml",
        ])
        .unwrap();
        assert_eq!(
            opts.global.config().renderers,
            Some(PathBuf::from("renderers.toml"))
        );
    }

    #[test]
    fn boolean_settings_are_yes_no_or_empty() {
        for (value, expected) in [
            ("", false),
            ("  ", false),
            ("0", false),
            ("off", false),
            ("1", true),
            (" TRUE ", true),
            ("yes", true),
            ("on", true),
        ] {
            assert_eq!(flag(value), Ok(expected), "{value:?}");
        }
        assert!(flag("maybe").is_err());
    }

    #[test]
    fn the_help_of_writes_says_so() {
        let opts = Opts::command();
        let mut writes = 0;
        for entry in polarion_commands::catalog().iter().filter(|e| e.write) {
            let command = opts
                .find_subcommand(entry.area)
                .and_then(|area| area.find_subcommand(entry.name))
                .unwrap_or_else(|| panic!("{} is not on the command line", entry.full_name()));
            // `-h`, and `--help` where the doc comment has more to say.
            let helps = [command.get_about(), command.get_long_about()];
            for help in helps.into_iter().flatten() {
                assert!(
                    help.to_string().ends_with(
                        "(Modifies data: needs POLARION_WRITE_PROJECTS for the project, or \
                         POLARION_WRITE_TARGETS naming the object.)"
                    ),
                    "{}: {help}",
                    entry.full_name()
                );
            }
            writes += 1;
        }
        assert!(writes > 50, "{writes}");
    }

    #[test]
    fn arguments_parse_into_the_dtos() {
        assert_eq!(
            args(&[
                "items",
                "query",
                "type:task",
                "--limit",
                "5",
                "--custom",
                "a,b",
                "--all"
            ]),
            json!({"query": "type:task", "limit": 5, "all": true, "custom": ["a", "b"]})
        );
        let a = args(&[
            "items",
            "update",
            "P-1",
            "--custom-fields",
            r#"{"asil": "D"}"#,
        ]);
        assert_eq!(a["custom-fields"], json!({"asil": "D"}));
        assert_eq!(a["item"], "P-1");
        let a = args(&["documents", "work-items", "Specs/SRS", "--deep=false"]);
        assert_eq!(a["deep"], Value::Bool(false));
        let a = args(&[
            "documents",
            "export-pdf",
            "Specs/SRS",
            "--orientation",
            "landscape",
        ]);
        assert_eq!(a["orientation"], "landscape");
    }

    #[test]
    fn the_help_of_text_arguments_names_the_file_forms() {
        let opts = Opts::command();
        let items = opts.find_subcommand("items").unwrap();
        for name in [
            "set-description-markdown",
            "append-description-markdown",
            "description-markdown",
        ] {
            let command = items.find_subcommand(name).unwrap();
            for help in [command.get_about(), command.get_long_about()]
                .into_iter()
                .flatten()
            {
                assert!(!help.to_string().contains("```"), "{name}: {help}");
            }
            if name == "description-markdown" {
                continue;
            }
            let markdown = command
                .get_arguments()
                .find(|a| a.get_id() == "markdown")
                .unwrap();
            let help = markdown.get_help().unwrap().to_string();
            assert!(
                help.ends_with(
                    "(also @FILE for a file's content, @- for standard input, @@... for text that \
                     starts with @)"
                ),
                "{name}: {help}"
            );
            assert!(markdown.is_allow_hyphen_values_set(), "{name}");
        }
        // Over JSON the description says nothing about files.
        let entry = polarion_commands::find("items.set-description-markdown").unwrap();
        let description = entry.input_schema()["properties"]["markdown"]["description"].clone();
        assert_eq!(description, "The new description: the Markdown text itself");
    }

    #[test]
    fn text_arguments_read_files() {
        let file =
            std::env::temp_dir().join(format!("polarion-cli-markdown-{}.md", std::process::id()));
        std::fs::write(&file, "# Brakes\n\nStop the car.\n").unwrap();
        let from_file = format!("@{}", file.display());
        let a = args(&[
            "items",
            "set-description-markdown",
            "P-1",
            "--markdown",
            &from_file,
            "--keep-orphans",
            "--id-prefixes",
            "MP,OP",
        ]);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(
            a,
            json!({"item": "P-1", "markdown": "# Brakes\n\nStop the car.\n", "keep-orphans": true, "id-prefixes": ["MP", "OP"]})
        );
        let a = args(&[
            "items",
            "append-description-markdown",
            "P-1",
            "--markdown",
            "@@team, see above",
        ]);
        assert_eq!(a["markdown"], "@team, see above");
        let a = args(&["items", "description-markdown", "P-1", "--drop-html"]);
        assert_eq!(a, json!({"item": "P-1", "drop-html": true}));

        // A file that cannot be read is a usage error.
        let e = Opts::try_parse_from([
            "polarion",
            "items",
            "set-description-markdown",
            "P-1",
            "--markdown",
            &from_file,
        ])
        .unwrap_err();
        assert_eq!(e.exit_code(), 2);
        assert!(e.to_string().contains("cannot read"), "{e}");
    }

    #[test]
    fn bad_values_are_usage_errors() {
        for argv in [
            &["items", "query", "--limit", "many"][..],
            &[
                "documents",
                "export-pdf",
                "Specs/SRS",
                "--orientation",
                "diagonal",
            ],
            &["items", "get", "a/b/c"],
        ] {
            let e = Opts::try_parse_from([&["polarion"], argv].concat()).unwrap_err();
            assert_eq!(e.exit_code(), 2, "{argv:?}");
        }
    }
}
