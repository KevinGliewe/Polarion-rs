//! The child processes the front ends start: the diagram renderers of the Markdown writes and the
//! workers that run scripts (crate `polarion-script`). Each gets a cleared environment
//! ([`child_env`]), runs in a group of its own where the system has one ([`isolate`]), and is killed
//! with the processes it started ([`kill_tree`], [`kill_group`]).

use std::collections::BTreeMap;
use std::ffi::OsString;
#[cfg(any(unix, windows))]
use std::path::Path;
#[cfg(any(unix, windows))]
use std::process::Stdio;
use std::process::{Child, Command};

/// Variables of the system passed on to every child; the rest of the environment, the
/// credentials of this process included, is cleared. Windows programs need these to start (and
/// `.cmd` wrappers, Java and Node to find their folders).
#[cfg(windows)]
pub const SYSTEM_VARS: &[&str] = &[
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
/// Variables of the system passed on to every child; the rest of the environment, the
/// credentials of this process included, is cleared.
#[cfg(not(windows))]
pub const SYSTEM_VARS: &[&str] = &["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE"];

/// The environment of a child: [`SYSTEM_VARS`] and `inherit` as this process has them, then
/// `set`. Give it to [`Command::env_clear`]ed commands.
pub fn child_env(inherit: &[String], set: &BTreeMap<String, String>) -> Vec<(OsString, OsString)> {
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

/// A child in a process group of its own, so that it can be killed with the processes it
/// starts.
#[cfg(unix)]
pub fn isolate(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0);
}

/// Windows has no process groups that std could kill: the tree is killed by its parent ids
/// (`taskkill /T`, [`kill_group`]). `CREATE_NO_WINDOW`: no console window opens for a console
/// child under a host that has none (an MCP client's GUI).
#[cfg(windows)]
pub fn isolate(command: &mut Command) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

/// No process groups on this system.
#[cfg(not(any(unix, windows)))]
pub fn isolate(_: &mut Command) {}

/// Kill a child and the processes it started, then the child itself in case that did not work.
/// `exited`: the child has ended (and was waited for), only what it started may run.
pub fn kill_tree(child: &mut Child, exited: bool) {
    if !kill_group(child.id(), exited) {
        let _ = child.kill();
    }
}

/// What kills a process group on Unix, without unsafe code and further dependencies.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Killer {
    /// The system's `kill` program (`/bin/kill`, `/usr/bin/kill`).
    Program(&'static str),
    /// The `kill` built into `/bin/sh`, which POSIX requires: slim images (`debian:*-slim`, so
    /// the official ones) have no `kill` program, which comes with `procps` there.
    Shell,
}

/// The [`Killer`] of this system, `None` without `/bin/kill`, `/usr/bin/kill` and `/bin/sh`.
#[cfg(unix)]
pub(crate) fn killer() -> Option<Killer> {
    ["/bin/kill", "/usr/bin/kill"]
        .into_iter()
        .find(|k| Path::new(k).is_file())
        .map(Killer::Program)
        .or_else(|| Path::new("/bin/sh").is_file().then_some(Killer::Shell))
}

/// That the processes a child starts can be killed with it: on Unix, that there is a `kill`
/// program or `/bin/sh`. Checked before children are configured: a child whose children could not
/// be killed would leave them running after every timeout, unnoticed.
#[cfg(unix)]
pub fn check_killer() -> std::result::Result<(), String> {
    const NONE: &str = "the processes a renderer starts could not be killed with it: there is \
                        no /bin/kill, /usr/bin/kill or /bin/sh";
    killer().map(|_| ()).ok_or_else(|| NONE.to_owned())
}

/// That the processes a child starts can be killed with it (always, here).
#[cfg(not(unix))]
pub fn check_killer() -> std::result::Result<(), String> {
    Ok(())
}

/// Kill the process group of the child `pid` ([`isolate`]d); whether that worked. The group
/// outlives its leader while a member runs, and its id is not reused before.
#[cfg(unix)]
pub fn kill_group(pid: u32, _exited: bool) -> bool {
    killer().is_some_and(|killer| kill_group_with(killer, pid))
}

/// Kill a process group with `killer`, with no input and no output. `-s KILL --` is the form
/// POSIX gives for a negative id, and the one dash's built-in `kill` parses (it takes `-KILL --`
/// for a signal and a bad id).
#[cfg(unix)]
pub(crate) fn kill_group_with(killer: Killer, pid: u32) -> bool {
    let group = format!("-{pid}");
    match killer {
        Killer::Program(kill) => quiet(Command::new(kill).args(["-s", "KILL", "--", &group])),
        // The group as an argument of the script, never in its text.
        Killer::Shell => {
            quiet(Command::new("/bin/sh").args(["-c", "kill -s KILL -- \"$1\"", "sh", &group]))
        }
    }
}

/// Kill the child `pid` and the processes it started, by their parent ids: the system's
/// `taskkill /T`, with no input and no output; whether that worked. `exited`: the child has
/// ended, and its children can no longer be found that way.
#[cfg(windows)]
pub fn kill_group(pid: u32, exited: bool) -> bool {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if exited {
        return false;
    }
    let taskkill = std::env::var_os("SYSTEMROOT")
        .map(|root| Path::new(&root).join("System32").join("taskkill.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "taskkill".into());
    quiet(
        Command::new(taskkill)
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW),
    )
}

/// No process groups on this system: nothing is killed.
#[cfg(not(any(unix, windows)))]
pub fn kill_group(_pid: u32, _exited: bool) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Each way of killing a group kills every process in it: a shell in a group of its own
    /// with a child that holds standard output open, so the pipe ends only once both are dead.
    #[cfg(unix)]
    #[test]
    fn process_groups_are_killed_by_the_program_and_by_the_shell() {
        use std::io::{BufRead as _, BufReader};
        use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
        use std::sync::mpsc;
        use std::time::Duration;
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
}
