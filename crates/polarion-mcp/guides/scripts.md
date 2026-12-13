# Scripts

`polarion_script` runs a Python script that calls this server's commands. One script can replace many tool
calls: query, loop, filter, write in bulk. It runs in Monty, a Python subset, in a worker process of its own
with no files, no environment and no network: it reaches Polarion only through the commands. It may call the
commands that have tools of their own on this server (the dedicated tools, under their command names), not the
`session` commands; a disabled command is refused, and an area's writes need its guide as they do for the tools.

## Arguments

- `source`: the script. The value of its last expression is the result (JSON); `print()` output is returned
  too.
- `inputs`: an object whose keys become globals the script can read, e.g. `{"ids": ["P-1", "P-2"]}`.

## Calling commands

The functions a script can call on this server, with their parameters, are listed at the end of this guide
("Functions on this server").

- Modules, one per area: `from polarion import items`, then `items.get("P-1")`,
  `items.query(query="type:task", limit=10)`. Function names are the command names with `_` for `-`
  (`items.back_links`); the first arguments of the command line are positional, the rest keywords with
  `_` for `-` (`due_date`). `global` is `global_`.
- `call("items.get", {"item": "P-1"})`: any reachable command by its name, with the arguments as
  `polarion_describe` shows them (keys with `-`).
- `try_call(...)`: the same, but it returns `{"ok": True, "result": ...}` or
  `{"ok": False, "error": {"code": ..., "message": ...}}` instead of raising.
- Results are the commands' JSON: dicts, lists, strings, numbers. File content is `{"size", "base64"}`; with
  the exchange folder, `save_as` saves it there and returns `{"savedTo", "size"}`.

## Type check

The script is checked against the modules' types before it runs; a type error or a syntax error stops it with
`scriptInvalid` and nothing is sent. Inputs and the results of `call` are typed `Any`; annotate where it
helps: `names: list[str] = ids`.

## Errors

- A command error raises: `invalid` → `ValueError`, `notFound` → `LookupError`, `readOnly`, `notAllowed`,
  `guideRequired` and other refusals → `PermissionError`, everything else → `RuntimeError`. The message
  starts with the code: `notFound: work item ...`. Catch them with `try`/`except`, or use `try_call`.
- An exception the script does not catch ends it with `scriptFailed`, its traceback, and the command error
  it came from.
- A script is not a transaction: when it fails, the writes it made stay. The result lists the write calls
  that went through.

## Not available

- Files (`open`, `pathlib`), the environment (`os.environ`, `os.getenv`), sockets, subprocesses and modules
  other than `polarion` and Monty's own (`json`, `re`, `math`, `datetime`, `collections`, `itertools`, ...).
- No `asyncio` waiting on commands: calls run one after the other.
- `time.sleep` counts against a sleep budget.

## Limits

A script stops with `scriptLimit` and the name of the limit:

- `time`: interpreter time; `wallClock`: the whole run, waiting for commands included.
- `calls`: command calls, imports and sleeps together; `writes`: write calls.
- `memory`, `recursion`, `sleep`.
- `print`, `result`, `source`: the bytes printed, of the result, of the script.

The server's operator sets the limits (`[scripts]` in its config file); at most two scripts run at once.
Keep results small: return what you need (ids, counts), not every field of every work item.

## Example

```python
from polarion import items

open_tasks = items.query(query="type:task AND status:open", fields=["title", "priority"], all=True)
marked = [t["id"] for t in open_tasks if "TBD" in t.get("title", "")]
for id in marked[:20]:
    items.update(id, priority=priority)
{"open": len(open_tasks), "updated": marked[:20]}
```

with `inputs` `{"priority": "high"}`. `items.update` is the command of `update_work_item`: writes need its area's
guide (`work-items`) too.
