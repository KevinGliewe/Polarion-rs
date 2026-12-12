# Scripting with Monty: design

Status: approved in conversation on 2026-12-12, waiting for spec review.

A script is a Python program, in the subset that [Pydantic Monty](https://github.com/pydantic/monty) 1.7.0 runs.
It reaches Polarion only through catalog commands. The CLI runs a script file. The MCP server offers a tool that
runs a script an agent sends. One script replaces many tool calls: it can loop over query results, filter them and
write in bulk within limits.

## Decisions

The user made these decisions:

| Topic | Decision |
|---|---|
| Engine | Monty 1.7.0, crates `monty` and `monty-types`, plus `monty-type-checking` and `monty-alloc`. Not monty-pool. |
| Rust version | The whole workspace moves from 1.95 to 1.98. |
| Licenses | `deny.toml` allows Python-2.0.1, BlueOak-1.0.0 and `Apache-2.0 WITH LLVM-exception` globally. |
| Isolation | Our own worker process from the first slice. The OS sandbox is a later step. |
| Writes | Allowed in the first slice, through the library's write guards, with a write budget. |
| Script API | `call()` and `try_call()`, plus generated `polarion` modules with `.pyi` stubs, plus type checking before a run. |
| CLI reach | Every catalog command. Local files only inside one folder given with `--files DIR`. |
| MCP reach | Only the commands of the `tools` selection and the curated tools. Narrower than `polarion_call`. |
| MCP listing | Opt-in (`scripts = true`, `POLARION_MCP_SCRIPTS`). Refused over HTTP. Needs its own `scripts` guide. |
| Limits | The defaults in [Limits](#limits). All of them are configurable. |

These are left for later: parallel calls with `asyncio`, the OS sandbox (seccomp and landlock on Linux; a Job Object
and a restricted token on Windows), scripts over HTTP, and REPL sessions.

## What Monty gives and does not give

Facts from reading the source at tag v1.7.0:

- `MontyRun::new` compiles. `start()` runs until the script needs the host. It returns a `RunProgress` value:
  `FunctionCall`, `OsCall`, `NameLookup`, `ResolveFutures` or `Complete`. The host answers with `resume(...)`. There
  are no callbacks. `MontyRun`, `RunProgress` and `MontyObject` are `Send`.
- The interpreter does no file, environment or network I/O itself. Each of these becomes an `OsCall` that the host
  answers. An `import` of a module Monty does not bundle becomes an `OsCall` `Import`. The host can answer it with a
  module object (`MontyObject::module`) whose attributes are functions.
- Time limits are checked at VM checkpoints and raise an uncatchable `TimeoutError`. The clock pauses while the host
  works. `max_memory` works only when `monty-alloc` is the global allocator. Recursion stops at depth 1000.
- Monty states that it is a language-level sandbox only: "There is no container, no seccomp filter and no virtual
  machine". A stack overflow or an allocator abort ends the process that runs the interpreter.
- There is no JSON mapping. `MontyObject`'s serde form is its arena graph. We write the mapping.

## Architecture

```mermaid
flowchart LR
  subgraph parent[polarion process: CLI or MCP server]
    front[polarion script / polarion_script tool] --> host[ScriptHost: budgets, deadline, call log]
    host --> invoke[invoke: selection, admit, files, run]
    invoke --> catalog[polarion-commands catalog]
    catalog --> lib[polarion library: write guards]
  end
  subgraph worker[polarion script-worker]
    loop[Monty start/resume loop] --> map[JSON to MontyObject mapping]
    loop --> mods[polarion modules]
    check[type checker] --> loop
  end
  host <-- framed JSON on stdin/stdout --> loop
```

### The crate `polarion-script`

A new published crate at the workspace version. It depends on `polarion-commands`, `monty`, `monty-types`,
`monty-type-checking` and `serde_json`. It contains no Polarion logic. Its parts:

- `protocol`: the messages between parent and worker. Each frame is a 4-byte length plus JSON. A frame larger than
  8 MiB is refused. The parent treats every worker frame as untrusted input.
  - Parent to worker: `Start { source, inputs, limits, catalog }`, `Reply { id, outcome }`.
  - Worker to parent: `Call { id, command, args }`, `Print { text }`, `Diagnostics { text }`, `Done { outcome }`.
- `worker`: `pub fn worker_main() -> ExitCode`. It reads `Start` and then:
  - Arms the `monty-alloc` memory limit.
  - Type-checks the source against the generated stubs. With errors it sends `Done` with the diagnostics and runs nothing.
  - Runs Monty on a thread with a 16 MiB stack. It answers:
    - `call` and `try_call`: inputs of kind `MontyObject::function`. Their names are reserved, and an input name that collides with them, or is not an identifier, is refused.
    - `Import` of `polarion` and `polarion.<area>`: module objects built from the catalog.
    - All other OS calls: denied (`no_handler_result`). Sleep is capped.
  - Counts every suspension against the call limit.
- `mapping`: JSON to `MontyObject` and back. It is iterative, not recursive, with a depth cap of 128 levels in both
  directions. It refuses cycles, NaN and infinity, integers outside i64 and u64, and dict keys that are not strings.
  Sets and tuples become lists. Bytes become `{size, base64}`. It never formats a value with `Display` or `py_repr`.
- `stubs`: generates the `.pyi` text of the `polarion` modules from the catalog. There is one module per area and one
  function per command. The function name is the command name with `-` turned into `_`. Arguments are keyword
  arguments, typed from the command's argument schema. `#[positional]` fields are also positional.
- `host`: the parent side.
  - `trait Host { fn call(&self, command: &str, args: Value) -> impl Future<Output = Result<Value, CommandError>> + Send; }`
    The front end implements it.
  - `run_script(source, inputs, limits, host, sink) -> ScriptOutcome` starts the worker through the shared process
    module. It serves `Call` frames one at a time. It enforces the wall-clock deadline, the call and write budgets
    and the size caps. It streams `Print` frames to the sink.
  - When the deadline passes or the run is cancelled, a call already running finishes (it cannot be stopped safely).
    Then the worker's process tree is killed.
  - `ScriptOutcome { result, printed, calls: Vec<CallRecord { command, ok | code }>, error }`. A script is not a
    transaction. The call log tells the caller what was already written.

### The worker process

- The binary runs `polarion script-worker` (hidden) through `std::env::current_exe()`. `main` dispatches it before
  clap reads any `POLARION_*` setting. The worker has no Polarion credentials and no Polarion client.
- The process code (cleared environment plus `SYSTEM_VARS`, a temp folder as working directory, reader threads, the
  deadline, killing the process tree, `Slots`) moves out of `polarion-commands/src/renderers.rs` into a module that
  renderers and scripts share.
- `monty-alloc` becomes the `#[global_allocator]` of the `polarion` binary. It is armed only in the worker. Not yet
  verified: that this passes `unsafe_code = "forbid"`, and how much it costs while unarmed. The first plan step checks both.
- A worker crash (panic, stack overflow, abort) becomes `error: { code: "scriptCrashed" }`. The parent keeps running.

### Inside a script

```python
from polarion import items

open_reqs = items.query(query="type:requirement AND status:open", all=True)
for wi in open_reqs:
    if "TBD" in wi.get("title", ""):
        items.update(item=wi["id"], priority="high")
len(open_reqs)
```

- `call("items.get", {"item": "X"})` runs one catalog command; the arguments are the command's JSON arguments, as
  for `polarion_call`. It returns plain dicts, lists, strings, numbers,
  booleans and None. A command error raises an exception chosen by the error code (`polarion-commands/src/error.rs`):

  | Code | Exception |
  |---|---|
  | `invalid` | `ValueError` |
  | `notFound` | `LookupError` |
  | `readOnly`, `guideRequired`, refusals by selection or budget | `PermissionError` |
  | any other code, `commitUncertain` included | `RuntimeError` |

  The message starts with the code, for example `notFound: ...`.
- `try_call(...)` takes the same arguments. It returns `{"ok": True, "result": ...}` or
  `{"ok": False, "error": {"code": ..., "message": ...}}` and never raises for a command error.
- The generated modules call the same path as `call`.
- Session commands (`SESSION_BOUND`, for example transactions) are refused inside scripts on every surface.
- `print()` output is streamed to the caller. The value of the last expression is the script's result.

### Type checking

- Before the run, the worker type-checks the script with `monty-type-checking` against the generated stubs. That
  crate is based on ty and salsa.
- It is on by default. `--no-type-check` (CLI) or `type_check = false` (MCP config) turns it off.
- Type errors stop the run before any call. The caller gets the diagnostics.
- Type checking runs inside the worker, under the worker's memory limit and the wall-clock deadline.
- The first plan step measures its start-up time, binary size and license tree. A license outside the new allow-list
  stops the work and goes to the user.

### CLI: `polarion script`

A hand-written `Top::Script` next to `Top::Mcp`. It is added to the check of hand-written names in `cli.rs`.

```
polarion script FILE|-        run a script (- reads standard input)
  --input NAME=JSON           a global the script can read; repeatable
  --files DIR                 the only folder that file arguments (save_as, *-file) may use; refused without it
  --timeout SECS              wall clock, default 600; 0 turns it off
  --max-calls N               default 10000
  --max-writes N              default 50
  --no-type-check
polarion script --stubs       print the .pyi stubs of the polarion modules
```

- Every catalog command is reachable. Writes need the configured write projects or targets, as for every CLI write.
- `print()` output goes to standard output as it arrives. At the end, the result is written as JSON if it is not
  None. `--out FILE` writes only the result.
- Exit codes:
  - 0: success.
  - 1: an uncaught exception, a type error, a syntax error, a limit or a crash. The traceback or diagnostics go to standard error.
  - An uncaught command error keeps the command's own exit code, for example 3 for `notFound`.
- The CLI logs out at the end, as its other commands do.

### MCP: `polarion_script`

- **Listing:** listed only when the config file sets `scripts = true` or `POLARION_MCP_SCRIPTS` is set. It can be
  disabled like the other generic tools. Over HTTP it is not listed, and a call is refused. The default tool counts
  that tests pin do not change.
- **Guide:** a new guide `crates/polarion-mcp/guides/scripts.md` explains the API, the limits, the call log and that
  a script is not a transaction. `polarion_script` needs this guide to have been read (`require_guides`). It is the
  eighth and last bit of `guides::Read`'s `AtomicU8`.
- **Arguments:** `code` (the source), `inputs` (a JSON object, optional).
- **Result:** `{result, printed, calls, error?}`, as JSON.
- **Reach:** `server.rs` gets `invoke(name, args, files)`, which runs `command()` (unknown or disabled), `admit()`
  (guide gate of the command's area), `files::prepare` and `run`. `polarion_call` uses it unchanged. The script host
  first checks that the command belongs to the `tools` selection or to the curated tools. It refuses everything else
  with `PermissionError`.
- **Files:** scripts use the exchange folder as `polarion_call` does: `save_as` and `*-file`, when the folder is
  configured.
- **Concurrency and cancellation:** at most 2 scripts run at once (`Slots`). A cancelled request
  (`RequestContext.ct`) stops its script.
- **API change:** `polarion_mcp::run` gets the path of the worker program as a parameter. It stays the crate's
  only entry point besides `HELP`.

## Limits

| Limit | CLI default | MCP default | Enforced by |
|---|---|---|---|
| Interpreter time (pauses during host calls) | 60 s | 10 s | Monty, uncatchable `TimeoutError` |
| Wall clock, type check and host calls included | 600 s (`--timeout`) | 300 s | parent, kills the worker |
| Calls (every suspension counts) | 10,000 | 1,000 | worker and parent |
| Write calls | 50 | 50 | parent |
| Memory of the worker | 256 MiB | 256 MiB | `monty-alloc` in the worker |
| Total sleep | 10 s | 10 s | worker |
| `print()` output | streamed | 1 MiB | parent |
| Result, and each call result sent to the worker | 16 MiB | 1 MiB result, 4 MiB per call result | parent |
| Source | 1 MiB | 100 KB | parent |
| Scripts at once | 1 | 2 | parent (`Slots`) |

The MCP defaults can be changed in the config file's `[scripts]` table and with `POLARION_MCP_SCRIPT_*` variables.
The CLI defaults can be changed with the options above.

## Workspace changes

- `Cargo.toml`: `rust-version = "1.98"`. Add `polarion-script` to `[workspace.dependencies]`.
- `ci.yml`: the `msrv` job uses Rust 1.98.
- `deny.toml`: add the three licenses to `allow`, with a comment naming the crates that need them.
- `release.yml`: publish `polarion-script` after `polarion-commands` and before `polarion-mcp` and `polarion-cli`.
- `THIRD-PARTY-NOTICES.md`: the license texts for Python-2.0.1 (Monty's vendored modules) and BlueOak-1.0.0
  (minicbor). It is attached to each GitHub release and copied into both Docker targets.
- `README.md` (the Rust version, a scripting section, "Not yet verified"), `docs/scripting.md` (a new page with
  these diagrams), `docs/front-ends.md`, `docs/architecture.md`, `CLAUDE.md` (the crate, the worker rule, the
  pre-push checks if they change), `docs/releasing.md` (the publish order and the notice file).

## Errors

| Situation | CLI | MCP |
|---|---|---|
| Syntax or type error | diagnostics on standard error, exit 1 | `error: {code: "scriptInvalid", diagnostics}` |
| Uncaught exception | traceback on standard error, exit 1, or the command's code | `error: {code: "scriptFailed", traceback}` plus the call log |
| Limit reached | message, exit 1 | `error: {code: "scriptLimit", limit}` plus the call log |
| Worker crash | message, exit 1 | `error: {code: "scriptCrashed"}` plus the call log |
| Tool not enabled, HTTP, guide not read | not applicable | refused before the worker starts |

## Tests

- **`polarion-script` unit tests:**
  - The mapping in both directions: deep nesting at and above the cap, cycles, big integers, NaN, non-string keys, bytes.
  - The protocol: oversized and malformed frames.
  - Stub generation for every catalog command. A test fails when a command cannot be typed.
- **Worker tests** that spawn the real binary:
  - `"x" * 10**12` raises `MemoryError` and does not abort.
  - Deep recursion and deep nesting.
  - `while True: pass` hits the time limit.
  - A sleep loop.
  - A loop of denied `open()` calls hits the call limit.
  - An unknown import.
  - A crash becomes `scriptCrashed`.
  - A type error stops the run.
- **CLI end-to-end tests** (`polarion-cli/tests/cli.rs`, wiremock):
  - A read through `call` and through the modules.
  - A write within the budget, and the write budget reached.
  - A write refused without write projects.
  - `--files`: a file argument works inside the folder, and is refused without the option.
  - `--input`, `--stubs`, the exit codes, the timeout kill.
- **MCP end-to-end tests** (`mcp.rs`, `mcp_http.rs`):
  - The tool is listed only when opted in, and is absent and refused over HTTP.
  - The guide gate.
  - A command outside the `tools` selection is refused inside a script.
  - A disabled command is refused.
  - The exchange folder.
  - Cancellation.
  - The concurrency limit.
- The Windows and macOS CI jobs run all of these.

## Risks

- **Monty is young (1.7.0).** Its fuzzing checks only for panics. Its crates pin each other exactly, so upgrades
  come in steps. Its MSRV may rise again.
- **Cost.** It was measured outside the workspace, single cold builds: about +14 MB binary and +2 min build time
  for `monty` alone, and about 90 new crates. The type checker adds more; it is measured in step 1. `icu` moves to 2.4
  and `hyper` to 1.13.1. Extra major versions of `fancy-regex`, `phf` and `rand` come in.
- **No OS sandbox yet.** Without one, a bug in Monty that escapes the interpreter runs with the user's rights. The
  worker's cleared environment and the missing credentials limit what such a bug finds. That is why HTTP stays off.
- **Bulk writes.** An LLM-written loop can write a lot. The write budget, the call log, the write projects and the
  guide limit this.
- **Windows.** `taskkill /T` cannot find orphaned grandchildren. The worker starts no children, so this matters
  only for a bug.
