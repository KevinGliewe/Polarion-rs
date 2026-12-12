//! The worker process. PLACEHOLDER: implemented in a later commit.

use std::process::ExitCode;

/// The argument that makes the `polarion` binary a worker: `polarion script-worker`.
pub const WORKER_ARG: &str = "script-worker";

/// The worker's `main`: reads the [`Start`](crate::protocol::Start) frame on standard input, runs
/// the script, and ends after the [`Done`](crate::protocol::FromWorker::Done) frame.
pub fn worker_main() -> ExitCode {
    unimplemented!()
}
