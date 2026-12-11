//! The custom grammars fenced code in Markdown is highlighted with (`POLARION_SYNTAXES`): read
//! from their files once, when the first Markdown write needs them ([`MarkdownSettings`]).

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use polarion::polarion_markdown::Syntaxes;

use crate::error::{CommandError, Result};

/// Largest grammar file, in bytes: a larger one is refused, not cut.
const MAX_SYNTAX_FILE: u64 = 1024 * 1024;

/// Most grammar files: more are refused.
const MAX_SYNTAX_FILES: usize = 64;

/// The grammars of the Markdown writes: built-in only, or the defaults plus the `.sublime-syntax`
/// files of the configured paths. Each path is a folder (its `*.sublime-syntax` files, not those
/// of folders below it, by file name) or a single file. The files are read and the grammars
/// built (about 150 ms) the first time [`MarkdownSettings::syntaxes`] is called; that result,
/// an error included, stays for the life of the settings, so a front end makes one per process.
#[derive(Debug, Default)]
pub struct MarkdownSettings {
    paths: Vec<PathBuf>,
    loaded: OnceLock<std::result::Result<Syntaxes, String>>,
}

impl MarkdownSettings {
    /// The built-in grammars only.
    pub const fn none() -> Self {
        Self {
            paths: Vec::new(),
            loaded: OnceLock::new(),
        }
    }

    /// The grammars of these folders and files ([`Config::syntaxes`](crate::Config::syntaxes)).
    /// Nothing is read yet.
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            loaded: OnceLock::new(),
        }
    }

    /// The configured folders and files.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// The grammars, loaded on the first call. A path that cannot be read, a file over 1 MiB,
    /// more than 64 files and a grammar that does not load are `config` errors naming the file.
    pub fn syntaxes(&self) -> Result<Syntaxes> {
        self.loaded
            .get_or_init(|| load(&self.paths))
            .clone()
            .map_err(CommandError::config)
    }
}

/// The grammar files of `paths`, in order: each folder's by file name.
fn files(paths: &[PathBuf]) -> std::result::Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for path in paths {
        let cannot = |e: std::io::Error| format!("{}: {e}", path.display());
        if !std::fs::metadata(path).map_err(cannot)?.is_dir() {
            files.push(path.clone());
            continue;
        }
        let mut found: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(cannot)?
            .map(|entry| entry.map(|e| e.path()).map_err(cannot))
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|p| {
                p.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("sublime-syntax"))
                    && p.is_file()
            })
            .collect();
        found.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
        files.extend(found);
    }
    if files.len() > MAX_SYNTAX_FILES {
        return Err(format!(
            "{} grammar files, more than the {MAX_SYNTAX_FILES} allowed",
            files.len()
        ));
    }
    Ok(files)
}

/// The text of a grammar file, at most [`MAX_SYNTAX_FILE`] bytes.
fn read(path: &Path) -> std::result::Result<String, String> {
    let cannot = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut data = Vec::new();
    std::fs::File::open(path)
        .map_err(cannot)?
        .take(MAX_SYNTAX_FILE + 1)
        .read_to_end(&mut data)
        .map_err(cannot)?;
    if data.len() as u64 > MAX_SYNTAX_FILE {
        return Err(format!(
            "{}: larger than {MAX_SYNTAX_FILE} bytes",
            path.display()
        ));
    }
    String::from_utf8(data).map_err(|_| format!("{}: not UTF-8", path.display()))
}

fn load(paths: &[PathBuf]) -> std::result::Result<Syntaxes, String> {
    let loaded = || {
        let files = files(paths)?;
        let texts = files
            .iter()
            .map(|f| read(f).map(|text| (f.display().to_string(), text)))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Syntaxes::with_sublime_syntaxes(texts.iter().map(|(f, t)| (f.as_str(), t.as_str())))
            .map_err(|e| e.to_string())
    };
    loaded().map_err(|e| format!("POLARION_SYNTAXES: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../polarion-markdown/tests/fixtures/syntaxes"
    );

    fn fixture(name: &str) -> PathBuf {
        Path::new(FIXTURES).join(name)
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("polarion-commands-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn copy(&self, fixture_name: &str, as_name: &str) -> PathBuf {
            let to = self.0.join(as_name);
            std::fs::copy(fixture(fixture_name), &to).unwrap();
            to
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn folders_give_their_grammar_files_by_name() {
        let dir = TempDir::new("syntaxes-folder");
        dir.copy("shellish.sublime-syntax", "b.sublime-syntax");
        dir.copy("d2.sublime-syntax", "a.SUBLIME-SYNTAX");
        // Other files and folders below are not grammars.
        dir.copy("bad-regex.sublime-syntax", "c.yaml");
        std::fs::write(dir.0.join("notes.txt"), "x").unwrap();
        std::fs::create_dir(dir.0.join("sub.sublime-syntax")).unwrap();
        std::fs::create_dir(dir.0.join("deeper")).unwrap();
        dir.copy("bad-regex.sublime-syntax", "deeper/d.sublime-syntax");
        let single = fixture("dup-a.sublime-syntax");

        let found = files(&[dir.0.clone(), single.clone()]).unwrap();
        assert_eq!(
            found,
            [
                dir.0.join("a.SUBLIME-SYNTAX"),
                dir.0.join("b.sublime-syntax"),
                single.clone()
            ]
        );
        let syntaxes = MarkdownSettings::new(vec![dir.0.clone(), single])
            .syntaxes()
            .unwrap();
        assert_eq!(
            syntaxes.custom_languages(),
            ["bash", "d2", "d2lang", "dup", "dupa", "shellish"]
        );
        // A single file is taken whatever its name.
        let file = dir.copy("d2.sublime-syntax", "grammar.txt");
        let syntaxes = MarkdownSettings::new(vec![file]).syntaxes().unwrap();
        assert_eq!(syntaxes.custom_languages(), ["d2", "d2lang"]);
    }

    #[test]
    fn nothing_is_read_before_the_first_use() {
        let missing = Path::new(FIXTURES).join("no-such-folder");
        let settings = MarkdownSettings::new(vec![missing.clone()]);
        assert_eq!(settings.paths(), std::slice::from_ref(&missing));
        let e = settings.syntaxes().unwrap_err();
        assert_eq!(e.code, "config");
        assert!(
            e.message.starts_with("POLARION_SYNTAXES: ")
                && e.message.contains(&missing.display().to_string()),
            "{}",
            e.message
        );
        // The same error again, without reading again.
        assert_eq!(settings.syntaxes().unwrap_err().message, e.message);
        // No paths: the built-in grammars, equal to the default.
        assert_eq!(
            MarkdownSettings::none().syntaxes().unwrap(),
            Syntaxes::default()
        );
        assert_eq!(
            MarkdownSettings::new(Vec::new()).syntaxes().unwrap(),
            Syntaxes::default()
        );
    }

    #[test]
    fn errors_name_the_file() {
        let dir = TempDir::new("syntaxes-errors");
        let bad = dir.copy("bad-regex.sublime-syntax", "bad.sublime-syntax");
        let e = MarkdownSettings::new(vec![dir.0.clone()])
            .syntaxes()
            .unwrap_err();
        assert!(
            e.message
                .starts_with(&format!("POLARION_SYNTAXES: {}: ", bad.display())),
            "{}",
            e.message
        );

        let big = dir.0.join("big.sublime-syntax");
        let mut text = std::fs::read_to_string(fixture("d2.sublime-syntax")).unwrap();
        text.push_str(&"#".repeat(MAX_SYNTAX_FILE as usize));
        std::fs::write(&big, text).unwrap();
        let e = MarkdownSettings::new(vec![big.clone()])
            .syntaxes()
            .unwrap_err();
        assert_eq!(
            e.message,
            format!(
                "POLARION_SYNTAXES: {}: larger than 1048576 bytes",
                big.display()
            )
        );

        let latin1 = dir.0.join("latin1.sublime-syntax");
        std::fs::write(&latin1, b"name: \xe4\n").unwrap();
        let e = MarkdownSettings::new(vec![latin1.clone()])
            .syntaxes()
            .unwrap_err();
        assert!(e.message.ends_with("not UTF-8"), "{}", e.message);

        let many = TempDir::new("syntaxes-many");
        for i in 0..=MAX_SYNTAX_FILES {
            std::fs::write(many.0.join(format!("{i:02}.sublime-syntax")), "x").unwrap();
        }
        let e = MarkdownSettings::new(vec![many.0.clone()])
            .syntaxes()
            .unwrap_err();
        assert_eq!(
            e.message,
            "POLARION_SYNTAXES: 65 grammar files, more than the 64 allowed"
        );
    }
}
