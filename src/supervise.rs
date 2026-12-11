//! Keeps a pane alive across a container rebuild.
//!
//! The container shell runs as a child, not in place of this process. When it
//! ends and its container is gone (removed by a rebuild, from herdr or VS Code)
//! the pane waits for the project's next running container and starts a fresh
//! shell there, instead of closing. Its scrollback stays; what ran in the old
//! container (the shell's state, jobs, servers) does not.
//!
//! The child runs in its own process group and owns the terminal, as a job of
//! an interactive shell does: Ctrl-C and Ctrl-Z reach only the container shell,
//! and herdr, which reads the pane's foreground process, sees the child (with
//! its HERDR_AGENT) rather than this supervisor.

use std::io::IsTerminal;
use std::os::fd::AsFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nix::sys::signal::{sigprocmask, SigSet, SigmaskHow, Signal};
use nix::unistd::{getpgrp, setpgid, tcsetpgrp, Pid};
use sha2::{Digest, Sha256};

use crate::discover;
use crate::error::Error;

const POLL: Duration = Duration::from_secs(2);

/// Gives the terminal to `pgrp`. SIGTTOU is blocked around the call: a process
/// outside the foreground group that changes it would otherwise be stopped.
/// Blocked, not ignored, because an ignored signal stays ignored across exec.
fn give_terminal(pgrp: Pid) {
    if std::io::stdin().is_terminal() {
        give_fd0(pgrp);
    }
}

/// Raw system calls only on fd 0: also called between fork and exec, where
/// std's stdin (a lock) isn't safe.
fn give_fd0(pgrp: Pid) {
    let mut ttou = SigSet::empty();
    ttou.add(Signal::SIGTTOU);
    let mut old = SigSet::empty();
    let _ = sigprocmask(SigmaskHow::SIG_BLOCK, Some(&ttou), Some(&mut old));
    // SAFETY: fd 0 stays open for the life of the process.
    let _ = tcsetpgrp(unsafe { std::os::fd::BorrowedFd::borrow_raw(0) }, pgrp);
    let _ = sigprocmask(SigmaskHow::SIG_SETMASK, Some(&old), None);
}

/// Runs argv in its own process group in the foreground, waits, and takes the
/// terminal back. Returns the exit code, 128 + signal when killed by one.
pub fn run_child(argv: &[String], agent: Option<&str>) -> std::io::Result<i32> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    if let Some(agent) = agent {
        cmd.env("HERDR_AGENT", agent);
    }
    let tty = std::io::stdin().is_terminal();
    // The child takes the terminal itself before exec, so it never reads it
    // while still in the background (which would stop it with SIGTTIN).
    unsafe {
        cmd.pre_exec(move || {
            let me = nix::unistd::getpid();
            setpgid(me, me).map_err(std::io::Error::from)?;
            if tty {
                give_fd0(me);
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    let pid = Pid::from_raw(child.id() as i32);
    let _ = setpgid(pid, pid);
    give_terminal(pid);
    let status = child.wait();
    give_terminal(getpgrp());
    let status = status?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
}

/// Set by SIGHUP/SIGTERM: herdr closes a pane with SIGHUP.
static HUNG_UP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_hangup(_: nix::libc::c_int) {
    HUNG_UP.store(true, Ordering::SeqCst);
}

/// Catches the pane closing instead of dying from it, so the container side
/// can be cleaned up first (see [`kill_tagged`]). A handler, not SIG_IGN: the
/// child's exec resets it, so `devcontainer exec` still dies from the hangup.
pub fn catch_hangup() {
    use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler};
    let action = SigAction::new(
        SigHandler::Handler(on_hangup),
        SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    for sig in [Signal::SIGHUP, Signal::SIGTERM] {
        // SAFETY: the handler only stores to an atomic.
        let _ = unsafe { sigaction(sig, &action) };
    }
}

pub fn hung_up() -> bool {
    HUNG_UP.load(Ordering::SeqCst)
}

/// Marks everything one pane starts in the container: children inherit it.
pub const PANE_VAR: &str = "HERDR_DEVC_PANE";

/// Unique per pane process: host pid plus start time.
pub fn pane_tag() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

/// Finds the processes carrying `PANE_VAR=<tag>` in their environment, sends
/// them SIGHUP, and SIGKILL a second later to what is left.
const KILL_TAGGED: &str = r#"t="$1"; pids=""
for d in /proc/[0-9]*; do
  tr '\0' '\n' 2>/dev/null < "$d/environ" | grep -qxF "$t" && pids="$pids ${d#/proc/}"
done
[ -n "$pids" ] || exit 0
kill -HUP $pids 2>/dev/null; sleep 1; kill -KILL $pids 2>/dev/null; exit 0"#;

/// Ends what a closed pane left running in the container. Killing the host's
/// `devcontainer exec` doesn't reach the shell `docker exec` started: it keeps
/// running (claude included) until the container stops.
///
/// As the pane's user, not root: without CAP_SYS_PTRACE (Docker's default)
/// root can't read another user's /proc/<pid>/environ, but the owner can.
pub fn kill_tagged(container_id: &str, user: Option<&str>, tag: &str) {
    let mut cmd = Command::new("docker");
    cmd.arg("exec");
    if let Some(user) = user {
        cmd.args(["-u", user]);
    }
    let _ = cmd
        .args([container_id, "sh", "-c", KILL_TAGGED, "sh"])
        .arg(format!("{PANE_VAR}={tag}"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Whether docker says the container runs. Gone, stopped or unanswerable all
/// count as not running.
pub fn container_running(container_id: &str) -> bool {
    Command::new("docker")
        .args(["inspect", "--format", "{{.State.Running}}", container_id])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false)
}

fn stop_marker(state_dir: &Path, repo_root: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let digest = Sha256::digest(repo_root.as_os_str().as_bytes());
    state_dir.join("stopping").join(format!("{digest:x}"))
}

/// Called by Stop container with the ids it stops: panes in those containers
/// close instead of waiting. Keyed on the container, not a time window, so a
/// later stop by someone else (docker stop, a Docker restart) still waits.
pub fn mark_stopping(repo_root: &Path, container_ids: &[String]) -> Result<(), Error> {
    let path = stop_marker(&crate::lockfile::state_dir()?, repo_root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, container_ids.join("\n"))?;
    Ok(())
}

/// docker ps gives short ids, devcontainer up full ones: either may be a prefix.
fn same_id(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

fn stopped_on_purpose_in(state_dir: &Path, repo_root: &Path, container_id: &str) -> bool {
    std::fs::read_to_string(stop_marker(state_dir, repo_root))
        .map(|ids| ids.lines().any(|id| same_id(id.trim(), container_id)))
        .unwrap_or(false)
}

pub fn stopped_on_purpose(repo_root: &Path, container_id: &str) -> bool {
    crate::lockfile::state_dir()
        .map(|dir| stopped_on_purpose_in(&dir, repo_root, container_id))
        .unwrap_or(false)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Wait {
    /// A running container is back: reconnect.
    Running,
    /// You asked to start it (nobody else was going to).
    StartNow,
    /// Close the pane.
    GiveUp,
}

/// What a line typed while waiting means: "r" starts the container, anything
/// else closes the pane.
pub fn answer(line: &str) -> Wait {
    if line.trim().eq_ignore_ascii_case("r") {
        Wait::StartNow
    } else {
        Wait::GiveUp
    }
}

/// Waits for the repo's container to run again, polling docker every couple of
/// seconds. A rebuild (here or in VS Code) brings it back by itself; a stopped
/// container doesn't, hence the prompt.
pub fn wait_for_container(repo_root: &Path, config_files: &[PathBuf], container_id: &str) -> Wait {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    eprintln!(
        "\r\ndev container for {} is gone (rebuilding?); waiting for it to come back.\r\n\
         r + Enter: start it now · Enter: close this pane",
        repo_root.display()
    );
    let stdin = std::io::stdin();
    let tty = stdin.is_terminal();
    loop {
        if hung_up() || stopped_on_purpose(repo_root, container_id) {
            return Wait::GiveUp;
        }
        if let Ok(list) = discover::list(repo_root, config_files) {
            if list.iter().any(|c| c.state == "running") {
                return Wait::Running;
            }
        }
        if tty {
            let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
            let ready = poll(&mut fds, PollTimeout::from(POLL.as_millis() as u16)).unwrap_or(0);
            if ready > 0 {
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
                    return Wait::GiveUp;
                }
                return answer(&line);
            }
        } else {
            std::thread::sleep(POLL);
        }
    }
}

/// Command for a reconnecting agent pane: Claude resumes its latest
/// conversation in that folder instead of starting a new one. With no
/// conversation there yet (nothing was sent before the rebuild), `--continue`
/// exits with an error and would close the pane, so a fresh one starts instead.
pub fn reconnect_command(cmd: &str, agent: Option<&str>) -> String {
    if agent == Some("claude")
        && !cmd
            .split_whitespace()
            .any(|w| w == "--continue" || w == "-c")
    {
        format!("{cmd} --continue || {cmd}")
    } else {
        cmd.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_containers_stop_container_stopped_count_as_on_purpose() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = Path::new("/u/dev/p/p");
        let marker = stop_marker(tmp.path(), repo);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, "46d59f091cc9\nabc123def456").unwrap();
        // devcontainer up reports full ids, docker ps short ones.
        assert!(stopped_on_purpose_in(
            tmp.path(),
            repo,
            "46d59f091cc9e0b1c2d3"
        ));
        assert!(stopped_on_purpose_in(tmp.path(), repo, "abc123def456"));
        // A later container of the same repo, stopped some other way, waits.
        assert!(!stopped_on_purpose_in(tmp.path(), repo, "fff000aaa111"));
        assert!(!stopped_on_purpose_in(tmp.path(), repo, ""));
        // Another repo's marker doesn't count.
        assert!(!stopped_on_purpose_in(
            tmp.path(),
            Path::new("/u/dev/q/q"),
            "46d59f091cc9"
        ));
    }

    #[test]
    fn only_r_starts_the_container() {
        assert_eq!(answer("r\n"), Wait::StartNow);
        assert_eq!(answer(" R \n"), Wait::StartNow);
        assert_eq!(answer("\n"), Wait::GiveUp);
        assert_eq!(answer("q\n"), Wait::GiveUp);
    }

    #[test]
    fn claude_continues_on_reconnect_and_other_commands_are_left_alone() {
        assert_eq!(
            reconnect_command("claude", Some("claude")),
            "claude --continue || claude"
        );
        assert_eq!(
            reconnect_command("claude --model opus", Some("claude")),
            "claude --model opus --continue || claude --model opus"
        );
        assert_eq!(
            reconnect_command("claude --continue", Some("claude")),
            "claude --continue"
        );
        assert_eq!(reconnect_command("claude -c", Some("claude")), "claude -c");
        assert_eq!(reconnect_command("codex", Some("codex")), "codex");
        assert_eq!(
            reconnect_command("source env.sh && claude", None),
            "source env.sh && claude"
        );
    }

    #[test]
    fn a_missing_container_is_not_running() {
        assert!(!container_running("no-such-container-herdr-devc-test"));
    }

    #[test]
    fn the_childs_exit_code_comes_back() {
        let code = run_child(&["sh".into(), "-c".into(), "exit 3".into()], None).unwrap();
        assert_eq!(code, 3);
        let code = run_child(&["sh".into(), "-c".into(), "kill -TERM $$".into()], None).unwrap();
        assert_eq!(code, 128 + 15);
    }
}
