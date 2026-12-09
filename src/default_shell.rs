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

/// Never returns: execs the container shell (via `pane::run_pane`) or the host
/// shell with herdr's arguments (e.g. `-l`).
pub fn run(args: &[String]) -> ! {
    let cfg = config::load();
    let configured_host = cfg.as_ref().ok().and_then(|c| c.host_shell.clone());
    let host = host_shell(
        configured_host.as_deref(),
        std::env::var("SHELL").ok().as_deref(),
    );

    let in_project = std::env::current_dir()
        .ok()
        .and_then(|cwd| find_devcontainer_root(&cwd))
        .is_some();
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
    let err = std::process::Command::new(shell).args(args).exec();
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
