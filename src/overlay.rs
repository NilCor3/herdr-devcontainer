//! Personal dev container overlays: `~/devcontainers/<project>/`.
//!
//! An overlay is a devcontainer.json with only your additions (Features, mounts,
//! env, extensions, lifecycle commands). At bring-up it is merged onto the
//! repo's own config into `.herdr-devc/devcontainer.json` beside that config
//! (the CLI accepts no other file name), with the repo config's relative paths
//! (Dockerfile, build context, compose files, local Features) rewritten for the
//! folder one level down, and `devcontainer up --config` starts from the
//! result. A repo without a config of its own starts from the overlay alone.
//!
//! The overlay's folder is found by its `config.json` (`{"repo": "<main
//! checkout>"}`), not by its name, so two projects with the same name don't
//! collide. Its first line records the version of the repo's config you last
//! accepted (`// repo-config: <git blob id> (accepted <date>)`); when the repo's
//! config differs, bring-up stops and asks.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Map, Value};

use crate::error::Error;

/// The generated config: a folder beside the repo's own config, holding a
/// `devcontainer.json` (`devcontainer up --config` refuses any other name).
pub const GENERATED_DIR: &str = ".herdr-devc";

/// Where the merged config of a repo config at `base` goes.
pub fn generated_path(base: &Path) -> PathBuf {
    base.with_file_name(GENERATED_DIR).join("devcontainer.json")
}

/// A path in the repo's config, made to resolve from the generated folder one
/// level down. Absolute paths and URLs stay.
fn one_up(path: &str) -> String {
    if path.starts_with('/') || path.contains("://") {
        path.to_string()
    } else {
        format!("../{}", path.strip_prefix("./").unwrap_or(path))
    }
}

/// Rewrites the repo config's relative paths for the generated folder: they
/// resolve against the config's own folder. A Dockerfile build without a
/// context used the config's folder as context, so it gets that explicitly.
pub fn relocate(config: &mut Value) {
    let Value::Object(obj) = config else { return };
    if let Some(Value::Object(build)) = obj.get_mut("build") {
        if let Some(Value::String(d)) = build.get_mut("dockerfile") {
            *d = one_up(d);
            match build.get_mut("context") {
                Some(Value::String(c)) => *c = one_up(c),
                _ => {
                    build.insert("context".into(), Value::String("..".into()));
                }
            }
        }
    }
    // The older top-level spelling.
    if let Some(Value::String(d)) = obj.get_mut("dockerFile") {
        *d = one_up(d);
        match obj.get_mut("context") {
            Some(Value::String(c)) => *c = one_up(c),
            _ => {
                obj.insert("context".into(), Value::String("..".into()));
            }
        }
    }
    match obj.get_mut("dockerComposeFile") {
        Some(Value::String(f)) => *f = one_up(f),
        Some(Value::Array(files)) => {
            for f in files.iter_mut() {
                if let Value::String(s) = f {
                    *s = one_up(s);
                }
            }
        }
        _ => {}
    }
    // Local Features are keys like "./my-feature".
    if let Some(Value::Object(features)) = obj.get_mut("features") {
        let local: Vec<String> = features
            .keys()
            .filter(|k| k.starts_with("./") || k.starts_with("../"))
            .cloned()
            .collect();
        for key in local {
            if let Some(v) = features.remove(&key) {
                features.insert(one_up(&key), v);
            }
        }
    }
}

/// First-line marker in an overlay: the repo config version you accepted.
const ACCEPTED: &str = "// repo-config:";

/// Where overlays live: `HERDR_DEVC_OVERLAYS`, else `~/devcontainers`.
pub fn overlays_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("HERDR_DEVC_OVERLAYS").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join("devcontainers"))
}

/// A repo's overlay and the files around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The overlay itself: `<dir>/devcontainer.json`.
    pub overlay: PathBuf,
    /// The repo's own config, when it has one.
    pub base: Option<PathBuf>,
    /// What `devcontainer up --config` gets: the generated file next to the
    /// base, or the overlay itself when there is no base.
    pub config: PathBuf,
}

pub fn parse_jsonc(text: &str) -> Result<Value, String> {
    jsonc_parser::parse_to_serde_value::<Value>(text, &Default::default())
        .map_err(|e| e.to_string())
}

fn read_jsonc(path: &Path) -> Result<Value, Error> {
    let text = std::fs::read_to_string(path)?;
    parse_jsonc(&text).map_err(|e| Error::Other(format!("{}: {e}", path.display())))
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// Whether any folder in `dir` has a `config.json`: lets callers on a hot path
/// (every new pane) skip the git lookup when there are no overlays at all.
pub fn any(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .any(|e| e.path().join("config.json").is_file())
        })
        .unwrap_or(false)
}

/// The overlay whose `config.json` names `main` (the main checkout). Folders
/// starting with `_` or `.` (templates, generated files) are skipped.
pub fn find(dir: &Path, main: &Path) -> Result<Option<Found>, Error> {
    find_in(dir, main, main)
}

/// `find` for a container rooted at `root`: the overlay is matched by the
/// repo's main checkout, but merged onto `root`'s config, which for a
/// worktree with its own container is the worktree's.
pub fn find_in(dir: &Path, main: &Path, root: &Path) -> Result<Option<Found>, Error> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(None);
    };
    let main = main.canonicalize().unwrap_or_else(|_| main.to_path_buf());
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut matches = vec![];
    for entry in entries.flatten() {
        let folder = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('_') || name.starts_with('.') {
            continue;
        }
        let config_json = folder.join("config.json");
        if !config_json.is_file() {
            continue;
        }
        let repo = read_jsonc(&config_json)?
            .get("repo")
            .and_then(Value::as_str)
            .map(expand_home);
        let Some(repo) = repo else { continue };
        if repo.canonicalize().unwrap_or(repo) == main {
            matches.push(folder);
        }
    }
    match matches.len() {
        0 => Ok(None),
        1 => {
            let folder = matches.remove(0);
            let overlay = folder.join("devcontainer.json");
            if !overlay.is_file() {
                return Err(Error::Other(format!(
                    "{} names this repo but has no devcontainer.json",
                    folder.join("config.json").display()
                )));
            }
            let base = crate::detect::config_candidates(&root, None)
                .into_iter()
                .find(|p| p.is_file());
            let config = match &base {
                Some(b) => generated_path(b),
                None => overlay.clone(),
            };
            Ok(Some(Found {
                overlay,
                base,
                config,
            }))
        }
        _ => Err(Error::Other(format!(
            "more than one overlay in {} names {}: {}",
            dir.display(),
            main.display(),
            matches
                .iter()
                .map(|m| m.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// The overlay for the repo containing `dir` (a checkout or one of its
/// worktrees), for `default-shell`'s container-or-host decision.
pub fn find_for_dir(dir: &Path) -> Option<Found> {
    let overlays = overlays_dir()?;
    if !any(&overlays) {
        return None;
    }
    let main = crate::context::main_worktree_root(dir)?;
    find(&overlays, &main).ok().flatten()
}

/// Every overlay's repo (as named, `~` expanded) and the config it starts from,
/// for scripts that check many repos at once (the picker). Unreadable folders
/// are skipped; `find` reports them when that repo starts.
pub fn list(dir: &Path) -> Vec<(PathBuf, Found)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut out = vec![];
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('_') || name.starts_with('.') {
            continue;
        }
        let repo = read_jsonc(&entry.path().join("config.json"))
            .ok()
            .and_then(|v| v.get("repo").and_then(Value::as_str).map(expand_home));
        let Some(repo) = repo else { continue };
        if let Ok(Some(found)) = find(dir, &repo) {
            out.push((repo, found));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

// ---------- Merge ----------

/// A place where your overlay overrides the repo's config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub key: String,
    pub detail: String,
}

const LIFECYCLE: &[&str] = &[
    "initializeCommand",
    "onCreateCommand",
    "updateContentCommand",
    "postCreateCommand",
    "postStartCommand",
    "postAttachCommand",
];
/// Merged by key; a key both set differently is a conflict.
const MAPS: &[&str] = &["containerEnv", "remoteEnv", "features", "portsAttributes"];
/// Union: the overlay's items are added.
const LISTS: &[&str] = &["forwardPorts", "runArgs", "capAdd", "securityOpt", "mounts"];

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(60).collect::<String>())
    } else {
        s
    }
}

fn merge_map(
    key: &str,
    base: &Map<String, Value>,
    overlay: &Map<String, Value>,
    conflicts: &mut Vec<Conflict>,
) -> Map<String, Value> {
    let mut out = base.clone();
    for (k, v) in overlay {
        if let Some(old) = base.get(k) {
            if old != v {
                conflicts.push(Conflict {
                    key: format!("{key}.{k}"),
                    detail: format!("repo {} → yours {}", short(old), short(v)),
                });
            }
        }
        out.insert(k.clone(), v.clone());
    }
    out
}

/// A mount's target, from the string form (`target=` / `dst=`) or the object.
fn mount_target(m: &Value) -> Option<String> {
    match m {
        Value::String(s) => s.split(',').find_map(|part| {
            let (k, v) = part.split_once('=')?;
            matches!(k.trim(), "target" | "dst" | "destination").then(|| v.trim().to_string())
        }),
        Value::Object(o) => o.get("target").and_then(Value::as_str).map(String::from),
        _ => None,
    }
}

fn merge_list(
    key: &str,
    base: &[Value],
    overlay: &[Value],
    conflicts: &mut Vec<Conflict>,
) -> Vec<Value> {
    let mut out = base.to_vec();
    for item in overlay {
        if out.contains(item) {
            continue;
        }
        if key == "mounts" {
            if let Some(target) = mount_target(item) {
                if let Some(old) = base
                    .iter()
                    .find(|m| mount_target(m).as_deref() == Some(&target))
                {
                    conflicts.push(Conflict {
                        key: format!("mounts[{target}]"),
                        detail: format!(
                            "repo {} and yours {} mount the same target",
                            short(old),
                            short(item)
                        ),
                    });
                }
            }
        }
        out.push(item.clone());
    }
    out
}

/// Both commands run: object form, the repo's under its own keys (or "repo"),
/// yours under "overlay…". The spec runs an object's commands in parallel.
fn merge_lifecycle(base: &Value, overlay: &Value) -> Value {
    let as_object = |v: &Value, name: &str| -> Map<String, Value> {
        match v {
            Value::Object(o) => o.clone(),
            other => Map::from_iter([(name.to_string(), other.clone())]),
        }
    };
    let mut out = as_object(base, "repo");
    for (k, v) in as_object(overlay, "overlay") {
        let mut key = if k.starts_with("overlay") {
            k
        } else {
            format!("overlay-{k}")
        };
        while out.contains_key(&key) {
            key.push('_');
        }
        out.insert(key, v);
    }
    Value::Object(out)
}

fn merge_customizations(
    base: &Map<String, Value>,
    overlay: &Map<String, Value>,
    conflicts: &mut Vec<Conflict>,
) -> Map<String, Value> {
    let mut out = base.clone();
    for (tool, ov) in overlay {
        let (Some(Value::Object(b)), Value::Object(o)) = (base.get(tool), ov) else {
            if let Some(old) = base.get(tool) {
                if old != ov {
                    conflicts.push(Conflict {
                        key: format!("customizations.{tool}"),
                        detail: format!("repo {} → yours {}", short(old), short(ov)),
                    });
                }
            }
            out.insert(tool.clone(), ov.clone());
            continue;
        };
        let mut merged = b.clone();
        for (k, v) in o {
            let path = format!("customizations.{tool}.{k}");
            let value = match (b.get(k), v) {
                (Some(Value::Array(bl)), Value::Array(ol)) => {
                    Value::Array(merge_list(&path, bl, ol, conflicts))
                }
                (Some(Value::Object(bm)), Value::Object(om)) => {
                    Value::Object(merge_map(&path, bm, om, conflicts))
                }
                (Some(old), new) if old != new => {
                    conflicts.push(Conflict {
                        key: path,
                        detail: format!("repo {} → yours {}", short(old), short(new)),
                    });
                    new.clone()
                }
                (_, new) => new.clone(),
            };
            merged.insert(k.clone(), value);
        }
        out.insert(tool.clone(), Value::Object(merged));
    }
    out
}

/// Your overlay merged onto the repo's config, and where it overrides it.
pub fn merge(base: &Value, overlay: &Value) -> (Value, Vec<Conflict>) {
    let mut conflicts = vec![];
    let (Value::Object(b), Value::Object(o)) = (base, overlay) else {
        return (overlay.clone(), conflicts);
    };
    let mut out = b.clone();
    for (k, v) in o {
        let merged = match (b.get(k), v) {
            (None, v) => v.clone(),
            (Some(old), v) if LIFECYCLE.contains(&k.as_str()) => merge_lifecycle(old, v),
            (Some(Value::Object(bm)), Value::Object(om)) if MAPS.contains(&k.as_str()) => {
                Value::Object(merge_map(k, bm, om, &mut conflicts))
            }
            (Some(Value::Array(bl)), Value::Array(ol)) if LISTS.contains(&k.as_str()) => {
                Value::Array(merge_list(k, bl, ol, &mut conflicts))
            }
            (Some(Value::Object(bm)), Value::Object(om)) if k == "customizations" => {
                Value::Object(merge_customizations(bm, om, &mut conflicts))
            }
            (Some(old), v) => {
                if old != v {
                    conflicts.push(Conflict {
                        key: k.clone(),
                        detail: format!("repo {} → yours {}", short(old), short(v)),
                    });
                }
                v.clone()
            }
        };
        out.insert(k.clone(), merged);
    }
    (Value::Object(out), conflicts)
}

// ---------- The accepted repo config ----------

/// The blob id recorded on the overlay's `// repo-config:` line.
pub fn accepted_blob(overlay_text: &str) -> Option<String> {
    overlay_text.lines().find_map(|l| {
        l.trim()
            .strip_prefix(ACCEPTED)
            .and_then(|rest| rest.split_whitespace().next())
            .map(String::from)
    })
}

/// The overlay text with `blob` recorded as accepted: the marker line replaced,
/// or added as the first line.
pub fn with_accepted(overlay_text: &str, blob: &str, date: &str) -> String {
    let line = format!("{ACCEPTED} {blob} (accepted {date})");
    if overlay_text.lines().any(|l| l.trim().starts_with(ACCEPTED)) {
        overlay_text
            .lines()
            .map(|l| {
                if l.trim().starts_with(ACCEPTED) {
                    line.as_str()
                } else {
                    l
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + if overlay_text.ends_with('\n') {
                "\n"
            } else {
                ""
            }
    } else {
        format!("{line}\n{overlay_text}")
    }
}

/// git's blob id for a file (what `git hash-object` prints): git keeps every
/// committed version under it, so an old one can be shown without a snapshot.
pub fn git_blob(repo: &Path, file: &Path) -> Result<String, Error> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .arg("hash-object")
        .arg(file)
        .output()?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "git hash-object {}: {}",
            file.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Accepted {
    /// The repo has no config of its own.
    NoBase,
    /// No `// repo-config:` line yet.
    Unrecorded {
        now: String,
    },
    Same,
    Changed {
        accepted: String,
        now: String,
    },
}

pub fn check(repo: &Path, found: &Found) -> Result<Accepted, Error> {
    let Some(base) = &found.base else {
        return Ok(Accepted::NoBase);
    };
    let now = git_blob(repo, base)?;
    let text = std::fs::read_to_string(&found.overlay)?;
    Ok(match accepted_blob(&text) {
        None => Accepted::Unrecorded { now },
        Some(a) if a == now => Accepted::Same,
        Some(accepted) => Accepted::Changed { accepted, now },
    })
}

fn today() -> String {
    Command::new("date")
        .arg("+%Y-%m-%d")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "unknown date".into())
}

fn accept(found: &Found, blob: &str) -> Result<(), Error> {
    let text = std::fs::read_to_string(&found.overlay)?;
    std::fs::write(&found.overlay, with_accepted(&text, blob, &today()))?;
    Ok(())
}

/// `diff -u` of the accepted version (from git's objects) against the repo's
/// config now.
fn show_diff(repo: &Path, base: &Path, accepted: &str) {
    let old = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "-p", accepted])
        .output()
        .ok()
        .filter(|o| o.status.success());
    let Some(old) = old else {
        eprintln!("the accepted version ({accepted}) isn't in this repo's git objects; compare by hand: {}", base.display());
        return;
    };
    let tmp = std::env::temp_dir().join(format!("herdr-devc-accepted-{accepted}.json"));
    if std::fs::write(&tmp, &old.stdout).is_err() {
        return;
    }
    let _ = Command::new("diff")
        .arg("-u")
        .arg("--label")
        .arg(format!("accepted ({accepted})"))
        .arg("--label")
        .arg(format!("now ({})", base.display()))
        .arg(&tmp)
        .arg(base)
        .status();
    let _ = std::fs::remove_file(&tmp);
}

/// Asks what to do about a changed repo config. Reads single lines from stdin.
fn ask(repo: &Path, found: &Found, accepted: &str, now: &str) -> Result<(), Error> {
    let base = found.base.as_deref().unwrap_or(Path::new(""));
    eprintln!(
        "\r\nThe repo's dev container config changed since you accepted it:\r\n  {}\r\n  your overlay: {}",
        base.display(),
        found.overlay.display()
    );
    let stdin = std::io::stdin();
    loop {
        eprint!("\r\n[d] diff · [s] start anyway · [a] accept and start · [q] cancel: ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            return Err(Error::Other(
                "cancelled: the repo's dev container config changed".into(),
            ));
        }
        match line.trim() {
            "d" | "D" => show_diff(repo, base, accepted),
            "s" | "S" => return Ok(()),
            "a" | "A" => {
                accept(found, now)?;
                eprintln!("accepted; recorded in {}", found.overlay.display());
                return Ok(());
            }
            "q" | "Q" => {
                return Err(Error::Other(
                    "cancelled: the repo's dev container config changed".into(),
                ))
            }
            _ => {}
        }
    }
}

// ---------- herdr-devc init ----------

/// Offered for a repo without a config of its own (or type another).
const IMAGES: &[&str] = &[
    "mcr.microsoft.com/devcontainers/javascript-node:24",
    "mcr.microsoft.com/devcontainers/java:21",
    "mcr.microsoft.com/devcontainers/go:1",
    "mcr.microsoft.com/devcontainers/python:3",
    "mcr.microsoft.com/devcontainers/base:ubuntu",
];

/// Used when `_templates/` has no file of that name.
const DEFAULT_OVERLAY: &str =
    "// Your additions to ${NAME}'s dev container, merged onto the repo's config.\n{\n}\n";
const DEFAULT_STANDALONE: &str =
    "// ${NAME}'s dev container (the repo has none of its own).\n{\n  \"name\": \"${NAME}\",\n  \"image\": \"${IMAGE}\"\n}\n";

/// The overlay folder's name: the project folder's (`learn/rentals/rentals` →
/// `rentals`), with `-2`, `-3`… when that is taken by another repo. Leading `.`
/// and `_` are dropped: `find` skips such folders (templates, generated files).
fn folder_name(dir: &Path, main: &Path) -> PathBuf {
    let name = main
        .file_name()
        .map(|n| {
            n.to_string_lossy()
                .trim_start_matches(['.', '_'])
                .to_string()
        })
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "repo".into());
    let mut candidate = dir.join(&name);
    let mut n = 2;
    while candidate.exists() {
        candidate = dir.join(format!("{name}-{n}"));
        n += 1;
    }
    candidate
}

fn tilde(path: &Path) -> String {
    match std::env::var_os("HOME").map(PathBuf::from) {
        Some(home) => match path.strip_prefix(&home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        },
        None => path.display().to_string(),
    }
}

fn pick_image(interactive: bool) -> Result<String, Error> {
    if !interactive {
        return Err(Error::Other(
            "this repo has no dev container config: pass --image <image>".into(),
        ));
    }
    eprintln!("This repo has no dev container config of its own. Base image:");
    for (i, image) in IMAGES.iter().enumerate() {
        eprintln!("  {}  {image}", i + 1);
    }
    eprint!("number, or type an image: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let line = line.trim();
    match line.parse::<usize>() {
        Ok(n) if (1..=IMAGES.len()).contains(&n) => Ok(IMAGES[n - 1].to_string()),
        _ if !line.is_empty() && !line.contains(char::is_whitespace) => Ok(line.to_string()),
        _ => Err(Error::Other("no image chosen".into())),
    }
}

/// The user a config's container runs as, for templates' `${USER}`: its
/// `remoteUser` or `containerUser`, else by the image (Microsoft's Node images
/// use `node`, their others `vscode`). A guess for anything else; init says so.
pub fn container_user(config: &Value) -> String {
    for key in ["remoteUser", "containerUser"] {
        if let Some(u) = config.get(key).and_then(Value::as_str) {
            return u.to_string();
        }
    }
    let image = config.get("image").and_then(Value::as_str).unwrap_or("");
    if image.contains("node") {
        "node".into()
    } else {
        "vscode".into()
    }
}

/// `herdr-devc init`: gives the repo containing `folder` an overlay in `dir`,
/// from `_templates/overlay.json` (repo has a config: your additions, with the
/// repo config recorded as accepted) or `_templates/standalone.json` (no config:
/// a whole one, `${IMAGE}` and `${NAME}` filled in). Validates the merge and
/// returns where it all is.
pub fn init(
    dir: &Path,
    folder: &Path,
    image: Option<&str>,
    interactive: bool,
) -> Result<(Found, Vec<Conflict>), Error> {
    let main = crate::context::main_worktree_root(folder).ok_or_else(|| Error::NotAGitRepo {
        cwd: folder.display().to_string(),
    })?;
    if let Some(found) = find(dir, &main)? {
        return Err(Error::Other(format!(
            "{} already has an overlay: {}",
            main.display(),
            found.overlay.display()
        )));
    }
    let base = crate::detect::config_candidates(&main, None)
        .into_iter()
        .find(|p| p.is_file());
    let template = |name: &str, default: &str| {
        std::fs::read_to_string(dir.join("_templates").join(name))
            .unwrap_or_else(|_| default.to_string())
    };
    let target = folder_name(dir, &main);
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let text = match &base {
        Some(base) => {
            let user = container_user(&read_jsonc(base)?);
            with_accepted(
                &template("overlay.json", DEFAULT_OVERLAY)
                    .replace("${NAME}", &name)
                    .replace("${USER}", &user),
                &git_blob(&main, base)?,
                &today(),
            )
        }
        None => {
            let image = match image {
                Some(i) => i.to_string(),
                None => pick_image(interactive)?,
            };
            let user = container_user(&serde_json::json!({ "image": image }));
            template("standalone.json", DEFAULT_STANDALONE)
                .replace("${NAME}", &name)
                .replace("${IMAGE}", &image)
                .replace("${USER}", &user)
        }
    };
    // A template that doesn't parse fails here, before anything is written.
    parse_jsonc(&text).map_err(|e| Error::Other(format!("the template doesn't parse: {e}")))?;
    std::fs::create_dir_all(&target)?;
    std::fs::write(target.join("devcontainer.json"), text)?;
    std::fs::write(
        target.join("config.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&serde_json::json!({ "repo": tilde(&main) }))
                .unwrap_or_default()
        ),
    )?;
    let found = find(dir, &main)?.ok_or_else(|| {
        Error::Other(format!(
            "{} wasn't found after writing it",
            target.display()
        ))
    })?;
    let (_, conflicts) = merged(&found)?;
    if found.base.is_some() {
        exclude(&main, &found.config)?;
    }
    Ok((found, conflicts))
}

/// Adds the generated config's folder to the repo's `.git/info/exclude` once.
fn exclude(repo: &Path, generated: &Path) -> Result<(), Error> {
    let Some(folder) = generated.parent() else {
        return Ok(());
    };
    let Ok(rel) = folder.strip_prefix(repo) else {
        return Ok(());
    };
    let rel = format!("/{}/", rel.display());
    // The common dir, not `<repo>/.git`: in a linked worktree `.git` is a
    // file. info/exclude there applies to every worktree.
    let git_dir = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| repo.join(".git"));
    let path = git_dir.join("info").join("exclude");
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if current.lines().any(|l| l.trim() == rel) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = current;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!(
        "# herdr-devc: generated dev container config\n{rel}\n"
    ));
    std::fs::write(&path, text)?;
    Ok(())
}

/// The merged config for `found`, without writing anything.
pub fn merged(found: &Found) -> Result<(Value, Vec<Conflict>), Error> {
    let overlay = read_jsonc(&found.overlay)?;
    match &found.base {
        Some(base) => {
            // The result lives one folder down from the repo's config.
            let mut base = read_jsonc(base)?;
            relocate(&mut base);
            Ok(merge(&base, &overlay))
        }
        None => Ok((overlay, vec![])),
    }
}

/// Before bring-up: the accepted-version check (asking when it changed and
/// `interactive`), the merge, the generated file and its exclude entry.
/// Returns the conflicts, for the caller to print.
pub fn prepare(repo: &Path, found: &Found, interactive: bool) -> Result<Vec<Conflict>, Error> {
    prepare_for(repo, found, interactive, true)
}

/// `prepare`, where `shared` is false for a worktree's own container: its
/// config is a branch's, so a difference from what you accepted (main's) is
/// expected. It's said, never asked or recorded: the overlay's header stays
/// main's.
pub fn prepare_for(
    repo: &Path,
    found: &Found,
    interactive: bool,
    shared: bool,
) -> Result<Vec<Conflict>, Error> {
    match check(repo, found)? {
        Accepted::NoBase | Accepted::Same => {}
        Accepted::Unrecorded { .. } if !shared => {}
        Accepted::Changed { accepted, now } if !shared => eprintln!(
            "note: this worktree's dev container config differs from the one your overlay accepted ({accepted} → {now}); merging onto it without recording"
        ),
        Accepted::Unrecorded { now } => {
            accept(found, &now)?;
            eprintln!(
                "note: recorded the repo's dev container config ({now}) as accepted in {}",
                found.overlay.display()
            );
        }
        Accepted::Changed { accepted, now } => {
            if !interactive {
                return Err(Error::Other(format!(
                    "the repo's dev container config changed since you accepted it ({accepted} → {now}); open a pane to review it, or run herdr-devc config --explain"
                )));
            }
            ask(repo, found, &accepted, &now)?;
        }
    }
    let (value, conflicts) = merged(found)?;
    if found.base.is_some() {
        let text = format!(
            "// Generated by herdr-devc from {} and your overlay {}.\n// Don't edit: change the overlay; this file is rewritten on every start.\n{}\n",
            found.base.as_deref().unwrap_or(Path::new("")).display(),
            found.overlay.display(),
            serde_json::to_string_pretty(&value).unwrap_or_default()
        );
        if std::fs::read_to_string(&found.config).ok().as_deref() != Some(text.as_str()) {
            if let Some(folder) = found.config.parent() {
                std::fs::create_dir_all(folder)?;
            }
            std::fs::write(&found.config, text)?;
        }
        exclude(repo, &found.config)?;
    }
    Ok(conflicts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jsonc_with_comments_and_trailing_commas_parses() {
        let v = parse_jsonc("// top\n{ \"a\": 1, /* x */ \"b\": [1, 2,], }").unwrap();
        assert_eq!(v, json!({"a": 1, "b": [1, 2]}));
    }

    #[test]
    fn overlay_additions_are_merged_onto_the_repo_config() {
        let base = json!({
            "image": "node:24",
            "features": {"ghcr.io/a/x:1": {}},
            "forwardPorts": [4200],
            "containerEnv": {"A": "1"},
            "customizations": {"vscode": {"extensions": ["e1"], "settings": {"s": 1}}}
        });
        let overlay = json!({
            "features": {"ghcr.io/anthropics/devcontainer-features/claude-code:1.0": {}},
            "mounts": ["source=claude-code-config,target=/home/node/.claude,type=volume"],
            "forwardPorts": [4200, 3000],
            "containerEnv": {"CLAUDE_CONFIG_DIR": "/home/node/.claude"},
            "customizations": {"vscode": {"extensions": ["e2"]}}
        });
        let (m, conflicts) = merge(&base, &overlay);
        assert_eq!(conflicts, vec![]);
        assert_eq!(m["image"], "node:24");
        assert_eq!(m["features"].as_object().unwrap().len(), 2);
        assert_eq!(m["forwardPorts"], json!([4200, 3000]));
        assert_eq!(
            m["containerEnv"],
            json!({"A": "1", "CLAUDE_CONFIG_DIR": "/home/node/.claude"})
        );
        assert_eq!(m["mounts"].as_array().unwrap().len(), 1);
        assert_eq!(
            m["customizations"]["vscode"]["extensions"],
            json!(["e1", "e2"])
        );
        assert_eq!(m["customizations"]["vscode"]["settings"], json!({"s": 1}));
    }

    #[test]
    fn overriding_what_the_repo_sets_is_a_conflict_and_yours_wins() {
        let base = json!({
            "image": "node:24",
            "containerEnv": {"A": "1"},
            "features": {"f": {"version": "1"}},
            "mounts": ["source=x,target=/data,type=volume"],
            "customizations": {"vscode": {"settings": {"s": 1}}}
        });
        let overlay = json!({
            "image": "node:22",
            "containerEnv": {"A": "2"},
            "features": {"f": {"version": "2"}},
            "mounts": ["source=y,target=/data,type=volume"],
            "customizations": {"vscode": {"settings": {"s": 2}}}
        });
        let (m, conflicts) = merge(&base, &overlay);
        // In key order: serde_json keeps object keys sorted.
        let keys: Vec<_> = conflicts.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "containerEnv.A",
                "customizations.vscode.settings.s",
                "features.f",
                "image",
                "mounts[/data]"
            ]
        );
        assert_eq!(m["image"], "node:22");
        assert_eq!(m["containerEnv"]["A"], "2");
    }

    #[test]
    fn both_lifecycle_commands_run() {
        let (m, conflicts) = merge(
            &json!({"postCreateCommand": "sudo corepack enable"}),
            &json!({"postCreateCommand": "echo mine", "onCreateCommand": "a"}),
        );
        assert_eq!(conflicts, vec![]);
        assert_eq!(
            m["postCreateCommand"],
            json!({"repo": "sudo corepack enable", "overlay": "echo mine"})
        );
        assert_eq!(m["onCreateCommand"], "a");
        let (m, _) = merge(
            &json!({"postStartCommand": {"x": "1"}}),
            &json!({"postStartCommand": {"x": "2"}}),
        );
        assert_eq!(m["postStartCommand"], json!({"x": "1", "overlay-x": "2"}));
    }

    #[test]
    fn the_accepted_line_is_read_replaced_or_added() {
        let text = "// repo-config: abc123 (accepted 2026-12-01)\n{ }\n";
        assert_eq!(accepted_blob(text).as_deref(), Some("abc123"));
        assert_eq!(
            with_accepted(text, "def456", "2026-12-11"),
            "// repo-config: def456 (accepted 2026-12-11)\n{ }\n"
        );
        assert_eq!(accepted_blob("{ }"), None);
        assert_eq!(
            with_accepted("{ }\n", "def456", "2026-12-11"),
            "// repo-config: def456 (accepted 2026-12-11)\n{ }\n"
        );
    }

    fn git(dir: &Path, args: &[&str]) {
        assert!(Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    /// A repo with a config, and an overlay folder naming it.
    fn setup(with_base: bool) -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        if with_base {
            std::fs::create_dir(repo.path().join(".devcontainer")).unwrap();
            std::fs::write(
                repo.path().join(".devcontainer/devcontainer.json"),
                "// repo\n{ \"image\": \"node:24\", }\n",
            )
            .unwrap();
        }
        let overlays = tempfile::tempdir().unwrap();
        let folder = overlays.path().join("proj");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(
            folder.join("config.json"),
            format!("{{\"repo\": \"{}\"}}", repo.path().display()),
        )
        .unwrap();
        std::fs::write(
            folder.join("devcontainer.json"),
            "{ \"containerEnv\": {\"MINE\": \"1\"} }\n",
        )
        .unwrap();
        (repo, overlays, folder)
    }

    #[test]
    fn an_overlay_is_found_by_its_config_json_not_its_name() {
        let (repo, overlays, folder) = setup(true);
        let found = find(overlays.path(), repo.path()).unwrap().unwrap();
        assert_eq!(found.overlay, folder.join("devcontainer.json"));
        let main = repo.path().canonicalize().unwrap();
        assert_eq!(
            found.base,
            Some(main.join(".devcontainer/devcontainer.json"))
        );
        assert_eq!(
            found.config,
            main.join(".devcontainer/.herdr-devc/devcontainer.json")
        );
        // Another repo has none.
        let other = tempfile::tempdir().unwrap();
        assert_eq!(find(overlays.path(), other.path()).unwrap(), None);
        // Templates are skipped.
        let tpl = overlays.path().join("_templates");
        std::fs::create_dir(&tpl).unwrap();
        std::fs::write(
            tpl.join("config.json"),
            format!("{{\"repo\": \"{}\"}}", repo.path().display()),
        )
        .unwrap();
        assert!(find(overlays.path(), repo.path()).unwrap().is_some());
    }

    // A worktree's own container merges onto the worktree's config, but the
    // overlay's accepted version stays main's: nothing is recorded.
    #[test]
    fn a_worktree_container_merges_onto_its_own_config_without_recording() {
        let (repo, overlays, _) = setup(true);
        let wt = tempfile::tempdir().unwrap();
        std::fs::create_dir(wt.path().join(".devcontainer")).unwrap();
        std::fs::write(
            wt.path().join(".devcontainer/devcontainer.json"),
            "{ \"image\": \"node:25\" }\n",
        )
        .unwrap();
        let found = find_in(overlays.path(), repo.path(), wt.path())
            .unwrap()
            .unwrap();
        let wt_root = wt.path().canonicalize().unwrap();
        assert_eq!(
            found.base,
            Some(wt_root.join(".devcontainer/devcontainer.json"))
        );
        let before = std::fs::read_to_string(&found.overlay).unwrap();
        prepare_for(&wt_root, &found, false, false).unwrap();
        assert_eq!(std::fs::read_to_string(&found.overlay).unwrap(), before);
        let generated = parse_jsonc(&std::fs::read_to_string(&found.config).unwrap()).unwrap();
        assert_eq!(generated["image"], "node:25");
    }

    #[test]
    fn without_a_repo_config_the_overlay_is_the_config() {
        let (repo, overlays, folder) = setup(false);
        let found = find(overlays.path(), repo.path()).unwrap().unwrap();
        assert_eq!(found.base, None);
        assert_eq!(found.config, folder.join("devcontainer.json"));
        assert_eq!(check(repo.path(), &found).unwrap(), Accepted::NoBase);
    }

    #[test]
    fn prepare_records_the_first_version_writes_the_merge_and_excludes_it() {
        let (repo, overlays, _) = setup(true);
        let found = find(overlays.path(), repo.path()).unwrap().unwrap();
        assert!(matches!(
            check(repo.path(), &found).unwrap(),
            Accepted::Unrecorded { .. }
        ));
        let conflicts = prepare(&repo.path().canonicalize().unwrap(), &found, false).unwrap();
        assert_eq!(conflicts, vec![]);
        assert_eq!(check(repo.path(), &found).unwrap(), Accepted::Same);
        let generated = parse_jsonc(&std::fs::read_to_string(&found.config).unwrap()).unwrap();
        assert_eq!(
            generated,
            json!({"image": "node:24", "containerEnv": {"MINE": "1"}})
        );
        let exclude = std::fs::read_to_string(repo.path().join(".git/info/exclude")).unwrap();
        assert!(exclude.contains("/.devcontainer/.herdr-devc/"));
        // Idempotent: a second run adds no second exclude line.
        prepare(&repo.path().canonicalize().unwrap(), &found, false).unwrap();
        let again = std::fs::read_to_string(repo.path().join(".git/info/exclude")).unwrap();
        assert_eq!(exclude, again);
    }

    #[test]
    fn init_writes_an_overlay_from_the_template_and_records_the_repo_config() {
        let (repo, overlays, folder) = setup(true);
        // setup() already made one for this repo: init refuses a second.
        let err = init(overlays.path(), repo.path(), None, false).unwrap_err();
        assert!(err.to_string().contains("already has an overlay"));
        std::fs::remove_dir_all(&folder).unwrap();

        std::fs::create_dir(overlays.path().join("_templates")).unwrap();
        std::fs::write(
            overlays.path().join("_templates/overlay.json"),
            "// ${NAME}\n{ \"containerEnv\": {\"MINE\": \"1\"}, }\n",
        )
        .unwrap();
        let (found, conflicts) = init(overlays.path(), repo.path(), None, false).unwrap();
        assert_eq!(conflicts, vec![]);
        let text = std::fs::read_to_string(&found.overlay).unwrap();
        let main = repo.path().canonicalize().unwrap();
        let blob = git_blob(&main, found.base.as_ref().unwrap()).unwrap();
        assert_eq!(accepted_blob(&text), Some(blob));
        assert!(text.contains("\n// "), "template comment kept: {text}");
        assert_eq!(check(&main, &found).unwrap(), Accepted::Same);
        let exclude = std::fs::read_to_string(main.join(".git/info/exclude")).unwrap();
        assert!(exclude.contains("/.devcontainer/.herdr-devc/"));
    }

    #[test]
    fn the_repo_configs_relative_paths_resolve_from_the_generated_folder() {
        let mut v = json!({
            "build": {"dockerfile": "Dockerfile"},
            "dockerComposeFile": ["compose.yml", "/abs/compose.yml"],
            "features": {"./local-feature": {}, "ghcr.io/x/y:1": {}}
        });
        relocate(&mut v);
        assert_eq!(
            v["build"],
            json!({"dockerfile": "../Dockerfile", "context": ".."})
        );
        assert_eq!(
            v["dockerComposeFile"],
            json!(["../compose.yml", "/abs/compose.yml"])
        );
        assert!(v["features"].get("../local-feature").is_some());
        assert!(v["features"].get("ghcr.io/x/y:1").is_some());

        let mut v = json!({"build": {"dockerfile": "Dockerfile", "context": ".."}});
        relocate(&mut v);
        assert_eq!(
            v["build"],
            json!({"dockerfile": "../Dockerfile", "context": "../.."})
        );

        let mut v = json!({"dockerFile": "Dockerfile"});
        relocate(&mut v);
        assert_eq!(v, json!({"dockerFile": "../Dockerfile", "context": ".."}));

        // An image-based config has nothing to rewrite.
        let mut v = json!({"image": "node:24"});
        relocate(&mut v);
        assert_eq!(v, json!({"image": "node:24"}));
    }

    #[test]
    fn init_without_a_repo_config_writes_a_whole_one_with_the_image() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        let overlays = tempfile::tempdir().unwrap();
        // Not interactive and no --image: refuses, writes nothing.
        assert!(init(overlays.path(), repo.path(), None, false).is_err());
        assert_eq!(std::fs::read_dir(overlays.path()).unwrap().count(), 0);
        let (found, _) = init(overlays.path(), repo.path(), Some("debian:12"), false).unwrap();
        assert_eq!(found.base, None);
        assert_eq!(found.config, found.overlay);
        let v = parse_jsonc(&std::fs::read_to_string(&found.overlay).unwrap()).unwrap();
        assert_eq!(v["image"], "debian:12");
    }

    #[test]
    fn the_container_user_comes_from_the_config_then_the_image() {
        assert_eq!(
            container_user(&json!({"remoteUser": "dev", "image": "x-node"})),
            "dev"
        );
        assert_eq!(container_user(&json!({"containerUser": "app"})), "app");
        assert_eq!(
            container_user(&json!({"image": "mcr.microsoft.com/devcontainers/javascript-node:24"})),
            "node"
        );
        assert_eq!(
            container_user(&json!({"image": "mcr.microsoft.com/devcontainers/java:21"})),
            "vscode"
        );
    }

    #[test]
    fn a_taken_folder_name_gets_a_number() {
        let overlays = tempfile::tempdir().unwrap();
        std::fs::create_dir(overlays.path().join("api")).unwrap();
        assert_eq!(
            folder_name(overlays.path(), Path::new("/u/kubicom/api/api")),
            overlays.path().join("api-2")
        );
    }

    #[test]
    fn a_changed_repo_config_is_detected() {
        let (repo, overlays, _) = setup(true);
        let found = find(overlays.path(), repo.path()).unwrap().unwrap();
        let main = repo.path().canonicalize().unwrap();
        prepare(&main, &found, false).unwrap();
        std::fs::write(found.base.as_ref().unwrap(), "{ \"image\": \"node:26\" }").unwrap();
        assert!(matches!(
            check(&main, &found).unwrap(),
            Accepted::Changed { .. }
        ));
        // Without a terminal to ask on, it refuses rather than starting.
        assert!(prepare(&main, &found, false).is_err());
    }
}
