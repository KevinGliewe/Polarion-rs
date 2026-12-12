//! `polarion script`: runs a Python script in a worker (`polarion script-worker`, crate
//! `polarion-script`) and answers its calls with the catalog, as the command line runs commands.

use std::io::{IsTerminal as _, Read as _, Write as _};
use std::process::ExitCode;
use std::time::Duration;

use polarion_commands::{
    CommandError, Config, Context, LocalFiles, MarkdownSettings, RendererSettings,
};
use polarion_script::{Api, Host, Limits, Script, ScriptError, run_script};
use serde_json::{Map, Value, json};

use crate::Globals;
use crate::cli::ScriptArgs;
use crate::render;

/// The commands of a script, run in the command line's context.
struct CliHost<'a> {
    cx: &'a Context<'a>,
}

impl Host for CliHost<'_> {
    async fn call(&self, command: &str, args: Value) -> Result<Value, CommandError> {
        let output = polarion_commands::call(self.cx, command, args).await?;
        Ok(serde_json::to_value(&output).expect("results serialize"))
    }
}

pub fn run(globals: &Globals, config: &Config, args: ScriptArgs) -> ExitCode {
    if args.stubs {
        // A closed pipe (`polarion script --stubs | head`) is not an error worth reporting.
        let stubs = polarion_script::stubs(&Api::new(None));
        let _ = std::io::stdout().lock().write_all(stubs.as_bytes());
        return ExitCode::SUCCESS;
    }
    let file = args
        .file
        .clone()
        .expect("clap requires FILE without --stubs");
    let (source, name) = if file.as_os_str() == "-" {
        let mut source = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut source) {
            return usage(&format!("cannot read the script from standard input: {e}"));
        }
        (source, "script.py".to_owned())
    } else {
        match std::fs::read_to_string(&file) {
            Ok(source) => (source, file.display().to_string()),
            Err(e) => return usage(&format!("cannot read {}: {e}", file.display())),
        }
    };
    let mut inputs = Map::new();
    for input in &args.inputs {
        let Some((key, value)) = input.split_once('=') else {
            return usage(&format!("--input {input}: expected NAME=JSON"));
        };
        match serde_json::from_str(value) {
            Ok(value) => {
                inputs.insert(key.to_owned(), value);
            }
            Err(e) => return usage(&format!("--input {key}: not JSON: {e}")),
        }
    }
    let mut limits = Limits::cli();
    if let Some(secs) = args.timeout {
        limits.wall_clock = (secs > 0).then(|| Duration::from_secs(secs));
    }
    if let Some(n) = args.max_calls {
        limits.max_calls = n;
    }
    if let Some(n) = args.max_writes {
        limits.max_writes = n;
    }
    limits.type_check = !args.no_type_check;
    let worker = match std::env::current_exe() {
        Ok(path) => path,
        Err(e) => {
            return crate::fail(
                globals,
                &CommandError::config(format!(
                    "cannot find this program to start the script worker: {e}"
                )),
            );
        }
    };
    let script = Script {
        worker: &worker,
        source: &source,
        name: &name,
        inputs,
        commands: None,
        limits: &limits,
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(execute(globals, config, script, args.files.as_deref()))
}

async fn execute(
    globals: &Globals,
    config: &Config,
    script: Script<'_>,
    files: Option<&std::path::Path>,
) -> ExitCode {
    let markdown = MarkdownSettings::new(config.syntaxes.clone());
    let renderers = match &config.renderers {
        Some(file) => RendererSettings::load(file),
        None => Ok(RendererSettings::none()),
    };
    let (polarion, renderers) = match renderers.and_then(|r| config.connect().map(|p| (p, r))) {
        Ok(both) => both,
        Err(e) => return crate::fail(globals, &e),
    };
    let cx = Context::new(&polarion, config.project.as_deref())
        .with_files(files.map_or(LocalFiles::Refused, LocalFiles::Within))
        .with_markdown(&markdown)
        .with_renderers(&renderers);
    let host = CliHost { cx: &cx };
    let mut stdout = std::io::stdout();
    let mut print = |text: &str| {
        // A closed pipe (`polarion script x.py | head`) is not an error worth reporting.
        let _ = stdout.write_all(text.as_bytes());
        let _ = stdout.flush();
    };
    let cancel = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    let outcome = run_script(script, &host, &mut print, cancel).await;
    // Every login opens a session on the server (which may hold a license); end it.
    let _ = polarion.logout().await;

    let writes: usize = outcome
        .calls
        .iter()
        .filter(|c| c.ok && polarion_commands::find(&c.command).is_some_and(|e| e.write))
        .count();
    let Some(error) = outcome.error else {
        let result = outcome.result.unwrap_or(Value::Null);
        if result.is_null() {
            return ExitCode::SUCCESS;
        }
        let text = render::json(
            &result,
            std::io::stdout().is_terminal() && globals.out.is_none(),
        ) + "\n";
        if let Some(path) = &globals.out {
            if let Err(e) = std::fs::write(path, &text) {
                return crate::fail(
                    globals,
                    &CommandError::invalid(format!("cannot write {path}: {e}")),
                );
            }
            eprintln!("wrote {} bytes to {path}", text.len());
        } else {
            let _ = std::io::stdout().lock().write_all(text.as_bytes());
        }
        return ExitCode::SUCCESS;
    };
    let code = match &error {
        ScriptError::Failed {
            command_error: Some(failure),
            ..
        } if failure.code == "notFound" => 3,
        _ => 1,
    };
    if globals.json {
        let mut detail =
            json!({"code": error.code(), "message": error.to_string(), "calls": outcome.calls});
        if let ScriptError::Failed {
            command_error: Some(failure),
            ..
        } = &error
        {
            detail["commandError"] = json!({"code": failure.code, "message": failure.message});
        }
        if let ScriptError::Limit { limit, .. } = &error {
            detail["limit"] = json!(limit);
        }
        eprintln!("{}", json!({ "error": detail }));
    } else {
        match &error {
            ScriptError::Invalid { diagnostics } => eprintln!("{diagnostics}"),
            ScriptError::Failed { traceback, .. } => eprintln!("{traceback}"),
            other => eprintln!("error: {other}"),
        }
        if writes > 0 {
            eprintln!(
                "note: the script had made {writes} write call{} before it stopped; they stay",
                if writes == 1 { "" } else { "s" }
            );
        }
    }
    ExitCode::from(code)
}

fn usage(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::from(2)
}
