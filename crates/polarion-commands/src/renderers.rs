//! The diagram renderers of a renderer file (`POLARION_RENDERERS`, `--renderers`, or the MCP
//! config file's `renderers`): fenced blocks of the languages it configures are rendered by
//! external programs ([`ProcessRenderer`]) and attached as images, as mermaid diagrams are. Only
//! the operator names the file and the programs; Markdown, command arguments and tool arguments
//! never do, and the diagram source never goes into a command line.
//!
//! ```toml
//! [limits]                       # optional; shared by every write of the process
//! concurrency = 2                # renders at the same time, all writes together (default 2)
//! per_write = "60s"              # all renders of one write, waiting included (default 60 s)
//! max_diagrams = 50              # new renders per write (default 50)
//! max_write_bytes = 33554432     # the images one write renders, in all (default 32 MiB)
//!
//! [renderers.d2]
//! command = "/usr/local/bin/d2"  # absolute, relative to this file's folder, or a name on PATH
//! args = ["--bundle=false", "-", "{output}"]
//! input = "stdin"                # "stdin" (default) | "file": {input} = <temp>/source.<language>
//! output = "file"                # "stdout" (default) | "file": {output} = <temp>/out.<svg|png>
//! format = "svg"                 # "svg" (default) | "png"
//! svg = "styled"                 # "strict" (default) | "styled": keeps embedded fonts
//! timeout = "20s"                # default 20 s, at most 120 s
//! max_source_bytes = 50000       # default 50,000
//! max_output_bytes = 10485760    # default 10 MiB, at most 20 MiB
//! env = { D2_LAYOUT = "dagre" }  # set in the otherwise cleared environment
//! inherit_env = []               # further variables passed on (never POLARION_*)
//! revision = "1"                 # part of the hash: a new one renders every diagram again
//! title = "D2 diagram"           # attachment title (default "<language> diagram")
//! stderr = "hide"                # "hide" (default) | "show": what it prints in the error
//! ```

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use polarion::polarion_markdown::diagram::{DiagramFormat, SvgPolicy};
use polarion::polarion_markdown::{DiagramKind, DiagramKinds};
use polarion::{DiagramRenderer, RenderError, RenderLimits, Renderers};
use serde::Deserialize;

use crate::error::{CommandError, Result};

/// Largest renderer file, in bytes.
const MAX_FILE: u64 = 1 << 20;
/// Most renderers in one file.
const MAX_RENDERERS: usize = 64;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PER_WRITE: Duration = Duration::from_secs(600);
const DEFAULT_CONCURRENCY: usize = 2;
const MAX_CONCURRENCY: usize = 64;
const MAX_DIAGRAMS: usize = 1000;
const DEFAULT_MAX_SOURCE: usize = 50_000;
const MAX_SOURCE: usize = 1 << 20;
const DEFAULT_MAX_OUTPUT: usize = 10 << 20;
/// Largest image a renderer may write: what a command may attach as an image.
const MAX_OUTPUT: usize = 20 << 20;
const MAX_WRITE: usize = 256 << 20;

/// What a renderer printed on standard error that is kept, in bytes.
const MAX_STDERR: usize = 4096;
/// How long a killed renderer, and the threads reading its output, may take to end before they
/// are left behind.
const GRACE: Duration = Duration::from_millis(500);
/// How often a running renderer is checked for its end.
const POLL: Duration = Duration::from_millis(10);
/// What the renderers' messages on standard error start with, unless the front end sets its own
/// ([`RendererSettings::log_as`]).
const DEFAULT_LOG_PREFIX: &str = "polarion";
/// Prefix of the temporary folder each render runs in.
const TEMP_PREFIX: &str = "polarion-render-";

/// Variables of the system passed on to every renderer; the rest of the environment, the
/// credentials of this process included, is cleared. Windows programs need these to start (and
/// `.cmd` wrappers, Java and Node to find their folders).
#[cfg(windows)]
const SYSTEM_VARS: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "LOCALAPPDATA",
];
#[cfg(not(windows))]
const SYSTEM_VARS: &[&str] = &["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE"];

/// The diagram renderers of the Markdown writes and the diagram languages of the Markdown reads:
/// none ([`RendererSettings::none`]), or those of a renderer file, loaded and checked at once
/// ([`RendererSettings::load`]): a front end loads it at startup, and a file that does not load
/// stops it. All writes of the process share the renderers, and so the `concurrency` limit.
#[derive(Debug, Clone, Default)]
pub struct RendererSettings {
    file: Option<PathBuf>,
    renderers: Renderers,
    programs: Vec<PathBuf>,
    /// The renderer of `renderers`, for [`RendererSettings::log_as`].
    process: Option<Arc<ProcessRenderer>>,
}

impl RendererSettings {
    /// No diagram languages besides mermaid.
    pub fn none() -> Self {
        Self::default()
    }

    /// The renderers of a renderer file (its keys: "Diagram renderers" in the README). A file that
    /// cannot be read, an unknown key, a value out of range, a command that is not found and (on
    /// Unix) a system that could not kill the processes a renderer starts are `config` errors
    /// naming the file.
    pub fn load(file: &Path) -> Result<Self> {
        let failed =
            |e: String| CommandError::config(format!("renderer file {}: {e}", file.display()));
        let text = read(file).map_err(failed)?;
        let absolute = std::path::absolute(file).map_err(|e| failed(e.to_string()))?;
        let dir = absolute.parent().unwrap_or(Path::new("/"));
        let mut settings = parse(&text, dir).map_err(failed)?;
        settings.file = Some(file.to_owned());
        Ok(settings)
    }

    /// The renderers of a renderer file's text; relative commands are found in `dir`. Errors as
    /// for [`RendererSettings::load`], without the file name.
    pub fn from_toml(text: &str, dir: &Path) -> Result<Self> {
        parse(text, dir).map_err(CommandError::config)
    }

    /// The file the renderers come from.
    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// The configured diagram languages, sorted.
    pub fn languages(&self) -> Vec<&str> {
        self.renderers.kinds.languages().collect()
    }

    /// The configured diagram languages and their kinds, for the Markdown reads.
    pub fn kinds(&self) -> &DiagramKinds {
        &self.renderers.kinds
    }

    /// The renderers, kinds and limits, for the Markdown writes.
    pub fn renderers(&self) -> &Renderers {
        &self.renderers
    }

    /// The programs the renderers run, as they were found.
    pub fn programs(&self) -> &[PathBuf] {
        &self.programs
    }

    /// The prefix of what the renderers log on standard error (what a renderer printed when it
    /// failed with `stderr = "hide"`), `polarion` unless the front end sets its own: the MCP
    /// server's messages all start with `polarion mcp:`. Every clone of these settings logs so.
    pub fn log_as(&self, prefix: &'static str) {
        if let Some(process) = &self.process {
            *process.log_prefix() = prefix;
        }
    }
}

/// The text of a renderer file, at most [`MAX_FILE`] bytes.
fn read(path: &Path) -> std::result::Result<String, String> {
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut data))
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_FILE {
        return Err(format!("larger than {MAX_FILE} bytes"));
    }
    String::from_utf8(data).map_err(|_| "not UTF-8".to_owned())
}

// ---- The file

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    limits: LimitsFile,
    #[serde(default)]
    renderers: BTreeMap<String, RendererFile>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LimitsFile {
    concurrency: Option<usize>,
    per_write: Option<DurationValue>,
    max_diagrams: Option<usize>,
    max_write_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RendererFile {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    input: Input,
    #[serde(default)]
    output: Output,
    #[serde(default)]
    format: Format,
    svg: Option<Policy>,
    timeout: Option<DurationValue>,
    max_source_bytes: Option<usize>,
    max_output_bytes: Option<usize>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    inherit_env: Vec<String>,
    #[serde(default)]
    revision: String,
    title: Option<String>,
    #[serde(default)]
    stderr: Stderr,
}

/// Where a renderer reads the source from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Input {
    #[default]
    Stdin,
    /// `<temp>/source.<language>`, named by `{input}`.
    File,
}

/// Where a renderer writes the image to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Output {
    #[default]
    Stdout,
    /// `<temp>/out.<svg|png>`, named by `{output}`.
    File,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    #[default]
    Svg,
    Png,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Policy {
    Strict,
    Styled,
}

/// What becomes of what a renderer prints on standard error when it fails.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Stderr {
    /// Only to this process's standard error: the error names the language, the exit code and
    /// that the renderer failed. Tools quote their input there, files they were made to read
    /// included, and the error goes to whoever wrote the Markdown.
    #[default]
    Hide,
    /// In the error, at most 4 KiB.
    Show,
}

/// A duration: whole seconds, or a number with the unit `ms`, `s` or `m`.
#[derive(Debug, Deserialize)]
#[serde(
    untagged,
    expecting = "a duration: whole seconds, or a string such as \"20s\", \"500ms\" or \"2m\""
)]
enum DurationValue {
    Seconds(u64),
    Text(String),
}

impl DurationValue {
    fn get(&self) -> std::result::Result<Duration, String> {
        let text = match self {
            DurationValue::Seconds(s) => return Ok(Duration::from_secs(*s)),
            DurationValue::Text(text) => text.trim(),
        };
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        let (number, unit) = text.split_at(digits);
        let number: u64 = number
            .parse()
            .map_err(|_| format!("`{text}` is no duration such as \"20s\", \"500ms\" or \"2m\""))?;
        match unit.trim() {
            "ms" => Ok(Duration::from_millis(number)),
            "s" | "" => Ok(Duration::from_secs(number)),
            "m" => Ok(Duration::from_secs(number.saturating_mul(60))),
            _ => Err(format!(
                "`{text}` is no duration such as \"20s\", \"500ms\" or \"2m\""
            )),
        }
    }
}

/// A value of a key, or its default, within `1..=max`.
fn bounded<T: PartialOrd + Copy + std::fmt::Display>(
    key: &str,
    value: Option<T>,
    default: T,
    min: T,
    max: T,
) -> std::result::Result<T, String> {
    let value = value.unwrap_or(default);
    if value < min || value > max {
        return Err(format!("`{key}` must be {min} to {max}, not {value}"));
    }
    Ok(value)
}

/// A duration of a key, or its default, more than zero and at most `max`.
fn duration(
    key: &str,
    value: Option<&DurationValue>,
    default: Duration,
    max: Duration,
) -> std::result::Result<Duration, String> {
    let value = match value {
        Some(value) => value.get().map_err(|e| format!("`{key}`: {e}"))?,
        None => default,
    };
    if value.is_zero() || value > max {
        return Err(format!(
            "`{key}` must be more than 0 and at most {} s",
            max.as_secs()
        ));
    }
    Ok(value)
}

fn parse(text: &str, dir: &Path) -> std::result::Result<RendererSettings, String> {
    let file: File = toml::from_str(text).map_err(|e| e.to_string().trim_end().to_owned())?;
    let defaults = RenderLimits::default();
    let limits = &file.limits;
    let concurrency = bounded(
        "limits.concurrency",
        limits.concurrency,
        DEFAULT_CONCURRENCY,
        1,
        MAX_CONCURRENCY,
    )?;
    let per_write = duration(
        "limits.per_write",
        limits.per_write.as_ref(),
        defaults.per_write,
        MAX_PER_WRITE,
    )?;
    let max_diagrams = bounded(
        "limits.max_diagrams",
        limits.max_diagrams,
        defaults.max_diagrams,
        1,
        MAX_DIAGRAMS,
    )?;
    let max_write_bytes = bounded(
        "limits.max_write_bytes",
        limits.max_write_bytes,
        defaults.max_write_bytes,
        1,
        MAX_WRITE,
    )?;
    if file.renderers.len() > MAX_RENDERERS {
        return Err(format!(
            "{} renderers, more than the {MAX_RENDERERS} allowed",
            file.renderers.len()
        ));
    }
    if !file.renderers.is_empty() {
        check_killer()?;
    }
    let mut kinds = DiagramKinds::new();
    let mut programs = BTreeMap::new();
    for (name, renderer) in &file.renderers {
        let (kind, program) =
            renderer_of(name, renderer, dir).map_err(|e| format!("`renderers.{name}`: {e}"))?;
        if let Some(other) = kinds.insert(kind) {
            return Err(format!(
                "`renderers.{name}`: the language `{}` is configured twice",
                other.language()
            ));
        }
        programs.insert(program.language.clone(), program);
    }
    let paths = programs.values().map(|p| p.path.clone()).collect();
    let process = (!programs.is_empty()).then(|| {
        Arc::new(ProcessRenderer {
            slots: Slots::new(concurrency),
            programs,
            log_prefix: Mutex::new(DEFAULT_LOG_PREFIX),
        })
    });
    let renderer = process
        .clone()
        .map(|process| process as Arc<dyn DiagramRenderer>);
    // The library's cap on one image is the largest a renderer may write; each renderer's own is
    // enforced while it runs (standard output as it comes, the file `{output}` every `POLL`).
    let max_output_bytes = file
        .renderers
        .values()
        .map(|r| r.max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT))
        .max()
        .unwrap_or(defaults.max_output_bytes);
    Ok(RendererSettings {
        file: None,
        renderers: Renderers {
            kinds,
            renderer,
            limits: RenderLimits {
                per_write,
                max_diagrams,
                max_output_bytes,
                max_write_bytes,
            },
        },
        programs: paths,
        process,
    })
}

/// The kind and the program of one `[renderers.<language>]` table.
fn renderer_of(
    name: &str,
    file: &RendererFile,
    dir: &Path,
) -> std::result::Result<(DiagramKind, Program), String> {
    let format = match file.format {
        Format::Svg => DiagramFormat::Svg,
        Format::Png => DiagramFormat::Png,
    };
    let policy = match (file.format, file.svg) {
        (Format::Png, Some(_)) => return Err("`svg` applies only to format = \"svg\"".into()),
        (_, Some(Policy::Styled)) => SvgPolicy::Styled,
        _ => SvgPolicy::Strict,
    };
    let mut kind = DiagramKind::new(name, format, &file.revision)
        .map_err(|e| e.to_string())?
        .with_svg_policy(policy);
    if let Some(title) = &file.title {
        kind = kind.with_title(title).map_err(|e| e.to_string())?;
    }
    let args = file
        .args
        .iter()
        .map(|a| arg(a, file.input, file.output))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let timeout = duration(
        "timeout",
        file.timeout.as_ref(),
        DEFAULT_TIMEOUT,
        MAX_TIMEOUT,
    )?;
    let max_source_bytes = bounded(
        "max_source_bytes",
        file.max_source_bytes,
        DEFAULT_MAX_SOURCE,
        1,
        MAX_SOURCE,
    )?;
    let max_output_bytes = bounded(
        "max_output_bytes",
        file.max_output_bytes,
        DEFAULT_MAX_OUTPUT,
        1,
        MAX_OUTPUT,
    )?;
    for name in &file.inherit_env {
        variable_name(name)?;
        if name.to_ascii_uppercase().starts_with("POLARION_") {
            return Err(format!(
                "`inherit_env`: `{name}` is not passed on: the POLARION_ variables hold this \
                 process's credentials and settings"
            ));
        }
    }
    for (name, value) in &file.env {
        variable_name(name)?;
        if value.contains('\0') {
            return Err(format!("`env.{name}` contains a NUL character"));
        }
    }
    let path = resolve(&file.command, dir)?;
    let program = Program {
        language: kind.language().to_owned(),
        path,
        args,
        input: file.input,
        output: file.output,
        extension: format.extension(),
        timeout,
        max_source_bytes,
        max_output_bytes,
        env: child_env(&file.inherit_env, &file.env),
        stderr: file.stderr,
    };
    Ok((kind, program))
}

/// A name of an environment variable: not empty, no `=` and no NUL.
fn variable_name(name: &str) -> std::result::Result<(), String> {
    if name.is_empty() || name.contains(['=', '\0']) {
        return Err(format!("`{name}` is no environment variable name"));
    }
    Ok(())
}

/// One argument of a renderer: `{input}` and `{output}` only as whole arguments, and only when
/// the source or the image is a file.
fn arg(text: &str, input: Input, output: Output) -> std::result::Result<Arg, String> {
    match text {
        "{input}" if input == Input::File => Ok(Arg::Input),
        "{input}" => Err("`{input}` needs input = \"file\"".into()),
        "{output}" if output == Output::File => Ok(Arg::Output),
        "{output}" => Err("`{output}` needs output = \"file\"".into()),
        _ if text.contains("{input}") || text.contains("{output}") => Err(format!(
            "`{text}`: {{input}} and {{output}} must be whole arguments"
        )),
        _ if text.contains('\0') => Err("an argument contains a NUL character".into()),
        _ => Ok(Arg::Text(text.to_owned())),
    }
}

/// The program `command` names, found now: an absolute path, a path relative to `dir` (the
/// renderer file's folder), or a name searched on this process's `PATH` (with `PATHEXT` on
/// Windows). It must be a file (an executable one on Unix).
fn resolve(command: &str, dir: &Path) -> std::result::Result<PathBuf, String> {
    if command.trim().is_empty() {
        return Err("`command` is empty".into());
    }
    let path = Path::new(command);
    let has_dir = path.parent().is_some_and(|p| !p.as_os_str().is_empty());
    let candidates: Vec<PathBuf> = if path.is_absolute() {
        vec![path.to_owned()]
    } else if has_dir {
        vec![dir.join(path)]
    } else {
        std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).map(|d| d.join(path)).collect())
            .unwrap_or_default()
    };
    candidates
        .iter()
        .flat_map(|c| with_extensions(c))
        .find(|c| executable(c))
        .map(|found| std::path::absolute(&found).unwrap_or(found))
        .ok_or_else(|| {
            if path.is_absolute() || has_dir {
                format!(
                    "`command`: {} is no executable file",
                    candidates[0].display()
                )
            } else {
                format!("`command`: `{command}` is not found on PATH")
            }
        })
}

/// A program path as Windows runs it: as it is when it has an extension, and with each of
/// `PATHEXT`'s.
#[cfg(windows)]
fn with_extensions(path: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if path.extension().is_some() {
        paths.push(path.to_owned());
    }
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    for ext in pathext.split(';').filter(|e| !e.is_empty()) {
        let mut name = path.as_os_str().to_owned();
        name.push(ext);
        paths.push(PathBuf::from(name));
    }
    paths
}

#[cfg(not(windows))]
fn with_extensions(path: &Path) -> Vec<PathBuf> {
    vec![path.to_owned()]
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    path.is_file()
}

/// The environment of a renderer: [`SYSTEM_VARS`] and `inherit` as this process has them, then
/// `set`.
fn child_env(inherit: &[String], set: &BTreeMap<String, String>) -> Vec<(OsString, OsString)> {
    let mut env: BTreeMap<OsString, OsString> = BTreeMap::new();
    for name in SYSTEM_VARS
        .iter()
        .copied()
        .chain(inherit.iter().map(String::as_str))
    {
        if let Some(value) = std::env::var_os(name) {
            env.insert(name.into(), value);
        }
    }
    for (name, value) in set {
        env.insert(name.into(), value.into());
    }
    env.into_iter().collect()
}

// ---- Running

/// Renders the diagrams of the configured languages with their programs, each in a fresh
/// temporary folder, with a cleared environment, with standard input, output and error piped
/// (never this process's: in stdio MCP its standard output is the protocol), within its timeout
/// and the write's time budget, and at most `concurrency` at the same time across all writes.
/// A renderer that runs too long or writes too much is killed with the processes it started.
pub(crate) struct ProcessRenderer {
    programs: BTreeMap<String, Program>,
    slots: Slots,
    log_prefix: Mutex<&'static str>,
}

impl ProcessRenderer {
    fn log_prefix(&self) -> MutexGuard<'_, &'static str> {
        // A prefix stays valid when a holder panicked.
        self.log_prefix
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl std::fmt::Debug for ProcessRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessRenderer")
            .field("programs", &self.programs)
            .field("concurrency", &self.slots.size)
            .finish()
    }
}

impl DiagramRenderer for ProcessRenderer {
    fn render(
        &self,
        kind: &DiagramKind,
        source: &str,
        deadline: Instant,
    ) -> std::result::Result<Vec<u8>, RenderError> {
        let Some(program) = self.programs.get(kind.language()) else {
            return Err(RenderError::Unavailable(format!(
                "no renderer of {} diagrams is configured",
                kind.language()
            )));
        };
        if source.len() > program.max_source_bytes {
            return Err(RenderError::TooLarge(format!(
                "the diagram has {} bytes, more than the {} its renderer takes",
                source.len(),
                program.max_source_bytes
            )));
        }
        let Some(_slot) = self.slots.acquire(deadline) else {
            return Err(RenderError::Timeout(
                "no renderer was free before the write's time for rendering ran out".into(),
            ));
        };
        let log_prefix = *self.log_prefix();
        program.run(source, deadline, log_prefix)
    }
}

/// One renderer as it runs.
struct Program {
    language: String,
    path: PathBuf,
    args: Vec<Arg>,
    input: Input,
    output: Output,
    extension: &'static str,
    timeout: Duration,
    max_source_bytes: usize,
    max_output_bytes: usize,
    env: Vec<(OsString, OsString)>,
    stderr: Stderr,
}

impl std::fmt::Debug for Program {
    // The variables' values stay out of logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Program")
            .field("language", &self.language)
            .field("path", &self.path)
            .field("args", &self.args)
            .field("input", &self.input)
            .field("output", &self.output)
            .field("timeout", &self.timeout)
            .field(
                "env",
                &self.env.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
enum Arg {
    Text(String),
    /// `{input}`: the source file.
    Input,
    /// `{output}`: the image file.
    Output,
}

/// The pipes of a running renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

/// What a pipe's reader reports.
enum Event {
    /// The end of the pipe, with what was kept of it.
    Done(Stream, Vec<u8>),
    /// More than the image may have came on standard output.
    Overflow,
}

/// Why a render was stopped.
enum Stop {
    Timeout,
    Overflow,
}

impl Program {
    /// Render `source` before `deadline`; what a failed renderer printed is logged with
    /// `log_prefix` unless it goes into the error.
    fn run(
        &self,
        source: &str,
        deadline: Instant,
        log_prefix: &str,
    ) -> std::result::Result<Vec<u8>, RenderError> {
        let started = Instant::now();
        let end = deadline.min(started + self.timeout);
        let dir = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempdir()
            .map_err(|e| {
                RenderError::Unavailable(format!("cannot create a temporary folder: {e}"))
            })?;
        let input = dir.path().join(format!("source.{}", self.language));
        let output = dir.path().join(format!("out.{}", self.extension));
        if self.input == Input::File {
            std::fs::write(&input, source).map_err(|e| {
                RenderError::Unavailable(format!(
                    "cannot write the source to {}: {e}",
                    input.display()
                ))
            })?;
        }
        let mut command = Command::new(&self.path);
        command
            .args(self.args.iter().map(|a| match a {
                Arg::Text(text) => text.as_ref(),
                Arg::Input => input.as_os_str(),
                Arg::Output => output.as_os_str(),
            }))
            .env_clear()
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .current_dir(dir.path())
            .stdin(if self.input == Input::Stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        isolate(&mut command);
        let mut child = command.spawn().map_err(|e| {
            RenderError::Unavailable(format!(
                "the renderer {} cannot be started: {e}",
                self.path.display()
            ))
        })?;

        // Each pipe has a thread of its own, so a full pipe never blocks the renderer while
        // another is waited for. The writer and the readers are left behind when the renderer
        // is killed and they do not end within the grace period.
        if let Some(mut stdin) = child.stdin.take() {
            let data = source.as_bytes().to_vec();
            std::thread::spawn(move || {
                // A renderer that does not read all of it fails or not on its own.
                let _ = stdin.write_all(&data);
            });
        }
        let (tx, rx) = mpsc::channel();
        let keep = match self.output {
            Output::Stdout => Some(self.max_output_bytes),
            // What a renderer that writes a file prints is not kept.
            Output::File => None,
        };
        if let Some(stdout) = child.stdout.take() {
            read_pipe(stdout, Stream::Stdout, keep, tx.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            read_pipe(stderr, Stream::Stderr, None, tx.clone());
        }
        drop(tx);

        let mut status: Option<ExitStatus> = None;
        let mut stdout: Option<Vec<u8>> = None;
        let mut stderr: Option<Vec<u8>> = None;
        let stopped = loop {
            if status.is_none() {
                status = child.try_wait().ok().flatten();
            }
            // The image file is watched as standard output is: a renderer that writes more is
            // stopped then, not when it ends, so it cannot fill the volume of the temporary
            // folder until its timeout.
            if self.output == Output::File && file_size(&output) > self.max_output_bytes as u64 {
                break Some(Stop::Overflow);
            }
            if let (Some(_), Some(_), Some(_)) = (status, &stdout, &stderr) {
                break None;
            }
            let now = Instant::now();
            if now >= end {
                break Some(Stop::Timeout);
            }
            match rx.recv_timeout(POLL.min(end - now)) {
                Ok(Event::Done(Stream::Stdout, data)) => stdout = Some(data),
                Ok(Event::Done(Stream::Stderr, data)) => stderr = Some(data),
                Ok(Event::Overflow) => break Some(Stop::Overflow),
                Err(RecvTimeoutError::Timeout) => {}
                // Both pipes ended: only the exit is waited for.
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(POLL.min(end - now)),
            }
        };
        if let Some(stop) = stopped {
            kill_tree(&mut child, status.is_some());
            // The deadline does not wait for the pipes to end: a process that left the
            // renderer's group may hold them open.
            let grace = Instant::now() + GRACE;
            while child.try_wait().ok().flatten().is_none() && Instant::now() < grace {
                std::thread::sleep(POLL);
            }
            let mut ended = usize::from(stdout.is_some()) + usize::from(stderr.is_some());
            while ended < 2 {
                let left = grace.saturating_duration_since(Instant::now());
                match rx.recv_timeout(left) {
                    Ok(Event::Done(..)) => ended += 1,
                    Ok(Event::Overflow) => ended += 1,
                    Err(_) => break,
                }
            }
            remove_soon(dir.path());
            return Err(match stop {
                Stop::Overflow => self.too_large(),
                Stop::Timeout if started + self.timeout <= deadline => {
                    RenderError::Timeout(format!(
                        "the renderer took longer than {} s",
                        self.timeout.as_secs_f64()
                    ))
                }
                Stop::Timeout => RenderError::Timeout(
                    "the write's time for rendering ran out while the renderer ran".into(),
                ),
            });
        }
        let (status, stdout, stderr) = (
            status.expect("the loop ends with the exit"),
            stdout.unwrap_or_default(),
            stderr.unwrap_or_default(),
        );
        if !status.success() {
            let printed = printed(&stderr);
            let shown = match self.stderr {
                Stderr::Show => Some(printed),
                Stderr::Hide => {
                    if !printed.is_empty() {
                        // Worded alike everywhere (`ExitStatus` shows "exit code" on Windows,
                        // "exit status" on Unix).
                        let exit = match status.code() {
                            Some(code) => format!("exit code {code}"),
                            None => "no exit code: ended by a signal".to_owned(),
                        };
                        // Only to this process's own standard error, never standard output.
                        eprintln!(
                            "{log_prefix}: the {} renderer failed ({exit}); it printed:\n{printed}",
                            self.language
                        );
                    }
                    None
                }
            };
            return Err(RenderError::Failed {
                code: status.code(),
                stderr: shown,
            });
        }
        let image = match self.output {
            Output::Stdout => stdout,
            Output::File => match read_capped(&output, self.max_output_bytes) {
                Ok(Some(image)) => image,
                Ok(None) => return Err(self.too_large()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(RenderError::Invalid(format!(
                        "the renderer wrote no image (no out.{})",
                        self.extension
                    )));
                }
                Err(e) => {
                    return Err(RenderError::Invalid(format!(
                        "the renderer's image cannot be read: {e}"
                    )));
                }
            },
        };
        if image.is_empty() {
            return Err(RenderError::Invalid("the renderer wrote no image".into()));
        }
        Ok(image)
    }

    fn too_large(&self) -> RenderError {
        RenderError::TooLarge(format!(
            "the renderer wrote more than the {} bytes a diagram of it may have",
            self.max_output_bytes
        ))
    }
}

/// Reads a pipe to its end on a thread of its own: with `keep`, the first `keep` bytes, and an
/// [`Event::Overflow`] (and the end of reading) when more come; without, the first
/// [`MAX_STDERR`] bytes of it, the rest drained, so the writer never blocks.
fn read_pipe(
    mut pipe: impl Read + Send + 'static,
    stream: Stream,
    keep: Option<usize>,
    tx: mpsc::Sender<Event>,
) {
    let (limit, overflows) = match (stream, keep) {
        (_, Some(keep)) => (keep, true),
        (Stream::Stderr, None) => (MAX_STDERR, false),
        (Stream::Stdout, None) => (0, false),
    };
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    let room = limit - kept.len();
                    kept.extend_from_slice(&buffer[..n.min(room)]);
                    if overflows && n > room {
                        let _ = tx.send(Event::Overflow);
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = tx.send(Event::Done(stream, kept));
    });
}

/// Remove the folder of a killed renderer. Windows keeps the folder a process works in, and the
/// files it has open, until the process has ended, which may take a moment after the kill: a few
/// tries within the grace period, then it is left (and its `TempDir` tries once more).
fn remove_soon(dir: &Path) {
    let until = Instant::now() + GRACE;
    while std::fs::remove_dir_all(dir).is_err() && dir.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The size of a file, 0 while there is none.
fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// A file of at most `max` bytes; `None` when it is larger.
fn read_capped(path: &Path, max: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut data)?;
    Ok((data.len() <= max).then_some(data))
}

/// What a renderer printed on standard error, as text, trimmed.
fn printed(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr).trim().to_owned()
}

/// A renderer in a process group of its own, so that it can be killed with the processes it
/// starts.
#[cfg(unix)]
fn isolate(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0);
}

/// Windows has no process groups that std could kill: the tree is killed by its parent ids
/// (`taskkill /T`, [`kill_tree`]). `CREATE_NO_WINDOW`: no console window opens for a console
/// renderer under a host that has none (an MCP client's GUI).
#[cfg(windows)]
fn isolate(command: &mut Command) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(any(unix, windows)))]
fn isolate(_: &mut Command) {}

/// Kill a renderer and the processes it started, then the renderer itself in case that did not
/// work. `exited`: the renderer has ended (and was waited for), only what it started may run.
fn kill_tree(child: &mut Child, exited: bool) {
    if !kill_group(child.id(), exited) {
        let _ = child.kill();
    }
}

/// What kills a process group on Unix, without unsafe code and further dependencies.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Killer {
    /// The system's `kill` program (`/bin/kill`, `/usr/bin/kill`).
    Program(&'static str),
    /// The `kill` built into `/bin/sh`, which POSIX requires: slim images (`debian:*-slim`, so
    /// the official ones) have no `kill` program, which comes with `procps` there.
    Shell,
}

/// The [`Killer`] of this system, `None` without `/bin/kill`, `/usr/bin/kill` and `/bin/sh`.
/// Checked when a renderer file loads: a renderer whose children could not be killed would
/// leave them running after every timeout, unnoticed.
#[cfg(unix)]
fn killer() -> Option<Killer> {
    ["/bin/kill", "/usr/bin/kill"]
        .into_iter()
        .find(|k| Path::new(k).is_file())
        .map(Killer::Program)
        .or_else(|| Path::new("/bin/sh").is_file().then_some(Killer::Shell))
}

/// That the processes a renderer starts can be killed with it.
#[cfg(unix)]
fn check_killer() -> std::result::Result<(), String> {
    const NONE: &str = "the processes a renderer starts could not be killed with it: there is \
                        no /bin/kill, /usr/bin/kill or /bin/sh";
    killer().map(|_| ()).ok_or_else(|| NONE.to_owned())
}

#[cfg(not(unix))]
fn check_killer() -> std::result::Result<(), String> {
    Ok(())
}

/// Kill the renderer's process group. The group outlives its leader while a member runs, and
/// its id is not reused before.
#[cfg(unix)]
fn kill_group(pid: u32, _exited: bool) -> bool {
    killer().is_some_and(|killer| kill_group_with(killer, pid))
}

/// Kill a process group with `killer`, with no input and no output. `-s KILL --` is the form
/// POSIX gives for a negative id, and the one dash's built-in `kill` parses (it takes `-KILL --`
/// for a signal and a bad id).
#[cfg(unix)]
fn kill_group_with(killer: Killer, pid: u32) -> bool {
    let group = format!("-{pid}");
    match killer {
        Killer::Program(kill) => quiet(Command::new(kill).args(["-s", "KILL", "--", &group])),
        // The group as an argument of the script, never in its text.
        Killer::Shell => {
            quiet(Command::new("/bin/sh").args(["-c", "kill -s KILL -- \"$1\"", "sh", &group]))
        }
    }
}

/// Kill the renderer and the processes it started, by their parent ids: the system's
/// `taskkill /T`, with no input and no output. Once the renderer has ended, its children can
/// no longer be found that way (the grace period of [`Program::run`] then bounds the wait).
#[cfg(windows)]
fn kill_group(pid: u32, exited: bool) -> bool {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if exited {
        return false;
    }
    let taskkill = std::env::var_os("SYSTEMROOT")
        .map(|root| PathBuf::from(root).join("System32").join("taskkill.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("taskkill"));
    quiet(
        Command::new(taskkill)
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW),
    )
}

#[cfg(not(any(unix, windows)))]
fn kill_group(_pid: u32, _exited: bool) -> bool {
    false
}

/// Run a helper without input or output; whether it succeeded.
#[cfg(any(unix, windows))]
fn quiet(command: &mut Command) -> bool {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

// ---- The concurrency limit

/// A counting semaphore: the renders that may run at the same time.
struct Slots {
    size: usize,
    free: Mutex<usize>,
    freed: Condvar,
}

/// A taken slot, given back when dropped.
struct Slot<'a>(&'a Slots);

impl Slots {
    fn new(size: usize) -> Slots {
        Slots {
            size,
            free: Mutex::new(size),
            freed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, usize> {
        // A count stays valid when a holder panicked.
        self.free.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A slot, waiting for one until `deadline`; `None` when none became free by then.
    fn acquire(&self, deadline: Instant) -> Option<Slot<'_>> {
        let mut free = self.lock();
        loop {
            if *free > 0 {
                *free -= 1;
                return Some(Slot(self));
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            if left.is_zero() {
                return None;
            }
            free = self
                .freed
                .wait_timeout(free, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *self.0.lock() += 1;
        self.0.freed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This test binary: a program that exists everywhere.
    fn exe() -> String {
        std::env::current_exe().unwrap().display().to_string()
    }

    fn parsed(toml: &str) -> std::result::Result<RendererSettings, String> {
        parse(toml, Path::new("."))
    }

    fn renderer(extra: &str) -> String {
        named("d2", extra)
    }

    fn named(language: &str, extra: &str) -> String {
        format!("[renderers.{language}]\ncommand = '{}'\n{extra}", exe())
    }

    fn error(toml: &str) -> String {
        parsed(toml).unwrap_err()
    }

    #[test]
    fn a_file_configures_kinds_programs_and_limits() {
        let settings = parsed(&format!(
            "[limits]\nconcurrency = 3\nper_write = \"90s\"\nmax_diagrams = 7\nmax_write_bytes = 1000\n\
             [renderers.D2]\ncommand = '{exe}'\nargs = [\"-\", \"{{output}}\"]\noutput = \"file\"\n\
             svg = \"styled\"\nrevision = \"2\"\ntitle = \"D2 diagram\"\nmax_output_bytes = 2000\n\
             [renderers.dot]\ncommand = '{exe}'\nformat = \"png\"\ntimeout = \"1500ms\"\n",
            exe = exe()
        ))
        .unwrap();
        assert_eq!(settings.languages(), ["d2", "dot"]);
        let d2 = settings.kinds().get("d2").unwrap();
        assert_eq!(
            (d2.format(), d2.svg_policy(), d2.revision(), d2.title()),
            (DiagramFormat::Svg, SvgPolicy::Styled, "2", "D2 diagram")
        );
        let dot = settings.kinds().get("dot").unwrap();
        assert_eq!(
            (dot.format(), dot.svg_policy(), dot.title()),
            (DiagramFormat::Png, SvgPolicy::Strict, "dot diagram")
        );
        let renderers = settings.renderers();
        assert_eq!(
            renderers.limits,
            RenderLimits {
                per_write: Duration::from_secs(90),
                max_diagrams: 7,
                // The larger of the renderers' (dot's is the default).
                max_output_bytes: DEFAULT_MAX_OUTPUT,
                max_write_bytes: 1000,
            }
        );
        assert!(renderers.renderer.is_some());
        let exe = std::path::absolute(std::env::current_exe().unwrap()).unwrap();
        assert_eq!(settings.programs(), [exe.clone(), exe]);
        let debug = format!("{renderers:?}");
        assert!(
            debug.contains("concurrency: 3") && debug.contains("1.5s"),
            "{debug}"
        );

        // Nothing configured: no renderer, the library's limits.
        let empty = parsed("").unwrap();
        assert!(empty.languages().is_empty() && empty.renderers().renderer.is_none());
        assert_eq!(empty.renderers().limits, RenderLimits::default());
        assert_eq!(empty.renderers(), RendererSettings::none().renderers());
    }

    #[test]
    fn bad_files_are_refused() {
        for (toml, why) in [
            (
                "[renderer.d2]\ncommand = 'x'".to_owned(),
                "unknown field `renderer`",
            ),
            (renderer("colour = \"red\""), "unknown field `colour`"),
            (
                "[limits]\nthreads = 2".to_owned(),
                "unknown field `threads`",
            ),
            (
                "[renderers.d2]\nargs = []".to_owned(),
                "missing field `command`",
            ),
            (renderer("input = \"pipe\""), "unknown variant `pipe`"),
            (renderer("stderr = \"log\""), "unknown variant `log`"),
            (
                named("mermaid", ""),
                "`renderers.mermaid`: `mermaid` is reserved",
            ),
            (named("math", ""), "`math` is reserved"),
            (named("\"c++\"", ""), "is no diagram language"),
            (named("\"-x\"", ""), "is no diagram language"),
            (
                format!("{}[renderers.D2]\ncommand = '{}'\n", renderer(""), exe()),
                "`renderers.d2`: the language `d2` is configured twice",
            ),
            (
                renderer("args = [\"{input}\"]"),
                "`{input}` needs input = \"file\"",
            ),
            (
                renderer("args = [\"{output}\"]"),
                "`{output}` needs output = \"file\"",
            ),
            (
                renderer("input = \"file\"\nargs = [\"--in={input}\"]"),
                "{input} and {output} must be whole arguments",
            ),
            (
                renderer("format = \"png\"\nsvg = \"strict\""),
                "`svg` applies only to format = \"svg\"",
            ),
            (
                renderer("timeout = \"121s\""),
                "`timeout` must be more than 0 and at most 120 s",
            ),
            (renderer("timeout = 0"), "`timeout` must be more than 0"),
            (
                renderer("timeout = \"soon\""),
                "`timeout`: `soon` is no duration",
            ),
            (renderer("timeout = \"5h\""), "`5h` is no duration"),
            (
                renderer("max_output_bytes = 0"),
                "`max_output_bytes` must be 1 to",
            ),
            (
                renderer("max_output_bytes = 30000000"),
                "`max_output_bytes` must be 1 to 20971520",
            ),
            (
                renderer("max_source_bytes = 0"),
                "`max_source_bytes` must be 1 to",
            ),
            (
                "[limits]\nconcurrency = 0".to_owned(),
                "`limits.concurrency` must be 1 to 64",
            ),
            (
                "[limits]\nper_write = \"11m\"".to_owned(),
                "`limits.per_write` must be",
            ),
            (
                "[limits]\nmax_diagrams = 0".to_owned(),
                "`limits.max_diagrams` must be",
            ),
            (
                "[limits]\nmax_write_bytes = 0".to_owned(),
                "`limits.max_write_bytes` must be",
            ),
            (
                renderer("inherit_env = [\"POLARION_TOKEN\"]"),
                "`POLARION_TOKEN` is not passed on",
            ),
            (
                renderer("inherit_env = [\"polarion_password\"]"),
                "is not passed on",
            ),
            (
                renderer("inherit_env = [\"A=B\"]"),
                "is no environment variable name",
            ),
            (
                renderer("env = { \"\" = \"x\" }"),
                "is no environment variable name",
            ),
            (renderer("revision = \"a\\nb\""), "revision"),
            (renderer("title = \" \""), "the title of `d2`"),
            (
                "[renderers.d2]\ncommand = \"\"".to_owned(),
                "`renderers.d2`: `command` is empty",
            ),
            (
                "[renderers.d2]\ncommand = \"no-such-renderer-anywhere\"".to_owned(),
                "`command`: `no-such-renderer-anywhere` is not found on PATH",
            ),
            (
                "[renderers.d2]\ncommand = \"bin/no-such-renderer\"".to_owned(),
                "is no executable file",
            ),
        ] {
            let e = error(&toml);
            assert!(e.contains(why), "{toml}\n{e}");
        }
    }

    #[test]
    fn durations_take_units() {
        let duration = |text: &str| DurationValue::Text(text.into()).get();
        assert_eq!(duration("20s"), Ok(Duration::from_secs(20)));
        assert_eq!(duration(" 500ms "), Ok(Duration::from_millis(500)));
        assert_eq!(duration("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(duration("7"), Ok(Duration::from_secs(7)));
        assert_eq!(DurationValue::Seconds(3).get(), Ok(Duration::from_secs(3)));
        for bad in ["", "s", "1.5s", "-1s", "1 h", "1sec"] {
            assert!(duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn commands_are_found_now() {
        let dir = std::env::current_exe().unwrap();
        let (dir, name) = (dir.parent().unwrap(), dir.file_name().unwrap());
        // Relative to the file's folder, whatever the current directory is. Through folders that
        // exist: Unix resolves `x/..` only when `x` does, Windows by the text alone.
        let relative = Path::new("..").join(dir.file_name().unwrap()).join(name);
        let found = resolve(relative.to_str().unwrap(), dir).unwrap();
        assert!(
            found.is_absolute() && found.is_file(),
            "{}",
            found.display()
        );
        // A name on PATH, as the system's shell would find it.
        #[cfg(windows)]
        let shell = "cmd";
        #[cfg(not(windows))]
        let shell = "sh";
        let found = resolve(shell, dir).unwrap();
        assert!(
            found.is_absolute() && found.is_file(),
            "{}",
            found.display()
        );
        // A folder is no program.
        assert!(resolve(&dir.display().to_string(), dir).is_err());
    }

    #[test]
    fn the_environment_is_cleared_but_for_the_system() {
        let set = BTreeMap::from([("D2_LAYOUT".to_owned(), "elk".to_owned())]);
        let env = child_env(&["NO_SUCH_VARIABLE_AT_ALL".to_owned()], &set);
        let names: Vec<&OsString> = env.iter().map(|(name, _)| name).collect();
        assert!(names.iter().all(|n| {
            let n = n.to_string_lossy();
            n == "D2_LAYOUT" || SYSTEM_VARS.contains(&n.as_ref())
        }));
        assert!(env.contains(&("D2_LAYOUT".into(), "elk".into())));
        assert!(names.iter().any(|n| *n == "PATH"), "{names:?}");
    }

    #[test]
    fn the_front_end_sets_the_log_prefix() {
        let settings = parsed(&renderer("")).unwrap();
        let process = settings.process.as_ref().unwrap();
        assert_eq!(*process.log_prefix(), "polarion");
        // Set on a clone, for the renderer all clones share.
        settings.clone().log_as("polarion mcp");
        assert_eq!(*process.log_prefix(), "polarion mcp");
        // Without renderers there is nothing to log.
        RendererSettings::none().log_as("polarion mcp");
    }

    /// Each way of killing a group kills every process in it: a shell in a group of its own
    /// with a child that holds standard output open, so the pipe ends only once both are dead.
    #[cfg(unix)]
    #[test]
    fn process_groups_are_killed_by_the_program_and_by_the_shell() {
        use std::io::{BufRead as _, BufReader};
        use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
        assert!(killer().is_some());
        let killers = ["/bin/kill", "/usr/bin/kill"]
            .into_iter()
            .filter(|k| Path::new(k).is_file())
            .map(Killer::Program)
            .chain([Killer::Shell]);
        for killer in killers {
            let mut leader = Command::new("/bin/sh")
                .args(["-c", "sleep 30 & echo started; wait"])
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut stdout = BufReader::new(leader.stdout.take().unwrap());
            let mut line = String::new();
            stdout.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "started");
            assert!(kill_group_with(killer, leader.id()), "{killer:?}");
            assert_eq!(leader.wait().unwrap().signal(), Some(9), "{killer:?}");
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut stdout, &mut std::io::sink());
                let _ = tx.send(());
            });
            assert!(
                rx.recv_timeout(Duration::from_secs(5)).is_ok(),
                "{killer:?} left the child running"
            );
        }
    }

    #[test]
    fn slots_are_waited_for_until_the_deadline() {
        let slots = Slots::new(1);
        let soon = || Instant::now() + Duration::from_millis(50);
        let first = slots.acquire(soon()).unwrap();
        let started = Instant::now();
        assert!(slots.acquire(soon()).is_none());
        assert!(started.elapsed() >= Duration::from_millis(40));
        // A deadline that has passed never waits.
        assert!(
            slots
                .acquire(Instant::now() - Duration::from_secs(1))
                .is_none()
        );
        drop(first);
        // A free slot is taken even then.
        drop(
            slots
                .acquire(Instant::now() - Duration::from_secs(1))
                .unwrap(),
        );

        // Given back by another render while one waits.
        let slots = Arc::new(Slots::new(1));
        let held = slots.acquire(soon()).unwrap();
        let waiter = {
            let slots = Arc::clone(&slots);
            std::thread::spawn(move || {
                slots
                    .acquire(Instant::now() + Duration::from_secs(10))
                    .is_some()
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        drop(held);
        assert!(waiter.join().unwrap());
    }
}
