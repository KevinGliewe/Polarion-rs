//! The catalog as Python modules. PLACEHOLDER: implemented in the next commit.

use serde_json::Value;

/// Catalog areas scripts never reach: `session` changes the Polarion session itself.
pub const EXCLUDED_AREAS: &[&str] = &["session"];

/// The `polarion` package: one module per catalog area.
#[derive(Debug, Clone)]
pub struct Api {
    pub modules: Vec<Module>,
}

/// `polarion.<name>`: the commands of one area.
#[derive(Debug, Clone)]
pub struct Module {
    /// The catalog area, e.g. `items`.
    pub area: &'static str,
    /// The Python module name, e.g. `items`.
    pub name: String,
    pub functions: Vec<Function>,
}

/// One command as a function.
#[derive(Debug, Clone)]
pub struct Function {
    /// The Python name, e.g. `back_links`.
    pub name: String,
    /// The catalog name, e.g. `items.back-links`.
    pub command: String,
    pub doc: String,
    pub write: bool,
    pub params: Vec<Param>,
    /// The Python type of the result, e.g. `list[dict[str, Any]]`.
    pub returns: String,
}

/// One argument.
#[derive(Debug, Clone)]
pub struct Param {
    /// The Python name, e.g. `due_date`.
    pub name: String,
    /// The JSON key, e.g. `due-date`.
    pub key: String,
    /// The Python type, e.g. `str | None`.
    pub py_type: String,
    pub required: bool,
    /// Also taken by position (the command line's positional arguments), in this order.
    pub positional: bool,
    pub doc: String,
}

impl Api {
    /// The catalog without [`EXCLUDED_AREAS`]; with `commands`, only those (`area.name`).
    pub fn new(_commands: Option<&[String]>) -> Api {
        unimplemented!()
    }

    /// The function of a catalog command (`area.name`).
    pub fn function(&self, _command: &str) -> Option<&Function> {
        unimplemented!()
    }
}

impl Function {
    /// The JSON arguments of a call with these positional and keyword (Python name) arguments;
    /// `None` values are left out. An error names what is wrong, as a Python `TypeError` would.
    pub fn arguments(
        &self,
        _positional: Vec<Value>,
        _keywords: Vec<(String, Value)>,
    ) -> Result<Value, String> {
        unimplemented!()
    }
}
