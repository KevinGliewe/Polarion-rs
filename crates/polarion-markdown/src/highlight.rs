//! Syntax highlighting of fenced code (feature `highlight`): syntect's default syntaxes with the
//! `InspiredGitHub` theme, as inline-styled spans. Without the feature code stays plain.
//!
//! What highlighting costs depends on the grammar more than on the code: about a millisecond per
//! kilobyte for most, tens for some (PHP, Lisp, Makefile), up to a few hundred milliseconds for a
//! single line of a few hundred bytes, and up to a second the first time a grammar is used (its
//! patterns are compiled then). So each document has a [`Budget`] of 64 KiB of code and one
//! second of highlighting, checked before each line; code that does not fit, and code with a
//! line longer than 512 bytes, stays plain. Only documents that run into the time limit can
//! come out differently on a faster or slower machine.
//!
//! Custom grammars ([`Syntaxes`], feature `custom-syntaxes`) come from the operator, but the code
//! they highlight does not: within one line only fancy-regex's backtracking limit bounds them,
//! so their lines may be 256 bytes at most.

use std::time::Duration;

use crate::Syntaxes;

/// What one document may still spend on highlighting: a code block that would exceed the bytes
/// stays plain, and once the time is used up the rest of the document does.
#[derive(Debug, Clone)]
// Without the feature nothing is highlighted, so nothing spends it.
#[cfg_attr(not(feature = "highlight"), allow(dead_code))]
pub(crate) struct Budget {
    pub(crate) bytes: usize,
    pub(crate) time: Duration,
}

impl Budget {
    /// Bytes of code highlighted per document at most.
    pub(crate) const BYTES: usize = 64 * 1024;
    /// Time spent highlighting per document at most.
    pub(crate) const TIME: Duration = Duration::from_secs(1);

    /// The budget of a document.
    pub(crate) fn per_document() -> Budget {
        Budget {
            bytes: Self::BYTES,
            time: Self::TIME,
        }
    }
}

/// The content of a `<pre>` for `code` in language `lang`: syntect's spans with the grammar of
/// `syntaxes` that `lang` names, or `None` when the language is unknown or plain text, the code
/// is empty, has a line longer than 512 bytes (256 for a custom grammar) or does not fit the
/// `budget`, or highlighting fails (the caller writes escaped text). Spends from the budget what
/// highlighting took.
#[cfg(feature = "highlight")]
pub(crate) fn highlight(
    lang: &str,
    code: &str,
    syntaxes: &Syntaxes,
    budget: &mut Budget,
) -> Option<String> {
    imp::highlight(lang, code, syntaxes, budget)
}

/// Without the `highlight` feature code is never highlighted.
#[cfg(not(feature = "highlight"))]
pub(crate) fn highlight(
    lang: &str,
    code: &str,
    syntaxes: &Syntaxes,
    budget: &mut Budget,
) -> Option<String> {
    let _ = (lang, code, syntaxes, budget);
    None
}

#[cfg(feature = "highlight")]
mod imp {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::LazyLock;
    use std::time::{Duration, Instant};

    use syntect::easy::HighlightLines;
    use syntect::highlighting::{Theme, ThemeSet};
    use syntect::html::{IncludeBackground, append_highlighted_html_for_styled_line};
    use syntect::parsing::{SyntaxReference, SyntaxSet};
    use syntect::util::LinesWithEndings;

    use super::Budget;
    use crate::Syntaxes;

    /// Code with a longer line stays plain: one line is highlighted at once, and a line this long
    /// can already take more than 100 ms.
    pub(super) const MAX_LINE: usize = 512;

    /// [`MAX_LINE`] for custom grammars, which nobody here has measured.
    #[cfg(feature = "custom-syntaxes")]
    pub(super) const MAX_CUSTOM_LINE: usize = 256;

    static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
    static THEME: LazyLock<Theme> = LazyLock::new(|| {
        let mut themes = ThemeSet::load_defaults();
        themes.themes.remove("InspiredGitHub").unwrap_or_default()
    });

    /// Common fence language names syntect does not resolve by extension or grammar name.
    const ALIASES: [(&str, &str); 11] = [
        ("c#", "cs"),
        ("csharp", "cs"),
        ("c++", "cpp"),
        ("cplusplus", "cpp"),
        ("shell", "sh"),
        ("bash", "sh"),
        ("zsh", "sh"),
        ("console", "sh"),
        ("yml", "yaml"),
        ("node", "js"),
        ("golang", "go"),
    ];

    /// The grammar for `lang`, the set it belongs to and the longest line it highlights.
    struct Grammar<'s> {
        set: &'s SyntaxSet,
        syntax: &'s SyntaxReference,
        max_line: usize,
    }

    /// The grammar `lang` names (case-insensitive): a custom grammar that claims it, else a
    /// built-in one by alias, extension or name; never plain text. Built-in grammars come from
    /// the default set even when custom grammars are loaded, so their output never depends on
    /// them.
    fn syntax<'s>(lang: &str, syntaxes: &'s Syntaxes) -> Option<Grammar<'s>> {
        let lang = lang.to_ascii_lowercase();
        #[cfg(feature = "custom-syntaxes")]
        if let Some(custom) = syntaxes.custom()
            && let Some(index) = custom.find(&lang)
        {
            let syntax = &custom.set.syntaxes()[index];
            return (syntax.name != "Plain Text").then_some(Grammar {
                set: &custom.set,
                syntax,
                max_line: MAX_CUSTOM_LINE,
            });
        }
        #[cfg(not(feature = "custom-syntaxes"))]
        let _ = syntaxes;
        let token = ALIASES
            .iter()
            .find(|(alias, _)| *alias == lang)
            .map_or(lang.as_str(), |(_, to)| to);
        let syntax = SYNTAXES
            .find_syntax_by_token(token)
            .filter(|s| s.name != "Plain Text")?;
        Some(Grammar {
            set: &SYNTAXES,
            syntax,
            max_line: MAX_LINE,
        })
    }

    pub(super) fn highlight(
        lang: &str,
        code: &str,
        syntaxes: &Syntaxes,
        budget: &mut Budget,
    ) -> Option<String> {
        if code.is_empty() || code.len() > budget.bytes || budget.time.is_zero() {
            return None;
        }
        let grammar = syntax(lang, syntaxes)?;
        if code.split('\n').any(|line| line.len() > grammar.max_line) {
            return None;
        }
        let started = Instant::now();
        let deadline = started + budget.time;
        // A bug in syntect or a grammar must not take the conversion down: the code stays plain.
        let spans = catch_unwind(AssertUnwindSafe(|| spans(&grammar, code, deadline)))
            .ok()
            .flatten();
        budget.time = budget.time.saturating_sub(started.elapsed());
        if Instant::now() >= deadline {
            budget.time = Duration::ZERO;
        }
        if spans.is_some() {
            budget.bytes -= code.len();
        }
        spans
    }

    /// The spans, or `None` once `deadline` has passed (checked before each line).
    fn spans(grammar: &Grammar<'_>, code: &str, deadline: Instant) -> Option<String> {
        let mut lines = HighlightLines::new(grammar.syntax, &THEME);
        let mut out = String::with_capacity(code.len() * 4);
        for line in LinesWithEndings::from(code) {
            if Instant::now() >= deadline {
                return None;
            }
            if line.ends_with('\n') {
                let regions = lines.highlight_line(line, grammar.set).ok()?;
                append_highlighted_html_for_styled_line(&regions, IncludeBackground::No, &mut out)
                    .ok()?;
            } else {
                // The grammars expect line ends: highlight the last line with one, then drop it.
                let terminated = format!("{line}\n");
                let mut regions = lines.highlight_line(&terminated, grammar.set).ok()?;
                if let Some((_, text)) = regions.last_mut() {
                    *text = text.strip_suffix('\n').unwrap_or(text);
                }
                regions.retain(|(_, text)| !text.is_empty());
                append_highlighted_html_for_styled_line(&regions, IncludeBackground::No, &mut out)
                    .ok()?;
            }
        }
        Some(out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// With the defaults and a document's whole budget.
        fn highlight(lang: &str, code: &str) -> Option<String> {
            super::highlight(
                lang,
                code,
                &Syntaxes::default(),
                &mut Budget::per_document(),
            )
        }

        /// The default grammar of `lang`.
        fn built_in(lang: &str) -> Option<&'static SyntaxReference> {
            static DEFAULTS: LazyLock<Syntaxes> = LazyLock::new(Syntaxes::default);
            syntax(lang, &DEFAULTS).map(|g| g.syntax)
        }

        #[test]
        fn known_languages_and_aliases() {
            for lang in [
                "rust", "rs", "csharp", "C#", "cs", "c++", "cpp", "bash", "shell", "yml", "yaml",
                "js", "py", "json", "golang", "Python",
            ] {
                assert!(built_in(lang).is_some(), "{lang}");
            }
            for lang in ["no-such-language", "text", "txt", ""] {
                assert!(built_in(lang).is_none(), "{lang}");
            }
        }

        #[test]
        fn spans_keep_the_text() {
            let code = "fn main() {\n    let x = \"<&>\";\n}";
            let html = highlight("rust", code).unwrap();
            assert!(html.starts_with("<span style=\""), "{html}");
            assert!(html.contains("color:#"), "{html}");
            assert!(!html.contains("background-color"), "{html}");
            assert!(html.contains("&lt;&amp;&gt;"), "{html}");
            // Stripping the tags gives the code back (syntect also escapes quotes).
            let mut text = String::new();
            let mut in_tag = false;
            for c in html.chars() {
                match c {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    c if !in_tag => text.push(c),
                    _ => {}
                }
            }
            let text = text
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&amp;", "&");
            assert_eq!(text, code);
        }

        #[test]
        fn no_trailing_newline_is_added() {
            let html = highlight("rust", "let x = 1;").unwrap();
            assert!(!html.contains('\n'), "{html}");
            assert_eq!(highlight("rust", "a\n").unwrap().matches('\n').count(), 1);
            assert!(highlight("rust", "").is_none());
            assert!(highlight("unknown", "x").is_none());
        }

        #[test]
        fn code_with_a_long_line_stays_plain() {
            assert_eq!(MAX_LINE, 512);
            let line = "x".repeat(MAX_LINE);
            assert!(highlight("rust", &format!("let a = 1;\n{line}")).is_some());
            assert!(highlight("rust", &format!("let a = 1;\n{line}x\nlet b = 2;")).is_none());
        }

        /// With custom grammars too, `lang` one of them.
        #[cfg(feature = "custom-syntaxes")]
        fn custom() -> (Syntaxes, &'static str) {
            (crate::syntaxes::tests::custom(), "d2")
        }

        #[test]
        fn highlighting_spends_the_bytes_of_the_budget() {
            spends_the_bytes_of_the_budget(&Syntaxes::default(), "rust");
            #[cfg(feature = "custom-syntaxes")]
            {
                let (syntaxes, lang) = custom();
                spends_the_bytes_of_the_budget(&syntaxes, lang);
                spends_the_bytes_of_the_budget(&syntaxes, "rust");
            }
        }

        fn spends_the_bytes_of_the_budget(syntaxes: &Syntaxes, lang: &str) {
            let mut budget = Budget {
                bytes: 21,
                time: Duration::from_secs(60),
            };
            assert!(super::highlight(lang, "let x = 1;", syntaxes, &mut budget).is_some());
            assert_eq!(budget.bytes, 11);
            // Unknown languages, empty code and code that stays plain spend nothing.
            assert!(super::highlight("unknown", "let x = 1;", syntaxes, &mut budget).is_none());
            assert!(super::highlight(lang, "", syntaxes, &mut budget).is_none());
            assert_eq!(budget.bytes, 11);
            // Code that does not fit stays plain; smaller code still fits.
            assert!(super::highlight(lang, "let yy = 22;", syntaxes, &mut budget).is_none());
            assert_eq!(budget.bytes, 11);
            assert!(super::highlight(lang, "let y = 2;", syntaxes, &mut budget).is_some());
            assert_eq!(budget.bytes, 1);
            assert!(budget.time > Duration::ZERO && budget.time < Duration::from_secs(60));
        }

        #[test]
        fn highlighting_stops_when_the_time_is_up() {
            stops_when_the_time_is_up(&Syntaxes::default(), "rust");
            #[cfg(feature = "custom-syntaxes")]
            {
                let (syntaxes, lang) = custom();
                stops_when_the_time_is_up(&syntaxes, lang);
            }
        }

        fn stops_when_the_time_is_up(syntaxes: &Syntaxes, lang: &str) {
            let code = "let x = 1;\n".repeat(100);
            let mut budget = Budget {
                bytes: Budget::BYTES,
                time: Duration::from_micros(1),
            };
            // The time is checked before each line: at the second one it is used up.
            assert!(super::highlight(lang, &code, syntaxes, &mut budget).is_none());
            assert_eq!(budget.time, Duration::ZERO);
            assert_eq!(budget.bytes, Budget::BYTES);
            // Then nothing more is highlighted.
            assert!(super::highlight(lang, "let x = 1;", syntaxes, &mut budget).is_none());
        }

        /// The time limit bounds grammars that are slow on lines within the length limit:
        /// without it this block takes several seconds.
        #[test]
        fn slow_code_stays_within_the_time_limit() {
            stays_within_the_time_limit(&Syntaxes::default(), "cs", MAX_LINE);
            #[cfg(feature = "custom-syntaxes")]
            {
                let (syntaxes, lang) = custom();
                stays_within_the_time_limit(&syntaxes, lang, MAX_CUSTOM_LINE);
                stays_within_the_time_limit(&syntaxes, "cs", MAX_LINE);
            }
        }

        fn stays_within_the_time_limit(syntaxes: &Syntaxes, lang: &str, line: usize) {
            let code = format!("{}\n", "a".repeat(line)).repeat(100);
            let mut budget = Budget::per_document();
            let started = Instant::now();
            let spans = super::highlight(lang, &code, syntaxes, &mut budget);
            let took = started.elapsed();
            assert!(took < Budget::TIME * 3, "{lang}: {took:?}");
            if spans.is_none() {
                assert_eq!(budget.time, Duration::ZERO, "{lang}");
            }
        }

        #[cfg(feature = "custom-syntaxes")]
        mod custom {
            use super::*;
            use crate::syntaxes::tests::fixture;

            /// The grammar's name `lang` resolves to with `syntaxes`.
            fn name(lang: &str, syntaxes: &Syntaxes) -> Option<String> {
                syntax(lang, syntaxes).map(|g| g.syntax.name.clone())
            }

            fn with(files: &[(&'static str, &'static str)]) -> Syntaxes {
                Syntaxes::with_sublime_syntaxes(files.iter().copied()).unwrap()
            }

            const SH: &str = "Bourne Again Shell (bash)";

            #[test]
            fn custom_grammars_win_the_names_they_list() {
                let (syntaxes, _) = custom();
                // `bash` is a built-in alias of `sh`: the custom grammar claiming it wins.
                assert_eq!(name("bash", &Syntaxes::default()).as_deref(), Some(SH));
                assert_eq!(name("bash", &syntaxes).as_deref(), Some("Shellish"));
                assert_eq!(name("BASH", &syntaxes).as_deref(), Some("Shellish"));
                // By name, case-insensitive; hidden extensions count.
                assert_eq!(name("ShellIsh", &syntaxes).as_deref(), Some("Shellish"));
                assert_eq!(name("D2LANG", &syntaxes).as_deref(), Some("D2 Diagram"));
                assert_eq!(name("d2", &Syntaxes::default()), None);
                // The other names of the built-in grammar stay built-in.
                for lang in ["sh", "shell", "zsh", "console"] {
                    assert_eq!(name(lang, &syntaxes).as_deref(), Some(SH), "{lang}");
                }
                for lang in ["rust", "C#", "yml", "js", "Python"] {
                    assert_eq!(
                        name(lang, &syntaxes),
                        name(lang, &Syntaxes::default()),
                        "{lang}"
                    );
                }
                // Plain text stays unknown unless claimed.
                for lang in ["text", "txt", "no-such-language", ""] {
                    assert_eq!(name(lang, &syntaxes), None, "{lang}");
                }
            }

            #[test]
            fn aliases_never_lead_to_custom_grammars() {
                let grammar = "name: MySh\nfile_extensions: [sh, txt]\nscope: source.mysh\ncontexts:\n  main:\n    - match: x\n      scope: keyword.x\n";
                let syntaxes = with(&[("mysh.sublime-syntax", grammar)]);
                assert_eq!(name("sh", &syntaxes).as_deref(), Some("MySh"));
                assert_eq!(name("txt", &syntaxes).as_deref(), Some("MySh"));
                // `shell` and `bash` are aliases of `sh`: always the built-in grammar.
                for lang in ["shell", "bash", "zsh"] {
                    assert_eq!(name(lang, &syntaxes).as_deref(), Some(SH), "{lang}");
                }
                assert_eq!(name("text", &syntaxes), None);
            }

            #[test]
            fn custom_grammars_are_colored_and_embed_built_in_ones() {
                let (syntaxes, _) = custom();
                let code = "# a comment\nx -> y: \"label\" 42 |js let n = 1; |";
                let html =
                    super::super::highlight("d2", code, &syntaxes, &mut Budget::per_document())
                        .unwrap();
                // Comments, strings, numbers and keywords have colors of their own, and so has
                // the embedded JavaScript.
                let colors: std::collections::BTreeSet<&str> = html
                    .split("color:")
                    .skip(1)
                    .filter_map(|rest| rest.split(';').next())
                    .collect();
                assert!(colors.len() >= 4, "{colors:?}: {html}");
                let js = super::super::highlight(
                    "js",
                    "let n = 1;",
                    &Syntaxes::default(),
                    &mut Budget::per_document(),
                )
                .unwrap();
                let keyword = js.split("let").next().unwrap();
                assert!(html.contains(&format!("{keyword}let")), "{html}\n{js}");
                assert!(highlight("d2", code).is_none());
            }

            #[test]
            fn custom_grammars_take_shorter_lines() {
                assert_eq!(MAX_CUSTOM_LINE, 256);
                let (syntaxes, _) = custom();
                let mut budget = Budget::per_document();
                let mut highlight = |lang: &str, line: usize| {
                    let code = format!("a -> b\n{}", "x".repeat(line));
                    super::super::highlight(lang, &code, &syntaxes, &mut budget).is_some()
                };
                assert!(highlight("d2", MAX_CUSTOM_LINE));
                assert!(!highlight("d2", MAX_CUSTOM_LINE + 1));
                // Built-in grammars keep theirs.
                assert!(highlight("rust", MAX_LINE));
                assert!(!highlight("rust", MAX_LINE + 1));
            }

            /// Loading custom grammars changes nothing for the built-in ones (the descriptions
            /// written before would otherwise all change).
            #[test]
            fn built_in_languages_come_out_the_same() {
                let corpus = [
                    ("rust", "fn main() {\n    let s = \"<&>\"; // x\n}\n"),
                    ("cs", "class A { int X => 42; /* c */ }\n"),
                    ("sh", "if [ -f x ]; then echo \"$HOME\"; fi\n"),
                    ("bash", "for i in 1 2; do echo $i; done\n"),
                    ("yml", "a: [1, \"b\"]\n# c\n"),
                    ("javascript", "const f = (x) => `${x}`;\n"),
                    (
                        "html",
                        "<p class=\"a\">x</p>\n<script>let n = 1;</script>\n<style>p { color: red; }</style>\n",
                    ),
                ];
                let loaded = with(&[
                    ("d2.sublime-syntax", fixture::D2),
                    // Claims names built-in grammars embed (`js`) or aliases lead to (`yaml`).
                    (
                        "js.sublime-syntax",
                        "name: MyJs\nfile_extensions: [js, yaml]\nscope: source.myjs\ncontexts:\n  main:\n    - match: let\n      scope: keyword.myjs\n",
                    ),
                ]);
                for (lang, code) in corpus {
                    let default = super::super::highlight(
                        lang,
                        code,
                        &Syntaxes::default(),
                        &mut Budget::per_document(),
                    );
                    let custom =
                        super::super::highlight(lang, code, &loaded, &mut Budget::per_document());
                    assert!(default.is_some(), "{lang}");
                    assert_eq!(default, custom, "{lang}");
                }
                // `yml` is an alias of `yaml`: still the built-in YAML.
                assert_eq!(name("yml", &loaded).as_deref(), Some("YAML"));
                assert_eq!(name("yaml", &loaded).as_deref(), Some("MyJs"));
                assert_eq!(name("js", &loaded).as_deref(), Some("MyJs"));
            }
        }
    }
}
