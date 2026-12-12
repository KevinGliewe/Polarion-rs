//! The `.pyi` stubs of the `polarion` modules. PLACEHOLDER: implemented in the next commit.

use monty_types::ModuleStub;

use crate::api::Api;

/// The stubs of every module of `api`, as one text for people and agents to read: each module
/// after a `# polarion/<module>.pyi` line, then the globals every script has (`call`, `try_call`).
pub fn stubs(_api: &Api) -> String {
    unimplemented!()
}

/// The stubs the type checker gets: the `polarion` package and its modules.
pub(crate) fn module_stubs(_api: &Api) -> Vec<ModuleStub> {
    unimplemented!()
}

/// The globals of a script (`call`, `try_call`, and its inputs, typed `Any`), star-imported by
/// the type checker.
pub(crate) fn globals_stub(_inputs: &[String]) -> String {
    unimplemented!()
}
