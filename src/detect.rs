use std::path::{Path, PathBuf};

use crate::config::{Enabled, RepoConfig};
use crate::error::Error;

#[derive(Debug, PartialEq, Eq)]
pub struct Detection {
    /// Explicit `--config` argument for `devcontainer up`, when configured.
    pub config_arg: Option<PathBuf>,
    /// Your overlay in `~/devcontainers`, when one names this repo: then
    /// `config_arg` is the config generated from it (see `overlay`).
    pub overlay: Option<crate::overlay::Found>,
    /// The config path that was confirmed to exist, when one was checked.
    ///
    /// `None` under `enabled = "true"`, which deliberately skips the stat —
    /// nothing was confirmed there, so nothing may be narrowed on its basis.
    pub config_file: Option<PathBuf>,
}

impl Detection {
    /// The config paths discovery should look a container up by.
    ///
    /// A confirmed path is the only one worth asking docker about: the others
    /// were just stat'd and found missing, so no container's `config_file`
    /// label can hold them, and each costs its own `docker ps` and timeout
    /// budget. Without a confirmation, every candidate stays in play.
    pub fn discovery_config_files(&self, repo_root: &Path) -> Vec<PathBuf> {
        match &self.config_file {
            Some(found) => vec![found.clone()],
            None => config_candidates(repo_root, self.config_arg.as_deref()),
        }
    }
}

/// The config paths a `devcontainer.config_file` label could name for this
/// repo. Shared with discovery: the CLI writes the config path it resolved into
/// that label, so these are exactly the values worth looking a container up by.
pub fn config_candidates(repo_root: &Path, config_arg: Option<&Path>) -> Vec<PathBuf> {
    match config_arg {
        Some(p) => vec![p.to_path_buf()],
        None => vec![
            repo_root.join(".devcontainer").join("devcontainer.json"),
            repo_root.join(".devcontainer.json"),
        ],
    }
}

/// Resolve a repo-configured `config` to an absolute path, rejecting one that
/// escapes the repo.
///
/// Shared with `stop`, which needs the same value for discovery but must not
/// run the rest of `detect` — a repo with `enabled = "false"` still has a
/// container worth stopping. Two independent derivations would eventually
/// drift, and a `stop` looking up a path no container's label holds is exactly
/// the "no running dev container" failure this discovery path exists to fix.
pub fn resolve_config_arg(repo_root: &Path, rc: &RepoConfig) -> Result<Option<PathBuf>, Error> {
    match rc.config.as_deref() {
        Some(rel) => Ok(Some(crate::config::resolve_repo_relative(repo_root, rel)?)),
        None => Ok(None),
    }
}

/// Your overlay for this repo, unless the repo config names a `config` of its
/// own (an explicit choice wins). Shared with `stop` for the same reason as
/// `resolve_config_arg`: both must look the container up by the same path.
pub fn find_overlay(
    repo_root: &Path,
    rc: &RepoConfig,
) -> Result<Option<crate::overlay::Found>, Error> {
    if rc.config.is_some() {
        return Ok(None);
    }
    let Some(dir) = crate::overlay::overlays_dir() else {
        return Ok(None);
    };
    // Overlays name the main checkout; a worktree with its own container
    // (`context::container_root`) uses the same overlay on its own config.
    let main =
        crate::context::main_worktree_root(repo_root).unwrap_or_else(|| repo_root.to_path_buf());
    crate::overlay::find_in(&dir, &main, repo_root)
}

/// The dev container files that differ between a checkout and the main
/// checkout, relative to the checkout (sorted). The container is always built
/// from the main checkout's config, so an edit made in a task worktree would
/// otherwise look like it did nothing. Compares what's on disk, not git, since
/// an uncommitted edit is exactly the case to catch. Skips `.herdr-devc/`, the
/// config generated from an overlay.
pub fn worktree_config_drift(checkout: &Path, main: &Path) -> Vec<PathBuf> {
    if checkout == main {
        return Vec::new();
    }
    let mut files = std::collections::BTreeSet::new();
    for root in [checkout, main] {
        collect_files(root, Path::new(".devcontainer"), &mut files);
        if root.join(".devcontainer.json").is_file() {
            files.insert(PathBuf::from(".devcontainer.json"));
        }
    }
    files
        .into_iter()
        .filter(|rel| std::fs::read(checkout.join(rel)).ok() != std::fs::read(main.join(rel)).ok())
        .collect()
}

fn collect_files(root: &Path, rel: &Path, out: &mut std::collections::BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root.join(rel)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == crate::overlay::GENERATED_DIR {
            continue;
        }
        let child = rel.join(&name);
        match entry.file_type() {
            Ok(t) if t.is_dir() => collect_files(root, &child, out),
            Ok(_) => {
                out.insert(child);
            }
            Err(_) => {}
        }
    }
}

pub fn detect(repo_root: &Path, rc: &RepoConfig) -> Result<Detection, Error> {
    // Validate before branching on `enabled`: `True` skips the stat, so a check
    // placed later would let an escaping path through in that mode.
    let config_arg = resolve_config_arg(repo_root, rc)?;
    if rc.enabled == Enabled::False {
        return Err(Error::DisabledByConfig {
            repo_root: repo_root.display().to_string(),
        });
    }
    // An overlay makes this a dev container repo even without a config of its
    // own. Its generated file may not exist yet; `pane` writes it before up.
    if let Some(found) = find_overlay(repo_root, rc)? {
        return Ok(Detection {
            config_arg: Some(found.config.clone()),
            config_file: Some(found.config.clone()),
            overlay: Some(found),
        });
    }
    match rc.enabled {
        Enabled::False => unreachable!("handled above"),
        Enabled::True => Ok(Detection {
            config_arg,
            overlay: None,
            config_file: None,
        }),
        Enabled::Auto => {
            let candidates = config_candidates(repo_root, config_arg.as_deref());
            for path in &candidates {
                match std::fs::metadata(path) {
                    Ok(_) => {
                        return Ok(Detection {
                            config_arg,
                            overlay: None,
                            config_file: Some(path.clone()),
                        })
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::Io(e)),
                }
            }
            Err(Error::NoDevcontainerConfig {
                repo_root: repo_root.display().to_string(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Enabled, RepoConfig};

    fn rc(enabled: Enabled, config: Option<&str>) -> RepoConfig {
        RepoConfig {
            enabled,
            config: config.map(String::from),
            ..RepoConfig::default()
        }
    }

    // Discovery needs the same paths `detect` stats, because the CLI writes the
    // resolved config path into `devcontainer.config_file`. A custom `config`
    // replaces the standard pair rather than adding to it: that is the only
    // path `devcontainer up --config` would have used, so it is the only value
    // the label can hold.
    // `detect` stats these paths to decide whether the repo has a dev container
    // at all, then threw the answer away — so discovery re-derived both and
    // asked docker about a path already known not to exist. Each lookup carries
    // its own 5s budget, and Docker Desktop over WSL (the platform the
    // config_file key exists for) is where a slow `docker ps` is routine.
    #[test]
    fn detect_reports_which_config_it_found() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".devcontainer.json"), "{}").unwrap();
        let det = detect(tmp.path(), &rc(Enabled::Auto, None)).unwrap();
        assert_eq!(det.config_file, Some(tmp.path().join(".devcontainer.json")));
        // One lookup, not two: the other candidate is known not to exist.
        assert_eq!(
            det.discovery_config_files(tmp.path()),
            vec![tmp.path().join(".devcontainer.json")]
        );
    }

    // `Enabled::True` deliberately skips the stat, so nothing was confirmed and
    // narrowing the search would be a guess. Both candidates stay in play.
    #[test]
    fn a_forced_repo_searches_every_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let det = detect(tmp.path(), &rc(Enabled::True, None)).unwrap();
        assert_eq!(det.config_file, None);
        assert_eq!(det.discovery_config_files(tmp.path()).len(), 2);
    }

    fn checkout_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let p = tmp.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        tmp
    }

    #[test]
    fn the_main_checkout_never_drifts_from_itself() {
        let main = checkout_with(&[(".devcontainer/devcontainer.json", "{}")]);
        assert!(worktree_config_drift(main.path(), main.path()).is_empty());
    }

    #[test]
    fn identical_configs_do_not_drift() {
        let files = [
            (".devcontainer/devcontainer.json", "{}"),
            (".devcontainer/Dockerfile", "FROM x"),
        ];
        let (main, wt) = (checkout_with(&files), checkout_with(&files));
        assert!(worktree_config_drift(wt.path(), main.path()).is_empty());
    }

    #[test]
    fn changed_added_and_removed_files_drift() {
        let main = checkout_with(&[
            (".devcontainer/devcontainer.json", "{}"),
            (".devcontainer/old.sh", "x"),
        ]);
        let wt = checkout_with(&[
            (".devcontainer/devcontainer.json", "{\"image\":\"y\"}"),
            (".devcontainer/features/new/install.sh", "x"),
        ]);
        assert_eq!(
            worktree_config_drift(wt.path(), main.path()),
            vec![
                PathBuf::from(".devcontainer/devcontainer.json"),
                PathBuf::from(".devcontainer/features/new/install.sh"),
                PathBuf::from(".devcontainer/old.sh"),
            ]
        );
    }

    #[test]
    fn a_top_level_config_drifts_too() {
        let main = checkout_with(&[(".devcontainer.json", "{}")]);
        let wt = checkout_with(&[(".devcontainer.json", "{ }")]);
        assert_eq!(
            worktree_config_drift(wt.path(), main.path()),
            vec![PathBuf::from(".devcontainer.json")]
        );
    }

    // The generated overlay output differs per checkout by design (and is
    // written by every start), so it must never count as a change.
    #[test]
    fn the_generated_overlay_config_is_ignored() {
        let main = checkout_with(&[(".devcontainer/devcontainer.json", "{}")]);
        let wt = checkout_with(&[
            (".devcontainer/devcontainer.json", "{}"),
            (".devcontainer/.herdr-devc/devcontainer.json", "{\"x\":1}"),
        ]);
        assert!(worktree_config_drift(wt.path(), main.path()).is_empty());
    }

    #[test]
    fn config_candidates_are_the_two_standard_locations() {
        let got = config_candidates(Path::new("/r"), None);
        assert_eq!(
            got,
            vec![
                PathBuf::from("/r/.devcontainer/devcontainer.json"),
                PathBuf::from("/r/.devcontainer.json"),
            ]
        );
    }

    #[test]
    fn a_custom_config_is_the_only_candidate() {
        let got = config_candidates(Path::new("/r"), Some(Path::new("/r/alt/devc.json")));
        assert_eq!(got, vec![PathBuf::from("/r/alt/devc.json")]);
    }

    #[test]
    fn disabled_is_a_classified_error() {
        let tmp = tempfile::tempdir().unwrap();
        let err = detect(tmp.path(), &rc(Enabled::False, None)).unwrap_err();
        assert!(matches!(err, crate::error::Error::DisabledByConfig { .. }));
    }

    #[test]
    fn forced_true_skips_the_stat() {
        let tmp = tempfile::tempdir().unwrap(); // no devcontainer files at all
        let det = detect(tmp.path(), &rc(Enabled::True, None)).unwrap();
        assert_eq!(det.config_arg, None);
    }

    #[test]
    fn auto_finds_the_standard_directory_config() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".devcontainer");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("devcontainer.json"), "{}").unwrap();
        assert!(detect(tmp.path(), &rc(Enabled::Auto, None)).is_ok());
    }

    #[test]
    fn auto_finds_the_top_level_config() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".devcontainer.json"), "{}").unwrap();
        assert!(detect(tmp.path(), &rc(Enabled::Auto, None)).is_ok());
    }

    #[test]
    fn auto_with_custom_path_stats_only_that_path() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".devcontainer.json"), "{}").unwrap(); // standard exists
        let err = detect(tmp.path(), &rc(Enabled::Auto, Some("alt/devc.json"))).unwrap_err();
        assert!(matches!(
            err,
            crate::error::Error::NoDevcontainerConfig { .. }
        ));
    }

    #[test]
    fn auto_without_any_config_is_a_classified_error() {
        let tmp = tempfile::tempdir().unwrap();
        let err = detect(tmp.path(), &rc(Enabled::Auto, None)).unwrap_err();
        assert!(matches!(
            err,
            crate::error::Error::NoDevcontainerConfig { .. }
        ));
    }

    #[test]
    fn custom_config_becomes_the_config_arg() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("alt")).unwrap();
        std::fs::write(tmp.path().join("alt/devc.json"), "{}").unwrap();
        let det = detect(tmp.path(), &rc(Enabled::Auto, Some("alt/devc.json"))).unwrap();
        assert_eq!(det.config_arg, Some(tmp.path().join("alt/devc.json")));
    }

    // Rejection must happen before the stat, or `Enabled::True` would skip the
    // check entirely and hand an escaping path straight to `devcontainer up`.
    #[test]
    fn escaping_custom_paths_are_rejected_in_every_mode() {
        let tmp = tempfile::tempdir().unwrap();
        for mode in [Enabled::Auto, Enabled::True] {
            let err = detect(tmp.path(), &rc(mode, Some("/etc/devc.json"))).unwrap_err();
            assert!(matches!(err, crate::error::Error::InvalidConfigPath { .. }));
            let err = detect(tmp.path(), &rc(mode, Some("../devc.json"))).unwrap_err();
            assert!(matches!(err, crate::error::Error::InvalidConfigPath { .. }));
        }
    }
}
