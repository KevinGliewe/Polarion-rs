//! The parent's side of a run. PLACEHOLDER: implemented in a later commit.

use std::future::Future;
use std::path::PathBuf;

use polarion_commands::CommandError;
use serde_json::{Map, Value};

use crate::limits::Limits;
use crate::protocol::CommandFailure;

/// Runs the catalog calls of a script, with the front end's checks.
pub trait Host: Sync {
    /// Run one catalog command (`area.name`) with its JSON arguments.
    fn call(
        &self,
        command: &str,
        args: Value,
    ) -> impl Future<Output = Result<Value, CommandError>> + Send;
}

/// One catalog call of a run.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CallRecord {
    pub command: String,
    pub ok: bool,
    /// The command error's code, when it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Why a run did not complete.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptError {
    Invalid {
        diagnostics: String,
    },
    Failed {
        exception: String,
        message: String,
        traceback: String,
        command_error: Option<CommandFailure>,
    },
    Limit {
        limit: String,
        message: String,
    },
    Crashed {
        message: String,
    },
}

/// What a run gave.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptOutcome {
    pub result: Option<Value>,
    pub calls: Vec<CallRecord>,
    pub error: Option<ScriptError>,
}

/// Run `source` in a worker started as `worker` with the argument
/// [`WORKER_ARG`](crate::WORKER_ARG).
pub async fn run_script(
    _worker: &PathBuf,
    _source: &str,
    _inputs: Map<String, Value>,
    _commands: Option<Vec<String>>,
    _limits: &Limits,
    _host: &impl Host,
    _print: &mut (dyn FnMut(&str) + Send),
) -> ScriptOutcome {
    unimplemented!()
}
