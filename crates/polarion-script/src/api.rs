//! The catalog as Python modules: one module per area, one function per command, its parameters
//! and result typed from the command's JSON Schemas. The positional parameters are the command
//! line's positional arguments, so `items.get("X")` reads like `polarion items get X`.

use std::collections::HashMap;

use polarion_commands::Entry;
use serde_json::{Map, Value};

/// Catalog areas scripts never reach: `session` changes the Polarion session itself.
pub const EXCLUDED_AREAS: &[&str] = &["session"];

/// Python's keywords: no function, parameter or module is named one.
const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// Python's soft keywords: valid names, but no function is named one.
const SOFT_KEYWORDS: &[&str] = &["_", "case", "match", "type"];

/// How deep `$ref`s and nested schemas are followed before a type becomes `Any`.
const MAX_DEPTH: usize = 16;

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
    /// The command's description.
    pub doc: String,
    /// The command's one-line summary (the description's first sentence, without the write note).
    pub summary: String,
    /// Modifies data.
    pub write: bool,
    /// The positional parameters first, in their order, then the others in the schema's order.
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
    /// The Python type, e.g. `str | None`; an optional parameter's type admits `None`.
    pub py_type: String,
    pub required: bool,
    /// Also taken by position (the command line's positional arguments), in this order.
    pub positional: bool,
    /// The property's description.
    pub doc: String,
}

impl Api {
    /// The catalog without the excluded areas (`session`); with `commands`, only those (`area.name`).
    pub fn new(commands: Option<&[String]>) -> Api {
        let positionals = positionals();
        let mut modules: Vec<Module> = Vec::new();
        for entry in polarion_commands::catalog() {
            if EXCLUDED_AREAS.contains(&entry.area) {
                continue;
            }
            let command = entry.full_name();
            if commands.is_some_and(|list| !list.contains(&command)) {
                continue;
            }
            let order = positionals.get(&command).map_or(&[][..], Vec::as_slice);
            let function = function(entry, command, order);
            match modules.iter_mut().find(|module| module.area == entry.area) {
                Some(module) => module.functions.push(function),
                None => modules.push(Module {
                    area: entry.area,
                    name: python_name(entry.area, false),
                    functions: vec![function],
                }),
            }
        }
        Api { modules }
    }

    /// The function of a catalog command (`area.name`).
    pub fn function(&self, command: &str) -> Option<&Function> {
        self.modules
            .iter()
            .flat_map(|module| &module.functions)
            .find(|function| function.command == command)
    }
}

impl Function {
    /// The JSON arguments of a call with these positional and keyword (Python name) arguments;
    /// `None` values are left out. An error names what is wrong, as a Python `TypeError` would.
    pub fn arguments(
        &self,
        positional: Vec<Value>,
        keywords: Vec<(String, Value)>,
    ) -> Result<Value, String> {
        let label = self.label();
        let slots: Vec<usize> = (0..self.params.len())
            .filter(|&i| self.params[i].positional)
            .collect();
        if positional.len() > slots.len() {
            let takes = match slots.len() {
                1 => "1 positional argument".to_owned(),
                n => format!("{n} positional arguments"),
            };
            let given = match positional.len() {
                1 => "1 was given".to_owned(),
                n => format!("{n} were given"),
            };
            return Err(format!("{label}() takes {takes} but {given}"));
        }
        // Per parameter, the value it was given (`None` included).
        let mut given: Vec<Option<Value>> = vec![None; self.params.len()];
        for (&i, value) in slots.iter().zip(positional) {
            given[i] = Some(value);
        }
        for (name, value) in keywords {
            let Some(i) = self.params.iter().position(|param| param.name == name) else {
                return Err(format!(
                    "{label}() got an unexpected keyword argument '{name}'"
                ));
            };
            if given[i].is_some() {
                return Err(format!(
                    "{label}() got multiple values for argument '{name}'"
                ));
            }
            given[i] = Some(value);
        }
        let missing: Vec<String> = self
            .params
            .iter()
            .zip(&given)
            .filter(|(param, value)| param.required && value.as_ref().is_none_or(Value::is_null))
            .map(|(param, _)| format!("'{}'", param.name))
            .collect();
        match missing.as_slice() {
            [] => {}
            [one] => return Err(format!("{label}() missing required argument: {one}")),
            [first @ .., last] => {
                return Err(format!(
                    "{label}() missing required arguments: {} and {last}",
                    first.join(", ")
                ));
            }
        }
        let arguments: Map<String, Value> = self
            .params
            .iter()
            .zip(given)
            .filter_map(|(param, value)| match value {
                None | Some(Value::Null) => None,
                Some(value) => Some((param.key.clone(), value)),
            })
            .collect();
        Ok(Value::Object(arguments))
    }

    /// `module.function`, as a script names it.
    fn label(&self) -> String {
        let area = self.command.split_once('.').map_or("", |(area, _)| area);
        format!("{}.{}", python_name(area, false), self.name)
    }
}

/// A catalog name as a Python identifier: `-` becomes `_`, and a keyword (with `soft`, a soft
/// keyword too) gets a trailing `_`.
fn python_name(name: &str, soft: bool) -> String {
    let mut ident = name.replace('-', "_");
    if KEYWORDS.contains(&ident.as_str()) || (soft && SOFT_KEYWORDS.contains(&ident.as_str())) {
        ident.push('_');
    }
    ident
}

/// The positional arguments of every command line command (`polarion <area> <command>`), by its
/// full name (`area.name`): their clap ids (the Rust field names), in order.
fn positionals() -> HashMap<String, Vec<String>> {
    let cli = <polarion_commands::Cli as clap::Subcommand>::augment_subcommands(
        clap::Command::new("polarion"),
    );
    let mut map = HashMap::new();
    for area in cli.get_subcommands() {
        for command in area.get_subcommands() {
            let ids = command
                .get_arguments()
                .filter(|arg| arg.is_positional())
                .map(|arg| arg.get_id().to_string())
                .collect();
            map.insert(format!("{}.{}", area.get_name(), command.get_name()), ids);
        }
    }
    map
}

/// One catalog command as a function; `positional` are its positional arguments' clap ids.
fn function(entry: &Entry, command: String, positional: &[String]) -> Function {
    let schema = entry.input_schema();
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut params: Vec<Param> = schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(key, property)| {
            let required = required.contains(&key.as_str());
            let mut parts = parts(property, &schema, 0);
            if !required {
                parts.push(Part::None);
            }
            Param {
                name: python_name(key, false),
                key: key.clone(),
                py_type: render(parts),
                required,
                positional: false,
                doc: description(property, &schema),
            }
        })
        .collect();
    // The positional ones first, in the command line's order.
    let mut ordered = Vec::with_capacity(params.len());
    for id in positional {
        if let Some(i) = params.iter().position(|p| p.key.replace('-', "_") == *id) {
            let mut param = params.remove(i);
            param.positional = true;
            ordered.push(param);
        }
    }
    ordered.append(&mut params);
    let output = entry.output_schema();
    Function {
        name: python_name(entry.name, true),
        command,
        doc: entry.description.to_owned(),
        summary: entry.summary.to_owned(),
        write: entry.write,
        params: ordered,
        returns: render(parts(&output, &output, 0)),
    }
}

/// A property's description, also through a `$ref`.
fn description(schema: &Value, root: &Value) -> String {
    let mut schema = schema;
    for _ in 0..MAX_DEPTH {
        if let Some(text) = schema.get("description").and_then(Value::as_str) {
            return text.trim().to_owned();
        }
        match schema
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| resolve(r, root))
        {
            Some(target) => schema = target,
            None => break,
        }
    }
    String::new()
}

/// One alternative of a Python union type.
#[derive(Debug, Clone, PartialEq)]
enum Part {
    Any,
    None,
    /// String values, merged into one `Literal[...]`.
    Literal(String),
    /// A type, e.g. `list[str]`.
    Type(String),
}

/// The union a schema describes; anything this does not understand is `Any`.
fn parts(schema: &Value, root: &Value, depth: usize) -> Vec<Part> {
    let Some(object) = schema.as_object() else {
        return vec![Part::Any];
    };
    if depth > MAX_DEPTH {
        return vec![Part::Any];
    }
    if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
        return match resolve(reference, root) {
            Some(target) => parts(target, root, depth + 1),
            None => vec![Part::Any],
        };
    }
    if let Some(value) = object.get("const") {
        return vec![literal(value)];
    }
    if let Some(values) = object.get("enum").and_then(Value::as_array) {
        return values.iter().map(literal).collect();
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(variants) = object.get(key).and_then(Value::as_array) {
            return variants
                .iter()
                .flat_map(|variant| parts(variant, root, depth + 1))
                .collect();
        }
    }
    if let Some(all) = object.get("allOf").and_then(Value::as_array) {
        return match all.as_slice() {
            [only] => parts(only, root, depth + 1),
            _ => vec![Part::Any],
        };
    }
    let types: Vec<&str> = match object.get("type") {
        Some(Value::String(name)) => vec![name.as_str()],
        Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).collect(),
        _ => return vec![Part::Any],
    };
    if types.is_empty() {
        return vec![Part::Any];
    }
    types
        .into_iter()
        .map(|name| match name {
            "string" => Part::Type("str".into()),
            "integer" => Part::Type("int".into()),
            "number" => Part::Type("float".into()),
            "boolean" => Part::Type("bool".into()),
            "null" => Part::None,
            "object" => Part::Type("dict[str, Any]".into()),
            "array" => match object.get("items") {
                Some(items) if items.is_object() => {
                    Part::Type(format!("list[{}]", render(parts(items, root, depth + 1))))
                }
                None | Some(Value::Bool(true)) => Part::Type("list[Any]".into()),
                Some(_) => Part::Any,
            },
            _ => Part::Any,
        })
        .collect()
}

/// A `const` or `enum` value: strings become literals, `null` is `None`.
fn literal(value: &Value) -> Part {
    match value {
        Value::String(text) => Part::Literal(text.clone()),
        Value::Null => Part::None,
        _ => Part::Any,
    }
}

/// A local `$ref` (`#/$defs/Name` or `#/definitions/Name`).
fn resolve<'a>(reference: &str, root: &'a Value) -> Option<&'a Value> {
    let pointer = reference.strip_prefix('#')?;
    root.pointer(pointer)
}

/// A union as Python: the literals merged into one `Literal[...]`, then the types, `None` last;
/// `Any` absorbs everything.
fn render(parts: Vec<Part>) -> String {
    if parts.is_empty() || parts.contains(&Part::Any) {
        return "Any".into();
    }
    let mut literals: Vec<String> = Vec::new();
    let mut types: Vec<String> = Vec::new();
    let mut none = false;
    for part in parts {
        match part {
            Part::Any => {}
            Part::None => none = true,
            Part::Literal(text) => {
                let quoted = py_str(&text);
                if !literals.contains(&quoted) {
                    literals.push(quoted);
                }
            }
            Part::Type(name) => {
                if !types.contains(&name) {
                    types.push(name);
                }
            }
        }
    }
    let mut union = Vec::new();
    // `str` already admits every string literal.
    if !literals.is_empty() && !types.iter().any(|t| t == "str") {
        union.push(format!("Literal[{}]", literals.join(", ")));
    }
    union.extend(types);
    if none {
        union.push("None".into());
    }
    union.join(" | ")
}

/// A Python string literal in single quotes.
pub(crate) fn py_str(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for c in text.chars() {
        match c {
            '\\' => quoted.push_str("\\\\"),
            '\'' => quoted.push_str("\\'"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            c if c.is_control() => quoted.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => quoted.push(c),
        }
    }
    quoted.push('\'');
    quoted
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::json;

    use super::*;

    fn is_identifier(name: &str) -> bool {
        let mut chars = name.chars();
        chars
            .next()
            .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
            && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
    }

    #[test]
    fn every_command_but_the_excluded_areas_is_a_function() {
        let api = Api::new(None);
        let expected: Vec<String> = polarion_commands::catalog()
            .iter()
            .filter(|entry| !EXCLUDED_AREAS.contains(&entry.area))
            .map(Entry::full_name)
            .collect();
        let got: Vec<&str> = api
            .modules
            .iter()
            .flat_map(|module| &module.functions)
            .map(|function| function.command.as_str())
            .collect();
        assert_eq!(got, expected);
        let mut modules = HashSet::new();
        for module in &api.modules {
            assert!(is_identifier(&module.name), "{}", module.name);
            assert!(!KEYWORDS.contains(&module.name.as_str()));
            assert!(modules.insert(&module.name), "module {} twice", module.name);
            let mut names = HashSet::new();
            for function in &module.functions {
                assert!(is_identifier(&function.name), "{}", function.command);
                assert!(!KEYWORDS.contains(&function.name.as_str()));
                assert!(!SOFT_KEYWORDS.contains(&function.name.as_str()));
                assert!(names.insert(&function.name), "{} twice", function.name);
                let mut params = HashSet::new();
                for param in &function.params {
                    assert!(
                        is_identifier(&param.name),
                        "{}: {}",
                        function.command,
                        param.name
                    );
                    assert!(!KEYWORDS.contains(&param.name.as_str()));
                    assert!(
                        params.insert(&param.name),
                        "{}: {} twice",
                        function.command,
                        param.name
                    );
                }
                // Positional parameters come first; a required one never follows an optional one.
                let positional: Vec<&Param> = function
                    .params
                    .iter()
                    .take_while(|p| p.positional)
                    .collect();
                assert!(
                    function.params[positional.len()..]
                        .iter()
                        .all(|p| !p.positional)
                );
                assert!(
                    positional
                        .windows(2)
                        .all(|w| w[0].required || !w[1].required)
                );
            }
        }
        assert!(!api.modules.iter().any(|module| module.area == "session"));
    }

    #[test]
    fn every_positional_argument_is_a_parameter() {
        let positionals = positionals();
        for entry in polarion_commands::catalog() {
            let ids = &positionals[&entry.full_name()];
            let function = function(entry, entry.full_name(), ids);
            let got: Vec<String> = function
                .params
                .iter()
                .filter(|p| p.positional)
                .map(|p| p.key.replace('-', "_"))
                .collect();
            assert_eq!(&got, ids, "{}", entry.full_name());
        }
    }

    #[test]
    fn a_selection_keeps_only_those_commands() {
        let api = Api::new(Some(&["items.get".into()]));
        assert_eq!(api.modules.len(), 1);
        assert_eq!(api.modules[0].name, "items");
        assert_eq!(api.modules[0].functions.len(), 1);
        assert!(api.function("items.get").is_some());
        assert!(api.function("items.query").is_none());
        let none = Api::new(Some(&["session.renew".into(), "nothing.here".into()]));
        assert!(none.modules.is_empty());
    }

    #[test]
    fn items_get_and_update() {
        let api = Api::new(None);
        let get = api.function("items.get").unwrap();
        assert_eq!(get.name, "get");
        assert!(!get.write);
        assert_eq!(get.returns, "dict[str, Any]");
        let item = &get.params[0];
        assert_eq!((item.name.as_str(), item.key.as_str()), ("item", "item"));
        assert!(item.positional && item.required);
        assert_eq!(item.py_type, "str");
        assert!(!item.doc.is_empty());
        let fields = get.params.iter().find(|p| p.name == "fields").unwrap();
        assert!(!fields.positional && !fields.required);
        assert_eq!(fields.py_type, "str | list[str] | None");
        let update = api.function("items.update").unwrap();
        assert!(update.write);
        let due = update.params.iter().find(|p| p.name == "due_date").unwrap();
        assert_eq!(due.key, "due-date");
        assert!(!due.positional);
        let back = api.function("items.back-links").unwrap();
        assert_eq!(back.name, "back_links");
        assert_eq!(back.returns, "list[dict[str, Any]]");
        let count = api.function("items.count").unwrap();
        assert_eq!(count.returns, "int");
        let query = api.function("items.query").unwrap();
        let limit = query.params.iter().find(|p| p.name == "limit").unwrap();
        assert_eq!(limit.py_type, "int | None");
    }

    #[test]
    fn keywords_get_a_trailing_underscore() {
        let api = Api::new(None);
        let list = api.function("folders.list").unwrap();
        let global = list.params.iter().find(|p| p.key == "global").unwrap();
        assert_eq!(global.name, "global_");
        assert_eq!(python_name("match", true), "match_");
        assert_eq!(python_name("type", false), "type");
        assert_eq!(python_name("back-links", true), "back_links");
    }

    #[test]
    fn types_from_schemas() {
        let ty = |schema: Value| render(parts(&schema, &schema, 0));
        assert_eq!(ty(json!({"type": "string"})), "str");
        assert_eq!(ty(json!({"type": ["integer", "null"]})), "int | None");
        assert_eq!(ty(json!({"type": "number"})), "float");
        assert_eq!(ty(json!({"type": "boolean"})), "bool");
        assert_eq!(ty(json!({"type": "null"})), "None");
        assert_eq!(ty(json!({"type": "object"})), "dict[str, Any]");
        assert_eq!(ty(json!({"type": "array"})), "list[Any]");
        assert_eq!(
            ty(json!({"type": "array", "items": {"type": "object"}})),
            "list[dict[str, Any]]"
        );
        assert_eq!(
            ty(json!({"type": ["string", "null"], "enum": ["a", "it's", null]})),
            "Literal['a', 'it\\'s'] | None"
        );
        assert_eq!(
            ty(json!({"oneOf": [{"const": "a"}, {"const": "b"}, {"type": "integer"}]})),
            "Literal['a', 'b'] | int"
        );
        assert_eq!(
            ty(
                json!({"anyOf": [{"$ref": "#/$defs/X"}, {"type": "null"}], "$defs": {"X": {"type": "object"}}})
            ),
            "dict[str, Any] | None"
        );
        assert_eq!(
            ty(json!({"allOf": [{"$ref": "#/$defs/X"}], "$defs": {"X": {"type": "integer"}}})),
            "int"
        );
        assert_eq!(ty(json!({"anyOf": [{"type": "string"}, {}]})), "Any");
        assert_eq!(ty(json!({})), "Any");
        assert_eq!(ty(json!(true)), "Any");
        assert_eq!(ty(json!({"$ref": "#/$defs/Missing"})), "Any");
        // A schema that refers to itself ends as `Any`.
        let recursive = ty(
            json!({"$ref": "#/$defs/A", "$defs": {"A": {"type": "array", "items": {"$ref": "#/$defs/A"}}}}),
        );
        assert!(
            recursive.starts_with("list[list[") && recursive.contains("[Any]"),
            "{recursive}"
        );
    }

    fn get() -> Function {
        Api::new(Some(&["items.get".into()])).modules[0].functions[0].clone()
    }

    #[test]
    fn arguments_by_position_and_keyword() {
        let get = get();
        let args = get
            .arguments(
                vec![json!("X")],
                vec![
                    ("fields".into(), json!(["title"])),
                    ("custom".into(), Value::Null),
                ],
            )
            .unwrap();
        assert_eq!(args, json!({"item": "X", "fields": ["title"]}));
        let args = get
            .arguments(vec![], vec![("item".into(), json!("Y"))])
            .unwrap();
        assert_eq!(args, json!({"item": "Y"}));
        let update = Api::new(Some(&["items.update".into()])).modules[0].functions[0].clone();
        let args = update
            .arguments(
                vec![json!("X")],
                vec![("due_date".into(), json!("2025-01-31"))],
            )
            .unwrap();
        assert_eq!(args, json!({"item": "X", "due-date": "2025-01-31"}));
    }

    #[test]
    fn argument_errors_read_like_python() {
        let get = get();
        assert_eq!(
            get.arguments(vec![json!("X"), json!("Y")], vec![])
                .unwrap_err(),
            "items.get() takes 1 positional argument but 2 were given"
        );
        assert_eq!(
            get.arguments(vec![json!("X")], vec![("x".into(), json!(1))])
                .unwrap_err(),
            "items.get() got an unexpected keyword argument 'x'"
        );
        assert_eq!(
            get.arguments(vec![json!("X")], vec![("item".into(), json!("Y"))])
                .unwrap_err(),
            "items.get() got multiple values for argument 'item'"
        );
        assert_eq!(
            get.arguments(
                vec![],
                vec![("fields".into(), json!(1)), ("fields".into(), json!(2))]
            )
            .unwrap_err(),
            "items.get() got multiple values for argument 'fields'"
        );
        assert_eq!(
            get.arguments(vec![], vec![]).unwrap_err(),
            "items.get() missing required argument: 'item'"
        );
        assert_eq!(
            get.arguments(vec![Value::Null], vec![]).unwrap_err(),
            "items.get() missing required argument: 'item'"
        );
        let mut two = get.clone();
        two.params[1].required = true;
        let second = two.params[1].name.clone();
        assert_eq!(
            two.arguments(vec![], vec![]).unwrap_err(),
            format!("items.get() missing required arguments: 'item' and '{second}'")
        );
        let back = Api::new(Some(&["items.back-links".into()])).modules[0].functions[0].clone();
        assert_eq!(
            back.arguments(vec![json!(1), json!(2), json!(3)], vec![])
                .unwrap_err(),
            "items.back_links() takes 1 positional argument but 3 were given"
        );
    }
}
