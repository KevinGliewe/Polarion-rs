# Scripts (`polarion-script`)

A script is a Python program in the subset that [Pydantic Monty](https://github.com/pydantic/monty) 1.7.0 runs. It
reaches Polarion only through catalog commands. `polarion script FILE` runs one from the command line; the MCP
server's opt-in tool `polarion_script` runs one an agent sends. One script replaces many tool calls: it can loop over
query results, filter them and write in bulk, within limits.

Monty is a language-level sandbox: the interpreter does no file, environment or network I/O itself, and asks its host
for each. It is no process sandbox ("no container, no seccomp filter and no virtual machine"): a stack overflow or an
allocator abort ends the process that runs it. So it runs in a worker process of its own, which has no Polarion
credentials and no client; an OS sandbox around that process is a later step.

```mermaid
flowchart LR
  subgraph parent["polarion process: polarion script, or polarion mcp"]
    front["script.rs (CLI) or PolarionMcp::script (MCP)"] --> run["run_script (host.rs):<br/>deadline, budgets, sizes, call log"]
    run --> host["Host::call: CliHost or ScriptHost"]
    host --> commands["polarion-commands catalog<br/>(MCP: command, admit, files::prepare, run)"]
    commands --> lib["polarion: write guards"]
  end
  subgraph worker["polarion script-worker (worker.rs)"]
    check["type check<br/>(monty-type-checking, stubs.rs)"] --> monty["MontyRun start/resume loop"]
    monty --> mapping["mapping.rs: JSON and MontyObject"]
    monty --> modules["polarion modules (api.rs)"]
  end
  run <-- "frames: u32 length + JSON<br/>(protocol.rs)" --> monty
```

## The crate

[`crates/polarion-script`](../crates/polarion-script) depends on `polarion-commands` (the catalog, the process
helpers) and Monty's crates, which it pins exactly (`=1.7.0`; `salsa` is pinned to `=0.28.5`, the version
`monty-type-checking` builds with). It has no Polarion logic.

| Module | What it does |
|---|---|
| [`protocol.rs`](../crates/polarion-script/src/protocol.rs) | The frames: a big-endian `u32` length and JSON, at most `MAX_FRAME` (32 MiB). `ToWorker::{Start, Reply}`, `FromWorker::{Call, Print, Done}`; `End::{Complete, Invalid, Failed, Limit}` |
| [`api.rs`](../crates/polarion-script/src/api.rs) | The catalog as Python modules: one per area (`session` excluded, `EXCLUDED_AREAS`), one function per command (`items.back-links` → `items.back_links`), parameters from the argument schema; `Function::arguments` turns a call's arguments into the command's JSON |
| [`stubs.rs`](../crates/polarion-script/src/stubs.rs) | The `.pyi` stubs of those modules and of the globals (`call`, `try_call`, the inputs); `polarion script --stubs` prints them. `function_list`: the same signatures as a Markdown list, the end of the MCP `scripts` guide |
| [`mapping.rs`](../crates/polarion-script/src/mapping.rs) | JSON to `MontyObject` and back, iterative, at most `MAX_DEPTH` (120) levels, below serde_json's limit with the frames' wrapping; refuses cycles, NaN and infinities, integers outside `i64`/`u64`, keys that are not strings, and shared sub-objects that would expand past a budget. Bytes become `{size, base64}`, dates ISO text |
| [`worker.rs`](../crates/polarion-script/src/worker.rs) | `worker_main`: the worker process |
| [`host.rs`](../crates/polarion-script/src/host.rs) | `run_script`, the `Host` trait the front ends implement, `ScriptOutcome` and `ScriptError` |
| [`limits.rs`](../crates/polarion-script/src/limits.rs) | `Limits`, with `Limits::cli()` and `Limits::mcp()` |

## The worker

The `polarion` binary is its own worker: `main` checks for the single argument `script-worker` before clap or any
`POLARION_*` setting is read, and calls `polarion_script::worker_main`. The binary's global allocator is
`polarion_script::Allocator` (`monty-alloc`'s `LimitedAllocator`); it counts allocations always and is armed with a
limit only in a worker.

```mermaid
sequenceDiagram
  participant P as run_script (parent)
  participant W as worker_main
  P->>W: spawn: cleared environment, temp folder, own process group
  P->>W: Start {source, inputs, commands, limits}
  W->>W: arm the memory limit (set_hard_limit)
  W->>W: type check against the stubs
  alt type or syntax errors
    W->>P: Done {end: invalid, diagnostics}
  else
    loop until the script ends
      W->>W: MontyRun start / resume
      W-->>P: Print {text}
      W->>P: Call {id, command, args}
      P->>P: budgets, Host::call
      P->>W: Reply {id, outcome}
    end
    W->>P: Done {end: complete | failed | limit}
  end
```

- The interpreter runs on a thread with a 64 MiB stack (`STACK`): Monty recurses on the native stack up to its
  recursion limit (1000) in repr, comparisons and the export of a result.
- `call` and `try_call` are inputs of kind `MontyObject::function`; their names, `polarion`, Python keywords and
  names that are not identifiers cannot be inputs.
- `import polarion` and `import polarion.<area>` are answered with module objects whose attributes are functions
  named `polarion.<area>.<function>`; every other import is refused (`ModuleNotFoundError`), as is every other
  operating-system call (files, environment).
- `time.sleep` sleeps within the sleep budget; a sleep that would pass it stops the run.
- Every suspension (call, import, refused operating-system call) counts against the call limit.
- A command the run may not call is refused in the worker (`notAllowed`) without asking the parent.
- When the script lets a command's exception through, the run's error carries that command error.

The process code is shared with the diagram renderers: `polarion_commands::process` (`child_env`, `isolate`,
`kill_group`). The worker gets a cleared environment with only `SYSTEM_VARS`, a temporary folder as its working
directory, and a process group of its own, which the parent kills.

## The parent

`run_script(script, host, print, cancel)` starts the worker and serves its frames one at a time:

- **Calls:** the parent checks each command again (the worker is not trusted): it must be in the catalog, outside
  `EXCLUDED_AREAS` and among the run's commands. Then it counts the call (`max_calls`) and, for a write command
  (`Entry::write`), the write (`max_writes`), and runs it through `Host::call`. A result larger than
  `max_call_result` is answered as the error `tooLarge`. Each call goes into the call log (`CallRecord`).
- **Output:** `Print` frames (of at most 1 MiB each) go to `print` as they come, up to `max_print` bytes.
- **Time:** the wall clock (`wall_clock`) covers the type check and the calls; the interpreter time
  (`interpreter_time`) is Monty's and pauses while the host works.
- **End:** when a limit is reached, the run is cancelled or the deadline passes, a call that is running finishes
  first and is logged (the deadline and a cancel cut off only the waiting for the worker, reads and writes); then
  the worker's process group is killed. A result too large for a frame (32 MiB) is the `result` limit. A worker that ends with exit code 65 went over its memory limit
  (`monty-alloc`'s `exit-code`); one that ends otherwise without a result is `scriptCrashed`.

A script is not a transaction: the calls that wrote before an error stay written. The call log says which.

## Inside a script

```python
from polarion import items

open_reqs = items.query(query="type:requirement AND status:open", all=True)
for wi in open_reqs:
    if "TBD" in wi.get("title", ""):
        items.update(item=wi["id"], priority="high")
len(open_reqs)
```

- A module function takes the command's positional arguments (the command line's) positionally and the others as
  keywords, named with `_` for `-`; `global` is `global_`.
- `call("items.get", {"item": "X"})` runs a command with its JSON arguments (keys with `-`), as `polarion_call`
  does; `try_call` returns `{"ok": True, "result": ...}` or `{"ok": False, "error": {"code", "message"}}`.
- A command error raises by its code: `invalid` → `ValueError`, `notFound` → `LookupError`; `readOnly`,
  `guideRequired`, `notAllowed`, `refused`, `disabled`, `forbidden` → `PermissionError`; every other code →
  `RuntimeError`. The message starts with the code.
- The value of the last expression is the result.

The type check (`monty-type-checking`, based on ty) runs in the worker before anything else, under its memory limit
and the wall clock. Type and syntax errors end the run as `scriptInvalid`; nothing is called.

## Front ends

### CLI: `polarion script`

[`crates/polarion-cli/src/script.rs`](../crates/polarion-cli/src/script.rs): every command but the session's is
reachable, run in the command line's context with the write settings as for every command. Local files only inside
`--files DIR` (`LocalFiles::Within`), none without it. `--input NAME=JSON`, `--timeout`, `--max-calls`,
`--max-writes`, `--no-type-check`, `--stubs`. `print()` goes to standard output as it comes, the result as JSON at
the end (`--out FILE`: there). Exit codes: 0; 1 for a script error, a type error, a limit or a crash; for an
uncaught command error the command's code (3 for `notFound`). Ctrl-C cancels the run.

### MCP: `polarion_script`

[`PolarionMcp::script`](../crates/polarion-mcp/src/server.rs):

- Offered only when opted in (`[scripts] enabled = true` in the config file, or `POLARION_MCP_SCRIPTS`), over stdio
  (over HTTP all clients share one Polarion session), and with a worker program (`polarion_mcp::run`'s
  `script_worker`).
- Its guide `scripts` ([`guides/scripts.md`](../crates/polarion-mcp/guides/scripts.md)) must be read first unless
  `require_guides` is `none`; the guide and its resource exist only where the tool is offered. Both end with
  "Functions on this server": `function_list` over the `Api` of the commands scripts reach here, one line per
  function (the signature the stubs type, `(write)`, the first line of its description), so an agent knows what
  it can call without the full stubs.
- Scripts reach the commands of the tools selection (`Selection::tools`: the commands with a tool of their own),
  not the `session` area. `ScriptHost::call` refuses a disabled command (`command()`) and one outside that list,
  then runs the rest as `polarion_call` does (`invoke`: `admit`, with the area's guide gate, `files::prepare`, `run`);
  file content is saved with `save_as` to the exchange folder.
- At most `SCRIPT_SLOTS` (2) scripts run at once; a cancelled request cancels its script.
- The limits are `Limits::mcp()` with the `[scripts]` table's changes.
- The result is `{"result", "printed", "calls", "writes"}`; an error is a tool error with the code and message, and
  the same report with `failedCalls`, `commandError` or `limit`.

## Limits

| Limit | CLI | MCP | Enforced by |
|---|---|---|---|
| Interpreter time | 60 s | 10 s | Monty: uncatchable `TimeoutError` |
| Wall clock (type check and calls included) | 600 s (`--timeout`) | 300 s | parent: kills the worker |
| Calls | 10,000 | 1,000 | worker (every suspension) and parent (calls) |
| Write calls | 50 | 50 | parent |
| Memory | 256 MiB | 256 MiB | Monty's tracker, `monty-alloc` in the worker |
| Total sleep | 10 s | 10 s | worker |
| `print()` output | unlimited (streamed) | 1 MiB | parent |
| Result | 16 MiB | 1 MiB | parent |
| Each call result | 16 MiB | 4 MiB | parent |
| Source | 1 MiB | 100,000 bytes | parent |
| Scripts at once | 1 | 2 | MCP server |

## Tests

- `polarion-script` unit tests: the frames, the modules and their arguments, the stubs checked by the real type
  checker, the mapping.
- [`polarion-cli/tests/script.rs`](../crates/polarion-cli/tests/script.rs): `run_script` with this binary as the
  worker and a host that answers from a table (results, the call mapping, every limit, the sandbox, cancelling, a
  worker that does not start), and `polarion script` against wiremock (reads, exit codes, write settings, `--files`).
- [`polarion-cli/tests/mcp.rs`](../crates/polarion-cli/tests/mcp.rs) and
  [`mcp_http.rs`](../crates/polarion-cli/tests/mcp_http.rs): the opt-in, the guide gate, the reach, writes and their
  guide, the config file's limits, and nothing over HTTP.

## Later

An OS sandbox around the worker (seccomp and landlock on Linux; a job object and a restricted token on Windows),
scripts over HTTP, `asyncio` with parallel calls, sessions that keep a script's state.
