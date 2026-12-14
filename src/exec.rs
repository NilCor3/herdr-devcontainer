use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Shell,
    Command(String),
}

/// Carries the mapped working directory into the container. `devcontainer exec`
/// has no workdir option, so the directory travels as an env var and a fixed
/// script `cd`s into it: no repository path is ever spliced into a shell string.
pub const CWD_VAR: &str = "HERDR_DEVC_CWD";

/// `wait_for` from the config: a file in the container (a leading `~/` means the
/// container user's home) and how long after the container started to wait for
/// it. Values travel as env vars, like the workdir.
pub const WAIT_FOR_VAR: &str = "HERDR_DEVC_WAIT_FOR";
pub const WAIT_SECS_VAR: &str = "HERDR_DEVC_WAIT_SECS";

/// VS Code stops a container ~10 s after the project's last window closes
/// (`shutdownAction: stopContainer`), killing every pane in it. Its shutdown
/// monitor first lists the container's processes and skips the stop when one
/// carries this variable with a session id other than the closing window's
/// (remote-containers `dist/shutdown/shutdownMonitorProcess.js`, 0.486). Panes
/// that carry it therefore keep the container running while they're open.
/// Undocumented VS Code behaviour: opt-in via `keep_container_running`.
pub const VSCODE_SESSION_VAR: &str = "VSCODE_REMOTE_CONTAINERS_SESSION";
pub const VSCODE_SESSION_ID: &str = "herdr-devcontainer";

/// Run by `sh` inside the container before the real shell.
///
/// First the optional wait: personal setup in a new container (VS Code's dotfiles
/// install) can still be running when a pane opens, and a shell started then
/// loads the image's rc files instead. So, if the file is missing and the
/// container (PID 1) started less than the configured seconds ago, wait for the
/// rest of that window. An old container without the file never waits.
///
/// The file is written on any exit, so panes never wait for nothing; a first
/// line starting with `failed` (e.g. `failed: exit 1 at mise install; log: …`)
/// is said in every pane, since the shell otherwise just looks misconfigured.
///
/// Then the `cd`. A directory that is not visible there (a checkout outside the
/// mount) is reported, not fatal.
pub const CD_SCRIPT: &str = concat!(
    r#"f=${HERDR_DEVC_WAIT_FOR:-}; "#,
    r#"if [ -n "$f" ]; then "#,
    r#"case $f in "~/"*) f="$HOME/${f#??}";; esac; "#,
    r#"now=$(date +%s); started=$(stat -c %Y /proc/1 2>/dev/null || echo "$now"); "#,
    r#"left=$(( ${HERDR_DEVC_WAIT_SECS:-0} - (now - started) )); "#,
    r#"if [ ! -e "$f" ] && [ "$left" -gt 0 ]; then "#,
    r#"echo "waiting for $f (personal setup still running, up to ${left}s) ..." >&2; "#,
    r#"while [ ! -e "$f" ] && [ "$left" -gt 0 ]; do sleep 1; left=$((left - 1)); done; "#,
    r#"[ -e "$f" ] || echo "note: $f did not appear; starting anyway" >&2; "#,
    r#"fi; "#,
    r#"s=$(head -n 1 "$f" 2>/dev/null); "#,
    r#"case $s in failed*) echo "warning: personal setup $s ($f). Fix the cause, then rebuild the container (prefix+s -> Rebuild container)." >&2;; esac; "#,
    r#"fi; "#,
    r#"cd -- "$HERDR_DEVC_CWD" 2>/dev/null || "#,
    r#"echo "note: $HERDR_DEVC_CWD is not available in the container; starting in $PWD" >&2; "#,
    r#"exec "$@""#
);

/// Both `docker exec` and `devcontainer exec` start the container shell with
/// TERM=xterm (8 colours), which strips prompt themes down to their fallback
/// palette. The pane's own TERM (e.g. xterm-kitty) usually has no terminfo in
/// the image; xterm-256color ships in every common base image.
pub const CONTAINER_TERM: &str = "xterm-256color";

/// Everything the container-side invocation needs. A struct rather than a
/// parameter list because `workdir`, `shell` and the container id are all bare
/// strings — an argument-order slip between them would produce a plausible
/// argv that fails only at runtime.
#[derive(Debug, Clone)]
pub struct ExecSpec<'a> {
    pub devcontainer_bin: &'a Path,
    pub container_id: &'a str,
    /// Lets the CLI resolve the merged configuration (remoteUser, remoteEnv)
    /// exactly as VS Code does.
    pub workspace_folder: &'a Path,
    pub config: Option<&'a Path>,
    pub workdir: &'a str,
    pub shell: &'a str,
    /// The pane's COLORTERM, forwarded so truecolor themes keep working.
    pub colorterm: Option<&'a str>,
    pub env: &'a [String],
    /// `wait_for` path and `wait_timeout_secs`; see [`CD_SCRIPT`].
    pub wait_for: Option<(&'a str, u64)>,
    /// Mark the pane as a VS Code session; see [`VSCODE_SESSION_VAR`].
    pub vscode_session: bool,
    pub payload: &'a Payload,
}

/// Shells verified to accept combined POSIX-style startup flags (`-li`,
/// `-lic`). Not every shell does: `tcsh -lic` fails outright with "Unknown
/// option", and a shell that rejects its own flags produces a pane that never
/// opens — worse than the plain `sh` this replaced. Anything not on this list
/// is driven with bare `-c`, which every shell worth naming accepts, and its
/// own rc handling is left to it.
const LOGIN_INTERACTIVE_SHELLS: &[&str] = &[
    "ash", "busybox", "dash", "fish", "ksh", "ksh93", "mksh", "pdksh", "sh", "yash", "zsh",
];

/// The startup flags that make `shell` read the rc file its container's setup
/// scripts write to, or `None` for a shell whose flags we cannot assume.
///
/// Interactive is the point: zsh sources `~/.zshrc`, and bash `~/.bashrc`,
/// *only* when interactive, and that is where Dev Container setup scripts put
/// PATH entries and API endpoints. A login-only shell reads `~/.zprofile` and
/// stops, which is how an agent ends up bypassing a configured proxy.
///
/// bash is then the exception on the *login* half. Its manual is explicit: an
/// interactive login shell reads `/etc/profile` and the first of
/// `~/.bash_profile`, `~/.bash_login`, `~/.profile` — and reads `~/.bashrc`
/// only when interactive and **not** a login shell. Images that ship a
/// `~/.bashrc` and no profile file at all are common (`devcontainers/base` is
/// one), so adding `-l` for bash silently loses the very environment this is
/// here to collect.
fn startup_flags(shell: &str, interactive_only: bool) -> Option<&'static str> {
    let base = shell.rsplit('/').next().unwrap_or_default();
    match base {
        "bash" if interactive_only => Some("-ic"),
        "bash" => Some("-i"),
        b if LOGIN_INTERACTIVE_SHELLS.contains(&b) && interactive_only => Some("-lic"),
        b if LOGIN_INTERACTIVE_SHELLS.contains(&b) => Some("-li"),
        _ => None,
    }
}

/// The command, then the same interactive shell a shell pane gets: quitting the
/// agent drops to a prompt in the container instead of closing the pane. A
/// newline, not `;`, so a payload ending in a `# comment` can't swallow it.
fn with_shell_after(cmd: &str, shell: &str) -> String {
    match startup_flags(shell, false) {
        Some(flags) => format!("{cmd}\nexec {shell} {flags}"),
        None => format!("{cmd}\nexec {shell}"),
    }
}

fn remote_env(argv: &mut Vec<String>, assignment: String) {
    argv.push("--remote-env".to_string());
    argv.push(assignment);
}

pub fn exec_argv(spec: &ExecSpec) -> Vec<String> {
    let mut argv = vec![
        spec.devcontainer_bin.display().to_string(),
        "exec".to_string(),
        "--container-id".to_string(),
        spec.container_id.to_string(),
        "--workspace-folder".to_string(),
        spec.workspace_folder.display().to_string(),
    ];
    if let Some(cfg) = spec.config {
        argv.push("--config".to_string());
        argv.push(cfg.display().to_string());
    }
    remote_env(&mut argv, format!("{CWD_VAR}={}", spec.workdir));
    remote_env(&mut argv, format!("TERM={CONTAINER_TERM}"));
    // `docker exec` starts nothing that sets SHELL, and tools in the container
    // (agents running `$SHELL -c`) need it to name the shell they run in.
    remote_env(&mut argv, format!("SHELL={}", spec.shell));
    if let Some(ct) = spec.colorterm.filter(|c| !c.is_empty()) {
        remote_env(&mut argv, format!("COLORTERM={ct}"));
    }
    if let Some((path, secs)) = spec.wait_for {
        remote_env(&mut argv, format!("{WAIT_FOR_VAR}={path}"));
        remote_env(&mut argv, format!("{WAIT_SECS_VAR}={secs}"));
    }
    if spec.vscode_session {
        remote_env(
            &mut argv,
            format!("{VSCODE_SESSION_VAR}={VSCODE_SESSION_ID}"),
        );
    }
    // After the defaults, so a repository's `env` can override TERM/COLORTERM.
    for assignment in spec.env {
        remote_env(&mut argv, assignment.clone());
    }
    // `sh` does the cd, then execs the real shell with its arguments as argv.
    argv.extend(
        ["sh", "-c", CD_SCRIPT, "sh", spec.shell]
            .iter()
            .map(|s| s.to_string()),
    );
    match spec.payload {
        // The pane's tty already makes a flagless shell interactive; `-i` is
        // passed anyway, where it is safe to, so the shape does not depend on
        // how the pane was wired.
        Payload::Shell => {
            if let Some(flags) = startup_flags(spec.shell, false) {
                argv.push(flags.to_string());
            }
        }
        Payload::Command(cmd) => {
            argv.push(startup_flags(spec.shell, true).unwrap_or("-c").to_string());
            // Deliberately *not* prefixed with `exec`. The payload is an
            // arbitrary shell fragment, and `exec` only accepts a command:
            // `exec source env.sh && claude` dies with "exec: source: not
            // found".
            argv.push(with_shell_after(cmd, spec.shell));
        }
    }
    argv
}

/// The agent a command pane runs, so a reconnect can resume it (`claude` →
/// `claude --continue`). Only a plain first word (`claude`, `/usr/bin/codex`)
/// names one; `source env.sh && claude` or `FOO=1 claude` does not. herdr
/// learns about the agent from the watcher in `agents`, not from this.
pub fn agent_name(payload: &Payload) -> Option<String> {
    let Payload::Command(cmd) = payload else {
        return None;
    };
    let first = cmd.split_whitespace().next()?;
    let base = first.rsplit('/').next()?;
    let plain = !base.is_empty()
        && base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    (plain && base != "source" && base != ".").then(|| base.to_string())
}

/// Replaces the current process. Returns only if exec failed. (Panes use
/// `supervise::run_child` instead, to outlive a rebuild.)
pub fn exec_into(argv: &[String]) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    cmd.exec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const NO_ENV: &[String] = &[];

    fn spec<'a>(workdir: &'a str, shell: &'a str, payload: &'a Payload) -> ExecSpec<'a> {
        ExecSpec {
            devcontainer_bin: Path::new("/bin/devcontainer"),
            container_id: "c0ffee",
            workspace_folder: Path::new("/r"),
            config: None,
            workdir,
            shell,
            colorterm: None,
            env: NO_ENV,
            wait_for: None,
            vscode_session: false,
            payload,
        }
    }

    #[test]
    fn the_vscode_session_marker_is_set_only_when_asked() {
        let argv = exec_argv(&ExecSpec {
            vscode_session: true,
            ..spec("/w", "sh", &Payload::Shell)
        });
        assert!(remote_envs(&argv).contains(&"VSCODE_REMOTE_CONTAINERS_SESSION=herdr-devcontainer"));
        let argv = exec_argv(&spec("/w", "sh", &Payload::Shell));
        assert!(!remote_envs(&argv).iter().any(|e| e.starts_with("VSCODE_")));
    }

    #[test]
    fn wait_for_travels_as_env_values_only_when_configured() {
        let argv = exec_argv(&ExecSpec {
            wait_for: Some(("~/.local/state/ready", 180)),
            ..spec("/w", "sh", &Payload::Shell)
        });
        let envs = remote_envs(&argv);
        assert!(envs.contains(&"HERDR_DEVC_WAIT_FOR=~/.local/state/ready"));
        assert!(envs.contains(&"HERDR_DEVC_WAIT_SECS=180"));
        assert!(!CD_SCRIPT.contains(".local/state"));

        let argv = exec_argv(&spec("/w", "sh", &Payload::Shell));
        assert!(!remote_envs(&argv)
            .iter()
            .any(|e| e.starts_with("HERDR_DEVC_WAIT")));
    }

    /// Runs CD_SCRIPT with a local `sh`, as the container would, and reports
    /// how long it took and what it printed. `/proc/1` decides the container's
    /// age, so this only runs where that exists (Linux, i.e. CI).
    #[cfg(target_os = "linux")]
    fn run_script(wait_for: &str, secs: u64) -> (std::time::Duration, String) {
        let start = std::time::Instant::now();
        let out = std::process::Command::new("sh")
            .args(["-c", CD_SCRIPT, "sh", "true"])
            .env(CWD_VAR, "/")
            .env(WAIT_FOR_VAR, wait_for)
            .env(WAIT_SECS_VAR, secs.to_string())
            .output()
            .unwrap();
        (
            start.elapsed(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_existing_file_or_an_old_container_never_waits() {
        // /proc/1 started long ago on any CI runner, so a 1 s window has passed.
        let (took, err) = run_script("/nonexistent/ready", 1);
        assert!(took.as_secs() < 1 && err.is_empty(), "{took:?} {err}");
        let (took, err) = run_script("/", 10_000_000);
        assert!(took.as_secs() < 1 && err.is_empty(), "{took:?} {err}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_missing_file_in_a_young_container_waits_then_starts_anyway() {
        // An enormous window makes any PID 1 "young"; the loop still ends
        // because `left` counts down from the window, so cap it via the file
        // appearing: create it from a background job after ~1 s.
        let dir = std::env::temp_dir().join(format!("herdr-devc-wait-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ready = dir.join("ready");
        let _ = std::fs::remove_file(&ready);
        let touch = std::process::Command::new("sh")
            .args(["-c", "sleep 1; touch \"$1\"", "sh"])
            .arg(&ready)
            .spawn()
            .unwrap();
        let (took, err) = run_script(ready.to_str().unwrap(), 10_000_000);
        drop(touch);
        assert!(
            took.as_millis() >= 900,
            "returned before the file appeared: {took:?}"
        );
        assert!(err.contains("waiting for"), "{err}");
        assert!(!err.contains("did not appear"), "{err}");
    }

    // A failed personal setup still writes the file (panes mustn't wait for
    // nothing), so its content is the only signal: said in every pane.
    #[test]
    fn a_failed_setup_is_reported_and_a_good_one_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let run = |content: &str| {
            std::fs::write(&ready, content).unwrap();
            let out = std::process::Command::new("sh")
                .args(["-c", CD_SCRIPT, "sh", "true"])
                .env(CWD_VAR, "/")
                .env(WAIT_FOR_VAR, &ready)
                .env(WAIT_SECS_VAR, "1")
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stderr).into_owned()
        };
        let err = run("failed: exit 1 at mise install; log: ~/x.log\n");
        assert!(
            err.contains("warning: personal setup failed: exit 1 at mise install"),
            "{err}"
        );
        assert_eq!(run("ok\n"), "");
        // Containers from before the status was written: an empty file.
        assert_eq!(run(""), "");
    }

    /// The values that follow each `--remote-env`.
    fn remote_envs(argv: &[String]) -> Vec<&str> {
        argv.windows(2)
            .filter(|w| w[0] == "--remote-env")
            .map(|w| w[1].as_str())
            .collect()
    }

    #[test]
    fn shell_variant_builds_the_full_argv() {
        let argv = exec_argv(&spec("/r/sub", "/bin/zsh", &Payload::Shell));
        assert_eq!(
            argv,
            vec![
                "/bin/devcontainer",
                "exec",
                "--container-id",
                "c0ffee",
                "--workspace-folder",
                "/r",
                "--remote-env",
                "HERDR_DEVC_CWD=/r/sub",
                "--remote-env",
                "TERM=xterm-256color",
                "--remote-env",
                "SHELL=/bin/zsh",
                "sh",
                "-c",
                CD_SCRIPT,
                "sh",
                "/bin/zsh",
                "-li"
            ]
        );
    }

    #[test]
    fn custom_config_is_passed_like_devcontainer_up() {
        let argv = exec_argv(&ExecSpec {
            config: Some(Path::new("/r/alt.json")),
            ..spec("/r", "sh", &Payload::Shell)
        });
        let i = argv.iter().position(|a| a == "--config").unwrap();
        assert_eq!(argv[i + 1], "/r/alt.json");
    }

    #[test]
    fn the_workdir_only_travels_as_an_env_value() {
        // Never spliced into the script: a hostile path stays data.
        let hostile = "/w/di r/'quoted'; rm -rf $HOME";
        let argv = exec_argv(&spec(hostile, "sh", &Payload::Shell));
        assert!(remote_envs(&argv).contains(&format!("{CWD_VAR}={hostile}").as_str()));
        assert!(!CD_SCRIPT.contains(hostile));
        assert_eq!(argv.iter().filter(|a| a.contains("rm -rf")).count(), 1);
    }

    #[test]
    fn colorterm_is_forwarded_only_when_set() {
        let argv = exec_argv(&ExecSpec {
            colorterm: Some("truecolor"),
            ..spec("/w", "sh", &Payload::Shell)
        });
        assert!(remote_envs(&argv).contains(&"COLORTERM=truecolor"));
        for unset in [None, Some("")] {
            let argv = exec_argv(&ExecSpec {
                colorterm: unset,
                ..spec("/w", "sh", &Payload::Shell)
            });
            assert!(!remote_envs(&argv)
                .iter()
                .any(|e| e.starts_with("COLORTERM")));
        }
    }

    #[test]
    fn repo_env_comes_after_the_defaults_so_it_can_override_them() {
        let env = vec!["TERM=screen-256color".to_string(), "BAZ=qu ux".to_string()];
        let argv = exec_argv(&ExecSpec {
            env: &env,
            ..spec("/w", "sh", &Payload::Shell)
        });
        assert_eq!(
            remote_envs(&argv),
            vec![
                "HERDR_DEVC_CWD=/w",
                "TERM=xterm-256color",
                "SHELL=sh",
                "TERM=screen-256color",
                "BAZ=qu ux"
            ]
        );
    }

    #[test]
    fn command_variant_uses_an_interactive_login_shell() {
        let argv = exec_argv(&spec("/w", "/bin/zsh", &Payload::Command("claude".into())));
        assert_eq!(
            argv[argv.len() - 3..],
            [
                "/bin/zsh".to_string(),
                "-lic".into(),
                "claude\nexec /bin/zsh -li".into()
            ]
        );
    }

    #[test]
    fn bash_drops_the_login_flag_that_would_skip_bashrc() {
        // Verified against mcr.microsoft.com/devcontainers/base:alpine, whose
        // vscode user has a ~/.bashrc and no profile file: `bash -lic` reports
        // an empty marker there, `bash -ic` reports it.
        let argv = exec_argv(&spec("/w", "/bin/bash", &Payload::Command("claude".into())));
        assert_eq!(
            argv[argv.len() - 3..],
            [
                "/bin/bash".to_string(),
                "-ic".into(),
                "claude\nexec /bin/bash -i".into()
            ]
        );
        let argv = exec_argv(&spec("/w", "/bin/bash", &Payload::Shell));
        assert_eq!(argv.last().unwrap(), "-i");
    }

    #[test]
    fn a_shell_merely_containing_bash_is_not_bash() {
        // Only the basename decides; /usr/local/bin/bashly is not bash — and it
        // is not a known shell either, so it gets the portable form.
        let argv = exec_argv(&spec("/w", "/usr/local/bin/bashly", &Payload::Shell));
        assert_eq!(argv.last().unwrap(), "/usr/local/bin/bashly");
    }

    #[test]
    fn an_unknown_shell_gets_the_portable_form_rather_than_broken_flags() {
        // `tcsh -lic` fails with "Unknown option: `-lic'" — a pane that never
        // opens, which is worse than the plain `sh` this replaced.
        let argv = exec_argv(&spec("/w", "/bin/tcsh", &Payload::Command("claude".into())));
        assert_eq!(
            argv[argv.len() - 3..],
            [
                "/bin/tcsh".to_string(),
                "-c".into(),
                "claude\nexec /bin/tcsh".into()
            ]
        );
        let argv = exec_argv(&spec("/w", "/bin/tcsh", &Payload::Shell));
        assert_eq!(argv.last().unwrap(), "/bin/tcsh");
    }

    #[test]
    fn the_known_shells_all_take_login_interactive_flags() {
        for shell in [
            "/bin/zsh",
            "/bin/dash",
            "/bin/ash",
            "/bin/mksh",
            "/usr/bin/fish",
        ] {
            let argv = exec_argv(&spec("/w", shell, &Payload::Command("claude".into())));
            assert_eq!(argv[argv.len() - 2], "-lic", "{shell} should get -lic");
        }
    }

    #[test]
    fn a_compound_payload_is_passed_through_untouched() {
        // Wrapping this in `exec` would turn a working payload into
        // "exec: source: not found".
        let payload = Payload::Command("source ~/env.sh && claude".into());
        let argv = exec_argv(&spec("/w", "sh", &payload));
        assert_eq!(
            argv.last().unwrap(),
            "source ~/env.sh && claude\nexec sh -li"
        );
    }

    #[test]
    fn the_command_payload_stays_a_single_argv_element() {
        let payload = Payload::Command("claude --model opus --flag 'a b'".into());
        let argv = exec_argv(&spec("/w", "sh", &payload));
        assert_eq!(
            argv.last().unwrap(),
            "claude --model opus --flag 'a b'\nexec sh -li"
        );
    }

    #[test]
    fn agent_name_is_the_plain_first_word_of_a_command() {
        let name = |c: &str| agent_name(&Payload::Command(c.into()));
        assert_eq!(name("claude").as_deref(), Some("claude"));
        assert_eq!(name("claude --model opus").as_deref(), Some("claude"));
        assert_eq!(name("/usr/local/bin/codex").as_deref(), Some("codex"));
        assert_eq!(name("source ~/env.sh && claude"), None);
        assert_eq!(name(". ~/env.sh; claude"), None);
        assert_eq!(name("FOO=1 claude"), None);
        assert_eq!(name("  "), None);
        assert_eq!(agent_name(&Payload::Shell), None);
    }
}
