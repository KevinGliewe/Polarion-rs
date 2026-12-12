//! The parent's side of a run: starts the worker, answers its calls through the front end's
//! [`Host`], streams its `print()` output, and holds it to the [`Limits`].

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use polarion_commands::CommandError;
use polarion_commands::process::{child_env, isolate, kill_group};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::AsyncReadExt as _;
use tokio::process::{Child, Command};
use tokio::time::Instant;

use crate::api::EXCLUDED_AREAS;
use crate::limits::Limits;
use crate::protocol::{
    CallOutcome, CommandFailure, End, FromWorker, Start, ToWorker, read_frame_async,
    write_frame_async,
};
use crate::worker::WORKER_ARG;

/// What a worker printed on standard error that is kept for the crash message.
const MAX_STDERR: usize = 4096;
/// How long a killed worker may take to end.
const GRACE: Duration = Duration::from_secs(2);
/// The exit code of a worker over its memory limit (`monty-alloc`'s `exit-code`).
const OOM_EXIT_CODE: i32 = 65;
/// Prefix of the temporary folder a worker runs in.
const TEMP_PREFIX: &str = "polarion-script-";

/// Runs the catalog calls of a script, with the front end's checks: the MCP server's selection,
/// guide gate and disabled commands, the CLI's file folder; the library's write guards in both.
pub trait Host: Sync {
    /// Run one catalog command (`area.name`) with its JSON arguments; the result as JSON.
    fn call(
        &self,
        command: &str,
        args: Value,
    ) -> impl Future<Output = Result<Value, CommandError>> + Send;
}

/// What to run.
#[derive(Debug, Clone)]
pub struct Script<'a> {
    /// The program to start as the worker: the `polarion` binary (`std::env::current_exe`).
    pub worker: &'a Path,
    pub source: &'a str,
    /// The file name tracebacks show.
    pub name: &'a str,
    /// Globals the script can read.
    pub inputs: Map<String, Value>,
    /// The commands it may call (`area.name`); `None`: every command but the session's.
    pub commands: Option<Vec<String>>,
    pub limits: &'a Limits,
}

/// One catalog call of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
    /// A syntax error or type errors: nothing ran.
    Invalid { diagnostics: String },
    /// An exception the script did not catch.
    Failed {
        exception: String,
        message: String,
        traceback: String,
        /// The command error the exception came from, when the script let it through.
        command_error: Option<CommandFailure>,
    },
    /// A limit: `time`, `wallClock`, `memory`, `calls`, `writes`, `sleep`, `recursion`, `print`,
    /// `result`, `source`.
    Limit { limit: String, message: String },
    /// The caller cancelled the run.
    Cancelled,
    /// The worker could not start, ended without a result, or broke the protocol.
    Crashed { message: String },
}

impl ScriptError {
    /// The stable code of the error: `scriptInvalid`, `scriptFailed`, `scriptLimit`,
    /// `scriptCancelled`, `scriptCrashed`.
    pub fn code(&self) -> &'static str {
        match self {
            ScriptError::Invalid { .. } => "scriptInvalid",
            ScriptError::Failed { .. } => "scriptFailed",
            ScriptError::Limit { .. } => "scriptLimit",
            ScriptError::Cancelled => "scriptCancelled",
            ScriptError::Crashed { .. } => "scriptCrashed",
        }
    }
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScriptError::Invalid { diagnostics } => write!(f, "{diagnostics}"),
            ScriptError::Failed { traceback, .. } => write!(f, "{traceback}"),
            ScriptError::Limit { message, .. } => write!(f, "{message}"),
            ScriptError::Cancelled => write!(f, "the script was cancelled"),
            ScriptError::Crashed { message } => write!(f, "{message}"),
        }
    }
}

/// What a run gave: the value of its last expression, or why there is none, and its calls in
/// order (a script is not a transaction: the calls that wrote before an error stay written).
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptOutcome {
    pub result: Option<Value>,
    pub calls: Vec<CallRecord>,
    pub error: Option<ScriptError>,
}

/// Run a script in a worker. `print` gets its `print()` output as it comes; `cancel` ends the
/// run when it completes (a call that is running finishes first, and is in the call log).
pub async fn run_script(
    script: Script<'_>,
    host: &impl Host,
    print: &mut (dyn FnMut(&str) + Send),
    cancel: impl Future<Output = ()>,
) -> ScriptOutcome {
    let mut run = Parent {
        limits: script.limits,
        commands: script.commands.as_deref(),
        calls: Vec::new(),
        writes: 0,
        printed: 0,
    };
    let error = match run.run(&script, host, print, cancel).await {
        Ok(result) => {
            return ScriptOutcome {
                result: Some(result),
                calls: run.calls,
                error: None,
            };
        }
        Err(error) => error,
    };
    ScriptOutcome {
        result: None,
        calls: run.calls,
        error: Some(error),
    }
}

struct Parent<'a> {
    limits: &'a Limits,
    /// The commands the script may call; `None`: all but the excluded areas'.
    commands: Option<&'a [String]>,
    calls: Vec<CallRecord>,
    writes: u32,
    printed: usize,
}

impl Parent<'_> {
    async fn run(
        &mut self,
        script: &Script<'_>,
        host: &impl Host,
        print: &mut (dyn FnMut(&str) + Send),
        cancel: impl Future<Output = ()>,
    ) -> Result<Value, ScriptError> {
        let limits = self.limits;
        if script.source.len() > limits.max_source {
            return Err(limit(
                "source",
                format!(
                    "the script has {} bytes, more than the {} allowed",
                    script.source.len(),
                    limits.max_source
                ),
            ));
        }
        let deadline = limits.wall_clock.map(|d| Instant::now() + d);
        let dir = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempdir()
            .map_err(|e| crashed(format!("cannot create a temporary folder: {e}")))?;
        let mut command = Command::new(script.worker);
        command
            .arg(WORKER_ARG)
            .env_clear()
            .envs(child_env(&[], &BTreeMap::new()))
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        isolate(command.as_std_mut());
        let mut child = command.spawn().map_err(|e| {
            crashed(format!(
                "the script worker {} cannot be started: {e}",
                script.worker.display()
            ))
        })?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().map(|mut pipe| {
            tokio::spawn(async move {
                let mut kept = Vec::new();
                let mut buffer = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut buffer).await {
                    if n == 0 {
                        break;
                    }
                    let room = MAX_STDERR.saturating_sub(kept.len());
                    kept.extend_from_slice(&buffer[..n.min(room)]);
                }
                String::from_utf8_lossy(&kept).trim().to_owned()
            })
        });

        let start = ToWorker::Start(Start {
            source: script.source.to_owned(),
            script_name: script.name.to_owned(),
            inputs: script.inputs.clone(),
            commands: script.commands.clone(),
            type_check: limits.type_check,
            interpreter_time_ms: limits.interpreter_time.as_millis() as u64,
            max_memory: limits.max_memory,
            max_sleep_ms: limits.max_sleep.as_millis() as u64,
            max_calls: limits.max_calls,
        });
        // Waiting for the worker (reading and writing) ends at the deadline and at a cancel; a
        // call that runs is never cut off: it finishes and is logged, the cancel is seen after it.
        let mut cancel = std::pin::pin!(cancel);
        let outcome = async {
            bounded(
                deadline,
                limits,
                cancel.as_mut(),
                write_frame_async(&mut stdin, &start),
            )
            .await?
            .map_err(|e| crashed(format!("the script worker did not take the script: {e}")))?;
            loop {
                let frame = bounded(
                    deadline,
                    limits,
                    cancel.as_mut(),
                    read_frame_async::<FromWorker>(&mut stdout),
                )
                .await?;
                let frame = match frame {
                    Ok(Some(frame)) => frame,
                    Ok(None) => return Err(Ended::Early),
                    Err(e) => return Err(Ended::Broken(e.to_string())),
                };
                match frame {
                    FromWorker::Print { text } => self.print(&text, print)?,
                    FromWorker::Call { id, command, args } => {
                        let outcome = self.call(host, command, args).await?;
                        if is_ready(cancel.as_mut()) {
                            return Err(Ended::Error(ScriptError::Cancelled));
                        }
                        if deadline.is_some_and(|d| Instant::now() >= d) {
                            return Err(wall_clock(limits));
                        }
                        let reply = ToWorker::Reply { id, outcome };
                        bounded(
                            deadline,
                            limits,
                            cancel.as_mut(),
                            write_frame_async(&mut stdin, &reply),
                        )
                        .await?
                        .map_err(|_| Ended::Early)?;
                    }
                    FromWorker::Done(end) => return self.end(end).map_err(Ended::Error),
                }
            }
        };
        let ended = outcome.await;
        let result = match ended {
            Ok(result) => {
                let _ = tokio::time::timeout(GRACE, child.wait()).await;
                Ok(result)
            }
            Err(Ended::Error(error)) => {
                stop(&mut child).await;
                Err(error)
            }
            Err(ended) => {
                // The worker ended, or broke the protocol: how it ended says why.
                let status = match ended {
                    Ended::Early => tokio::time::timeout(GRACE, child.wait())
                        .await
                        .ok()
                        .and_then(Result::ok),
                    _ => {
                        stop(&mut child).await;
                        None
                    }
                };
                let printed = match stderr {
                    Some(task) => tokio::time::timeout(GRACE, task)
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or_default(),
                    None => String::new(),
                };
                Err(match (ended, status.and_then(|s| s.code())) {
                    (Ended::Early, Some(OOM_EXIT_CODE)) => limit(
                        "memory",
                        format!(
                            "the script used more than {} bytes of memory",
                            limits.max_memory
                        ),
                    ),
                    (Ended::Broken(what), _) => {
                        crashed(format!("the script worker broke the protocol: {what}"))
                    }
                    (_, code) => {
                        let exit =
                            code.map_or("no exit code".to_owned(), |c| format!("exit code {c}"));
                        let mut message =
                            format!("the script worker ended without a result ({exit})");
                        if !printed.is_empty() {
                            message.push_str(": ");
                            message.push_str(&printed);
                        }
                        crashed(message)
                    }
                })
            }
        };
        drop(dir);
        result
    }

    fn print(&mut self, text: &str, print: &mut (dyn FnMut(&str) + Send)) -> Result<(), Ended> {
        self.printed += text.len();
        if let Some(max) = self.limits.max_print
            && self.printed > max
        {
            return Err(Ended::Error(limit(
                "print",
                format!("the script printed more than {max} bytes"),
            )));
        }
        print(text);
        Ok(())
    }

    async fn call(
        &mut self,
        host: &impl Host,
        command: String,
        args: Value,
    ) -> Result<CallOutcome, Ended> {
        let limits = self.limits;
        if self.calls.len() >= limits.max_calls as usize {
            return Err(Ended::Error(limit(
                "calls",
                format!("the script made more than {} calls", limits.max_calls),
            )));
        }
        // The worker offers only these commands, but what it sends is not trusted.
        let entry = polarion_commands::find(&command).filter(|e| {
            !EXCLUDED_AREAS.contains(&e.area) && self.commands.is_none_or(|c| c.contains(&command))
        });
        let Some(entry) = entry else {
            let outcome = CallOutcome::Err {
                code: "notAllowed".into(),
                message: format!("{command} is not a command scripts may call here"),
            };
            self.calls.push(CallRecord {
                command,
                ok: false,
                code: Some("notAllowed".into()),
            });
            return Ok(outcome);
        };
        let write = entry.write;
        if write {
            if self.writes >= limits.max_writes {
                return Err(Ended::Error(limit(
                    "writes",
                    format!(
                        "the script made more than {} write calls",
                        limits.max_writes
                    ),
                )));
            }
            self.writes += 1;
        }
        let outcome = match host.call(&command, args).await {
            Ok(result) => {
                let size = serde_json::to_vec(&result).map_or(usize::MAX, |b| b.len());
                if size > limits.max_call_result {
                    CallOutcome::Err {
                        code: "tooLarge".into(),
                        message: format!(
                            "the result has {size} bytes, more than the {} a script may get",
                            limits.max_call_result
                        ),
                    }
                } else {
                    CallOutcome::Ok { result }
                }
            }
            Err(e) => CallOutcome::Err {
                code: e.code.into(),
                message: e.message,
            },
        };
        self.calls.push(CallRecord {
            command,
            ok: matches!(outcome, CallOutcome::Ok { .. }),
            code: match &outcome {
                CallOutcome::Err { code, .. } => Some(code.clone()),
                CallOutcome::Ok { .. } => None,
            },
        });
        Ok(outcome)
    }

    fn end(&self, end: End) -> Result<Value, ScriptError> {
        match end {
            End::Complete { result } => {
                let size = serde_json::to_vec(&result).map_or(usize::MAX, |b| b.len());
                if size > self.limits.max_result {
                    return Err(limit(
                        "result",
                        format!(
                            "the result has {size} bytes, more than the {} allowed",
                            self.limits.max_result
                        ),
                    ));
                }
                Ok(result)
            }
            End::Invalid { diagnostics } => Err(ScriptError::Invalid { diagnostics }),
            End::Failed {
                exception,
                message,
                traceback,
                command_error,
            } => Err(ScriptError::Failed {
                exception,
                message,
                traceback,
                command_error,
            }),
            End::Limit {
                limit: name,
                message,
            } => Err(limit(&name, message)),
        }
    }
}

/// How the exchange with a worker ended without a result.
enum Ended {
    /// A decided error (a limit, a cancel): the worker is killed.
    Error(ScriptError),
    /// The worker's output ended before its result.
    Early,
    /// A frame that is not one, or not in order.
    Broken(String),
}

impl From<ScriptError> for Ended {
    fn from(error: ScriptError) -> Self {
        Ended::Error(error)
    }
}

/// `work`, ended by the deadline (the wall-clock limit) or by `cancel`.
async fn bounded<T>(
    deadline: Option<Instant>,
    limits: &Limits,
    cancel: Pin<&mut impl Future<Output = ()>>,
    work: impl Future<Output = T>,
) -> Result<T, Ended> {
    let timed = async {
        match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, work)
                .await
                .map_err(|_| wall_clock(limits)),
            None => Ok(work.await),
        }
    };
    tokio::select! {
        result = timed => result,
        () = cancel => Err(Ended::Error(ScriptError::Cancelled)),
    }
}

/// Whether `future` has completed, polled once without waiting. Not polled again after it has.
fn is_ready(future: Pin<&mut impl Future<Output = ()>>) -> bool {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    future.poll(&mut cx).is_ready()
}

/// Kill a worker and what it started, and wait for it to end.
async fn stop(child: &mut Child) {
    if let Some(pid) = child.id()
        && !kill_group(pid, false)
    {
        let _ = child.start_kill();
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(GRACE, child.wait()).await;
}

fn limit(name: &str, message: String) -> ScriptError {
    ScriptError::Limit {
        limit: name.into(),
        message,
    }
}

fn wall_clock(limits: &Limits) -> Ended {
    let secs = limits.wall_clock.map_or(0.0, |d| d.as_secs_f64());
    Ended::Error(limit(
        "wallClock",
        format!("the script ran longer than {secs} s"),
    ))
}

fn crashed(message: String) -> ScriptError {
    ScriptError::Crashed { message }
}
