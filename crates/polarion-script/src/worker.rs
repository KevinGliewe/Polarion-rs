//! The worker process: `polarion script-worker`, started by [`run_script`](crate::run_script).
//!
//! It reads one [`Start`] frame, type-checks and runs the script in Monty, and answers what the
//! interpreter asks for: `call`, `try_call` and the `polarion` modules' functions become
//! [`FromWorker::Call`] frames the parent answers; `import polarion...` gets the modules; a sleep
//! sleeps within the run's sleep budget; every other operating-system call (files, environment,
//! other imports) is refused. It has no Polarion credentials and no client of its own.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::ExitCode;
use std::time::Duration;

use monty::{MontyRun, RunProgress};
use monty_type_checking::{SourceFile, TypeCheckContext, TypeChecker};
use monty_types::{
    CompileOptions, ExcType, ExtFunctionResult, MontyException, MontyObject, MontyUuid,
    NameLookupResult, OsFunctionCall, OsPolicy, PrintWriter, PrintWriterCallback, ResourceLimits,
    ResourceTracker, SleepMode, TypeCheckingConfig, TypeCheckingFormat,
};
use serde_json::{Value, json};

use crate::api::{Api, Function};
use crate::mapping::{from_monty, to_monty};
use crate::protocol::{
    CallOutcome, CommandFailure, End, FrameError, FromWorker, Start, ToWorker, read_frame,
    write_frame,
};
use crate::stubs::{globals_stub, module_stubs};

/// The argument that makes the `polarion` binary a worker: `polarion script-worker`.
pub const WORKER_ARG: &str = "script-worker";

/// The stack of the thread the interpreter runs on. Monty recurses on the native stack up to its
/// recursion limit (1000) in repr, comparisons and the export of the result; a debug build needs
/// more than 2 MiB for that, and a main thread on Windows has 1 MiB. Only what is used is committed.
const STACK: usize = 64 << 20;
/// The functions every script has.
const CALL: &str = "call";
const TRY_CALL: &str = "try_call";
/// The package of the generated modules.
const PACKAGE: &str = "polarion";
/// The most bytes of `print()` output one frame carries: far below the frame limit.
const PRINT_CHUNK: usize = 1 << 20;
/// What the type checker names the globals' stub file (its stem is star-imported).
const GLOBALS_STUB: &str = "polarion_globals.pyi";

/// The worker's `main`: reads the [`Start`] frame on standard input, runs the script, and ends
/// after the [`FromWorker::Done`] frame. The binary must have [`Allocator`](crate::Allocator) as
/// its global allocator, or the worker refuses to run (its memory limit could not hold).
pub fn worker_main() -> ExitCode {
    let thread = std::thread::Builder::new()
        .name("script".into())
        .stack_size(STACK)
        .spawn(|| {
            let mut input = std::io::stdin().lock();
            let mut output = std::io::stdout().lock();
            serve(&mut input, &mut output, true)
        });
    match thread.map(|t| t.join()) {
        Ok(Ok(Ok(()))) => ExitCode::SUCCESS,
        Ok(Ok(Err(e))) => {
            eprintln!("polarion script-worker: {e}");
            ExitCode::FAILURE
        }
        _ => ExitCode::FAILURE,
    }
}

/// Run one script: [`worker_main`] on any pipes. `arm_memory`: apply the memory limit to the
/// process's allocator (refused when it is not [`Allocator`](crate::Allocator)).
pub(crate) fn serve(
    input: &mut impl Read,
    output: &mut impl Write,
    arm_memory: bool,
) -> Result<(), FrameError> {
    let start = match read_frame::<ToWorker>(input)? {
        Some(ToWorker::Start(start)) => start,
        _ => return Err(FrameError::Protocol("the first frame is not a start")),
    };
    let end = Run::new(&start, input, output).execute(&start, arm_memory)?;
    match write_frame(output, &FromWorker::Done(end)) {
        // Over the frame limit: reported as the result limit, not as a broken worker.
        Err(FrameError::TooLarge(size)) => {
            let end = End::Limit {
                limit: "result".into(),
                message: format!("the result has more than {size} bytes as JSON, too many to send"),
            };
            write_frame(output, &FromWorker::Done(end))
        }
        written => written,
    }
}

/// One script run.
struct Run<'io, R, W> {
    input: &'io mut R,
    output: &'io mut W,
    api: Api,
    /// The modules' functions by their qualified name (`polarion.items.get`).
    functions: HashMap<String, Function>,
    calls: u32,
    max_calls: u32,
    slept: Duration,
    max_sleep: Duration,
    next_id: u32,
    /// The exception the last failed `call` raised, with its command error: when the script lets
    /// it through, the run reports the command error.
    last_failure: Option<(String, String, CommandFailure)>,
    /// A limit the worker stopped the run for.
    limit: Option<(&'static str, String)>,
}

impl<'io, R: Read, W: Write> Run<'io, R, W> {
    fn new(start: &Start, input: &'io mut R, output: &'io mut W) -> Self {
        let api = Api::new(start.commands.as_deref());
        let functions = api
            .modules
            .iter()
            .flat_map(|m| {
                m.functions
                    .iter()
                    .map(move |f| (format!("{PACKAGE}.{}.{}", m.name, f.name), f.clone()))
            })
            .collect();
        Run {
            input,
            output,
            api,
            functions,
            calls: 0,
            max_calls: start.max_calls,
            slept: Duration::ZERO,
            max_sleep: Duration::from_millis(start.max_sleep_ms),
            next_id: 0,
            last_failure: None,
            limit: None,
        }
    }

    fn execute(mut self, start: &Start, arm_memory: bool) -> Result<End, FrameError> {
        let mut names: Vec<String> = vec![CALL.into(), TRY_CALL.into()];
        let mut values = vec![
            MontyObject::function(CALL, Some(CALL_DOC.into())),
            MontyObject::function(TRY_CALL, Some(TRY_CALL_DOC.into())),
        ];
        for (name, value) in &start.inputs {
            if !is_input_name(name) {
                return Ok(invalid(format!(
                    "the input name {name:?} is not a Python identifier, or is reserved"
                )));
            }
            match to_monty(value) {
                Ok(object) => {
                    names.push(name.clone());
                    values.push(object);
                }
                Err(e) => return Ok(invalid(format!("the input {name} does not convert: {e}"))),
            }
        }
        let script_name = file_name(&start.script_name);

        if arm_memory {
            let budget =
                monty_types::memory_limit_with_headroom(Some(start.max_memory), start.type_check);
            if let Err(e) = monty_alloc::set_hard_limit(budget) {
                return Ok(End::Limit {
                    limit: "memory".into(),
                    message: format!("the memory limit cannot be applied: {e}"),
                });
            }
        }

        if start.type_check {
            let globals = globals_stub(&names[2..]);
            let modules = module_stubs(&self.api);
            let mut checker = TypeChecker::default();
            let context = TypeCheckContext {
                stubs: Some(&SourceFile::new(&globals, GLOBALS_STUB)),
                module_stubs: &modules,
                prelude: "",
            };
            let config = TypeCheckingConfig {
                format: TypeCheckingFormat::Full,
                color: false,
            };
            match checker.run_with(
                &SourceFile::new(&start.source, &script_name),
                &context,
                config,
            ) {
                Ok(None) => {}
                Ok(Some(diagnostics)) => return Ok(invalid(diagnostics.to_string())),
                Err(e) => return Ok(invalid(format!("the type check failed: {e}"))),
            }
        }

        let runner = match MontyRun::new(
            start.source.clone(),
            &script_name,
            names,
            CompileOptions::default(),
        ) {
            Ok(runner) => runner.with_os_policy(OsPolicy {
                // Monty shortens every sleep to this cap; above the budget, a sleep longer than
                // what is left still reaches the budget check and stops the run.
                sleep: SleepMode::System(self.max_sleep + Duration::from_secs(1)),
                ..OsPolicy::default()
            }),
            Err(e) => return Ok(invalid(e.to_string())),
        };
        let limits = ResourceLimits::default()
            .max_feed_duration(Duration::from_millis(start.interpreter_time_ms))
            .max_memory(start.max_memory)
            .max_suspensions(start.max_calls as usize)
            .max_total_sleep(self.max_sleep);
        let mut printer = Printer::new(&mut *self.output);
        let progress = runner.start(
            values,
            ResourceTracker::new(limits),
            PrintWriter::Callback(&mut printer),
        );
        printer.check()?;
        self.drive(progress)
    }

    /// Answer the interpreter until the script ends.
    fn drive(
        &mut self,
        mut progress: Result<RunProgress, MontyException>,
    ) -> Result<End, FrameError> {
        loop {
            let step = match progress {
                Ok(RunProgress::Complete(value)) => return Ok(self.complete(&value)),
                Ok(step) => step,
                Err(exc) => return Ok(self.failed(&exc)),
            };
            // Every suspension counts: catalog calls, imports, refused operating-system calls.
            self.calls += 1;
            if self.calls > self.max_calls {
                let message = format!("the script made more than {} calls", self.max_calls);
                progress = self.stop(step, "calls", ExcType::RuntimeError, message);
                continue;
            }
            progress = match step {
                RunProgress::FunctionCall(call) => {
                    let result = self.function(&call)?;
                    let mut printer = Printer::new(&mut *self.output);
                    let next = call.resume(result, PrintWriter::Callback(&mut printer));
                    printer.check()?;
                    next
                }
                RunProgress::OsCall(os) => {
                    let delay = match &os.function_call {
                        OsFunctionCall::SystemSleep(delay) => Some(*delay),
                        OsFunctionCall::AsyncSystemSleep(delay) if os.allow_eager_await => {
                            Some(*delay)
                        }
                        _ => None,
                    };
                    if let Some(delay) = delay
                        && self.slept + delay > self.max_sleep
                    {
                        let message = format!(
                            "the script slept more than {} s",
                            self.max_sleep.as_secs_f64()
                        );
                        progress = self.stop(
                            RunProgress::OsCall(os),
                            "sleep",
                            ExcType::TimeoutError,
                            message,
                        );
                        continue;
                    }
                    let eager = matches!(os.function_call, OsFunctionCall::AsyncSystemSleep(_));
                    let result = match (&os.function_call, delay) {
                        (_, Some(delay)) => {
                            self.slept += delay;
                            std::thread::sleep(delay);
                            ExtFunctionResult::Return(MontyObject::none())
                        }
                        (OsFunctionCall::Import(args), None) => self.import(&args.module),
                        (other, None) => other.no_handler_result(),
                    };
                    let mut printer = Printer::new(&mut *self.output);
                    let print = PrintWriter::Callback(&mut printer);
                    let next = match (eager && delay.is_some(), result) {
                        (true, ExtFunctionResult::Return(value)) => {
                            os.resume_eager(Ok(value), print)
                        }
                        (_, result) => os.resume(result, print),
                    };
                    printer.check()?;
                    next
                }
                RunProgress::NameLookup(lookup) => {
                    let mut printer = Printer::new(&mut *self.output);
                    let next = lookup.resume(
                        NameLookupResult::Undefined,
                        PrintWriter::Callback(&mut printer),
                    );
                    printer.check()?;
                    next
                }
                // No call is answered with a future, so nothing can wait for one.
                RunProgress::ResolveFutures(futures) => futures.abort(
                    MontyException::new(
                        ExcType::RuntimeError,
                        Some("scripts cannot wait for host futures".into()),
                    ),
                    PrintWriter::Disabled,
                ),
                RunProgress::Complete(_) => unreachable!("handled above"),
            };
        }
    }

    /// Stop the run for a limit, with an uncatchable exception.
    fn stop(
        &mut self,
        step: RunProgress,
        limit: &'static str,
        exc_type: ExcType,
        message: String,
    ) -> Result<RunProgress, MontyException> {
        self.limit = Some((limit, message.clone()));
        let exc = MontyException::new(exc_type, Some(message));
        match step {
            RunProgress::FunctionCall(s) => s.abort(exc, PrintWriter::Disabled),
            RunProgress::OsCall(s) => s.abort(exc, PrintWriter::Disabled),
            RunProgress::NameLookup(s) => s.abort(exc, PrintWriter::Disabled),
            RunProgress::ResolveFutures(s) => s.abort(exc, PrintWriter::Disabled),
            RunProgress::Complete(_) => Err(exc),
        }
    }

    /// The answer to a call of a host function: `call`, `try_call` or a module's function.
    fn function(&mut self, call: &monty::FunctionCall) -> Result<ExtFunctionResult, FrameError> {
        if call.object_id.is_some() {
            return Ok(error(
                ExcType::TypeError,
                "scripts have no host objects".into(),
            ));
        }
        let name = call.function_name.as_str();
        let positional: Vec<Value> = match call
            .args
            .args()
            .map(|a| from_monty(&a.to_owned()))
            .collect()
        {
            Ok(values) => values,
            Err(e) => {
                return Ok(error(
                    ExcType::TypeError,
                    format!("{name}(): an argument does not convert to JSON: {e}"),
                ));
            }
        };
        let mut keywords = Vec::new();
        for (key, value) in call.args.kwargs() {
            let Some(key) = key.as_str() else {
                return Ok(error(
                    ExcType::TypeError,
                    format!("{name}(): keywords must be strings"),
                ));
            };
            match from_monty(&value.to_owned()) {
                Ok(value) => keywords.push((key.to_owned(), value)),
                Err(e) => {
                    return Ok(error(
                        ExcType::TypeError,
                        format!("{name}(): the argument {key} does not convert to JSON: {e}"),
                    ));
                }
            }
        }
        let (command, args, tolerant) = match name {
            CALL | TRY_CALL => match call_arguments(name, positional, keywords) {
                Ok((command, args)) => (command, args, name == TRY_CALL),
                Err(e) => return Ok(error(ExcType::TypeError, e)),
            },
            qualified => {
                let Some(function) = self.functions.get(qualified) else {
                    return Ok(error(
                        ExcType::NameError,
                        format!("{qualified} is not defined"),
                    ));
                };
                match function.arguments(positional, keywords) {
                    Ok(args) => (function.command.clone(), args, false),
                    Err(e) => return Ok(error(ExcType::TypeError, e)),
                }
            }
        };
        if self.api.function(&command).is_none() {
            let outcome = CallOutcome::Err {
                code: "notAllowed".into(),
                message: format!("{command} is not a command scripts may call here"),
            };
            return Ok(self.answer(outcome, tolerant));
        }
        let outcome = self.ask(command, args)?;
        Ok(self.answer(outcome, tolerant))
    }

    /// Send a call to the parent and wait for its reply.
    fn ask(&mut self, command: String, args: Value) -> Result<CallOutcome, FrameError> {
        self.next_id += 1;
        let id = self.next_id;
        match write_frame(self.output, &FromWorker::Call { id, command, args }) {
            // Nothing was written: the script gets the error.
            Err(FrameError::TooLarge(size)) => {
                return Ok(CallOutcome::Err {
                    code: "tooLarge".into(),
                    message: format!("the arguments have {size} bytes as JSON, too many to send"),
                });
            }
            written => written?,
        }
        match read_frame::<ToWorker>(self.input)? {
            Some(ToWorker::Reply { id: reply, outcome }) if reply == id => Ok(outcome),
            Some(_) => Err(FrameError::Protocol("a reply to another call")),
            None => Err(FrameError::Protocol("the parent closed the pipe")),
        }
    }

    /// A call's outcome as the script sees it: `call` returns the result or raises,
    /// `try_call` returns `{"ok": ..., "result" | "error": ...}`.
    fn answer(&mut self, outcome: CallOutcome, tolerant: bool) -> ExtFunctionResult {
        let value = match (outcome, tolerant) {
            (CallOutcome::Ok { result }, false) => result,
            (CallOutcome::Ok { result }, true) => json!({"ok": true, "result": result}),
            (CallOutcome::Err { code, message }, true) => {
                json!({"ok": false, "error": {"code": code, "message": message}})
            }
            (CallOutcome::Err { code, message }, false) => {
                let exc_type = exception_of(&code);
                let text = format!("{code}: {message}");
                self.last_failure = Some((
                    exc_type.to_string(),
                    text.clone(),
                    CommandFailure { code, message },
                ));
                return error(exc_type, text);
            }
        };
        match to_monty(&value) {
            Ok(value) => ExtFunctionResult::Return(value),
            Err(e) => error(
                ExcType::RuntimeError,
                format!("the result does not convert to Python: {e}"),
            ),
        }
    }

    /// The `polarion` package and its modules; any other import is refused.
    fn import(&self, module: &str) -> ExtFunctionResult {
        if module == PACKAGE {
            let attrs = self
                .api
                .modules
                .iter()
                .enumerate()
                .map(|(i, m)| (MontyObject::string(m.name.clone()), self.module_object(i)));
            return ExtFunctionResult::Return(MontyObject::module(PACKAGE, uuid(0), attrs));
        }
        let index = module
            .strip_prefix(PACKAGE)
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|name| self.api.modules.iter().position(|m| m.name == name));
        match index {
            Some(i) => ExtFunctionResult::Return(self.module_object(i)),
            None => {
                OsFunctionCall::Import(monty_types::ImportArgs::new(module)).no_handler_result()
            }
        }
    }

    /// `polarion.<module>` as a module object: its functions are host functions named
    /// `polarion.<module>.<function>`.
    fn module_object(&self, index: usize) -> MontyObject {
        let module = &self.api.modules[index];
        let attrs = module.functions.iter().map(|f| {
            (
                MontyObject::string(f.name.clone()),
                MontyObject::function(
                    format!("{PACKAGE}.{}.{}", module.name, f.name),
                    Some(f.doc.clone()),
                ),
            )
        });
        MontyObject::module(
            format!("{PACKAGE}.{}", module.name),
            uuid(index as u64 + 1),
            attrs,
        )
    }

    fn complete(&mut self, value: &MontyObject) -> End {
        match from_monty(value) {
            Ok(result) => End::Complete { result },
            Err(e) => End::Failed {
                exception: "TypeError".into(),
                message: format!("the script's result does not convert to JSON: {e}"),
                traceback: String::new(),
                command_error: None,
            },
        }
    }

    fn failed(&mut self, exc: &MontyException) -> End {
        if let Some((limit, message)) = self.limit.take() {
            return End::Limit {
                limit: limit.into(),
                message,
            };
        }
        let exception = exc.exc_type().to_string();
        let message = exc.message().unwrap_or_default().to_owned();
        // Monty's own messages (`ResourceError`'s); an exception the script raises with another
        // message is an exception. A refused allocation is a `MemoryError` without a message.
        // A syntax error here comes from `eval`/`exec` at run time: an exception too.
        let limit = match exc.exc_type() {
            ExcType::TimeoutError if message.contains("time limit exceeded") => Some("time"),
            ExcType::MemoryError
                if message.is_empty() || message.starts_with("memory limit exceeded") =>
            {
                Some("memory")
            }
            ExcType::RecursionError if message == "maximum recursion depth exceeded" => {
                Some("recursion")
            }
            _ => None,
        };
        if let Some(limit) = limit {
            return End::Limit {
                limit: limit.into(),
                message,
            };
        }
        let command_error = self
            .last_failure
            .take()
            .filter(|(t, m, _)| *t == exception && *m == message)
            .map(|(_, _, failure)| failure);
        End::Failed {
            exception,
            message,
            traceback: exc.to_string(),
            command_error,
        }
    }
}

/// `print()` output, sent to the parent as it comes.
struct Printer<'a, W> {
    output: &'a mut W,
    /// The frame that could not be written: the run stops with it.
    failed: Option<FrameError>,
}

impl<'a, W: Write> Printer<'a, W> {
    fn new(output: &'a mut W) -> Self {
        Printer {
            output,
            failed: None,
        }
    }

    /// Whether every print frame was written.
    fn check(self) -> Result<(), FrameError> {
        self.failed.map_or(Ok(()), Err)
    }

    /// Send `text` in frames of at most [`PRINT_CHUNK`] bytes.
    fn send(&mut self, text: &str) -> Result<(), MontyException> {
        let closed = || MontyException::new(ExcType::RuntimeError, Some("output closed".into()));
        let mut rest = text;
        while !rest.is_empty() {
            if self.failed.is_some() {
                return Err(closed());
            }
            let mut end = rest.len().min(PRINT_CHUNK);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            let (chunk, tail) = rest.split_at(end);
            let print = FromWorker::Print {
                text: chunk.to_owned(),
            };
            if let Err(e) = write_frame(self.output, &print) {
                self.failed = Some(e);
                return Err(closed());
            }
            rest = tail;
        }
        Ok(())
    }
}

impl<W: Write> PrintWriterCallback for Printer<'_, W> {
    fn stdout_write(&mut self, output: std::borrow::Cow<'_, str>) -> Result<(), MontyException> {
        self.send(&output)
    }

    fn stdout_push(&mut self, end: char) -> Result<(), MontyException> {
        self.send(end.encode_utf8(&mut [0; 4]))
    }
}

/// The arguments of `call(command, args=None)` and `try_call(...)`.
fn call_arguments(
    name: &str,
    positional: Vec<Value>,
    keywords: Vec<(String, Value)>,
) -> Result<(String, Value), String> {
    if positional.len() > 2 {
        return Err(format!(
            "{name}() takes from 1 to 2 positional arguments but {} were given",
            positional.len()
        ));
    }
    let mut slots: [Option<Value>; 2] = [None, None];
    for (i, value) in positional.into_iter().enumerate() {
        slots[i] = Some(value);
    }
    for (key, value) in keywords {
        let i = match key.as_str() {
            "command" => 0,
            "args" => 1,
            _ => {
                return Err(format!(
                    "{name}() got an unexpected keyword argument '{key}'"
                ));
            }
        };
        if slots[i].replace(value).is_some() {
            return Err(format!("{name}() got multiple values for argument '{key}'"));
        }
    }
    let [command, args] = slots;
    let command = match command {
        Some(Value::String(command)) => command,
        Some(_) => return Err(format!("{name}(): command must be a str")),
        None => return Err(format!("{name}() missing required argument: 'command'")),
    };
    let args = match args {
        None | Some(Value::Null) => Value::Object(Default::default()),
        Some(args @ Value::Object(_)) => args,
        Some(_) => return Err(format!("{name}(): args must be a dict")),
    };
    Ok((command, args))
}

/// The Python exception a command error raises.
fn exception_of(code: &str) -> ExcType {
    match code {
        "invalid" => ExcType::ValueError,
        "notFound" => ExcType::LookupError,
        "readOnly" | "guideRequired" | "notAllowed" | "refused" | "disabled" | "forbidden" => {
            ExcType::PermissionError
        }
        _ => ExcType::RuntimeError,
    }
}

fn error(exc_type: ExcType, message: String) -> ExtFunctionResult {
    ExtFunctionResult::Error(MontyException::new(exc_type, Some(message)))
}

fn invalid(diagnostics: String) -> End {
    End::Invalid { diagnostics }
}

/// An input name: an identifier that is not a keyword, not `call`, `try_call` or `polarion`.
fn is_input_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
        && chars.all(|c| c == '_' || c.is_alphanumeric())
        && ![CALL, TRY_CALL, PACKAGE].contains(&name)
        && !PYTHON_KEYWORDS.contains(&name)
}

const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// The script's file name as tracebacks show it: the last part of the path, `script.py` when
/// that is not a plain `.py` file name.
fn file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let plain = base
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if plain && base.len() > 3 && base.ends_with(".py") {
        base.to_owned()
    } else {
        "script.py".to_owned()
    }
}

/// A fixed id per module.
fn uuid(n: u64) -> MontyUuid {
    let mut bytes = [0x70; 16];
    bytes[8..].copy_from_slice(&n.to_be_bytes());
    MontyUuid::from_bytes(bytes)
}

const CALL_DOC: &str = "call(command, args=None): run a catalog command (`area.name`) with its \
JSON arguments; returns the result, raises on a command error";
const TRY_CALL_DOC: &str = "try_call(command, args=None): like call, but returns {\"ok\": True, \
\"result\": ...} or {\"ok\": False, \"error\": {\"code\": ..., \"message\": ...}}";
