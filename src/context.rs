use std::path::{Path, PathBuf};

use crate::error::Error;

#[derive(Debug, Default, serde::Deserialize)]
pub struct PluginContext {
    pub focused_pane_cwd: Option<String>,
    pub workspace_cwd: Option<String>,
    pub worktree: Option<WorktreeContext>,
}

#[derive(Debug, serde::Deserialize)]
pub struct WorktreeContext {
    pub repo_root: Option<String>,
}

pub fn parse_context(raw: &str) -> PluginContext {
    serde_json::from_str(raw).unwrap_or_default()
}

pub fn load_context() -> PluginContext {
    std::env::var("HERDR_PLUGIN_CONTEXT_JSON")
        .map(|raw| parse_context(&raw))
        .unwrap_or_default()
}

pub fn resolve_repo_root(ctx: &PluginContext, process_cwd: &Path) -> Result<PathBuf, Error> {
    if let Some(root) = ctx.worktree.as_ref().and_then(|w| w.repo_root.as_deref()) {
        // Normalize through git like the cwd path below: container identity is
        // keyed on the *main* worktree, and herdr's `repo_root` is not
        // guaranteed to be one. A non-git path still falls back to its own
        // canonical form rather than being discarded.
        if let Some(main) = main_worktree_root(Path::new(root)) {
            return Ok(main);
        }
        if let Ok(canon) = Path::new(root).canonicalize() {
            return Ok(canon);
        }
    }
    let from_herdr: Vec<&Path> = [
        ctx.focused_pane_cwd.as_deref(),
        ctx.workspace_cwd.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|d| !d.trim().is_empty())
    .map(Path::new)
    .collect();
    // The process cwd only without herdr's context: a plugin pane starts in the
    // plugin's own folder, which is a repo, so falling back to it blamed the
    // plugin for having no dev container when the pane was opened outside one.
    let candidates = if from_herdr.is_empty() {
        vec![process_cwd]
    } else {
        from_herdr.clone()
    };
    for dir in &candidates {
        if let Some(root) = main_worktree_root(dir) {
            return Ok(root);
        }
    }
    Err(Error::NotAGitRepo {
        cwd: candidates[0].display().to_string(),
    })
}

/// Where the pane will start, plus any directory that was named but could not
/// be resolved. Falling through an unreadable directory can land somewhere that
/// is still inside the repository, where nothing downstream would notice — so
/// the skipped name travels with the result for the caller to report.
#[derive(Debug, PartialEq, Eq)]
pub struct PaneCwd {
    pub path: PathBuf,
    pub unresolved: Option<String>,
}

/// The directory the *user* is in, for mapping into the container.
///
/// Not the wrapper's own cwd: herdr spawns a plugin pane with the plugin root
/// as its working directory (manifest commands are plugin-relative, so they
/// could not resolve otherwise). Reading `current_dir()` here made every launch
/// look like an out-of-repo checkout. The invocation context carries the real
/// pane directory; the process cwd survives only as the last resort for a
/// context-less invocation.
pub fn pane_cwd(ctx: &PluginContext, process_cwd: &Path) -> PaneCwd {
    let candidates = [
        ctx.focused_pane_cwd.as_deref(),
        ctx.workspace_cwd.as_deref(),
    ];
    let mut unresolved = None;
    for dir in candidates
        .into_iter()
        .flatten()
        .filter(|d| !d.trim().is_empty())
    {
        match Path::new(dir).canonicalize() {
            Ok(canon) => {
                return PaneCwd {
                    path: canon,
                    unresolved,
                }
            }
            // Only the first one is worth reporting: it is the directory the
            // user was actually in.
            Err(_) => unresolved.get_or_insert_with(|| dir.to_string()),
        };
    }
    PaneCwd {
        path: process_cwd
            .canonicalize()
            .unwrap_or_else(|_| process_cwd.to_path_buf()),
        unresolved,
    }
}

/// The checkout `dir` belongs to: the main worktree or a linked one.
pub fn checkout_root(dir: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Path::new(text.trim()).canonicalize().ok()
}

/// The first `worktree` entry of `git worktree list --porcelain` is the main
/// worktree — the repo-scoped container identity from the spec.
pub fn main_worktree_root(dir: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().find_map(|l| l.strip_prefix("worktree "))?;
    Path::new(first).canonicalize().ok()
}

/// Marks a task worktree that has a container of its own, built from its own
/// `.devcontainer`. Kept in the worktree's private git dir
/// (`.git/worktrees/<name>/`): per worktree, never committed, and gone with
/// `git worktree remove`.
pub const OWN_CONTAINER_MARKER: &str = "herdr-devc-own-container";

/// Where `checkout`'s own-container marker lives, for a linked worktree only:
/// the main checkout is the shared container's root already.
pub fn own_container_marker(checkout: &Path, main: &Path) -> Option<PathBuf> {
    if checkout == main {
        return None;
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let git_dir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    Some(git_dir.join(OWN_CONTAINER_MARKER))
}

/// The folder the container of `dir` belongs to: the main checkout (one
/// container shared by all worktrees), or `dir`'s worktree when it's marked
/// for a container of its own. Everything container-scoped (discovery label,
/// lock, `--workspace-folder`) keys on this.
pub fn container_root(main: &Path, dir: &Path) -> PathBuf {
    let Some(checkout) = checkout_root(dir) else {
        return main.to_path_buf();
    };
    match own_container_marker(&checkout, main) {
        Some(marker) if marker.is_file() => checkout,
        _ => main.to_path_buf(),
    }
}

/// The project folder when the main checkout uses the project-folder layout:
/// `<project>/<repo>` with the same name, and worktrees beside it as
/// `<project>/<repo>-<branch>`. A plain name check, so a repo never gets its
/// parent mounted by accident (that would expose every sibling repo).
pub fn project_folder(repo_root: &Path) -> Option<PathBuf> {
    let parent = repo_root.parent()?;
    let same = repo_root.file_name().is_some() && parent.file_name() == repo_root.file_name();
    same.then(|| parent.to_path_buf())
}

/// The project folder when the container doesn't have it mounted at its host
/// path. Mounts are fixed when a container is created, and only herdr-devc adds
/// this one, so a container created or rebuilt by VS Code lacks it: worktrees
/// beside the main checkout are then outside the container.
pub fn missing_project_mount(repo_root: &Path, same_path_mounts: &[PathBuf]) -> Option<PathBuf> {
    let project = project_folder(repo_root)?;
    (!same_path_mounts.iter().any(|m| m == &project)).then_some(project)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_container_without_the_project_mount_is_reported() {
        let repo = Path::new("/u/dev/rentals/rentals");
        let project = PathBuf::from("/u/dev/rentals");
        // host-path alone (VS Code created it): only the main checkout.
        assert_eq!(
            missing_project_mount(repo, &[repo.to_path_buf()]),
            Some(project.clone())
        );
        // herdr-devc created it: the project folder is there.
        assert_eq!(
            missing_project_mount(repo, &[repo.to_path_buf(), project]),
            None
        );
        // Not in a project folder: nothing to miss.
        assert_eq!(missing_project_mount(Path::new("/u/dev/blink"), &[]), None);
    }

    #[test]
    fn project_folder_needs_the_same_name_one_level_up() {
        assert_eq!(
            project_folder(Path::new("/u/dev/rentals/rentals")),
            Some(PathBuf::from("/u/dev/rentals"))
        );
        assert_eq!(project_folder(Path::new("/u/dev/learn/rentals")), None);
        assert_eq!(project_folder(Path::new("/rentals")), None);
        assert_eq!(project_folder(Path::new("/")), None);
    }
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed in {dir:?}");
    }

    fn make_repo(dir: &Path) {
        git(dir, &["init", "-b", "main"]);
        git(
            dir,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                // A global commit.gpgsign would make the test wait on a signing agent.
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "x",
            ],
        );
    }

    #[test]
    fn garbage_context_parses_to_default() {
        let ctx = parse_context("not json at all");
        assert!(ctx.focused_pane_cwd.is_none());
        assert!(ctx.worktree.is_none());
    }

    #[test]
    fn full_context_parses_and_ignores_unknown_fields() {
        let raw = r#"{"focused_pane_cwd":"/a","workspace_cwd":"/b",
                      "worktree":{"repo_root":"/c","repo_key":"k","is_linked_worktree":true},
                      "selected_text":"ignored"}"#;
        let ctx = parse_context(raw);
        assert_eq!(ctx.focused_pane_cwd.as_deref(), Some("/a"));
        assert_eq!(ctx.worktree.unwrap().repo_root.as_deref(), Some("/c"));
    }

    #[test]
    fn worktree_repo_root_wins_when_present_and_valid() {
        let tmp = tempfile::tempdir().unwrap();
        make_repo(tmp.path());
        let ctx = PluginContext {
            worktree: Some(WorktreeContext {
                repo_root: Some(tmp.path().display().to_string()),
            }),
            ..Default::default()
        };
        let root = resolve_repo_root(&ctx, Path::new("/")).unwrap();
        assert_eq!(root, tmp.path().canonicalize().unwrap());
    }

    #[test]
    fn linked_worktree_resolves_to_the_main_root_via_git() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        std::fs::create_dir(&main).unwrap();
        make_repo(&main);
        let linked = tmp.path().join("linked");
        git(
            &main,
            &["worktree", "add", linked.to_str().unwrap(), "-b", "wt"],
        );
        let ctx = PluginContext {
            focused_pane_cwd: Some(linked.display().to_string()),
            ..Default::default()
        };
        let root = resolve_repo_root(&ctx, Path::new("/")).unwrap();
        assert_eq!(root, main.canonicalize().unwrap());
    }

    // Shared by default; a marked worktree is its own container's root, and
    // only that worktree: main and unmarked worktrees stay on the shared one.
    #[test]
    fn a_marked_worktree_is_its_own_container_root() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        std::fs::create_dir(&main).unwrap();
        make_repo(&main);
        let main = main.canonicalize().unwrap();
        let (own, other) = (tmp.path().join("own"), tmp.path().join("other"));
        git(
            &main,
            &["worktree", "add", own.to_str().unwrap(), "-b", "own"],
        );
        git(
            &main,
            &["worktree", "add", other.to_str().unwrap(), "-b", "other"],
        );
        let own = own.canonicalize().unwrap();
        assert_eq!(container_root(&main, &own), main);

        let marker = own_container_marker(&own, &main).unwrap();
        std::fs::write(&marker, "").unwrap();
        assert_eq!(container_root(&main, &own), own);
        std::fs::create_dir(own.join("sub")).unwrap();
        assert_eq!(container_root(&main, &own.join("sub")), own);
        assert_eq!(container_root(&main, &other), main);
        assert_eq!(container_root(&main, &main), main);
        assert_eq!(own_container_marker(&main, &main), None);
    }

    #[test]
    fn a_linked_worktree_in_repo_root_still_resolves_to_the_main_root() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        std::fs::create_dir(&main).unwrap();
        make_repo(&main);
        let linked = tmp.path().join("linked");
        git(
            &main,
            &["worktree", "add", linked.to_str().unwrap(), "-b", "wt2"],
        );
        // All worktrees of a repo must share one container, so a linked path
        // arriving via herdr's context must normalize the same way a cwd does.
        let ctx = PluginContext {
            worktree: Some(WorktreeContext {
                repo_root: Some(linked.display().to_string()),
            }),
            ..Default::default()
        };
        let root = resolve_repo_root(&ctx, Path::new("/")).unwrap();
        assert_eq!(root, main.canonicalize().unwrap());
    }

    #[test]
    fn pane_cwd_prefers_the_focused_pane_over_everything_else() {
        let tmp = tempfile::tempdir().unwrap();
        let focused = tmp.path().join("focused");
        let workspace = tmp.path().join("workspace");
        std::fs::create_dir(&focused).unwrap();
        std::fs::create_dir(&workspace).unwrap();
        let ctx = PluginContext {
            focused_pane_cwd: Some(focused.display().to_string()),
            workspace_cwd: Some(workspace.display().to_string()),
            ..Default::default()
        };
        let cwd = pane_cwd(&ctx, Path::new("/"));
        assert_eq!(cwd.path, focused.canonicalize().unwrap());
        assert_eq!(cwd.unresolved, None);
    }

    #[test]
    fn pane_cwd_falls_through_a_directory_that_no_longer_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let gone = tmp.path().join("gone");
        let ctx = PluginContext {
            focused_pane_cwd: Some(gone.display().to_string()),
            workspace_cwd: Some(workspace.display().to_string()),
            ..Default::default()
        };
        let cwd = pane_cwd(&ctx, Path::new("/"));
        assert_eq!(cwd.path, workspace.canonicalize().unwrap());
        // The fallback can land inside the repo, where nothing downstream would
        // notice the user's real directory went missing.
        assert_eq!(
            cwd.unresolved.as_deref(),
            Some(gone.display().to_string()).as_deref()
        );
    }

    #[test]
    fn pane_cwd_ignores_empty_context_strings() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = PluginContext {
            focused_pane_cwd: Some(String::new()),
            workspace_cwd: Some(String::new()),
            ..Default::default()
        };
        let cwd = pane_cwd(&ctx, tmp.path());
        assert_eq!(cwd.path, tmp.path().canonicalize().unwrap());
        assert_eq!(cwd.unresolved, None);
    }

    #[test]
    fn pane_cwd_without_context_is_the_process_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = PluginContext::default();
        let cwd = pane_cwd(&ctx, tmp.path());
        assert_eq!(cwd.path, tmp.path().canonicalize().unwrap());
        assert_eq!(cwd.unresolved, None);
    }

    #[test]
    fn a_pane_outside_any_repo_names_its_folder_not_the_process_cwd() {
        // The process cwd is a repo (as the plugin's own folder is), the folder
        // herdr names is not: the error is about the folder herdr named.
        let repo = tempfile::tempdir().unwrap();
        make_repo(repo.path());
        let outside = tempfile::tempdir().unwrap();
        let ctx = PluginContext {
            focused_pane_cwd: Some(outside.path().display().to_string()),
            ..Default::default()
        };
        match resolve_repo_root(&ctx, repo.path()).unwrap_err() {
            crate::error::Error::NotAGitRepo { cwd } => {
                assert_eq!(cwd, outside.path().display().to_string())
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn no_repo_anywhere_is_a_classified_error() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = PluginContext::default();
        let err = resolve_repo_root(&ctx, tmp.path()).unwrap_err();
        assert!(matches!(err, crate::error::Error::NotAGitRepo { .. }));
    }
}
