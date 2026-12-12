//! Python scripts: `polarion_script::run_script` with this package's binary as the worker and a
//! host that answers from a table (the limits, the sandbox, the call mapping), and
//! `polarion script` end to end against a mock SOAP server.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use polarion_commands::CommandError;
use polarion_script::{CallRecord, Host, Limits, Script, ScriptError, ScriptOutcome, run_script};
use serde_json::{Map, Value, json};
use wiremock::matchers::{body_string_contains, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const WORKER: &str = env!("CARGO_BIN_EXE_polarion");

/// Answers `items.get` with `{"id": ...}` (`notFound` for IDs ending in 9, a long title for
/// `BIG`), every other command with `{"command": ...}`; records what it was asked.
#[derive(Default)]
struct Table {
    calls: Mutex<Vec<(String, Value)>>,
}

impl Table {
    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Host for Table {
    async fn call(&self, command: &str, args: Value) -> Result<Value, CommandError> {
        self.calls
            .lock()
            .unwrap()
            .push((command.to_owned(), args.clone()));
        match (command, args["item"].as_str()) {
            ("items.get", Some(id)) if id.ends_with('9') => Err(CommandError {
                code: "notFound",
                message: format!("work item `{id}` not found"),
            }),
            ("items.get", Some("BIG")) => Ok(json!({"id": "BIG", "title": "x".repeat(10_000)})),
            ("items.get", Some(id)) => Ok(json!({"id": id})),
            _ => Ok(json!({ "command": command })),
        }
    }
}

fn limits() -> Limits {
    Limits {
        wall_clock: Some(Duration::from_secs(300)),
        ..Limits::cli()
    }
}

async fn run_with(
    source: &str,
    limits: &Limits,
    inputs: Value,
    commands: Option<&[&str]>,
    host: &Table,
) -> (ScriptOutcome, String) {
    let script = Script {
        worker: Path::new(WORKER),
        source,
        name: "test.py",
        inputs: match inputs {
            Value::Object(map) => map,
            _ => Map::new(),
        },
        commands: commands.map(|c| c.iter().map(|s| (*s).to_owned()).collect()),
        limits,
    };
    let mut printed = String::new();
    let mut print = |text: &str| printed.push_str(text);
    let outcome = run_script(script, host, &mut print, std::future::pending()).await;
    (outcome, printed)
}

async fn run(source: &str) -> ScriptOutcome {
    run_with(source, &limits(), json!({}), None, &Table::default())
        .await
        .0
}

/// The limit a run stopped at.
fn stopped_at(outcome: &ScriptOutcome) -> &str {
    match &outcome.error {
        Some(ScriptError::Limit { limit, .. }) => limit,
        other => panic!("expected a limit, got {other:?}"),
    }
}

/// The exception a run failed with, and its message.
fn exception(outcome: &ScriptOutcome) -> (&str, &str) {
    match &outcome.error {
        Some(ScriptError::Failed {
            exception, message, ..
        }) => (exception, message),
        other => panic!("expected an exception, got {other:?}"),
    }
}

fn invalid(outcome: &ScriptOutcome) -> &str {
    match &outcome.error {
        Some(ScriptError::Invalid { diagnostics }) => diagnostics,
        other => panic!("expected an invalid script, got {other:?}"),
    }
}

// ---- results, print, calls

#[tokio::test(flavor = "multi_thread")]
async fn the_last_expression_is_the_result_and_print_streams() {
    let (outcome, printed) = run_with(
        "print('a', 1)\nprint('b', end='')\n{'x': [1, 2.5, None, True], 'n': n}",
        &limits(),
        json!({"n": "input"}),
        None,
        &Table::default(),
    )
    .await;
    assert_eq!(outcome.error, None);
    assert_eq!(
        outcome.result,
        Some(json!({"x": [1, 2.5, null, true], "n": "input"}))
    );
    assert_eq!(printed, "a 1\nb");
    assert!(outcome.calls.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn modules_and_call_send_the_same_command() {
    let host = Table::default();
    let source = "\
from polarion import items
import polarion
a = items.get('X-1', fields=['title'])
b = call('items.get', {'item': 'X-2'})
c = polarion.items.get(item='X-3')
d = items.add_assignee('X-4', user='jdoe')
[a['id'], b['id'], c['id'], d]";
    let (outcome, _) = run_with(source, &limits(), json!({}), None, &host).await;
    assert_eq!(outcome.error, None);
    assert_eq!(
        outcome.result,
        Some(json!(["X-1", "X-2", "X-3", {"command": "items.add-assignee"}]))
    );
    assert_eq!(
        host.calls(),
        vec![
            (
                "items.get".to_owned(),
                json!({"item": "X-1", "fields": ["title"]})
            ),
            ("items.get".to_owned(), json!({"item": "X-2"})),
            ("items.get".to_owned(), json!({"item": "X-3"})),
            (
                "items.add-assignee".to_owned(),
                json!({"item": "X-4", "user": "jdoe"})
            ),
        ]
    );
    assert!(outcome.calls.iter().all(|c| c.ok));
}

#[tokio::test(flavor = "multi_thread")]
async fn command_errors_raise_or_come_back_from_try_call() {
    let source = "\
from polarion import items
r = try_call('items.get', {'item': 'X-9'})
try:
    items.get('X-19')
    caught = None
except LookupError as e:
    caught = str(e)
[r, caught]";
    let outcome = run(source).await;
    assert_eq!(outcome.error, None);
    assert_eq!(
        outcome.result,
        Some(json!([
            {"ok": false, "error": {"code": "notFound", "message": "work item `X-9` not found"}},
            "notFound: work item `X-19` not found"
        ]))
    );
    assert_eq!(
        outcome.calls[0],
        CallRecord {
            command: "items.get".into(),
            ok: false,
            code: Some("notFound".into())
        }
    );

    // Not caught: the run fails with the command's error.
    let outcome = run("from polarion import items\nitems.get('X-9')").await;
    let Some(ScriptError::Failed {
        exception,
        command_error: Some(failure),
        traceback,
        ..
    }) = &outcome.error
    else {
        panic!("{:?}", outcome.error)
    };
    assert_eq!(exception, "LookupError");
    assert_eq!(failure.code, "notFound");
    assert!(traceback.contains("test.py"), "{traceback}");
    assert_eq!(outcome.error.as_ref().unwrap().code(), "scriptFailed");
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_arguments_are_type_errors_before_anything_is_sent() {
    let mut no_check = limits();
    no_check.type_check = false;
    for source in [
        "from polarion import items\nitems.get()",
        "from polarion import items\nitems.get('X-1', itme='X-2')",
        "call('items.get', 'X-1')",
        "call(1)",
    ] {
        let host = Table::default();
        let (outcome, _) = run_with(source, &no_check, json!({}), None, &host).await;
        assert_eq!(exception(&outcome).0, "TypeError", "{source}");
        assert!(host.calls().is_empty(), "{source}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn results_and_arguments_must_be_json() {
    let outcome = run("x = []\nx.append(x)\nx").await;
    assert_eq!(exception(&outcome).0, "TypeError");
    let outcome = run("{1: 2}").await;
    assert_eq!(exception(&outcome).0, "TypeError");
    let outcome = run("call('items.get', {'item': float('nan')})").await;
    assert_eq!(exception(&outcome).0, "TypeError");
    // Deeper than the mapping goes.
    let outcome = run("x = []\nfor i in range(500):\n    x = [x]\nx").await;
    assert_eq!(exception(&outcome).0, "TypeError");
    // As deep as Monty goes: the worker's stack holds.
    let outcome = run("x = []\nfor i in range(990):\n    x = [x]\nlen(repr(x))").await;
    assert_eq!(outcome.result, Some(json!(1982)));
    // Bytes are given as their size and base64.
    let outcome = run("b'ab'").await;
    assert_eq!(outcome.result, Some(json!({"size": 2, "base64": "YWI="})));
}

// ---- what scripts may call

#[tokio::test(flavor = "multi_thread")]
async fn only_the_selection_may_be_called() {
    let host = Table::default();
    let mut no_check = limits();
    no_check.type_check = false;
    let source = "\
from polarion import items
r = try_call('items.update', {'item': 'X-1', 'title': 't'})
try:
    from polarion import documents
    imported = True
except ImportError:
    imported = False
[items.get('X-1')['id'], r['error']['code'], imported]";
    let (outcome, _) = run_with(source, &no_check, json!({}), Some(&["items.get"]), &host).await;
    assert_eq!(outcome.error, None);
    assert_eq!(outcome.result, Some(json!(["X-1", "notAllowed", false])));
    assert_eq!(host.calls().len(), 1);

    // The stubs know only the selection: the type check refuses the rest.
    let (outcome, _) = run_with(
        "from polarion import items\nitems.update('X-1', title='t')",
        &limits(),
        json!({}),
        Some(&["items.get"]),
        &host,
    )
    .await;
    invalid(&outcome);
}

#[tokio::test(flavor = "multi_thread")]
async fn session_commands_are_never_offered() {
    let host = Table::default();
    let (outcome, _) = run_with(
        "call('session.begin-transaction')",
        &limits(),
        json!({}),
        None,
        &host,
    )
    .await;
    let (exception, message) = exception(&outcome);
    assert_eq!(exception, "PermissionError");
    assert!(message.starts_with("notAllowed"), "{message}");
    assert!(host.calls().is_empty());
    // Not even when named in the selection.
    let (outcome, _) = run_with(
        "call('session.commit')",
        &limits(),
        json!({}),
        Some(&["session.commit"]),
        &host,
    )
    .await;
    assert_eq!(self::exception(&outcome).0, "PermissionError");
    assert!(host.calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_machine_is_out_of_reach() {
    let mut no_check = limits();
    no_check.type_check = false;
    for (source, expected) in [
        ("open('Cargo.toml').read()", "PermissionError"),
        (
            "from pathlib import Path\nPath('Cargo.toml').read_text()",
            "PermissionError",
        ),
        ("import os\nos.getenv('PATH')", "RuntimeError"),
        ("import os\nos.environ", "RuntimeError"),
        ("import socket", "ModuleNotFoundError"),
        ("import subprocess", "ModuleNotFoundError"),
        ("import polarion.nothing", "ModuleNotFoundError"),
    ] {
        let (outcome, _) = run_with(source, &no_check, json!({}), None, &Table::default()).await;
        assert_eq!(exception(&outcome).0, expected, "{source}");
    }
}

// ---- checks before the run

#[tokio::test(flavor = "multi_thread")]
async fn type_and_syntax_errors_stop_the_script_before_it_runs() {
    let host = Table::default();
    let (outcome, printed) = run_with(
        "print('ran')\nx: int = 'a'",
        &limits(),
        json!({}),
        None,
        &host,
    )
    .await;
    assert!(invalid(&outcome).contains("invalid-assignment"));
    assert_eq!(printed, "");
    let outcome = run("from polarion import items\nitems.get(itme='X-1')").await;
    assert!(invalid(&outcome).contains("itme"), "{}", invalid(&outcome));
    let outcome = run("n: int = ids[0]\nn").await;
    invalid(&outcome);
    let (outcome, _) = run_with(
        "n: int = ids[0]\nn",
        &limits(),
        json!({"ids": [1, 2]}),
        None,
        &host,
    )
    .await;
    assert_eq!(outcome.result, Some(json!(1)));
    let outcome = run("def f(:\n  pass").await;
    invalid(&outcome);
    assert_eq!(outcome.error.unwrap().code(), "scriptInvalid");
}

#[tokio::test(flavor = "multi_thread")]
async fn input_names_must_be_free_identifiers() {
    for name in ["call", "try_call", "polarion", "class", "1x", "a-b", ""] {
        let (outcome, _) =
            run_with("1", &limits(), json!({ name: 1 }), None, &Table::default()).await;
        invalid(&outcome);
    }
}

// ---- limits

#[tokio::test(flavor = "multi_thread")]
async fn the_write_budget_stops_the_script_and_the_writes_stay() {
    let host = Table::default();
    let mut limits = limits();
    limits.max_writes = 2;
    let source = "\
from polarion import items
for i in range(5):
    items.get('X-1')
    items.add_assignee('X-1', user='u' + str(i))";
    let (outcome, _) = run_with(source, &limits, json!({}), None, &host).await;
    assert_eq!(stopped_at(&outcome), "writes");
    let writes = host
        .calls()
        .iter()
        .filter(|(c, _)| c == "items.add-assignee")
        .count();
    assert_eq!(writes, 2);
    assert_eq!(outcome.calls.len(), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_call_budget_stops_the_script() {
    let host = Table::default();
    let mut limits = limits();
    limits.max_calls = 5;
    let source = "while True:\n    try_call('items.get', {'item': 'X-1'})";
    let (outcome, _) = run_with(source, &limits, json!({}), None, &host).await;
    assert_eq!(stopped_at(&outcome), "calls");
    assert!(host.calls().len() <= 5);
    // Calls that are refused count too.
    let source = "while True:\n    try:\n        open('x')\n    except OSError:\n        pass";
    let (outcome, _) = run_with(source, &limits, json!({}), None, &host).await;
    assert_eq!(stopped_at(&outcome), "calls");
}

#[tokio::test(flavor = "multi_thread")]
async fn time_limits_stop_endless_scripts() {
    let mut limits = limits();
    limits.interpreter_time = Duration::from_secs(1);
    limits.type_check = false;
    let started = Instant::now();
    let (outcome, _) = run_with(
        "while True:\n    pass",
        &limits,
        json!({}),
        None,
        &Table::default(),
    )
    .await;
    assert_eq!(stopped_at(&outcome), "time");
    assert!(started.elapsed() < Duration::from_secs(60));

    // The wall clock: also while the worker waits.
    let mut limits = self::limits();
    limits.wall_clock = Some(Duration::from_secs(2));
    limits.type_check = false;
    let started = Instant::now();
    let (outcome, _) = run_with(
        "import time\nwhile True:\n    time.sleep(0.5)",
        &limits,
        json!({}),
        None,
        &Table::default(),
    )
    .await;
    assert_eq!(stopped_at(&outcome), "wallClock");
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    // The exception cannot be caught.
    let (outcome, _) = run_with(
        "while True:\n    try:\n        pass\n    except BaseException:\n        pass",
        &Limits {
            interpreter_time: Duration::from_secs(1),
            ..self::limits()
        },
        json!({}),
        None,
        &Table::default(),
    )
    .await;
    assert_eq!(stopped_at(&outcome), "time");
}

#[tokio::test(flavor = "multi_thread")]
async fn sleep_has_a_budget() {
    let mut limits = limits();
    limits.max_sleep = Duration::from_secs(1);
    // Timed: without the type check, which is slow in a debug build under load.
    limits.type_check = false;
    let started = Instant::now();
    let (outcome, _) = run_with(
        "import time\ntime.sleep(30)",
        &limits,
        json!({}),
        None,
        &Table::default(),
    )
    .await;
    assert_eq!(stopped_at(&outcome), "sleep");
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    let (outcome, _) = run_with(
        "import time\ntry:\n    for i in range(10):\n        time.sleep(0.3)\nexcept BaseException:\n    pass\n'caught'",
        &limits,
        json!({}),
        None,
        &Table::default(),
    )
    .await;
    assert_eq!(stopped_at(&outcome), "sleep");
}

#[tokio::test(flavor = "multi_thread")]
async fn memory_and_recursion_are_limited() {
    let mut limits = limits();
    limits.max_memory = 64 << 20;
    let outcome = run_with(
        "x = []\nwhile True:\n    x.append('a' * 1000000)",
        &limits,
        json!({}),
        None,
        &Table::default(),
    )
    .await
    .0;
    assert_eq!(stopped_at(&outcome), "memory");
    let outcome = run("def f(n):\n    return f(n + 1)\nf(0)").await;
    assert_eq!(stopped_at(&outcome), "recursion");
    let outcome = run("'a' * (1 << 40)").await;
    assert_eq!(stopped_at(&outcome), "memory");
}

#[tokio::test(flavor = "multi_thread")]
async fn sizes_are_limited() {
    let host = Table::default();
    let mut limits = limits();
    limits.max_result = 100;
    limits.max_print = Some(100);
    limits.max_call_result = 1000;
    limits.max_source = 1000;
    let (outcome, _) = run_with("'a' * 1000", &limits, json!({}), None, &host).await;
    assert_eq!(stopped_at(&outcome), "result");
    let (outcome, printed) = run_with(
        "while True:\n    print('a' * 10)",
        &limits,
        json!({}),
        None,
        &host,
    )
    .await;
    assert_eq!(stopped_at(&outcome), "print");
    assert!(printed.len() <= 100);
    let (outcome, _) = run_with(
        "try_call('items.get', {'item': 'BIG'})['error']['code']",
        &limits,
        json!({}),
        None,
        &host,
    )
    .await;
    assert_eq!(outcome.result, Some(json!("tooLarge")));
    let source = format!("# {}\n1", "x".repeat(1000));
    let (outcome, _) = run_with(&source, &limits, json!({}), None, &host).await;
    assert_eq!(stopped_at(&outcome), "source");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_run_ends_at_once() {
    let limits = Limits {
        type_check: false,
        ..limits()
    };
    let script = Script {
        worker: Path::new(WORKER),
        source: "while True:\n    pass",
        name: "test.py",
        inputs: Map::new(),
        commands: None,
        limits: &limits,
    };
    let started = Instant::now();
    let outcome = run_script(
        script,
        &Table::default(),
        &mut |_| {},
        tokio::time::sleep(Duration::from_millis(500)),
    )
    .await;
    assert_eq!(outcome.error, Some(ScriptError::Cancelled));
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
}

/// A host whose calls take a second; `started` once one began.
#[derive(Default)]
struct Slow {
    started: std::sync::atomic::AtomicBool,
}

impl Host for Slow {
    async fn call(&self, command: &str, _args: Value) -> Result<Value, CommandError> {
        self.started
            .store(true, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(1)).await;
        Ok(json!({ "command": command }))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_lets_the_running_call_finish_and_logs_it() {
    let limits = Limits {
        type_check: false,
        ..limits()
    };
    let script = Script {
        worker: Path::new(WORKER),
        source: "while True:\n    call('items.add-assignee', {'item': 'X-1', 'user': 'u'})",
        name: "test.py",
        inputs: Map::new(),
        commands: None,
        limits: &limits,
    };
    // Cancelled while a call runs.
    let host = Slow::default();
    let cancel = async {
        while !host.started.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let outcome = run_script(script, &host, &mut |_| {}, cancel).await;
    assert_eq!(outcome.error, Some(ScriptError::Cancelled));
    assert!(!outcome.calls.is_empty());
    assert!(
        outcome
            .calls
            .iter()
            .all(|c| c.ok && c.command == "items.add-assignee"),
        "{:?}",
        outcome.calls
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn large_output_and_results_are_not_crashes() {
    let mut limits = limits();
    limits.type_check = false;
    limits.max_result = 64 << 20;
    // 40 MB printed at once: sent in pieces.
    let (outcome, printed) = run_with(
        "print('x' * 40000000, end='')\n'done'",
        &limits,
        json!({}),
        None,
        &Table::default(),
    )
    .await;
    assert_eq!(outcome.error, None);
    assert_eq!(printed.len(), 40_000_000);
    // A result larger than a frame: the result limit.
    let (outcome, _) = run_with(
        "'x' * 40000000",
        &limits,
        json!({}),
        None,
        &Table::default(),
    )
    .await;
    assert_eq!(stopped_at(&outcome), "result");
    // Arguments larger than a frame: an error for the script.
    let (outcome, _) = run_with(
        "try_call('items.get', {'item': 'x' * 40000000})['error']['code']",
        &limits,
        json!({}),
        None,
        &Table::default(),
    )
    .await;
    assert_eq!(outcome.result, Some(json!("tooLarge")));
}

#[tokio::test(flavor = "multi_thread")]
async fn exceptions_the_script_raises_are_not_limits() {
    let mut no_check = limits();
    no_check.type_check = false;
    for (source, expected) in [
        ("raise MemoryError('mine')", "MemoryError"),
        ("raise RecursionError('mine')", "RecursionError"),
        ("raise TimeoutError('mine')", "TimeoutError"),
    ] {
        let (outcome, _) = run_with(source, &no_check, json!({}), None, &Table::default()).await;
        assert_eq!(exception(&outcome).0, expected, "{source}");
    }
    // As deep as a value can be, and one level more.
    let outcome = run("x = []\nfor i in range(119):\n    x = [x]\nx").await;
    assert!(outcome.result.is_some(), "{:?}", outcome.error);
    let outcome = run("x = []\nfor i in range(120):\n    x = [x]\nx").await;
    assert_eq!(exception(&outcome).0, "TypeError");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_does_not_start_is_reported() {
    let limits = limits();
    let script = Script {
        worker: Path::new("no-such-polarion-binary"),
        source: "1",
        name: "test.py",
        inputs: Map::new(),
        commands: None,
        limits: &limits,
    };
    let outcome = run_script(
        script,
        &Table::default(),
        &mut |_| {},
        std::future::pending(),
    )
    .await;
    let Some(error @ ScriptError::Crashed { .. }) = &outcome.error else {
        panic!("{:?}", outcome.error)
    };
    assert_eq!(error.code(), "scriptCrashed");
}

#[test]
fn the_worker_reads_no_option_and_refuses_a_bad_start() {
    // Without a start frame (standard input closed), it fails at once, and an option after the
    // worker argument makes it the ordinary command line (which has no such command).
    let out = std::process::Command::new(WORKER)
        .arg("script-worker")
        .env("POLARION_URL", "::not a url::")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let out = std::process::Command::new(WORKER)
        .args(["script-worker", "--help"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

// ---- `polarion script` end to end

const SESSION: &str = "/polarion/ws/services/SessionWebService";
const TRACKER: &str = "/polarion/ws/services/TrackerWebService";
const URI: &str = "subterra:data-service:objects:/default/";

fn envelope(header: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">{header}<soapenv:Body>{body}</soapenv:Body></soapenv:Envelope>"#
    )
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(envelope("", body), "text/xml; charset=utf-8")
}

/// A server that accepts a token login and expects one logout.
async fn server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path(SESSION))
        .and(body_string_contains("logInWithToken>"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            envelope(
                r#"<soapenv:Header><ns1:sessionID xmlns:ns1="http://ws.polarion.com/session">-1</ns1:sessionID></soapenv:Header>"#,
                "<logInWithTokenResponse/>",
            ),
            "text/xml",
        ))
        .mount(&server)
        .await;
    Mock::given(path(SESSION))
        .and(body_string_contains("endSession>"))
        .respond_with(xml("<endSessionResponse/>"))
        .expect(1)
        .mount(&server)
        .await;
    for id in ["P-1", "P-2"] {
        Mock::given(path(TRACKER))
            .and(body_string_contains("getWorkItemById>"))
            .and(body_string_contains(format!(">{id}<")))
            .respond_with(xml(&format!(
                r#"<getWorkItemByIdResponse><getWorkItemByIdReturn uri="{URI}P${{WorkItem}}{id}"><id>{id}</id><title>Title of {id}</title></getWorkItemByIdReturn></getWorkItemByIdResponse>"#
            )))
            .mount(&server)
            .await;
    }
    Mock::given(path(TRACKER))
        .and(body_string_contains("getWorkItemById>"))
        .and(body_string_contains(">P-9<"))
        .respond_with(xml(&format!(
            r#"<getWorkItemByIdResponse><getWorkItemByIdReturn uri="{URI}P${{WorkItem}}P-9" unresolvable="true"/></getWorkItemByIdResponse>"#
        )))
        .mount(&server)
        .await;
    server
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

/// `polarion script` with the script on standard input, against `server`, in project P.
async fn script(server: &MockServer, env: &[(&str, &str)], args: &[&str], source: &str) -> Run {
    let mut cmd = std::process::Command::new(WORKER);
    for (var, _) in std::env::vars() {
        if var.starts_with("POLARION_") {
            cmd.env_remove(var);
        }
    }
    cmd.env("POLARION_URL", format!("{}/polarion", server.uri()))
        .env("POLARION_TOKEN", "t")
        .env("POLARION_PROJECT", "P")
        .envs(env.iter().copied())
        .arg("script")
        .args(args)
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let source = source.to_owned();
    let out = tokio::task::spawn_blocking(move || {
        use std::io::Write as _;
        let mut child = cmd.spawn()?;
        child.stdin.take().unwrap().write_all(source.as_bytes())?;
        child.wait_with_output()
    })
    .await
    .unwrap()
    .unwrap();
    Run {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_reads_through_the_commands() {
    let server = server().await;
    let source = "\
from polarion import items
for id in ids:
    print(id, items.get(id)['title'])
[items.get(id)['id'] for id in ids]";
    let run = script(&server, &[], &["--input", r#"ids=["P-1","P-2"]"#], source).await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(
        run.stdout,
        "P-1 Title of P-1\nP-2 Title of P-2\n[\"P-1\",\"P-2\"]\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_uncaught_not_found_exits_with_3() {
    let server = server().await;
    let run = script(
        &server,
        &[],
        &[],
        "from polarion import items\nitems.get('P-1')\nitems.get('P-9')",
    )
    .await;
    assert_eq!(run.code, 3, "{}", run.stderr);
    assert!(
        run.stderr.contains("LookupError: notFound"),
        "{}",
        run.stderr
    );

    let server = self::server().await;
    let run = script(
        &server,
        &[],
        &["--json"],
        "from polarion import items\nitems.get('P-9')",
    )
    .await;
    assert_eq!(run.code, 3);
    let error: Value = serde_json::from_str(run.stderr.trim()).unwrap();
    assert_eq!(error["error"]["code"], "scriptFailed");
    assert_eq!(error["error"]["commandError"]["code"], "notFound");
    assert_eq!(
        error["error"]["calls"],
        json!([{"command": "items.get", "ok": false, "code": "notFound"}])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_need_the_write_settings() {
    let server = MockServer::start().await;
    let run = script(
        &server,
        &[],
        &["--json"],
        "from polarion import items\nitems.add_assignee('P-1', user='jdoe')",
    )
    .await;
    assert_eq!(run.code, 1);
    let error: Value = serde_json::from_str(run.stderr.trim()).unwrap();
    assert_eq!(error["error"]["commandError"]["code"], "readOnly");
    assert!(
        server.received_requests().await.unwrap().iter().all(|r| {
            let body = String::from_utf8_lossy(&r.body);
            !body.contains("addAssignee")
        }),
        "no write may be sent"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn local_files_only_inside_the_files_folder() {
    let server = MockServer::start().await;
    let call = "call('items.export-description', {'item': 'P-1', 'dir': 'out'})";
    let run = script(&server, &[], &["--json"], call).await;
    assert_eq!(run.code, 1);
    let error: Value = serde_json::from_str(run.stderr.trim()).unwrap();
    assert_eq!(error["error"]["commandError"]["code"], "invalid");
    assert!(
        error["error"]["commandError"]["message"]
            .as_str()
            .unwrap()
            .contains("local files are not available here"),
        "{error}"
    );

    let dir = tempfile::tempdir().unwrap();
    let outside = "call('items.export-description', {'item': 'P-1', 'dir': '../out'})";
    let run = script(
        &server,
        &[],
        &["--json", "--files", dir.path().to_str().unwrap()],
        outside,
    )
    .await;
    assert_eq!(run.code, 1);
    let error: Value = serde_json::from_str(run.stderr.trim()).unwrap();
    assert_eq!(error["error"]["commandError"]["code"], "invalid");
}

#[tokio::test(flavor = "multi_thread")]
async fn options_set_the_limits() {
    let server = MockServer::start().await;
    let run = script(
        &server,
        &[],
        &["--json", "--timeout", "1"],
        "while True:\n    pass",
    )
    .await;
    assert_eq!(run.code, 1);
    let error: Value = serde_json::from_str(run.stderr.trim()).unwrap();
    assert_eq!(error["error"]["code"], "scriptLimit");
    assert_eq!(error["error"]["limit"], "wallClock");

    let run = script(&server, &[], &[], "x: int = 'a'").await;
    assert_eq!(run.code, 1);
    assert!(run.stderr.contains("invalid-assignment"), "{}", run.stderr);
    let run = script(&server, &[], &["--no-type-check"], "x: int = 'a'\nx").await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.stdout, "\"a\"\n");
}

#[test]
fn the_stubs_are_printed() {
    let out = std::process::Command::new(WORKER)
        .args(["script", "--stubs"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stubs = String::from_utf8(out.stdout).unwrap();
    assert!(stubs.contains("# polarion/items.pyi"));
    assert!(stubs.contains("def get(item: str"));
    assert!(!stubs.contains("polarion/session.pyi"));
}
