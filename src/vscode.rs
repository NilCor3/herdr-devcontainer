//! Reads VS Code's user settings, so containers this plugin starts get the same
//! personal Features and dotfiles as ones VS Code starts, from the one list in
//! VS Code (`dev.containers.defaultFeatures`, `dotfiles.*`).

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Where `vscode_settings` points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsPath {
    /// VS Code's default user settings file for this OS.
    Default,
    /// A path from the config; `~/` is the user's home.
    Path(String),
}

impl SettingsPath {
    pub fn resolve(&self, home: Option<&Path>) -> Option<PathBuf> {
        match self {
            SettingsPath::Default => {
                let rel = if cfg!(target_os = "macos") {
                    "Library/Application Support/Code/User/settings.json"
                } else {
                    ".config/Code/User/settings.json"
                };
                home.map(|h| h.join(rel))
            }
            SettingsPath::Path(p) => match p.strip_prefix("~/") {
                Some(rest) => home.map(|h| h.join(rest)),
                None => Some(PathBuf::from(p)),
            },
        }
    }
}

/// The `devcontainer up` flags for the settings file at `path`.
pub fn up_args_from_file(path: &Path, dotfiles_over_ssh: bool) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read VS Code settings {}: {e}", path.display()))?;
    let settings: Value = serde_json::from_str(&strip_jsonc(&text))
        .map_err(|e| format!("cannot parse VS Code settings {}: {e}", path.display()))?;
    Ok(up_args(&settings, dotfiles_over_ssh))
}

/// VS Code's settings keys are flat dotted names, not nested objects.
pub fn up_args(settings: &Value, dotfiles_over_ssh: bool) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(features) = settings
        .get("dev.containers.defaultFeatures")
        .and_then(Value::as_object)
        .filter(|f| !f.is_empty())
    {
        args.push("--additional-features".to_string());
        args.push(Value::Object(features.clone()).to_string());
    }
    let text = |key: &str| {
        settings
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    // Like VS Code: without a repository, the other dotfiles settings do nothing.
    if let Some(repo) = text("dotfiles.repository") {
        let repo = if dotfiles_over_ssh {
            github_ssh_url(repo).unwrap_or_else(|| repo.to_string())
        } else {
            repo.to_string()
        };
        args.extend(["--dotfiles-repository".to_string(), repo]);
        if let Some(cmd) = text("dotfiles.installCommand") {
            args.extend(["--dotfiles-install-command".to_string(), cmd.to_string()]);
        }
        if let Some(target) = text("dotfiles.targetPath") {
            args.extend(["--dotfiles-target-path".to_string(), target.to_string()]);
        }
    }
    args
}

/// An `up_args` entry that sets what VS Code's settings already provide, which
/// would make two lists to keep in step again.
pub fn overlapping_flag(up_args: &[String]) -> Option<&str> {
    up_args.iter().map(String::as_str).find(|arg| {
        let name = arg.split_once('=').map_or(*arg, |(name, _)| name);
        // The CLI's yargs parser also accepts camelCase aliases.
        matches!(name, "--additional-features" | "--additionalFeatures")
            || name.starts_with("--dotfiles")
    })
}

/// `owner/repo` (VS Code's GitHub shorthand) or a GitHub https URL as an SSH URL.
/// A container this plugin starts has no VS Code credential forwarding, so a
/// private repository can only be cloned over SSH. Anything else: `None`.
fn github_ssh_url(repo: &str) -> Option<String> {
    let path = repo
        .strip_prefix("https://github.com/")
        .or_else(|| (!repo.contains(':')).then_some(repo))?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if owner.is_empty() || name.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(format!("git@github.com:{owner}/{name}.git"))
}

/// JSON with comments (`//`, `/* */`) and trailing commas, as VS Code writes
/// settings, made into plain JSON. Strings are left untouched.
pub fn strip_jsonc(text: &str) -> String {
    let without_comments = strip_comments(text);
    strip_trailing_commas(&without_comments)
}

fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for next in chars.by_ref() {
                    if prev == '*' && next == '/' {
                        break;
                    }
                    prev = next;
                }
                // Keep tokens on either side apart.
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(&next) = chars.get(i + 1) {
                    out.push(next);
                    i += 1;
                }
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            out.push(c);
        } else if c == ',' {
            let next = chars[i + 1..].iter().find(|ch| !ch.is_whitespace());
            if !matches!(next, Some('}') | Some(']')) {
                out.push(c);
            }
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        serde_json::from_str(&strip_jsonc(text)).expect("valid after stripping")
    }

    #[test]
    fn comments_and_trailing_commas_are_removed() {
        let v = parse(
            "{\n  // line comment\n  \"a\": 1, /* block\n comment */ \"b\": [1, 2,],\n  \"c\": {\"d\": true,},\n}\n",
        );
        assert_eq!(
            v,
            serde_json::json!({"a": 1, "b": [1, 2], "c": {"d": true}})
        );
    }

    #[test]
    fn comment_markers_and_commas_inside_strings_are_kept() {
        let v =
            parse(r#"{"url": "https://x.y/z", "s": "a /* b */ c", "t": ",}", "q": "say \"//\"",}"#);
        assert_eq!(v["url"], "https://x.y/z");
        assert_eq!(v["s"], "a /* b */ c");
        assert_eq!(v["t"], ",}");
        assert_eq!(v["q"], "say \"//\"");
    }

    #[test]
    fn features_and_dotfiles_become_up_args() {
        let v = parse(
            r#"{
              "editor.fontSize": 13,
              "dev.containers.defaultFeatures": {
                "ghcr.io/o/f/a:1": {},
                "ghcr.io/o/f/b:1": {"x": "y"},
              },
              // Every new dev container clones the dotfiles
              "dotfiles.repository": "Owner/dotfiles",
              "dotfiles.targetPath": "~/dotfiles",
              "dotfiles.installCommand": "install.sh",
            }"#,
        );
        assert_eq!(
            up_args(&v, true),
            vec![
                "--additional-features",
                r#"{"ghcr.io/o/f/a:1":{},"ghcr.io/o/f/b:1":{"x":"y"}}"#,
                "--dotfiles-repository",
                "git@github.com:Owner/dotfiles.git",
                "--dotfiles-install-command",
                "install.sh",
                "--dotfiles-target-path",
                "~/dotfiles",
            ]
        );
        assert_eq!(up_args(&v, false)[3], "Owner/dotfiles");
    }

    #[test]
    fn missing_or_empty_settings_give_no_args() {
        assert!(up_args(&parse("{}"), true).is_empty());
        let v = parse(
            r#"{"dev.containers.defaultFeatures": {}, "dotfiles.repository": " ", "dotfiles.installCommand": "i.sh"}"#,
        );
        assert!(up_args(&v, true).is_empty());
    }

    #[test]
    fn only_github_repositories_are_rewritten_to_ssh() {
        let ssh = |r| github_ssh_url(r);
        assert_eq!(ssh("o/r").as_deref(), Some("git@github.com:o/r.git"));
        assert_eq!(
            ssh("https://github.com/o/r").as_deref(),
            Some("git@github.com:o/r.git")
        );
        assert_eq!(
            ssh("https://github.com/o/r.git/").as_deref(),
            Some("git@github.com:o/r.git")
        );
        assert_eq!(ssh("git@github.com:o/r.git"), None);
        assert_eq!(ssh("https://gitlab.com/o/r"), None);
        assert_eq!(ssh("o/r/extra"), None);
        assert_eq!(ssh("o/"), None);
    }

    #[test]
    fn settings_paths_resolve_against_home() {
        let home = Path::new("/h");
        let default = SettingsPath::Default.resolve(Some(home)).unwrap();
        assert!(default.starts_with("/h") && default.ends_with("Code/User/settings.json"));
        assert_eq!(
            SettingsPath::Path("~/s.json".into()).resolve(Some(home)),
            Some(PathBuf::from("/h/s.json"))
        );
        assert_eq!(
            SettingsPath::Path("/abs/s.json".into()).resolve(None),
            Some(PathBuf::from("/abs/s.json"))
        );
        assert_eq!(SettingsPath::Default.resolve(None), None);
    }

    #[test]
    fn up_args_that_overlap_vscode_settings_are_found() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(overlapping_flag(&args(&["--log-level", "debug"])), None);
        assert_eq!(
            overlapping_flag(&args(&["--additional-features", "{}"])),
            Some("--additional-features")
        );
        assert_eq!(
            overlapping_flag(&args(&["--dotfilesRepository=o/r"])),
            Some("--dotfilesRepository=o/r")
        );
        assert_eq!(
            overlapping_flag(&args(&["--dotfiles-target-path", "~/d"])),
            Some("--dotfiles-target-path")
        );
    }

    #[test]
    fn unreadable_or_invalid_files_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert!(up_args_from_file(&dir.path().join("none.json"), true).is_err());
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, "{ not json").unwrap();
        assert!(up_args_from_file(&bad, true).is_err());
    }
}
