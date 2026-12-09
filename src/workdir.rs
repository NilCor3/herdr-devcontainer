use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub struct Workdir {
    pub path: String,
    pub outside_repo: bool,
}

pub fn map_workdir(repo_root: &Path, cwd: &Path, remote_root: &str) -> Workdir {
    match cwd.strip_prefix(repo_root) {
        Ok(rel) if rel.as_os_str().is_empty() => Workdir {
            path: remote_root.trim_end_matches('/').to_string(),
            outside_repo: false,
        },
        Ok(rel) => {
            let mut path = remote_root.trim_end_matches('/').to_string();
            for comp in rel.components() {
                path.push('/');
                path.push_str(&comp.as_os_str().to_string_lossy());
            }
            Workdir {
                path,
                outside_repo: false,
            }
        }
        Err(_) if is_sibling_under_identity_mount(repo_root, cwd, remote_root) => Workdir {
            path: cwd.to_string_lossy().into_owned(),
            outside_repo: false,
        },
        Err(_) => Workdir {
            path: remote_root.trim_end_matches('/').to_string(),
            outside_repo: true,
        },
    }
}

/// A config that mounts the repo's parent at its host path (`workspaceFolder`
/// equal to the host repo root) makes sibling checkouts, such as linked
/// worktrees next to the repo, visible in the container at the same paths. The
/// mount itself isn't visible from here, so the exec step reports a directory
/// that turns out to be missing instead of failing.
fn is_sibling_under_identity_mount(repo_root: &Path, cwd: &Path, remote_root: &str) -> bool {
    let identity = Path::new(remote_root.trim_end_matches('/')) == repo_root;
    match repo_root.parent() {
        Some(parent) if identity && parent != Path::new("/") => cwd.starts_with(parent),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn repo_root_maps_to_remote_root() {
        let wd = map_workdir(Path::new("/r"), Path::new("/r"), "/workspaces/p");
        assert_eq!(wd.path, "/workspaces/p");
        assert!(!wd.outside_repo);
    }

    #[test]
    fn subdirectory_is_joined_posix_style() {
        let wd = map_workdir(Path::new("/r"), Path::new("/r/sub/dir"), "/workspaces/p");
        assert_eq!(wd.path, "/workspaces/p/sub/dir");
    }

    #[test]
    fn trailing_slash_on_remote_root_does_not_double() {
        let wd = map_workdir(Path::new("/r"), Path::new("/r/sub"), "/workspaces/p/");
        assert_eq!(wd.path, "/workspaces/p/sub");
    }

    #[test]
    fn sibling_worktree_maps_to_itself_under_an_identity_mount() {
        let wd = map_workdir(
            Path::new("/u/dev/learn/rentals"),
            Path::new("/u/dev/learn/rentals-feat/web"),
            "/u/dev/learn/rentals",
        );
        assert_eq!(wd.path, "/u/dev/learn/rentals-feat/web");
        assert!(!wd.outside_repo);
    }

    #[test]
    fn sibling_is_not_mapped_when_the_workspace_is_elsewhere() {
        // Default /workspaces mount: the sibling isn't in the container.
        let wd = map_workdir(
            Path::new("/u/dev/learn/rentals"),
            Path::new("/u/dev/learn/rentals-feat"),
            "/workspaces/rentals",
        );
        assert_eq!(wd.path, "/workspaces/rentals");
        assert!(wd.outside_repo);
    }

    #[test]
    fn identity_mount_does_not_reach_beyond_the_parent() {
        let wd = map_workdir(
            Path::new("/u/dev/learn/rentals"),
            Path::new("/u/dev/other"),
            "/u/dev/learn/rentals/",
        );
        assert_eq!(wd.path, "/u/dev/learn/rentals");
        assert!(wd.outside_repo);
    }

    #[test]
    fn a_repo_at_the_top_level_has_no_siblings_to_map() {
        // Parent "/" would make every path a sibling.
        let wd = map_workdir(Path::new("/repo"), Path::new("/etc"), "/repo");
        assert!(wd.outside_repo);
    }

    #[test]
    fn cwd_outside_the_repo_falls_back_to_remote_root() {
        let wd = map_workdir(Path::new("/r"), Path::new("/elsewhere/wt"), "/workspaces/p");
        assert_eq!(wd.path, "/workspaces/p");
        assert!(wd.outside_repo);
    }
}
