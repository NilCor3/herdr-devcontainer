//! Tells herdr about agents running inside a container pane.
//!
//! herdr finds agents by their process on the host, and in a container pane
//! that process is `devcontainer exec`, so herdr can't see `claude` inside it.
//! The pane relays instead: the agent's own hooks (in the container, from the
//! dotfiles) append one line per lifecycle event to a file named after the
//! pane's tag, and a watcher in the container follows that file and prints
//! the lines here. Each line becomes a `herdr pane report-agent` (state, and a
//! resume command for after a herdr restart) or `release-agent`.
//!
//! A report is authoritative: herdr does no detection of its own for the pane,
//! so every state change is reported, and a release is sent explicitly when
//! the agent ends (herdr can't see the container's prompt come back).
//! A `/proc` scan in the same watcher is the backup for an agent that dies
//! without its end hook.
//!
//! Adding an agent: a row in [`AGENTS`], its hooks writing
//! `<key> <event> [session]` lines (see [`EVENT_DIR`]), and the docs.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;

use crate::supervise::PANE_VAR;

/// One agent the watcher knows.
pub struct Agent {
    /// The first word of its event lines, written by its hooks.
    pub key: &'static str,
    /// The name herdr shows. Not herdr's own name for the agent: herdr's
    /// integrations own those (and can't see container panes anyway).
    pub label: &'static str,
    /// Its process name (`/proc/<pid>/comm`), for the crash backup.
    pub process: &'static str,
    /// How to reopen a session after a herdr restart. herdr types it into the
    /// restored pane's default shell, which is the container shell.
    pub resume: fn(&str) -> Vec<String>,
}

pub const AGENTS: &[Agent] = &[Agent {
    key: "claude",
    label: "claude-devc",
    process: "claude",
    resume: |session| vec!["claude".into(), "--resume".into(), session.into()],
}];

/// Where hooks append events: `<EVENT_DIR>/<the pane's HERDR_DEVC_PANE>`.
pub const EVENT_DIR: &str = "/tmp/herdr-devc";

/// herdr's name for this integration; `herdr:` is reserved for its own.
const SOURCE: &str = "herdr-devc";

/// Runs in the container, carrying the pane's tag (so closing the pane ends it
/// with everything else). Prints `event <line>` for each new event line, and
/// `procs <names…>` whenever the set of this pane's agent processes changes.
/// Builtins only in the scan loop: it runs once a second.
const WATCH_SCRIPT: &str = r#"f="/tmp/herdr-devc/$HERDR_DEVC_PANE"
mkdir -p /tmp/herdr-devc && : >> "$f" || exit 1
tail -n 0 -F "$f" 2>/dev/null | while IFS= read -r l; do echo "event $l"; done &
prev=""
while sleep 1; do
  now=""
  for d in /proc/[0-9]*; do
    read -r c < "$d/comm" 2>/dev/null || continue
    for a in "$@"; do
      [ "$c" = "$a" ] || continue
      tr '\0' '\n' 2>/dev/null < "$d/environ" | grep -qxF "HERDR_DEVC_PANE=$HERDR_DEVC_PANE" && now="$now $a"
    done
  done
  [ "$now" = "$prev" ] || echo "procs$now"
  prev=$now
done"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Report {
        label: &'static str,
        state: &'static str,
        resume: Option<Vec<String>>,
    },
    Release {
        label: &'static str,
    },
}

/// What the watcher has told herdr so far, per agent.
#[derive(Debug, Default)]
pub struct Tracker {
    sessions: std::collections::HashMap<&'static str, Option<String>>,
    running: Vec<&'static str>,
}

impl Tracker {
    fn reported(&self, label: &str) -> bool {
        self.sessions.contains_key(label)
    }

    /// The herdr calls one watcher line asks for.
    pub fn handle(&mut self, line: &str) -> Vec<Call> {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("event") => {
                let (Some(key), Some(event)) = (words.next(), words.next()) else {
                    return vec![];
                };
                let Some(agent) = AGENTS.iter().find(|a| a.key == key) else {
                    return vec![];
                };
                let state = match event {
                    "SessionStart" => {
                        let session = words.next().map(str::to_string);
                        self.sessions.insert(agent.label, session);
                        "idle"
                    }
                    "UserPromptSubmit" | "PostToolUse" => "working",
                    "Stop" => "idle",
                    "Notification" => "blocked",
                    "SessionEnd" => {
                        return if self.sessions.remove(agent.label).is_some() {
                            vec![Call::Release { label: agent.label }]
                        } else {
                            vec![]
                        };
                    }
                    _ => return vec![],
                };
                // A state for an agent that never reported its start (the hook
                // was added mid-session): still tracked, just not resumable.
                let session = self.sessions.entry(agent.label).or_insert(None);
                vec![Call::Report {
                    label: agent.label,
                    state,
                    resume: session.as_deref().map(agent.resume),
                }]
            }
            Some("procs") => {
                let now: Vec<&'static str> = AGENTS
                    .iter()
                    .filter(|a| line.split_whitespace().skip(1).any(|w| w == a.process))
                    .map(|a| a.process)
                    .collect();
                // Only changes count. A new process that no hook reported (an
                // agent without hooks, or hooks not installed) is reported as
                // idle without a resume command; one that was seen and is gone
                // is released. The start hook can run before or after the scan
                // sees the process, so neither order reports twice wrongly.
                let mut calls = vec![];
                for agent in AGENTS {
                    let was = self.running.contains(&agent.process);
                    let is = now.contains(&agent.process);
                    if !was && is && !self.reported(agent.label) {
                        self.sessions.insert(agent.label, None);
                        calls.push(Call::Report {
                            label: agent.label,
                            state: "idle",
                            resume: None,
                        });
                    } else if was && !is && self.reported(agent.label) {
                        self.sessions.remove(agent.label);
                        calls.push(Call::Release { label: agent.label });
                    }
                }
                self.running = now;
                calls
            }
            _ => vec![],
        }
    }

    /// Releases for everything still reported: the pane is leaving this
    /// container (a rebuild) while herdr keeps the pane.
    pub fn release_all(&mut self) -> Vec<Call> {
        let calls = self
            .sessions
            .keys()
            .map(|label| Call::Release { label })
            .collect();
        self.sessions.clear();
        calls
    }
}

/// The herdr CLI argv for a call. `--seq` must grow with every call from this
/// source, across processes too, so it is the time in nanoseconds.
pub fn herdr_args(call: &Call, pane_id: &str, seq: u128) -> Vec<String> {
    let seq = seq.to_string();
    match call {
        Call::Report {
            label,
            state,
            resume,
        } => {
            let mut args: Vec<String> = [
                "pane",
                "report-agent",
                "--source",
                SOURCE,
                "--agent",
                label,
                "--state",
                state,
                "--seq",
                &seq,
                pane_id,
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            if let Some(resume) = resume {
                args.push("--".into());
                args.extend(resume.iter().cloned());
            }
            args
        }
        // The pane id must come first here; release-agent rejects it after the flags.
        Call::Release { label } => [
            "pane",
            "release-agent",
            pane_id,
            "--source",
            SOURCE,
            "--agent",
            label,
            "--seq",
            &seq,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    }
}

fn now_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// The herdr pane this process runs in, when it runs in herdr at all.
fn herdr_pane() -> Option<(String, String)> {
    if std::env::var("HERDR_ENV").ok().as_deref() != Some("1") {
        return None;
    }
    let pane = std::env::var("HERDR_PANE_ID")
        .ok()
        .filter(|p| !p.is_empty())?;
    let bin = std::env::var("HERDR_BIN_PATH")
        .ok()
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "herdr".into());
    Some((bin, pane))
}

fn send(bin: &str, pane: &str, call: &Call) {
    let _ = Command::new(bin)
        .args(herdr_args(call, pane, now_ns()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// The watcher for one connection to one container.
pub struct Watcher {
    child: Child,
    thread: JoinHandle<Tracker>,
    bin: String,
    pane: String,
}

impl Watcher {
    /// Starts watching; `None` outside herdr or when docker can't start it
    /// (the pane then works as before, just without agent tracking).
    pub fn start(container_id: &str, user: Option<&str>, tag: &str) -> Option<Watcher> {
        let (bin, pane) = herdr_pane()?;
        let mut cmd = Command::new("docker");
        cmd.arg("exec");
        if let Some(user) = user {
            cmd.args(["-u", user]);
        }
        let mut child = cmd
            .args(["-e", &format!("{PANE_VAR}={tag}"), container_id])
            .args(["sh", "-c", WATCH_SCRIPT, "sh"])
            .args(AGENTS.iter().map(|a| a.process))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let (b, p) = (bin.clone(), pane.clone());
        let thread = std::thread::spawn(move || {
            let mut tracker = Tracker::default();
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                for call in tracker.handle(&line) {
                    send(&b, &p, &call);
                }
            }
            tracker
        });
        Some(Watcher {
            child,
            thread,
            bin,
            pane,
        })
    }

    /// Stops watching. `release` clears what is still reported; not on a
    /// hangup, where herdr may be shutting down and saving the resume command.
    pub fn stop(mut self, release: bool) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Ok(mut tracker) = self.thread.join() {
            if release {
                for call in tracker.release_all() {
                    send(&self.bin, &self.pane, &call);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resume(id: &str) -> Option<Vec<String>> {
        Some(vec!["claude".into(), "--resume".into(), id.into()])
    }

    #[test]
    fn a_claude_session_is_reported_through_its_states_and_released() {
        let mut t = Tracker::default();
        let report = |state, resume| Call::Report {
            label: "claude-devc",
            state,
            resume,
        };
        assert_eq!(
            t.handle("event claude SessionStart abc"),
            vec![report("idle", resume("abc"))]
        );
        assert_eq!(
            t.handle("event claude UserPromptSubmit abc"),
            vec![report("working", resume("abc"))]
        );
        assert_eq!(
            t.handle("event claude Notification abc"),
            vec![report("blocked", resume("abc"))]
        );
        assert_eq!(
            t.handle("event claude PostToolUse abc"),
            vec![report("working", resume("abc"))]
        );
        assert_eq!(
            t.handle("event claude Stop abc"),
            vec![report("idle", resume("abc"))]
        );
        assert_eq!(
            t.handle("event claude SessionEnd abc"),
            vec![Call::Release {
                label: "claude-devc"
            }]
        );
        // Nothing left to release.
        assert_eq!(t.handle("event claude SessionEnd abc"), vec![]);
    }

    #[test]
    fn a_state_without_a_start_is_reported_without_a_resume_command() {
        let mut t = Tracker::default();
        assert_eq!(
            t.handle("event claude UserPromptSubmit"),
            vec![Call::Report {
                label: "claude-devc",
                state: "working",
                resume: None
            }]
        );
    }

    #[test]
    fn an_agent_without_hooks_is_tracked_from_the_scan_alone() {
        let mut t = Tracker::default();
        assert_eq!(
            t.handle("procs claude"),
            vec![Call::Report {
                label: "claude-devc",
                state: "idle",
                resume: None
            }]
        );
        // Its start hook arriving later adds the resume command.
        assert_eq!(
            t.handle("event claude SessionStart abc"),
            vec![Call::Report {
                label: "claude-devc",
                state: "idle",
                resume: resume("abc")
            }]
        );
        assert_eq!(
            t.handle("procs"),
            vec![Call::Release {
                label: "claude-devc"
            }]
        );
    }

    #[test]
    fn an_agent_that_vanishes_without_its_end_hook_is_released() {
        let mut t = Tracker::default();
        t.handle("event claude SessionStart abc");
        // The scan had not seen it yet: no release for "not running", and no
        // second report for one a hook already reported.
        assert_eq!(t.handle("procs"), vec![]);
        assert_eq!(t.handle("procs claude"), vec![]);
        assert_eq!(
            t.handle("procs"),
            vec![Call::Release {
                label: "claude-devc"
            }]
        );
    }

    #[test]
    fn unknown_agents_events_and_lines_are_ignored() {
        let mut t = Tracker::default();
        assert_eq!(t.handle("event codex SessionStart x"), vec![]);
        assert_eq!(t.handle("event claude PreCompact x"), vec![]);
        assert_eq!(t.handle("garbage"), vec![]);
        assert_eq!(t.handle(""), vec![]);
    }

    #[test]
    fn release_all_clears_what_is_reported() {
        let mut t = Tracker::default();
        t.handle("event claude SessionStart abc");
        assert_eq!(
            t.release_all(),
            vec![Call::Release {
                label: "claude-devc"
            }]
        );
        assert_eq!(t.release_all(), vec![]);
    }

    #[test]
    fn herdr_args_put_the_pane_where_each_command_wants_it() {
        let report = Call::Report {
            label: "claude-devc",
            state: "working",
            resume: resume("abc"),
        };
        assert_eq!(
            herdr_args(&report, "w1:p1", 7),
            [
                "pane",
                "report-agent",
                "--source",
                "herdr-devc",
                "--agent",
                "claude-devc",
                "--state",
                "working",
                "--seq",
                "7",
                "w1:p1",
                "--",
                "claude",
                "--resume",
                "abc"
            ]
        );
        let release = Call::Release {
            label: "claude-devc",
        };
        assert_eq!(
            herdr_args(&release, "w1:p1", 8),
            [
                "pane",
                "release-agent",
                "w1:p1",
                "--source",
                "herdr-devc",
                "--agent",
                "claude-devc",
                "--seq",
                "8"
            ]
        );
    }
}
