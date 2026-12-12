//! Python scripts that call the `polarion-commands` catalog.
//!
//! A script runs in the Python subset of [Monty](https://github.com/pydantic/monty), inside a worker
//! process the `polarion` binary starts (`polarion script-worker`). Every Polarion call the script makes
//! goes back to the parent process, which runs it through the same checks as any other command.
