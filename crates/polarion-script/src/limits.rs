//! What one script may use.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The limits of one script run. [`Limits::cli`] and [`Limits::mcp`] are the defaults of the two
/// front ends; every field can be changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Time the interpreter may run, summed over the run; the clock stops while a call runs in the
    /// parent. Over it, the script ends with an uncatchable `TimeoutError`.
    pub interpreter_time: Duration,
    /// Time of the whole run, type check and calls included; `None`: none. Over it, the worker is
    /// killed (a call that is running finishes first).
    pub wall_clock: Option<Duration>,
    /// Calls the script may make (every suspension of the interpreter counts: catalog calls,
    /// imports, refused operating-system calls).
    pub max_calls: u32,
    /// Catalog calls of write commands the script may make.
    pub max_writes: u32,
    /// Bytes the worker may allocate; a script over it gets a `MemoryError`, a worker far over it
    /// ends.
    pub max_memory: usize,
    /// Time `time.sleep` may sleep in all.
    pub max_sleep: Duration,
    /// Bytes of `print()` output; `None`: unlimited.
    pub max_print: Option<usize>,
    /// Bytes of the script's result, as JSON.
    pub max_result: usize,
    /// Bytes of one call's result, as JSON, sent to the worker.
    pub max_call_result: usize,
    /// Bytes of the source.
    pub max_source: usize,
    /// Type-check the script against the stubs before it runs.
    pub type_check: bool,
}

const MIB: usize = 1 << 20;

impl Limits {
    /// The defaults of `polarion script`.
    pub fn cli() -> Self {
        Limits {
            interpreter_time: Duration::from_secs(60),
            wall_clock: Some(Duration::from_secs(600)),
            max_calls: 10_000,
            max_writes: 50,
            max_memory: 256 * MIB,
            max_sleep: Duration::from_secs(10),
            max_print: None,
            max_result: 16 * MIB,
            max_call_result: 16 * MIB,
            max_source: MIB,
            type_check: true,
        }
    }

    /// The defaults of the MCP tool `polarion_script`.
    pub fn mcp() -> Self {
        Limits {
            interpreter_time: Duration::from_secs(10),
            wall_clock: Some(Duration::from_secs(300)),
            max_calls: 1_000,
            max_writes: 50,
            max_memory: 256 * MIB,
            max_sleep: Duration::from_secs(10),
            max_print: Some(MIB),
            max_result: MIB,
            max_call_result: 4 * MIB,
            max_source: 100_000,
            type_check: true,
        }
    }
}
