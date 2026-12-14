//! Docker's disk. On Docker Desktop every container's `/` is the same VM disk,
//! so `df /` in any running container tells how full it is. A full disk shows
//! up as odd failures elsewhere (a dotfiles install that stops halfway, a
//! build that dies), so a start or rebuild says so first.

use std::process::Command;

/// Warn at or below this many free bytes, or at or above `WARN_USED_PERCENT`.
pub const WARN_FREE_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub const WARN_USED_PERCENT: u8 = 90;

#[derive(Debug, PartialEq, Eq)]
pub struct Usage {
    pub free_bytes: u64,
    pub used_percent: u8,
}

/// `df -Pk /` output: a header, then `fs blocks used available capacity mount`.
pub fn parse_df(out: &str) -> Option<Usage> {
    let line = out.lines().nth(1)?;
    let cols: Vec<&str> = line.split_whitespace().collect();
    let free_kb: u64 = cols.get(3)?.parse().ok()?;
    let used_percent: u8 = cols.get(4)?.trim_end_matches('%').parse().ok()?;
    Some(Usage {
        free_bytes: free_kb * 1024,
        used_percent,
    })
}

/// Docker's disk, read through any running container; `None` when none runs
/// or it can't be read (nothing is said then).
pub fn usage() -> Option<Usage> {
    let ps = Command::new("docker").args(["ps", "-q"]).output().ok()?;
    let id = String::from_utf8_lossy(&ps.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    let df = Command::new("docker")
        .args(["exec", &id, "df", "-Pk", "/"])
        .output()
        .ok()?;
    if !df.status.success() {
        return None;
    }
    parse_df(&String::from_utf8_lossy(&df.stdout))
}

pub fn is_low(u: &Usage) -> bool {
    u.free_bytes <= WARN_FREE_BYTES || u.used_percent >= WARN_USED_PERCENT
}

/// The warning for a low disk, `None` when there's room.
pub fn warning(u: &Usage) -> Option<String> {
    is_low(u).then(|| {
        format!(
            "warning: Docker's disk has {:.1} GB free ({}% used); a new container or a rebuild may fail. \
             Free space (docker system df -v shows where it goes): docker builder prune -a, unused images, \
             orphan volumes (devc-volumes); or raise Docker Desktop's disk limit (Settings → Resources).",
            u.free_bytes as f64 / 1e9,
            u.used_percent
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn df_output_is_parsed() {
        let out = "Filesystem     1024-blocks     Used Available Capacity Mounted on\n\
                   overlay           15371520 12379136   2943384      81% /\n";
        assert_eq!(
            parse_df(out),
            Some(Usage {
                free_bytes: 2943384 * 1024,
                used_percent: 81
            })
        );
        assert_eq!(parse_df("garbage"), None);
    }

    #[test]
    fn low_means_little_free_or_nearly_full() {
        let gb = 1024 * 1024 * 1024;
        assert!(warning(&Usage {
            free_bytes: 2 * gb,
            used_percent: 81
        })
        .is_some());
        assert!(warning(&Usage {
            free_bytes: 20 * gb,
            used_percent: 95
        })
        .is_some());
        assert!(warning(&Usage {
            free_bytes: 20 * gb,
            used_percent: 60
        })
        .is_none());
    }
}
