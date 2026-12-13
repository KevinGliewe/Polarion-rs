//! The `.pyi` stubs of the `polarion` modules: what the type checker checks a script against, and
//! what people and agents read to write one.

use std::fmt::Write as _;

use monty_types::ModuleStub;

use crate::api::{Api, Function, Module};

/// The package that holds one module per area.
const PACKAGE: &str = "polarion";

/// Names the stubs use in types; a module that defines a function of one of these names (e.g.
/// `projects.list`) refers to the builtin as `builtins.<name>`.
const TYPE_NAMES: &[&str] = &["str", "int", "float", "bool", "list", "dict"];

/// The stubs of every module of `api`, as one text for people and agents to read: each module
/// after a `# polarion/<module>.pyi` line, then the globals every script has (`call`, `try_call`).
pub fn stubs(api: &Api) -> String {
    let mut text = format!("# {PACKAGE}/__init__.pyi\n{}", package_source(api));
    for module in &api.modules {
        let _ = write!(
            text,
            "\n# {PACKAGE}/{}.pyi\n{}",
            module.name,
            module_source(module)
        );
    }
    let _ = write!(text, "\n# globals\n{}", globals_stub(&[]));
    text
}

/// The stubs the type checker gets: the `polarion` package and its modules.
pub(crate) fn module_stubs(api: &Api) -> Vec<ModuleStub> {
    let package =
        ModuleStub::new(PACKAGE, package_source(api)).expect("`polarion` is a valid module name");
    let modules = api.modules.iter().map(|module| {
        ModuleStub::new(format!("{PACKAGE}.{}", module.name), module_source(module))
            .expect("module names are identifiers")
    });
    std::iter::once(package).chain(modules).collect()
}

/// The globals of a script (`call`, `try_call`, and its inputs, typed `Any`), star-imported by
/// the type checker.
pub(crate) fn globals_stub(inputs: &[String]) -> String {
    let mut text = String::from(
        r#"from typing import Any

def call(command: str, args: dict[str, Any] | None = None) -> Any:
    """Run a catalog command, e.g. `call("items.get", {"item": "X"})`.

    `command` is the full name (`area.name`), `args` its JSON arguments by their JSON keys
    (e.g. `due-date`). Returns the command's result; a failure raises an exception.
    """
    ...

def try_call(command: str, args: dict[str, Any] | None = None) -> dict[str, Any]:
    """Run a catalog command like `call`, without raising when the command fails.

    Returns `{"ok": True, "result": ...}` on success, or
    `{"ok": False, "error": {"code": ..., "message": ...}}` when the command failed.
    """
    ...
"#,
    );
    if !inputs.is_empty() {
        text.push('\n');
        for input in inputs {
            let _ = writeln!(text, "{input}: Any");
        }
    }
    text
}

/// `polarion/__init__.pyi`: re-exports every module, so that both `import polarion` and
/// `from polarion import items` know them.
fn package_source(api: &Api) -> String {
    let mut text =
        String::from("\"\"\"Polarion: one module per area of the command catalog.\"\"\"\n\n");
    for module in &api.modules {
        let _ = writeln!(text, "from . import {0} as {0}", module.name);
    }
    text
}

/// `polarion/<module>.pyi`: one function per command.
fn module_source(module: &Module) -> String {
    let shadowed: Vec<&str> = TYPE_NAMES
        .iter()
        .copied()
        .filter(|name| module.functions.iter().any(|f| f.name == *name))
        .collect();
    let mut text = String::new();
    if let Some((_, doc)) = polarion_commands::AREAS
        .iter()
        .find(|(area, _)| *area == module.area)
    {
        let _ = writeln!(text, "{}\n", docstring(doc, ""));
    }
    text.push_str("from typing import Any, Literal\n");
    if !shadowed.is_empty() {
        text.push_str("import builtins\n");
    }
    for function in &module.functions {
        text.push('\n');
        function_source(&mut text, function, &shadowed);
    }
    text
}

/// One `def`: its signature, then its docstring.
fn function_source(text: &mut String, function: &Function, shadowed: &[&str]) {
    let _ = writeln!(text, "def {}:", signature(function, shadowed));
    let mut doc = function.doc.trim().to_owned();
    let documented: Vec<_> = function
        .params
        .iter()
        .filter(|p| !p.doc.is_empty())
        .collect();
    if !documented.is_empty() {
        doc.push_str("\n\nArgs:");
        for param in documented {
            let _ = write!(
                doc,
                "\n    {}: {}",
                param.name,
                param.doc.replace('\n', "\n        ")
            );
        }
    }
    let _ = write!(doc, "\n\nCommand: `{}`", function.command);
    let _ = writeln!(text, "{}\n    ...", docstring(&doc, "    "));
}

/// `name(params) -> returns`: the positional parameters, then `*` and the keyword-only ones.
fn signature(function: &Function, shadowed: &[&str]) -> String {
    let mut params = Vec::new();
    let mut star = false;
    for param in &function.params {
        if !param.positional && !star {
            params.push("*".to_owned());
            star = true;
        }
        let ty = qualify(&param.py_type, shadowed);
        params.push(if param.required {
            format!("{}: {ty}", param.name)
        } else {
            format!("{}: {ty} = None", param.name)
        });
    }
    format!(
        "{}({}) -> {}",
        function.name,
        params.join(", "),
        qualify(&function.returns, shadowed)
    )
}

/// The functions of `api` as Markdown, for an agent's guide: per module, one line per function
/// with its signature, `(write)` for a write, and its summary.
pub fn function_list(api: &Api) -> String {
    let mut text = String::from("## Functions on this server\n\n");
    if api.modules.is_empty() {
        text.push_str("No command can be called from a script on this server.\n");
        return text;
    }
    text.push_str(
        "Every function a script can call here, by module (`from polarion import <module>`); \
         the parameters before `*` are positional, `= None` marks an optional one. \
         `call(\"<area>.<command>\", {...})` takes the same commands by their catalog names.\n",
    );
    for module in &api.modules {
        let _ = write!(text, "\n### `{}`\n\n", module.name);
        for function in &module.functions {
            let summary = function.summary.trim();
            let summary = summary.strip_suffix('.').unwrap_or(summary);
            let _ = write!(text, "- `{}.{}`", module.name, signature(function, &[]));
            if function.write {
                text.push_str(" (write)");
            }
            if !summary.is_empty() {
                let _ = write!(text, ": {summary}");
            }
            text.push('\n');
        }
    }
    text
}

/// A `"""` docstring, its lines indented by `indent`.
fn docstring(doc: &str, indent: &str) -> String {
    let escaped = doc.trim().replace('\\', "\\\\").replace('"', "\\\"");
    let body: Vec<String> = escaped
        .lines()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                format!("{indent}{}", line.trim_end())
            }
        })
        .collect();
    let body = body.join("\n");
    let body = body.strip_prefix(indent).unwrap_or(&body);
    if body.contains('\n') {
        format!("{indent}\"\"\"{body}\n{indent}\"\"\"")
    } else {
        format!("{indent}\"\"\"{body}\"\"\"")
    }
}

/// A type with the `shadowed` names (outside string literals) as `builtins.<name>`.
fn qualify(ty: &str, shadowed: &[&str]) -> String {
    if shadowed.is_empty() {
        return ty.to_owned();
    }
    let mut out = String::with_capacity(ty.len());
    let mut chars = ty.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c == '\'' || c == '"' {
            // A literal: copied as it is, escapes included.
            out.push(c);
            while let Some((_, d)) = chars.next() {
                out.push(d);
                if d == '\\' {
                    if let Some((_, e)) = chars.next() {
                        out.push(e);
                    }
                } else if d == c {
                    break;
                }
            }
        } else if c == '_' || c.is_ascii_alphabetic() {
            let mut end = start + c.len_utf8();
            while let Some(&(i, d)) = chars.peek() {
                if d == '_' || d == '.' || d.is_ascii_alphanumeric() {
                    end = i + d.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            let word = &ty[start..end];
            if shadowed.contains(&word) {
                out.push_str("builtins.");
            }
            out.push_str(word);
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use monty_type_checking::{SourceFile, TypeCheckContext, TypeChecker};
    use monty_types::TypeCheckingConfig;

    use super::*;

    /// The diagnostics of `script` against the stubs of `api`, or `None`.
    fn check(api: &Api, script: &str) -> Option<String> {
        check_as(api, script, "main.py")
    }

    fn check_as(api: &Api, script: &str, path: &str) -> Option<String> {
        let globals = globals_stub(&["data".into()]);
        let globals = SourceFile::new(&globals, "globals.pyi");
        let module_stubs = module_stubs(api);
        let context = TypeCheckContext {
            stubs: Some(&globals),
            module_stubs: &module_stubs,
            prelude: "",
        };
        let mut checker = TypeChecker::default();
        checker
            .run_with(
                &SourceFile::new(script, path),
                &context,
                TypeCheckingConfig::default(),
            )
            .expect("the type checker runs")
            .map(|diagnostics| diagnostics.to_string())
    }

    #[test]
    fn the_function_list_has_every_function_once_as_the_stubs_type_it() {
        let commands: Vec<String> = ["items.get", "items.update", "projects.list", "wiki.get"]
            .map(String::from)
            .to_vec();
        let api = Api::new(Some(&commands));
        let list = function_list(&api);
        let stubs = stubs(&api);
        let lines: Vec<&str> = list.lines().filter(|l| l.starts_with("- `")).collect();
        assert_eq!(lines.len(), commands.len(), "{list}");
        for module in &api.modules {
            assert!(list.contains(&format!("### `{}`", module.name)), "{list}");
            for function in &module.functions {
                let signature = signature(function, &[]);
                let entry = format!("- `{}.{signature}`", module.name);
                let found: Vec<_> = lines.iter().filter(|l| l.starts_with(&entry)).collect();
                assert_eq!(found.len(), 1, "{entry} in {list}");
                assert_eq!(found[0].contains("(write)"), function.write, "{}", found[0]);
                assert!(!found[0].contains("Modifies data"), "{}", found[0]);
                // The stubs type the same signature (`projects.list` shadows `list` there).
                let shadowed: Vec<&str> = TYPE_NAMES
                    .iter()
                    .copied()
                    .filter(|n| module.functions.iter().any(|f| f.name == *n))
                    .collect();
                let def = format!("def {}:", super::signature(function, &shadowed));
                assert!(stubs.contains(&def), "{def}");
            }
        }
        assert!(list.contains("- `items.update(item: str, *"), "{list}");
        assert!(!list.contains("items.query("), "{list}");
        assert!(function_list(&Api::new(Some(&[]))).contains("No command can be called"));
    }

    #[test]
    fn a_script_using_the_modules_and_globals_checks_clean() {
        let api = Api::new(None);
        let script = r#"
from typing import Any
import polarion
from polarion import items, projects

item = items.get("X")
title: Any = item.get("title")
found = items.query(query="type:task", all=True)
for one in found:
    print(one["id"])
n: int = items.count("type:task")
more = items.get("X", fields=["title", "status"], custom=["c"])
links = items.back_links("X")
again = polarion.items.get(item="Y")
everything: list[dict[str, Any]] = projects.list()
raw = call("items.get", {"item": "X"})
outcome = try_call("items.get", {"item": "X"})
if outcome["ok"]:
    print(outcome["result"])
print(data)
"#;
        assert_eq!(check(&api, script), None);
    }

    #[test]
    fn wrong_names_and_types_are_reported() {
        let api = Api::new(None);
        let typo = check(&api, "from polarion import items\nitems.get(itme=\"X\")\n");
        assert!(typo.is_some_and(|d| d.contains("itme")));
        let wrong = check(
            &api,
            "from polarion import items\nitems.query(limit=\"ten\")\n",
        );
        assert!(wrong.is_some(), "a str for an int");
        let positional = check(
            &api,
            "from polarion import items\nitems.get(\"X\", \"Y\")\n",
        );
        assert!(positional.is_some(), "a second positional argument");
        let missing = check(&api, "from polarion import items\nitems.get()\n");
        assert!(missing.is_some(), "the required item");
        // `projects.list` returns a list, though the module defines `list`.
        let shadowed = check(
            &api,
            "from polarion import projects\nn: int = projects.list()\n",
        );
        assert!(shadowed.is_some_and(|d| d.contains("list")));
        let unknown = check(
            &api,
            "from polarion import items\nitems.no_such_command()\n",
        );
        assert!(unknown.is_some());
        let session = check(&api, "from polarion import session\n");
        assert!(session.is_some(), "session is not a module");
    }

    #[test]
    fn every_module_stub_checks_clean() {
        let api = Api::new(None);
        let mut imports = String::from("import polarion\n");
        for module in &api.modules {
            let _ = writeln!(
                imports,
                "from polarion import {0}\nimport polarion.{0}",
                module.name
            );
            let _ = writeln!(imports, "print({0}, polarion.{0})", module.name);
            // Each stub checked as a file of its own reports what is wrong inside it.
            let path = format!("check_{}.pyi", module.name);
            assert_eq!(
                check_as(&api, &module_source(module), &path),
                None,
                "{}",
                module.name
            );
        }
        assert_eq!(check(&api, &imports), None);
    }

    #[test]
    fn the_stubs_text_has_every_module_and_the_globals() {
        let api = Api::new(None);
        let text = stubs(&api);
        assert!(text.starts_with("# polarion/__init__.pyi\n"));
        for module in &api.modules {
            assert!(text.contains(&format!("\n# polarion/{}.pyi\n", module.name)));
        }
        assert!(text.contains("\n# globals\nfrom typing import Any\n"));
        assert!(text.contains("def try_call("));
        assert!(text.contains("def get(item: str, *, fields: str | list[str] | None = None"));
        assert!(
            text.contains("def list(*, project: str | None = None, global_: bool | None = None)")
        );
        assert!(text.contains("-> builtins.list[dict[str, Any]]:"));
    }

    #[test]
    fn globals_declare_the_inputs() {
        let text = globals_stub(&["a".into(), "rows".into()]);
        assert!(text.ends_with("\na: Any\nrows: Any\n"));
        assert!(!globals_stub(&[]).contains(": Any\n\n"));
    }

    #[test]
    fn docstrings_and_types_are_escaped() {
        assert_eq!(
            docstring("say \"hi\" \\ there", ""),
            r#""""say \"hi\" \\ there""""#
        );
        assert_eq!(
            docstring("first\n\nsecond", "    "),
            "    \"\"\"first\n\n    second\n    \"\"\""
        );
        assert_eq!(
            qualify(
                "list[dict[str, Any]] | Literal['list', 'a\\'list'] | None",
                &["list"]
            ),
            "builtins.list[dict[str, Any]] | Literal['list', 'a\\'list'] | None"
        );
        assert_eq!(
            qualify("listing | list", &["list"]),
            "listing | builtins.list"
        );
    }
}
