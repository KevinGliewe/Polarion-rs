//! A diagram renderer for tests: the test binary itself, run again by the renderer under test.
//! Each test binary that uses it has a `#[test] fn fake_renderer_entry` that calls [`entry`]:
//! with `POLARION_FAKE_RENDERER=<mode>` in its environment (from the renderer table's `env`) it
//! acts as a renderer and exits, without it it returns at once, so the normal test run passes it.
//! [`table`] configures it; libtest runs nothing but the entry (`--exact`).
//!
//! libtest prints `running 1 test` on standard output before the entry runs, which no option
//! turns off, so what this renderer writes there comes after that line: tests of standard output
//! find the image behind it ([`after_harness`]), and tests that need the bare image let it write
//! the image to a file (`output = "file"`). Not a Cargo example found by its path: an example is
//! not built for `cargo test --test <name>`, and its path depends on the target folder.
//!
//! Shared by `polarion-commands/tests/renderers.rs` and the CLI's end-to-end tests
//! (`#[path]`); each uses some of it.
#![allow(dead_code)]

use std::io::{Read as _, Write as _};
use std::path::Path;
use std::time::Duration;

/// The variable that selects the mode.
pub const MODE: &str = "POLARION_FAKE_RENDERER";
/// How long `sleep` sleeps, in milliseconds (default: 30 s).
pub const SLEEP_MS: &str = "FAKE_RENDERER_SLEEP_MS";
/// A file `sleep` writes once it has slept: it ran that long, so it was not killed.
pub const MARKER: &str = "FAKE_RENDERER_MARKER";
/// `env`: comma-separated `NAME` (set), `NAME=value` (set to the value) and `!NAME` (not set).
pub const EXPECT: &str = "FAKE_RENDERER_EXPECT";
/// What `fail` prints on standard error.
pub const STDERR_MARKER: &str = "FAKE-STDERR-MARKER";
/// What `file` prints on standard output besides writing the image.
pub const STDOUT_NOISE: &str = "FAKE-STDOUT-NOISE";

/// A 1 × 1 PNG, with valid CRCs.
pub const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0B, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0x60, 0x00, 0x02, 0x00,
    0x00, 0x05, 0x00, 0x01, 0xE9, 0xFA, 0xDC, 0xD8, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44,
    0xAE, 0x42, 0x60, 0x82,
];

/// Where the renderer reads the source from and writes the image to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Io {
    /// Standard input and output.
    Stdio,
    /// Standard input, the image as `{output}`.
    Output,
    /// `{input}` and `{output}`.
    Files,
}

/// A `[renderers.<language>]` table that runs this test binary's `entry` (its test path, e.g.
/// `fake_renderer_entry`) in `mode`, with further variables and keys.
pub fn table(
    language: &str,
    entry: &str,
    mode: &str,
    io: Io,
    env: &[(&str, &str)],
    extra: &str,
) -> String {
    let exe = std::env::current_exe().unwrap();
    let (keys, placeholders) = match io {
        Io::Stdio => ("", ""),
        Io::Output => ("output = \"file\"\n", ", \"{output}\""),
        Io::Files => (
            "input = \"file\"\noutput = \"file\"\n",
            ", \"{input}\", \"{output}\"",
        ),
    };
    let env: String = [(MODE, mode)]
        .iter()
        .chain(env)
        .map(|(name, value)| format!(", {name} = '{value}'"))
        .collect();
    format!(
        "[renderers.{language}]\ncommand = '{}'\n\
         args = [\"--exact\", \"{entry}\", \"--nocapture\", \"--test-threads=1\", \"-q\"{placeholders}]\n\
         {keys}env = {{ {} }}\n{extra}\n",
        exe.display(),
        &env[2..]
    )
}

/// What a renderer wrote on standard output after libtest's own lines: from the first `<svg` or
/// PNG signature on, and libtest's line is what comes before it.
pub fn after_harness(stdout: &[u8]) -> &[u8] {
    let at = [&b"<svg"[..], &PNG[..8]]
        .iter()
        .filter_map(|start| stdout.windows(start.len()).position(|w| w == *start))
        .min()
        .unwrap_or_else(|| panic!("no image in {:?}", String::from_utf8_lossy(stdout)));
    let harness = String::from_utf8_lossy(&stdout[..at]);
    assert!(harness.contains("running 1 test"), "{harness:?}");
    &stdout[at..]
}

/// The SVG `svg` and `file` write for a source.
pub fn svg(source: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="40" viewBox="0 0 200 40"><text x="4" y="24">{}</text></svg>"#,
        escape(source)
    )
}

/// The text of the `<text>` element of an SVG [`svg`] wrote (as the sanitizer leaves it).
pub fn text_of(svg: &str) -> String {
    let start = svg.find("<text").unwrap();
    let start = start + svg[start..].find('>').unwrap() + 1;
    let end = start + svg[start..].find("</text>").unwrap();
    svg[start..end]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// What `evil-svg` writes: script, an event handler, links and an image out of the diagram,
/// HTML, and a source element of its own.
pub fn evil_svg(source: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="200" height="40"><script>alert(document.cookie)</script><metadata><source xmlns="urn:polarion-rs:diagram" language="evil" version="1">spoofed</source></metadata><a href="https://evil.example/phish"><text x="4" y="24" onclick="alert(1)">{}</text></a><image href="https://evil.example/track.png" width="1" height="1"/><foreignObject width="10" height="10"><div xmlns="http://www.w3.org/1999/xhtml">html</div></foreignObject></svg>"#,
        escape(source)
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The renderer, when `POLARION_FAKE_RENDERER` names a mode: it never returns then.
pub fn entry() {
    let Some(mode) = std::env::var_os(MODE) else {
        return;
    };
    let code = run(&mode.to_string_lossy());
    let _ = std::io::stdout().flush();
    // Before libtest prints the test's result on standard output.
    std::process::exit(code);
}

fn named<'a>(args: &'a [String], prefix: &str) -> Option<&'a str> {
    args.iter()
        .find(|a| {
            Path::new(a)
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
        })
        .map(String::as_str)
}

fn run(mode: &str) -> i32 {
    let args: Vec<String> = std::env::args().collect();
    let input = named(&args, "source.");
    let output = named(&args, "out.");
    let source = match input {
        Some(path) => std::fs::read_to_string(path).unwrap_or_default(),
        None => {
            let mut source = String::new();
            let _ = std::io::stdin().read_to_string(&mut source);
            source
        }
    };
    match mode {
        "svg" => emit(output, svg(&source).as_bytes()),
        "png" => emit(output, PNG),
        "file" => {
            if input.is_none() || output.is_none() {
                eprintln!("file: expected the arguments {{input}} and {{output}}: {args:?}");
                return 2;
            }
            println!("{STDOUT_NOISE}");
            emit(output, svg(&source).as_bytes())
        }
        "evil-svg" => emit(output, evil_svg(&source).as_bytes()),
        "sleep" => {
            let ms = std::env::var(SLEEP_MS)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30_000);
            std::thread::sleep(Duration::from_millis(ms));
            if let Some(marker) = std::env::var_os(MARKER) {
                let _ = std::fs::write(marker, "survived");
            }
            emit(output, svg(&source).as_bytes())
        }
        "grandchild-sleep" => {
            // A process of its own that holds standard output and error open, then the renderer
            // waits as well.
            let spawned = std::process::Command::new(std::env::current_exe().unwrap())
                .args(&args[1..])
                .env(MODE, "sleep")
                .stdin(std::process::Stdio::null())
                .spawn();
            if let Err(e) = spawned {
                eprintln!("grandchild-sleep: {e}");
                return 2;
            }
            std::thread::sleep(Duration::from_secs(30));
            0
        }
        "flood" => match output {
            Some(path) => {
                let _ = std::fs::write(path, vec![b'x'; 3 << 20]);
                0
            }
            None => {
                let chunk = vec![b'x'; 64 * 1024];
                let mut stdout = std::io::stdout().lock();
                while stdout.write_all(&chunk).is_ok() {}
                0
            }
        },
        "file-flood" => {
            // Writes the image file on and on (up to 64 MiB), then waits: only a renderer that
            // is watched while it runs is stopped before its timeout.
            let Some(path) = output else {
                eprintln!("file-flood: expected the argument {{output}}: {args:?}");
                return 2;
            };
            let Ok(mut file) = std::fs::File::create(path) else {
                return 2;
            };
            let chunk = vec![b'x'; 64 * 1024];
            for _ in 0..1024 {
                if file.write_all(&chunk).and_then(|()| file.flush()).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_secs(30));
            0
        }
        "fail" => {
            eprintln!(
                "{STDERR_MARKER}: cannot parse {}",
                source.lines().next().unwrap_or_default()
            );
            3
        }
        "env" => match unmet() {
            None => emit(output, svg(&source).as_bytes()),
            Some(why) => {
                eprintln!("env: {why}");
                1
            }
        },
        "cwd" => {
            let cwd = std::env::current_dir().unwrap();
            let name = cwd.file_name().unwrap().to_string_lossy().into_owned();
            let entries: Vec<String> = std::fs::read_dir(&cwd)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            let own = entries.iter().all(|e| e.starts_with("source."));
            if !name.starts_with("polarion-render-") || !own {
                eprintln!("cwd: {} holds {entries:?}", cwd.display());
                return 1;
            }
            emit(output, svg(&cwd.display().to_string()).as_bytes())
        }
        other => {
            eprintln!("unknown mode {other}");
            2
        }
    }
}

/// Why the environment is not as [`EXPECT`] says, or a `POLARION_` variable besides the mode is
/// set.
fn unmet() -> Option<String> {
    let leaked: Vec<String> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().to_ascii_uppercase())
        .filter(|name| name.starts_with("POLARION_") && name != MODE)
        .collect();
    if !leaked.is_empty() {
        return Some(format!("set: {leaked:?}"));
    }
    let expected = std::env::var(EXPECT).unwrap_or_default();
    for rule in expected.split(',').map(str::trim).filter(|r| !r.is_empty()) {
        let met = if let Some(name) = rule.strip_prefix('!') {
            std::env::var_os(name).is_none()
        } else if let Some((name, value)) = rule.split_once('=') {
            std::env::var(name).ok().as_deref() == Some(value)
        } else {
            std::env::var_os(rule).is_some()
        };
        if !met {
            return Some(format!("expected {rule}"));
        }
    }
    None
}

fn emit(output: Option<&str>, image: &[u8]) -> i32 {
    let written = match output {
        Some(path) => std::fs::write(path, image),
        None => std::io::stdout().write_all(image),
    };
    i32::from(written.is_err())
}
