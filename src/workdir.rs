use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub struct Workdir {
    pub path: String,
    pub outside_repo: bool,
}

/// Where the pane starts inside the container.
///
/// `same_path_mounts` are the container's bind mounts whose target equals their
/// host source (a Feature or `--mount` that mounts a folder at its own path). A
/// cwd under one of them is used as is, so panes see the same paths as the
/// host: worktree `.git` files resolve, and tools, links and per-path state
/// (Claude's sessions) agree on both sides. Otherwise a cwd in the repo maps
/// under the remote workspace folder (`/workspaces/<repo>`).
pub fn map_workdir(
    repo_root: &Path,
    cwd: &Path,
    remote_root: &str,
    same_path_mounts: &[PathBuf],
) -> Workdir {
    if same_path_mounts.iter().any(|m| cwd.starts_with(m)) {
        return Workdir {
            path: cwd.to_string_lossy().into_owned(),
            outside_repo: false,
        };
    }
    match cwd.strip_prefix(repo_root) {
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
        Err(_) => Workdir {
            path: remote_root.trim_end_matches('/').to_string(),
            outside_repo: true,
        },
    }
}

/// Bind mounts with the same source and target, from `docker inspect`'s
/// `.Mounts` JSON. Docker Desktop reports most sources as the host path, but a
/// `--mount` given to `devcontainer up` as `/host_mnt<host path>`, its VM's view
/// of the Mac (verified 2026-12-10), so that prefix is ignored.
pub fn parse_same_path_mounts(mounts_json: &str) -> Vec<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Mount {
        #[serde(rename = "Type", default)]
        kind: String,
        #[serde(rename = "Source", default)]
        source: String,
        #[serde(rename = "Destination", default)]
        destination: String,
    }
    let mounts: Vec<Mount> = serde_json::from_str(mounts_json.trim()).unwrap_or_default();
    mounts
        .into_iter()
        .filter(|m| {
            let source = m.source.strip_prefix("/host_mnt").unwrap_or(&m.source);
            m.kind == "bind" && !source.is_empty() && source == m.destination
        })
        .map(|m| PathBuf::from(m.destination))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn none() -> Vec<PathBuf> {
        Vec::new()
    }

    #[test]
    fn repo_root_maps_to_remote_root() {
        let wd = map_workdir(Path::new("/r"), Path::new("/r"), "/workspaces/p", &none());
        assert_eq!(wd.path, "/workspaces/p");
        assert!(!wd.outside_repo);
    }

    #[test]
    fn subdirectory_is_joined_posix_style() {
        let wd = map_workdir(
            Path::new("/r"),
            Path::new("/r/sub/dir"),
            "/workspaces/p",
            &none(),
        );
        assert_eq!(wd.path, "/workspaces/p/sub/dir");
    }

    #[test]
    fn trailing_slash_on_remote_root_does_not_double() {
        let wd = map_workdir(
            Path::new("/r"),
            Path::new("/r/sub"),
            "/workspaces/p/",
            &none(),
        );
        assert_eq!(wd.path, "/workspaces/p/sub");
    }

    #[test]
    fn a_same_path_mount_keeps_the_host_path() {
        // host-path Feature: the checkout itself at its host path.
        let m = vec![PathBuf::from("/u/dev/rentals/rentals")];
        let wd = map_workdir(
            Path::new("/u/dev/rentals/rentals"),
            Path::new("/u/dev/rentals/rentals/web"),
            "/workspaces/rentals",
            &m,
        );
        assert_eq!(wd.path, "/u/dev/rentals/rentals/web");
        assert!(!wd.outside_repo);
    }

    #[test]
    fn a_sibling_worktree_under_a_project_mount_keeps_its_path() {
        let m = vec![PathBuf::from("/u/dev/rentals")];
        let wd = map_workdir(
            Path::new("/u/dev/rentals/rentals"),
            Path::new("/u/dev/rentals/rentals-feat"),
            "/workspaces/rentals",
            &m,
        );
        assert_eq!(wd.path, "/u/dev/rentals/rentals-feat");
        assert!(!wd.outside_repo);
    }

    #[test]
    fn a_sibling_without_a_mount_is_outside() {
        let wd = map_workdir(
            Path::new("/u/dev/rentals/rentals"),
            Path::new("/u/dev/rentals/rentals-feat"),
            "/workspaces/rentals",
            &[PathBuf::from("/u/dev/rentals/rentals")],
        );
        assert!(wd.outside_repo);
    }

    #[test]
    fn a_mount_matches_whole_components_only() {
        // "/u/dev/rentals" must not cover "/u/dev/rentals-old".
        let wd = map_workdir(
            Path::new("/u/dev/rentals/rentals"),
            Path::new("/u/dev/rentals-old"),
            "/workspaces/rentals",
            &[PathBuf::from("/u/dev/rentals")],
        );
        assert!(wd.outside_repo);
    }

    #[test]
    fn cwd_outside_the_repo_falls_back_to_remote_root() {
        let wd = map_workdir(
            Path::new("/r"),
            Path::new("/elsewhere/wt"),
            "/workspaces/p",
            &none(),
        );
        assert_eq!(wd.path, "/workspaces/p");
        assert!(wd.outside_repo);
    }

    #[test]
    fn parses_only_same_path_bind_mounts() {
        let json = r#"[
          {"Type":"bind","Source":"/u/dev/p/p","Destination":"/workspaces/p"},
          {"Type":"bind","Source":"/u/dev/p","Destination":"/u/dev/p"},
          {"Type":"bind","Source":"/host_mnt/u/dev/q","Destination":"/u/dev/q"},
          {"Type":"bind","Source":"/host_mnt/u/dev/r","Destination":"/u/dev/other"},
          {"Type":"volume","Name":"x","Source":"/var/lib/docker/volumes/x/_data","Destination":"/var/lib/personal-state"},
          {"Type":"bind","Source":"/run/host-services/ssh-auth.sock","Destination":"/run/host-services/ssh-auth.sock"}
        ]"#;
        assert_eq!(
            parse_same_path_mounts(json),
            vec![
                PathBuf::from("/u/dev/p"),
                PathBuf::from("/u/dev/q"),
                PathBuf::from("/run/host-services/ssh-auth.sock")
            ]
        );
    }

    #[test]
    fn unreadable_mount_json_means_no_mounts() {
        assert!(parse_same_path_mounts("not json").is_empty());
        assert!(parse_same_path_mounts("").is_empty());
    }
}
