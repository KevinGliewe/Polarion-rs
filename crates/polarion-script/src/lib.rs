//! Python scripts that call the `polarion-commands` catalog.
//!
//! A script runs in the Python subset of [Monty](https://github.com/pydantic/monty), inside a worker
//! process that the `polarion` binary starts again as `polarion script-worker` ([`worker_main`]). The
//! worker has no Polarion credentials, no files and no environment: every Polarion call the script
//! makes is sent back to the parent process ([`run_script`]), which runs it through the front end's
//! own checks ([`Host`]) and the library's write guards.
//!
//! In a script, `call("items.get", {"item": "X"})` and `try_call(...)` run one catalog command with
//! its JSON arguments; `from polarion import items` gives one function per command
//! (`items.get(item="X")`), typed by the `.pyi` stubs ([`stubs`]) the script is checked against
//! before it runs.

mod api;
mod host;
mod limits;
mod mapping;
pub mod protocol;
mod stubs;
mod worker;

pub use api::{Api, Function, Module, Param};
pub use host::{CallRecord, Host, Script, ScriptError, ScriptOutcome, run_script};
pub use limits::Limits;
pub use stubs::{function_list, stubs};
pub use worker::{WORKER_ARG, worker_main};

/// The global allocator a binary that runs [`worker_main`] must install: it counts the bytes the
/// worker allocates, which the memory limit needs.
///
/// ```ignore
/// #[global_allocator]
/// static ALLOCATOR: polarion_script::Allocator = polarion_script::Allocator;
/// ```
pub use monty_alloc::LimitedAllocator as Allocator;
