//! The grammars fenced code is highlighted with ([`Syntaxes`]): syntect's defaults, or the
//! defaults plus custom Sublime Text grammars (`.sublime-syntax`, feature `custom-syntaxes`).
//!
//! Loading reads no file: the caller passes the files' names and contents. It builds a syntax
//! set once (the defaults plus the custom grammars, linked, so a custom grammar can `include`,
//! `push` or `embed` a built-in one by scope), about 150 ms; a front end loads it once per
//! process and clones the handle (syntect interns scope names process-wide, so loading again and
//! again grows that table).

use std::sync::Arc;

/// The syntaxes fenced code is highlighted with: syntect's defaults ([`Syntaxes::default`]), or
/// the defaults plus custom `.sublime-syntax` grammars ([`Syntaxes::with_sublime_syntaxes`]).
///
/// Cheap to clone (an [`Arc`]). Two values are equal when both are the defaults or both are the
/// same load: two loads of the same files are not equal.
///
/// A fence name (the first word of the info string, case-insensitive) is looked up in the
/// custom grammars first, by their file extensions (`file_extensions` and
/// `hidden_file_extensions`) and then by their names, so a custom grammar wins the names it
/// lists, also names of built-in grammars (`ts`, `bash`), but not `math` and `mermaid`, whose
/// blocks are formulas and diagrams. Otherwise the built-in aliases (`c#`,
/// `shell`, `yml`, ...) and grammars apply, as without custom grammars: an alias always means a
/// built-in grammar, even when a custom one claims its target. Built-in languages are
/// highlighted exactly as without custom grammars, and so are the languages built-in grammars
/// embed (JavaScript in HTML), even when a custom grammar claims their names.
#[derive(Clone, Default)]
pub struct Syntaxes(Option<Arc<Custom>>);

/// Custom grammars, linked with the defaults.
#[cfg(feature = "custom-syntaxes")]
pub(crate) struct Custom {
    /// The defaults, then the custom grammars in the order given.
    pub(crate) set: syntect::parsing::SyntaxSet,
    /// The index in `set` of each fence name the custom grammars claim (lowercase).
    names: std::collections::BTreeMap<String, usize>,
}

/// Without the feature there are no custom grammars.
#[cfg(not(feature = "custom-syntaxes"))]
pub(crate) enum Custom {}

/// Why custom grammars could not be loaded. Each error names the file it is about (as given).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SyntaxError {
    /// Not a grammar syntect can load: YAML, a regular expression or a scope it cannot parse, a
    /// missing key, no `main` context (Sublime Text 4 grammars that `extends` another one), or
    /// contexts that include each other in a cycle (on which syntect would never stop matching).
    #[error("{file}: {message}")]
    Invalid { file: String, message: String },
    /// The grammar refers to a context or a syntax (by scope or file) that is not loaded, in an
    /// `include`, `push`, `set`, `embed` or `with_prototype`.
    #[error("{file}: {message}")]
    Unlinked { file: String, message: String },
    /// Two custom grammars claim the same fence name.
    #[error("{} and {} both claim the fence name `{name}`", .files.0, .files.1)]
    Duplicate {
        name: String,
        files: (String, String),
    },
    /// Built without the `custom-syntaxes` feature.
    #[error("custom syntaxes need the `custom-syntaxes` feature")]
    Disabled,
}

impl Syntaxes {
    /// The defaults plus the grammars of `files`: (file name for messages, the
    /// `.sublime-syntax` text). No files: the defaults.
    ///
    /// - Needs the `custom-syntaxes` feature, else [`SyntaxError::Disabled`].
    /// - A grammar's fence names are its file extensions and, when it is a single word, its name
    ///   (without one, the file name without `.sublime-syntax`), except `math` and `mermaid`.
    /// - Refused: a file syntect cannot load or an include cycle ([`SyntaxError::Invalid`]), a
    ///   reference to a context or syntax that is not loaded ([`SyntaxError::Unlinked`]; syntect
    ///   would skip the rules or highlight embedded code as plain text), two grammars claiming
    ///   one fence name ([`SyntaxError::Duplicate`]).
    /// - Not supported by syntect: `extends` (refused, as there is no `main`), `branch_point`
    ///   and `fail` (ignored), TextMate grammars (`.tmLanguage`; Sublime Text converts them).
    pub fn with_sublime_syntaxes<'a>(
        files: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Syntaxes, SyntaxError> {
        #[cfg(feature = "custom-syntaxes")]
        {
            load::load(files.into_iter().collect())
        }
        #[cfg(not(feature = "custom-syntaxes"))]
        {
            let _ = files;
            Err(SyntaxError::Disabled)
        }
    }

    /// The fence names the custom grammars add: their file extensions and single-word names,
    /// lowercase, sorted, each once, without `math` and `mermaid`. Empty for the defaults.
    pub fn custom_languages(&self) -> Vec<String> {
        match self.custom() {
            #[cfg(feature = "custom-syntaxes")]
            Some(custom) => custom.names.keys().cloned().collect(),
            #[cfg(not(feature = "custom-syntaxes"))]
            Some(custom) => match *custom {},
            None => Vec::new(),
        }
    }

    /// The custom grammars, if any.
    pub(crate) fn custom(&self) -> Option<&Custom> {
        self.0.as_deref()
    }
}

#[cfg(feature = "custom-syntaxes")]
impl Custom {
    /// The custom grammar `lang` (lowercase) names, as an index in [`Custom::set`].
    pub(crate) fn find(&self, lang: &str) -> Option<usize> {
        self.names.get(lang).copied()
    }
}

impl PartialEq for Syntaxes {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for Syntaxes {}

impl std::fmt::Debug for Syntaxes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.is_none() {
            return f.write_str("Syntaxes(built-in)");
        }
        f.debug_tuple("Syntaxes")
            .field(&self.custom_languages())
            .finish()
    }
}

#[cfg(feature = "custom-syntaxes")]
mod load {
    use std::collections::{BTreeMap, BTreeSet};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::Path;
    use std::sync::{Arc, LazyLock};

    use syntect::parsing::syntax_definition::{ContextReference, MatchOperation, Pattern};
    use syntect::parsing::{SyntaxDefinition, SyntaxSet};

    use super::{Custom, SyntaxError, Syntaxes};

    /// What `find_unlinked_contexts` reports for the defaults alone: not the custom grammars'
    /// fault.
    static DEFAULT_UNLINKED: LazyLock<BTreeSet<String>> =
        LazyLock::new(|| SyntaxSet::load_defaults_newlines().find_unlinked_contexts());

    /// Fence names whose code is never highlighted: a `math` block is a formula, a `mermaid`
    /// block a diagram (or plain code when it is not rendered).
    const RESERVED: [&str; 2] = ["math", "mermaid"];

    /// The fence names a grammar claims: its extensions and its name if that is one word, all
    /// lowercase, except the [`RESERVED`] ones.
    fn fence_names(definition: &SyntaxDefinition) -> BTreeSet<String> {
        definition
            .file_extensions
            .iter()
            .chain([&definition.name])
            .filter(|name| !name.is_empty() && !name.contains(char::is_whitespace))
            .map(|name| name.to_ascii_lowercase())
            .filter(|name| !RESERVED.contains(&name.as_str()))
            .collect()
    }

    /// The message of a panic.
    fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
        let what = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        format!("the grammar loader failed: {what}")
    }

    pub(super) fn load(files: Vec<(&str, &str)>) -> Result<Syntaxes, SyntaxError> {
        if files.is_empty() {
            return Ok(Syntaxes::default());
        }
        let mut definitions = Vec::with_capacity(files.len());
        for (file, text) in &files {
            let invalid = |message: String| SyntaxError::Invalid {
                file: (*file).to_owned(),
                message,
            };
            let stem = Path::new(file)
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.strip_suffix(".sublime-syntax").unwrap_or(name));
            // The grammars expect line ends (`lines_include_newline`), as the defaults do
            // (`load_defaults_newlines`) and as the highlighter passes them.
            let definition = catch_unwind(|| SyntaxDefinition::load_from_str(text, true, stem))
                .map_err(|panic| invalid(panic_message(&*panic)))?
                .map_err(|e| invalid(e.to_string()))?;
            definitions.push(definition);
        }

        let mut names: BTreeMap<String, usize> = BTreeMap::new();
        let mut claimed: BTreeMap<String, usize> = BTreeMap::new();
        let mut builder = SyntaxSet::load_defaults_newlines().into_builder();
        let built_in = builder.syntaxes().len();
        for (i, definition) in definitions.iter().enumerate() {
            for name in fence_names(definition) {
                if let Some(&before) = claimed.get(&name) {
                    return Err(SyntaxError::Duplicate {
                        name,
                        files: (files[before].0.to_owned(), files[i].0.to_owned()),
                    });
                }
                claimed.insert(name.clone(), i);
                names.insert(name, built_in + i);
            }
        }
        // Each grammar's prefix of `find_unlinked_contexts` messages, to name its file.
        let prefixes: Vec<String> = definitions
            .iter()
            .map(|d| format!("Syntax '{}' with scope '{}' ", d.name, d.scope))
            .collect();
        for definition in definitions {
            builder.add(definition);
        }
        let file_names: Vec<&str> = files.iter().map(|(f, _)| *f).collect();
        check_references(builder.syntaxes(), built_in, &file_names)?;
        let set = catch_unwind(AssertUnwindSafe(|| builder.build())).map_err(|panic| {
            SyntaxError::Invalid {
                file: files.iter().map(|(f, _)| *f).collect::<Vec<_>>().join(", "),
                message: panic_message(&*panic),
            }
        })?;
        // syntect's own check of `push`/`set` targets, after linking: `check_references` should
        // have found them all, unless its model of the linker misses a case.
        let unlinked = set.find_unlinked_contexts();
        if let Some(message) = unlinked.difference(&DEFAULT_UNLINKED).next() {
            let i = prefixes
                .iter()
                .position(|p| message.starts_with(p.as_str()))
                .unwrap_or(0);
            return Err(SyntaxError::Unlinked {
                file: files[i].0.to_owned(),
                message: message.clone(),
            });
        }
        Ok(Syntaxes(Some(Arc::new(Custom { set, names }))))
    }

    /// Where a reference leads, as syntect's linker (`SyntaxSetBuilder::build`) resolves it.
    enum Target<'a> {
        /// A context of `all[syntax]`.
        Context { syntax: usize, context: &'a str },
        /// Already linked: a reference of a built-in grammar, to a built-in context.
        Linked,
        /// Nothing: syntect skips an `include` of it, links an `embed` of it to Plain Text and
        /// leaves a `push` or `set` unlinked.
        Missing,
    }

    /// The target of `reference` in a context of `all[at]`. By scope or file the last syntax with
    /// that scope or name counts, as for syntect, even when it lacks the context named.
    fn target<'a>(
        all: &'a [SyntaxDefinition],
        at: usize,
        reference: &ContextReference,
    ) -> Target<'a> {
        let in_syntax = |syntax: usize, context: &str| {
            all[syntax]
                .contexts
                .get_key_value(context)
                .map_or(Target::Missing, |(context, _)| Target::Context {
                    syntax,
                    context: context.as_str(),
                })
        };
        let by = |sub_context: &Option<String>, found: Option<usize>| {
            found.map_or(Target::Missing, |syntax| {
                in_syntax(syntax, sub_context.as_deref().unwrap_or("main"))
            })
        };
        match reference {
            ContextReference::Named { 0: name, .. } | ContextReference::Inline { 0: name, .. } => {
                in_syntax(
                    at,
                    if name == "$top_level_main" {
                        "main"
                    } else {
                        name
                    },
                )
            }
            ContextReference::ByScope {
                scope, sub_context, ..
            } => by(sub_context, all.iter().rposition(|s| s.scope == *scope)),
            ContextReference::File {
                name, sub_context, ..
            } => by(sub_context, all.iter().rposition(|s| s.name == *name)),
            _ => Target::Linked,
        }
    }

    /// A reference as a grammar writes it.
    fn written(reference: &ContextReference) -> String {
        let with_sub = |base: String, sub_context: &Option<String>| match sub_context {
            Some(sub) => format!("{base}#{sub}"),
            None => base,
        };
        match reference {
            ContextReference::Named { 0: name, .. } | ContextReference::Inline { 0: name, .. } => {
                name.clone()
            }
            ContextReference::ByScope {
                scope, sub_context, ..
            } => with_sub(format!("scope:{scope}"), sub_context),
            ContextReference::File {
                name, sub_context, ..
            } => with_sub(format!("{name}.sublime-syntax"), sub_context),
            other => format!("{other:?}"),
        }
    }

    /// Refuses what syntect would accept and then get wrong, in the custom grammars
    /// (`all[built_in..]`, named by `files`):
    ///
    /// - A reference to a context or a syntax that is not loaded ([`SyntaxError::Unlinked`]):
    ///   syntect skips such an `include` and highlights an `embed` of it as plain text, without
    ///   a word, and `find_unlinked_contexts` only looks at `push` and `set`.
    /// - A cycle of `include`s ([`SyntaxError::Invalid`], an error in Sublime Text too): syntect
    ///   follows includes without looking back, so matching a context on the cycle never ends and
    ///   grows memory until the process dies; no time limit can stop it.
    ///
    /// Only includes between custom contexts can form a cycle: the built-in grammars' includes
    /// are linked already and lead to built-in contexts only (a test checks this), and the
    /// built-in grammars have no cycle.
    fn check_references(
        all: &[SyntaxDefinition],
        built_in: usize,
        files: &[&str],
    ) -> Result<(), SyntaxError> {
        // The includes between custom contexts, by context, in a fixed order.
        let mut includes: BTreeMap<(usize, &str), Vec<(usize, &str)>> = BTreeMap::new();
        for (syntax, definition) in all.iter().enumerate().skip(built_in) {
            let file = files[syntax - built_in];
            let mut contexts: Vec<_> = definition.contexts.iter().collect();
            contexts.sort_unstable_by_key(|(name, _)| name.as_str());
            for (name, context) in contexts {
                let edges = includes.entry((syntax, name.as_str())).or_default();
                for pattern in &context.patterns {
                    let (references, include) = match pattern {
                        Pattern::Include(reference) => (vec![reference], true),
                        Pattern::Match(pattern) => {
                            let mut references: Vec<&ContextReference> = match &pattern.operation {
                                MatchOperation::Push(to) | MatchOperation::Set(to) => {
                                    to.iter().collect()
                                }
                                _ => Vec::new(),
                            };
                            references.extend(&pattern.with_prototype);
                            (references, false)
                        }
                    };
                    for reference in references {
                        match target(all, syntax, reference) {
                            Target::Missing => {
                                return Err(SyntaxError::Unlinked {
                                    file: file.to_owned(),
                                    message: format!(
                                        "context `{name}` refers to `{}`, which is not loaded",
                                        written(reference)
                                    ),
                                });
                            }
                            Target::Context {
                                syntax: to,
                                context,
                            } if include && to >= built_in => {
                                edges.push((to, context));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if let Some(cycle) = include_cycle(&includes) {
            let (syntax, _) = cycle[0];
            let label = |&(at, context): &(usize, &str)| {
                if at == syntax {
                    context.to_owned()
                } else {
                    format!("{}#{context}", files[at - built_in])
                }
            };
            return Err(SyntaxError::Invalid {
                file: files[syntax - built_in].to_owned(),
                message: format!(
                    "the includes form a cycle: {}",
                    cycle.iter().map(label).collect::<Vec<_>>().join(" -> ")
                ),
            });
        }
        Ok(())
    }

    /// A cycle of `includes` (a context, the contexts it includes up to that context again), if
    /// there is one: a depth-first search without recursion, as grammars may be deep.
    fn include_cycle<'a>(
        includes: &BTreeMap<(usize, &'a str), Vec<(usize, &'a str)>>,
    ) -> Option<Vec<(usize, &'a str)>> {
        /// A context the search has reached (one it has not reached is absent).
        enum Seen {
            /// On the current path.
            OnPath,
            /// Searched: no cycle passes it.
            Done,
        }
        let mut seen: BTreeMap<(usize, &str), Seen> = BTreeMap::new();
        for &start in includes.keys() {
            if seen.contains_key(&start) {
                continue;
            }
            // The path from `start`, each context with the index of its next include.
            let mut path: Vec<((usize, &str), usize)> = vec![(start, 0)];
            seen.insert(start, Seen::OnPath);
            while let Some((node, next)) = path.last_mut() {
                let Some(&to) = includes.get(node).and_then(|edges| edges.get(*next)) else {
                    seen.insert(*node, Seen::Done);
                    path.pop();
                    continue;
                };
                *next += 1;
                match seen.get(&to) {
                    Some(Seen::Done) => {}
                    Some(Seen::OnPath) => {
                        let from = path.iter().position(|(n, _)| *n == to).unwrap_or(0);
                        let mut cycle: Vec<_> = path[from..].iter().map(|(n, _)| *n).collect();
                        cycle.push(to);
                        return Some(cycle);
                    }
                    None => {
                        seen.insert(to, Seen::OnPath);
                        path.push((to, 0));
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn handles_compare_by_identity_and_cross_threads() {
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<Syntaxes>();
        assert_eq!(Syntaxes::default(), Syntaxes::default());
        assert!(Syntaxes::default().custom_languages().is_empty());
        assert_eq!(format!("{:?}", Syntaxes::default()), "Syntaxes(built-in)");
        // No files: the defaults, whatever the build.
        assert_eq!(
            Syntaxes::with_sublime_syntaxes([]).ok(),
            cfg!(feature = "custom-syntaxes").then(Syntaxes::default)
        );
    }

    #[cfg(not(feature = "custom-syntaxes"))]
    #[test]
    fn without_the_feature_grammars_are_refused() {
        let e = Syntaxes::with_sublime_syntaxes([("d2.sublime-syntax", fixture::D2)]).unwrap_err();
        assert!(matches!(e, SyntaxError::Disabled), "{e:?}");
        assert!(e.to_string().contains("`custom-syntaxes`"), "{e}");
        // The options still work, highlighting or not.
        let html = crate::to_html("```rust\nfn x() {}\n```", &crate::ToHtmlOptions::default());
        assert_eq!(
            html.contains("<span style=\"color:"),
            cfg!(feature = "highlight"),
            "{html}"
        );
    }

    /// The grammars of `tests/fixtures/syntaxes`.
    pub(crate) mod fixture {
        pub(crate) const D2: &str = include_str!("../tests/fixtures/syntaxes/d2.sublime-syntax");
        #[cfg(feature = "custom-syntaxes")]
        pub(crate) const SHELLISH: &str =
            include_str!("../tests/fixtures/syntaxes/shellish.sublime-syntax");
        #[cfg(feature = "custom-syntaxes")]
        pub(crate) const BAD_REGEX: &str =
            include_str!("../tests/fixtures/syntaxes/bad-regex.sublime-syntax");
        #[cfg(feature = "custom-syntaxes")]
        pub(crate) const EXTENDS: &str =
            include_str!("../tests/fixtures/syntaxes/extends.sublime-syntax");
        #[cfg(feature = "custom-syntaxes")]
        pub(crate) const UNLINKED: &str =
            include_str!("../tests/fixtures/syntaxes/unlinked.sublime-syntax");
        #[cfg(feature = "custom-syntaxes")]
        pub(crate) const UNLINKED_INCLUDE: &str =
            include_str!("../tests/fixtures/syntaxes/unlinked-include.sublime-syntax");
        #[cfg(feature = "custom-syntaxes")]
        pub(crate) const UNLINKED_EMBED: &str =
            include_str!("../tests/fixtures/syntaxes/unlinked-embed.sublime-syntax");
        #[cfg(feature = "custom-syntaxes")]
        pub(crate) const INCLUDE_CYCLE: &str =
            include_str!("../tests/fixtures/syntaxes/include-cycle.sublime-syntax");
        #[cfg(feature = "custom-syntaxes")]
        pub(crate) const DUP_A: &str =
            include_str!("../tests/fixtures/syntaxes/dup-a.sublime-syntax");
        #[cfg(feature = "custom-syntaxes")]
        pub(crate) const DUP_B: &str =
            include_str!("../tests/fixtures/syntaxes/dup-b.sublime-syntax");
    }

    #[cfg(feature = "custom-syntaxes")]
    mod loading {
        use super::*;

        /// The d2 and shellish grammars.
        pub(crate) fn custom() -> Syntaxes {
            Syntaxes::with_sublime_syntaxes([
                ("d2.sublime-syntax", fixture::D2),
                ("shellish.sublime-syntax", fixture::SHELLISH),
            ])
            .unwrap()
        }

        #[test]
        fn fence_names_are_extensions_and_single_word_names() {
            let syntaxes = custom();
            // `D2 Diagram` is no fence word; `hidden_file_extensions` count.
            assert_eq!(
                syntaxes.custom_languages(),
                ["bash", "d2", "d2lang", "shellish"]
            );
            assert_eq!(
                format!("{syntaxes:?}"),
                r#"Syntaxes(["bash", "d2", "d2lang", "shellish"])"#
            );
            // Without a name, the file's.
            let unnamed = Syntaxes::with_sublime_syntaxes([(
                "dir/Pikchr.sublime-syntax",
                "scope: source.pikchr\ncontexts:\n  main:\n    - match: x\n      scope: keyword.x\n",
            )])
            .unwrap();
            assert_eq!(unnamed.custom_languages(), ["pikchr"]);
        }

        #[test]
        fn loads_are_equal_only_to_themselves() {
            let a = custom();
            assert_eq!(a, a.clone());
            assert_ne!(a, custom());
            assert_ne!(a, Syntaxes::default());
        }

        #[test]
        fn each_error_names_its_file() {
            let load = |files: &[(&'static str, &'static str)]| {
                Syntaxes::with_sublime_syntaxes(files.iter().copied()).unwrap_err()
            };
            let d2 = ("d2.sublime-syntax", fixture::D2);
            for (file, text, why) in [
                ("bad-regex.sublime-syntax", fixture::BAD_REGEX, "regex"),
                (
                    "extends.sublime-syntax",
                    fixture::EXTENDS,
                    "'main' is missing",
                ),
                ("yaml.sublime-syntax", "name: [", "YAML"),
                ("empty.sublime-syntax", "", "at least one YAML document"),
                ("scope.sublime-syntax", "name: x\ncontexts: {}\n", "scope"),
            ] {
                let e = load(&[d2, (file, text)]);
                assert!(
                    matches!(&e, SyntaxError::Invalid { file: f, message } if f == file && message.contains(why)),
                    "{file}: {e:?}"
                );
                assert!(e.to_string().starts_with(&format!("{file}: ")), "{e}");
            }
            let e = load(&[d2, ("unlinked.sublime-syntax", fixture::UNLINKED)]);
            assert!(
                matches!(&e, SyntaxError::Unlinked { file, message }
                    if file == "unlinked.sublime-syntax" && message.contains("source.nope")),
                "{e:?}"
            );
            let e = load(&[
                ("dup-a.sublime-syntax", fixture::DUP_A),
                d2,
                ("dup-b.sublime-syntax", fixture::DUP_B),
            ]);
            assert!(
                matches!(&e, SyntaxError::Duplicate { name, files }
                    if name == "dup" && files.0 == "dup-a.sublime-syntax" && files.1 == "dup-b.sublime-syntax"),
                "{e:?}"
            );
            assert_eq!(
                e.to_string(),
                "dup-a.sublime-syntax and dup-b.sublime-syntax both claim the fence name `dup`"
            );
            // A grammar claiming a built-in name is no duplicate.
            custom();
        }

        /// A grammar of `name` with the contexts of `contexts` (YAML).
        fn grammar(name: &str, contexts: &str) -> String {
            format!("name: {name}\nscope: source.{name}\ncontexts:\n{contexts}")
        }

        #[test]
        fn every_reference_must_be_loaded() {
            let load =
                |files: &[(&str, &str)]| Syntaxes::with_sublime_syntaxes(files.iter().copied());
            let unlinked = |files: &[(&str, &str)], file: &str, reference: &str| {
                let e = load(files).unwrap_err();
                assert!(
                    matches!(&e, SyntaxError::Unlinked { file: f, message }
                        if f == file && message.contains(&format!("`{reference}`"))),
                    "{reference}: {e:?}"
                );
            };
            // syntect's own check does not look at includes and embeds.
            unlinked(
                &[("unlinked-include.sublime-syntax", fixture::UNLINKED_INCLUDE)],
                "unlinked-include.sublime-syntax",
                "commnets",
            );
            unlinked(
                &[("unlinked-embed.sublime-syntax", fixture::UNLINKED_EMBED)],
                "unlinked-embed.sublime-syntax",
                "scope:source.nope",
            );
            for (reference, contexts) in [
                (
                    "scope:source.typo",
                    "  main:\n    - include: scope:source.typo\n",
                ),
                // The grammar of the scope is loaded, the context is not.
                (
                    "scope:source.js#nope",
                    "  main:\n    - include: scope:source.js#nope\n",
                ),
                (
                    "Nope.sublime-syntax",
                    "  main:\n    - include: Packages/x/Nope.sublime-syntax\n",
                ),
                (
                    "nope",
                    "  main:\n    - match: a\n      push: main\n      with_prototype:\n        - include: nope\n",
                ),
                ("nope", "  main:\n    - match: a\n      set: [main, nope]\n"),
            ] {
                let text = grammar("x", contexts);
                unlinked(
                    &[("x.sublime-syntax", &text)],
                    "x.sublime-syntax",
                    reference,
                );
            }
            // Built-in grammars and contexts, by scope or file, and the other custom grammars.
            let other = grammar(
                "other",
                "  main:\n    - include: scope:source.js#comments\n",
            );
            let text = grammar(
                "x",
                "  main:\n    - include: scope:source.js\n    \
                 - include: Packages/JavaScript/JavaScript.sublime-syntax\n    \
                 - include: scope:source.other\n    - match: a\n      push: $top_level_main\n",
            );
            load(&[("x.sublime-syntax", &text), ("o.sublime-syntax", &other)]).unwrap();
        }

        #[test]
        fn include_cycles_are_refused() {
            let cycle = |files: &[(&str, &str)], file: &str, path: &str| {
                let e = Syntaxes::with_sublime_syntaxes(files.iter().copied()).unwrap_err();
                assert!(
                    matches!(&e, SyntaxError::Invalid { file: f, message }
                        if f == file && message == &format!("the includes form a cycle: {path}")),
                    "{e:?}"
                );
            };
            cycle(
                &[("include-cycle.sublime-syntax", fixture::INCLUDE_CYCLE)],
                "include-cycle.sublime-syntax",
                "words -> numbers -> words",
            );
            let me = grammar("me", "  main:\n    - include: main\n");
            cycle(
                &[("me.sublime-syntax", &me)],
                "me.sublime-syntax",
                "main -> main",
            );
            // `$top_level_main` is `main`; an inline context is a context too.
            let top = grammar(
                "top",
                "  main:\n    - match: a\n      push: [[{include: $top_level_main}]]\n    - include: x\n  x:\n    - include: $top_level_main\n",
            );
            cycle(
                &[("top.sublime-syntax", &top)],
                "top.sublime-syntax",
                "main -> x -> main",
            );
            // Across grammars, by scope and by file.
            let a = grammar("a", "  main:\n    - include: scope:source.b#inner\n");
            let b = grammar(
                "b",
                "  main: []\n  inner:\n    - include: Packages/A/a.sublime-syntax\n",
            );
            cycle(
                &[
                    ("d2.sublime-syntax", fixture::D2),
                    ("a.sublime-syntax", &a),
                    ("b.sublime-syntax", &b),
                ],
                "a.sublime-syntax",
                "main -> b.sublime-syntax#inner -> main",
            );
            // Including the same context twice, or a context that includes a built-in one
            // (JavaScript includes itself in its own contexts), is no cycle.
            let fine = grammar(
                "fine",
                "  main:\n    - include: x\n    - include: x\n    - include: scope:source.js\n  x:\n    - include: y\n  y: []\n",
            );
            Syntaxes::with_sublime_syntaxes([("fine.sublime-syntax", fine.as_str())]).unwrap();
        }

        /// The built-in grammars' includes are linked, or name a context of their own grammar
        /// that it lacks (MATLAB's `double_quote`), which linking again cannot find either: they
        /// never lead to a custom grammar, which the cycle check takes for granted.
        #[test]
        fn built_in_includes_are_linked() {
            use syntect::parsing::syntax_definition::{ContextReference, Pattern};
            let builder = syntect::parsing::SyntaxSet::load_defaults_newlines().into_builder();
            for syntax in builder.syntaxes() {
                for (name, context) in &syntax.contexts {
                    for pattern in &context.patterns {
                        if let Pattern::Include(reference) = pattern {
                            assert!(
                                matches!(
                                    reference,
                                    ContextReference::Direct { .. }
                                        | ContextReference::Named { .. }
                                        | ContextReference::Inline { .. }
                                ),
                                "{}#{name}: {reference:?}",
                                syntax.name
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn math_and_mermaid_are_never_claimed() {
            let mermaid = "name: Mermaid\nfile_extensions: [mmd, MATH]\nscope: source.mermaid\ncontexts:\n  main: []\n";
            let other = "name: Other\nfile_extensions: [mermaid]\nscope: source.other\ncontexts:\n  main: []\n";
            // Both list `mermaid`, which neither gets: no duplicate.
            let syntaxes = Syntaxes::with_sublime_syntaxes([
                ("mermaid.sublime-syntax", mermaid),
                ("other.sublime-syntax", other),
            ])
            .unwrap();
            assert_eq!(syntaxes.custom_languages(), ["mmd", "other"]);
            let options = crate::ToHtmlOptions {
                syntaxes,
                ..crate::ToHtmlOptions::default()
            };
            let html = crate::to_html("```math\nx^2\n```\n\n```mermaid\nA\n```", &options);
            assert_eq!(
                html,
                crate::to_html(
                    "```math\nx^2\n```\n\n```mermaid\nA\n```",
                    &crate::ToHtmlOptions::default()
                )
            );
        }
    }

    #[cfg(feature = "custom-syntaxes")]
    pub(crate) use loading::custom;
}
