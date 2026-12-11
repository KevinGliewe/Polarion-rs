//! The diagram renderers of a renderer file, run for real: this test binary is the renderer
//! (`support/fake_renderer.rs`).

#[path = "support/fake_renderer.rs"]
mod fake_renderer;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fake_renderer::{Io, PNG, STDERR_MARKER, svg, table};
use polarion::RenderError;
use polarion_commands::RendererSettings;

/// The test this binary runs as the renderer.
const ENTRY: &str = "fake_renderer_entry";

/// The renderer, when this binary is run as one; nothing otherwise.
#[test]
fn fake_renderer_entry() {
    fake_renderer::entry();
}

fn settings(toml: &str) -> RendererSettings {
    RendererSettings::from_toml(toml, Path::new(".")).unwrap_or_else(|e| panic!("{e}\n{toml}"))
}

/// A renderer of `d2` in `mode`.
fn d2(mode: &str, io: Io, env: &[(&str, &str)], extra: &str) -> RendererSettings {
    settings(&table("d2", ENTRY, mode, io, env, extra))
}

/// A diagram of `language` rendered with `budget` for the write.
fn render(
    settings: &RendererSettings,
    language: &str,
    source: &str,
    budget: Duration,
) -> Result<Vec<u8>, RenderError> {
    let renderers = settings.renderers();
    let kind = renderers.kinds.get(language).unwrap();
    renderers
        .renderer
        .as_ref()
        .unwrap()
        .render(kind, source, Instant::now() + budget)
}

const LONG: Duration = Duration::from_secs(60);

/// A fresh directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "polarion-commands-renderers-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn images_come_from_standard_output_or_a_file() {
    let source = "a -> b: <x> & y";
    // Standard input and output: the image is what the renderer wrote (after libtest's line).
    let out = render(&d2("svg", Io::Stdio, &[], ""), "d2", source, LONG).unwrap();
    assert_eq!(fake_renderer::after_harness(&out), svg(source).as_bytes());
    let png = settings(&table(
        "dot",
        ENTRY,
        "png",
        Io::Stdio,
        &[],
        "format = \"png\"",
    ));
    let out = render(&png, "dot", source, LONG).unwrap();
    assert_eq!(fake_renderer::after_harness(&out), PNG);

    // Files: the source in {input}, the image from {output}, standard output is not the image.
    let out = render(&d2("file", Io::Files, &[], ""), "d2", source, LONG).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), svg(source));
    let png = settings(&table(
        "dot",
        ENTRY,
        "png",
        Io::Output,
        &[],
        "format = \"png\"",
    ));
    assert_eq!(render(&png, "dot", source, LONG).unwrap(), PNG);
}

#[test]
fn each_render_runs_in_a_temporary_folder_of_its_own() {
    let settings = d2("cwd", Io::Files, &[], "");
    let out = render(&settings, "d2", "x", LONG).unwrap();
    let folder = PathBuf::from(fake_renderer::text_of(&String::from_utf8(out).unwrap()));
    assert!(
        folder
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("polarion-render-"),
        "{}",
        folder.display()
    );
    assert_ne!(folder, std::env::current_dir().unwrap());
    assert!(!folder.exists(), "{} is left behind", folder.display());
    // Another render, another folder.
    let again = render(&settings, "d2", "x", LONG).unwrap();
    assert_ne!(
        fake_renderer::text_of(&String::from_utf8(again).unwrap()),
        folder.display().to_string()
    );
}

#[test]
fn the_environment_is_cleared() {
    // Cargo sets these for the test, so they are there to leak; run otherwise, they are not.
    let mut expect = vec![
        "FAKE_SET=configured".to_owned(),
        "PATH".to_owned(),
        "!CARGO_MANIFEST_DIR".to_owned(),
    ];
    let inherited = std::env::var("CARGO_PKG_NAME").ok();
    if let Some(name) = &inherited {
        expect.push(format!("CARGO_PKG_NAME={name}"));
    }
    let expect = expect.join(",");
    let settings = d2(
        "env",
        Io::Output,
        &[("FAKE_SET", "configured"), (fake_renderer::EXPECT, &expect)],
        "inherit_env = [\"CARGO_PKG_NAME\"]\nstderr = \"show\"",
    );
    render(&settings, "d2", "x", LONG).unwrap();
    // An unmet expectation fails the renderer, so the check above checks.
    let settings = d2(
        "env",
        Io::Output,
        &[(fake_renderer::EXPECT, "NO_SUCH_VARIABLE_AT_ALL")],
        "stderr = \"show\"",
    );
    let e = render(&settings, "d2", "x", LONG).unwrap_err();
    assert!(
        e.to_string().contains("expected NO_SUCH_VARIABLE_AT_ALL"),
        "{e}"
    );
}

#[test]
fn what_a_failed_renderer_prints_is_hidden_unless_shown() {
    let source = "secret line from /etc/passwd";
    let e = render(&d2("fail", Io::Stdio, &[], ""), "d2", source, LONG).unwrap_err();
    assert_eq!(
        e,
        RenderError::Failed {
            code: Some(3),
            stderr: None
        }
    );
    let message = e.to_string();
    assert_eq!(message, "the renderer failed with exit code 3");
    assert!(!message.contains(STDERR_MARKER) && !message.contains("secret"));

    let e = render(
        &d2("fail", Io::Stdio, &[], "stderr = \"show\""),
        "d2",
        source,
        LONG,
    )
    .unwrap_err();
    let message = e.to_string();
    assert!(
        message.starts_with("the renderer failed with exit code 3: ")
            && message.contains(STDERR_MARKER)
            && message.contains(source),
        "{message}"
    );
}

#[test]
fn a_renderer_that_runs_too_long_is_killed() {
    let started = Instant::now();
    let e = render(
        &d2("sleep", Io::Stdio, &[], "timeout = \"500ms\""),
        "d2",
        "x",
        LONG,
    )
    .unwrap_err();
    assert_eq!(
        e,
        RenderError::Timeout("the renderer took longer than 0.5 s".into())
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );

    // The write's budget ends first.
    let started = Instant::now();
    let e = render(
        &d2("sleep", Io::Stdio, &[], ""),
        "d2",
        "x",
        Duration::from_millis(300),
    )
    .unwrap_err();
    assert!(
        matches!(&e, RenderError::Timeout(m) if m.contains("the write's time")),
        "{e}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

/// The renderer starts a process that holds its standard output open: the render ends at its
/// timeout all the same, and that process is killed with the renderer.
#[test]
fn the_processes_a_renderer_starts_are_killed_with_it() {
    let dir = TempDir::new("grandchild");
    let marker = dir.0.join("survived");
    let marker_text = marker.display().to_string();
    let settings = d2(
        "grandchild-sleep",
        Io::Stdio,
        &[
            (fake_renderer::SLEEP_MS, "3000"),
            (fake_renderer::MARKER, &marker_text),
        ],
        "timeout = \"1s\"",
    );
    let started = Instant::now();
    let e = render(&settings, "d2", "x", LONG).unwrap_err();
    assert!(matches!(e, RenderError::Timeout(_)), "{e}");
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "{took:?}");
    // The grandchild would have written its marker after 3 s.
    std::thread::sleep(Duration::from_millis(4500).saturating_sub(started.elapsed()));
    assert!(!marker.exists(), "the renderer's child was not killed");
}

#[test]
fn a_renderer_that_writes_too_much_is_stopped() {
    let started = Instant::now();
    let e = render(
        &d2("flood", Io::Stdio, &[], "max_output_bytes = 1048576"),
        "d2",
        "x",
        LONG,
    )
    .unwrap_err();
    assert_eq!(
        e,
        RenderError::TooLarge(
            "the renderer wrote more than the 1048576 bytes a diagram of it may have".into()
        )
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    // A file too large is not read.
    let e = render(
        &d2("flood", Io::Output, &[], "max_output_bytes = 1048576"),
        "d2",
        "x",
        LONG,
    )
    .unwrap_err();
    assert!(matches!(e, RenderError::TooLarge(_)), "{e}");
    // A file that grows too large while the renderer runs stops it then, long before its
    // timeout.
    let started = Instant::now();
    let e = render(
        &d2(
            "file-flood",
            Io::Output,
            &[],
            "max_output_bytes = 1048576\ntimeout = \"60s\"",
        ),
        "d2",
        "x",
        LONG,
    )
    .unwrap_err();
    assert_eq!(
        e,
        RenderError::TooLarge(
            "the renderer wrote more than the 1048576 bytes a diagram of it may have".into()
        )
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    // A source too large is not rendered.
    let e = render(
        &d2("svg", Io::Stdio, &[], "max_source_bytes = 10"),
        "d2",
        "01234567890",
        LONG,
    )
    .unwrap_err();
    assert_eq!(
        e,
        RenderError::TooLarge(
            "the diagram has 11 bytes, more than the 10 its renderer takes".into()
        )
    );
}

#[test]
fn renders_beyond_the_concurrency_wait() {
    let toml = format!(
        "[limits]\nconcurrency = 1\n{}",
        table(
            "d2",
            ENTRY,
            "sleep",
            Io::Output,
            &[(fake_renderer::SLEEP_MS, "1500")],
            ""
        )
    );
    let settings = std::sync::Arc::new(settings(&toml));
    let busy = {
        let settings = std::sync::Arc::clone(&settings);
        std::thread::spawn(move || render(&settings, "d2", "first", LONG))
    };
    std::thread::sleep(Duration::from_millis(300));
    // No slot within the budget: the wait counts against it.
    let started = Instant::now();
    let e = render(&settings, "d2", "second", Duration::from_millis(400)).unwrap_err();
    assert_eq!(
        e,
        RenderError::Timeout(
            "no renderer was free before the write's time for rendering ran out".into()
        )
    );
    assert!(started.elapsed() >= Duration::from_millis(350));
    assert_eq!(busy.join().unwrap().unwrap(), svg("first").as_bytes());
    // Free again.
    assert_eq!(
        render(&settings, "d2", "third", LONG).unwrap(),
        svg("third").as_bytes()
    );
}

#[test]
fn a_kind_without_its_program_is_unavailable() {
    use polarion::polarion_markdown::DiagramKind;
    use polarion::polarion_markdown::diagram::DiagramFormat;
    let settings = d2("svg", Io::Stdio, &[], "");
    let other = DiagramKind::new("dot", DiagramFormat::Svg, "").unwrap();
    let e = settings
        .renderers()
        .renderer
        .as_ref()
        .unwrap()
        .render(&other, "x", Instant::now() + LONG)
        .unwrap_err();
    assert!(matches!(e, RenderError::Unavailable(_)), "{e}");
}

#[test]
fn files_load_with_their_folder_and_name_errors() {
    let dir = TempDir::new("load");
    let exe = std::env::current_exe().unwrap();
    // A command relative to the file's folder.
    let bin = dir.0.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let name = exe.file_name().unwrap().to_string_lossy().into_owned();
    std::fs::copy(&exe, bin.join(&name)).unwrap();
    let file = dir.0.join("renderers.toml");
    std::fs::write(
        &file,
        format!("[renderers.d2]\ncommand = 'bin/{name}'\ntitle = \"D2 diagram\"\n"),
    )
    .unwrap();
    let settings = RendererSettings::load(&file).unwrap();
    assert_eq!(settings.file(), Some(file.as_path()));
    assert_eq!(settings.languages(), ["d2"]);
    assert_eq!(settings.kinds().get("d2").unwrap().title(), "D2 diagram");
    assert_eq!(
        settings.programs(),
        [std::path::absolute(bin.join(&name)).unwrap()]
    );

    for (text, why) in [
        (
            "[renderers.d2]\ncommand = 'bin/missing'\n",
            "is no executable file",
        ),
        ("renderers = 1", "invalid type"),
        ("x = \"", "invalid"),
    ] {
        std::fs::write(&file, text).unwrap();
        let e = RendererSettings::load(&file).unwrap_err();
        assert_eq!(e.code, "config");
        assert!(
            e.message
                .starts_with(&format!("renderer file {}: ", file.display()))
                && e.message.contains(why),
            "{}",
            e.message
        );
    }
    let missing = dir.0.join("missing.toml");
    let e = RendererSettings::load(&missing).unwrap_err();
    assert!(
        e.message
            .starts_with(&format!("renderer file {}: ", missing.display())),
        "{}",
        e.message
    );
}

/// A renderer file's text with every `command` replaced by this test binary, which exists
/// everywhere: the rest of the file is checked as the front ends check it at startup.
fn with_this_binary(text: &str) -> String {
    let exe = std::env::current_exe().unwrap();
    text.lines()
        .map(|line| {
            if line.trim_start().starts_with("command = ") {
                format!("command = '{}'", exe.display())
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The sample renderer files in `examples/renderers/` and the renderer file of the README load,
/// with the keys they document; only their programs are not run.
#[test]
fn the_documented_renderer_files_load() {
    use polarion::polarion_markdown::diagram::{DiagramFormat, SvgPolicy};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let example = |name: &str| {
        let path = root.join("examples/renderers").join(name);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        settings(&with_this_binary(&text))
    };

    let d2 = example("d2.toml");
    let kind = d2.kinds().get("d2").unwrap();
    assert_eq!(
        (
            kind.format(),
            kind.svg_policy(),
            kind.title(),
            kind.revision()
        ),
        (DiagramFormat::Svg, SvgPolicy::Styled, "D2 diagram", "1")
    );
    let limits = d2.renderers().limits;
    assert_eq!(
        (
            limits.per_write,
            limits.max_diagrams,
            limits.max_write_bytes
        ),
        (Duration::from_secs(60), 50, 32 << 20)
    );
    // d2 fetches what a source names unless told not to.
    assert!(format!("{d2:?}").contains("\"--bundle=false\""), "{d2:?}");

    let dot = example("graphviz.toml");
    let kind = dot.kinds().get("dot").unwrap();
    assert_eq!(
        (kind.format(), kind.svg_policy(), kind.title()),
        (DiagramFormat::Svg, SvgPolicy::Strict, "Graphviz diagram")
    );

    let plantuml = example("plantuml.toml");
    let kind = plantuml.kinds().get("plantuml").unwrap();
    assert_eq!(
        (kind.format(), kind.title()),
        (DiagramFormat::Svg, "PlantUML diagram")
    );
    assert!(
        format!("{plantuml:?}").contains("\"-DPLANTUML_SECURITY_PROFILE=SANDBOX\""),
        "{plantuml:?}"
    );

    // Every TOML block of the README's renderer section.
    // A Windows checkout (core.autocrlf, as on the CI runners) has CRLF line ends.
    let readme = std::fs::read_to_string(root.join("README.md"))
        .unwrap()
        .replace("\r\n", "\n");
    let section = readme
        .split_once("### Diagram renderers")
        .expect("the README has a section on renderer files")
        .1;
    let section = section.split("\n### ").next().unwrap();
    let blocks: Vec<&str> = section
        .split("```toml\n")
        .skip(1)
        .map(|block| block.split("```").next().unwrap())
        .collect();
    assert!(!blocks.is_empty());
    for block in blocks {
        let loaded = settings(&with_this_binary(block));
        assert!(!loaded.languages().is_empty(), "{block}");
    }
}
