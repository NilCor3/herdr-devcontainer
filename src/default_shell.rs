//! herdr's `default_shell`: every new pane in a Dev Container project opens a
//! shell inside that container; everywhere else, and whenever that fails, the
//! host shell. A pane must never be left broken, so every failure path ends in
//! the host shell, with a note saying why.

use std::path::{Path, PathBuf};

use crate::error::Error;
use crate::{config, pane};

/// The nearest directory at or above `start` with a Dev Container config. A
/// plain file walk, so panes outside container projects start without delay.
pub fn find_devcontainer_root(start: &Path) -> Option<PathBuf> {
    start.ancestors().find_map(|dir| {
        let has_config = dir
            .join(".devcontainer")
            .join("devcontainer.json")
            .is_file()
            || dir.join(".devcontainer.json").is_file();
        has_config.then(|| dir.to_path_buf())
    })
}

/// Config `host_shell`, else `$SHELL`, else `/bin/sh`. A `$SHELL` naming this
/// wrapper is skipped, so it can never exec itself in a loop.
pub fn host_shell(configured: Option<&str>, env_shell: Option<&str>) -> String {
    let is_self = |s: &str| {
        let base = s.rsplit('/').next().unwrap_or_default();
        base == "default-shell" || base == "herdr-devc"
    };
    configured
        .or(env_shell.filter(|s| !s.is_empty() && !is_self(s)))
        .unwrap_or("/bin/sh")
        .to_string()
}

/// Whether this is a pane starting an interactive shell, the only case that
/// goes into a container. herdr exports `SHELL` as this wrapper, so host tools
/// that run `$SHELL -c '…'` (agents, editors, git UIs) also land here; those
/// must run on the host exactly as asked.
pub fn is_interactive_start(args: &[String], stdin_is_tty: bool) -> bool {
    stdin_is_tty
        && args
            .iter()
            .all(|a| matches!(a.as_str(), "-l" | "-i" | "-il" | "-li" | "--login"))
}

/// Never returns: execs the container shell (via `pane::run_pane`) or the host
/// shell with herdr's arguments (e.g. `-l`).
pub fn run(args: &[String]) -> ! {
    use std::io::IsTerminal;
    let cfg = config::load();
    let configured_host = cfg.as_ref().ok().and_then(|c| c.host_shell.clone());
    let host = host_shell(
        configured_host.as_deref(),
        std::env::var("SHELL").ok().as_deref(),
    );

    // A repo whose only config is your overlay in ~/devcontainers counts too.
    let in_project = is_interactive_start(args, std::io::stdin().is_terminal())
        && std::env::current_dir().ok().is_some_and(|cwd| {
            find_devcontainer_root(&cwd).is_some() || crate::overlay::find_for_dir(&cwd).is_some()
        });
    if in_project {
        match pane::run_pane(true) {
            // A repo opted out with `enabled = "false"`: a plain host shell.
            Err(Error::DisabledByConfig { .. }) => {}
            Err(err) => {
                eprintln!("note: no dev container shell ({err}); opening a host shell");
            }
            Ok(()) => {}
        }
    }
    exec_host(&host, args)
}

fn exec_host(shell: &str, args: &[String]) -> ! {
    use std::os::unix::process::CommandExt;
    // Programs started from this shell see the real shell, not the wrapper.
    let err = std::process::Command::new(shell)
        .args(args)
        .env("SHELL", shell)
        .exec();
    eprintln!("error: could not start {shell}: {err}");
    // Last resort: a pane with a POSIX shell beats a pane that closes at once.
    let err = std::process::Command::new("/bin/sh").exec();
    eprintln!("error: could not start /bin/sh: {err}");
    std::process::exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_config_in_a_parent_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".devcontainer")).unwrap();
        std::fs::write(repo.join(".devcontainer/devcontainer.json"), "{}").unwrap();
        std::fs::create_dir_all(repo.join("web/src")).unwrap();
        assert_eq!(find_devcontainer_root(&repo.join("web/src")), Some(repo));
    }

    #[test]
    fn a_root_level_devcontainer_json_counts() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".devcontainer.json"), "{}").unwrap();
        assert_eq!(
            find_devcontainer_root(tmp.path()),
            Some(tmp.path().to_path_buf())
        );
    }

    #[test]
    fn no_config_means_no_project() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("plain")).unwrap();
        assert_eq!(find_devcontainer_root(&tmp.path().join("plain")), None);
    }

    #[test]
    fn only_plain_interactive_starts_go_into_a_container() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_interactive_start(&a(&[]), true));
        assert!(is_interactive_start(&a(&["-l"]), true));
        assert!(is_interactive_start(&a(&["-il"]), true));
        // `$SHELL -c '…'` from a host tool runs on the host.
        assert!(!is_interactive_start(&a(&["-c", "git status"]), true));
        assert!(!is_interactive_start(&a(&["-lc", "ls"]), true));
        assert!(!is_interactive_start(&a(&["script.sh"]), true));
        // No terminal: a script or pipe, never a pane.
        assert!(!is_interactive_start(&a(&[]), false));
    }

    #[test]
    fn host_shell_prefers_config_then_env() {
        assert_eq!(host_shell(Some("/bin/fish"), Some("/bin/zsh")), "/bin/fish");
        assert_eq!(host_shell(None, Some("/bin/zsh")), "/bin/zsh");
        assert_eq!(host_shell(None, None), "/bin/sh");
        assert_eq!(host_shell(None, Some("")), "/bin/sh");
    }

    #[test]
    fn host_shell_never_names_this_wrapper() {
        // herdr may export SHELL as its default_shell: exec'ing it would loop.
        assert_eq!(
            host_shell(None, Some("/x/herdr-devcontainer/scripts/default-shell")),
            "/bin/sh"
        );
        assert_eq!(
            host_shell(None, Some("/x/target/release/herdr-devc")),
            "/bin/sh"
        );
    }
}
