use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::discover::{self, Container};
use crate::error::Error;
use crate::exec::{self, Payload};
use crate::{
    agents, config, context, detect, lockfile, overlay, preflight, shell, supervise, up, vscode,
    workdir,
};

/// Spec wrapper-flow step 4. `select_running` already refuses to choose between
/// several running matches; here we only need its error, not its selection.
pub fn check_unambiguous(containers: &[Container], repo_root: &Path) -> Result<(), Error> {
    discover::select_running(containers, repo_root).map(|_| ())
}

/// VS Code's Features and dotfiles first, then the configured `up_args`. Read
/// on every start, so a change in VS Code applies to the next container. A
/// settings file that can't be used only warns: the container still starts.
fn up_args(cfg: &config::Config, repo_cfg: &config::RepoConfig) -> Vec<String> {
    let configured = cfg.up_args(repo_cfg);
    let Some(setting) = &cfg.vscode_settings else {
        return configured;
    };
    if let Some(flag) = vscode::overlapping_flag(&configured) {
        eprintln!("config: `up_args` sets {flag}, which `vscode_settings` already provides");
    }
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let Some(path) = setting.resolve(home.as_deref()) else {
        eprintln!("config: `vscode_settings` ignored; HOME is not set");
        return configured;
    };
    match vscode::up_args_from_file(&path, cfg.dotfiles_over_ssh) {
        Ok(mut args) => {
            args.extend(configured);
            args
        }
        Err(e) => {
            eprintln!("config: {e}; starting without VS Code's Features and dotfiles");
            configured
        }
    }
}

/// The repo's container, running, with everything a pane needs to enter it.
struct Ready {
    cfg: config::Config,
    repo_cfg: config::RepoConfig,
    /// The container's root: the main checkout, or a worktree with its own
    /// container (`context::container_root`).
    repo_root: PathBuf,
    /// The repo's main checkout, for what stays repo-wide (the project-folder
    /// mount).
    main_root: PathBuf,
    cwd: context::PaneCwd,
    detection: detect::Detection,
    devcontainer_bin: PathBuf,
    up_result: up::UpResult,
}

/// Extra `devcontainer up` flags that come from the repo's layout and the
/// caller, not from config. A project folder (`<project>/<repo>`) is mounted at
/// its host path so the worktrees beside the main checkout are in the
/// container too. A worktree's own container (`repo_root` isn't `main_root`)
/// needs the main checkout too, without a project folder: the worktree's
/// `.git` file points into its `.git`. Mounts only apply when the container
/// is created.
fn layout_args(repo_root: &Path, main_root: &Path, rebuild: bool) -> Vec<String> {
    let mut args = Vec::new();
    let shared_mount = context::project_folder(main_root)
        .or_else(|| (repo_root != main_root).then(|| main_root.to_path_buf()));
    if let Some(project) = shared_mount {
        let p = project.display().to_string();
        // The CLI splits --mount on commas; such a path can't be expressed.
        if p.contains(',') {
            eprintln!("note: {p} contains a comma; its worktrees won't be mounted");
        } else {
            args.push("--mount".to_string());
            args.push(format!("type=bind,source={p},target={p}"));
        }
    }
    if rebuild {
        args.push("--remove-existing-container".to_string());
    }
    args
}

/// Removes the repo's containers made from another config (`docker rm -f`;
/// named volumes stay). A rebuild does it without asking, since replacing the
/// container is what it is for; otherwise asks, or refuses without a terminal.
/// Panes in a removed container reconnect to the new one: they wait for any
/// running container of the same folder.
fn replace_other_config(
    others: &[discover::OtherConfig],
    config_files: &[PathBuf],
    rebuild: bool,
    interactive: bool,
) -> Result<(), Error> {
    use std::io::{BufRead, Write};
    let now = config_files
        .first()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    eprintln!("\r\nThis repo has a dev container made from another config than it starts from now ({now}):");
    for o in others {
        eprintln!(
            "  {} ({}, {}) from {}",
            o.container.name, o.container.id, o.container.state, o.config_file
        );
    }
    if !rebuild {
        if !interactive {
            return Err(Error::Other(
                "a container of this repo was made from another config; replace it with prefix+s → Rebuild container (herdr-devc up --rebuild)".into(),
            ));
        }
        eprint!("[r] replace it (volumes are kept) · [q] cancel: ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        if !line.trim().eq_ignore_ascii_case("r") {
            return Err(Error::Other(
                "cancelled: the repo's old container is still there".into(),
            ));
        }
    }
    for o in others {
        let out = std::process::Command::new("docker")
            .args(["rm", "-f", &o.container.id])
            .output()?;
        if !out.status.success() {
            return Err(Error::Other(format!(
                "docker rm -f {}: {}",
                o.container.id,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        eprintln!("removed {} ({})", o.container.name, o.container.id);
    }
    Ok(())
}

/// Resolves the repo from herdr's context (else the process cwd) and runs
/// `devcontainer up` on its main checkout. Every worktree shares that one
/// container: worktrees live in the repo (`.worktrees/`) or beside it in its
/// project folder, which is mounted too.
fn bring_up_repo(rebuild: bool) -> Result<Ready, Error> {
    let cfg = config::load()?;
    for warning in &cfg.warnings {
        eprintln!("config: {warning}");
    }

    let ctx = context::load_context();
    let process_cwd = std::env::current_dir()?;
    let main_root = context::resolve_repo_root(&ctx, &process_cwd)?;
    let cwd = context::pane_cwd(&ctx, &process_cwd);
    let repo_root = context::container_root(&main_root, &cwd.path);
    let shared = repo_root == main_root;
    if !shared {
        eprintln!(
            "note: this worktree has its own dev container, from its own config ({})",
            repo_root.display()
        );
    }
    // Settings are per repo (keyed on the main checkout); the config they
    // name is read from the container's root, the worktree's when it's its own.
    let repo_cfg = cfg.repo(&main_root);
    let detection = detect::detect(&repo_root, &repo_cfg)?;

    let path_var = std::env::var("PATH").unwrap_or_default();
    let devcontainer_bin = preflight::find_devcontainer(&path_var)?;
    preflight::check_docker("docker")?;

    let config_files = detection.discovery_config_files(&repo_root);
    // A container of this repo made from another config (the repo moved onto an
    // overlay, or off one) must go first: the CLI would make a second container
    // beside it, and two would make the repo ambiguous. Under the lock, so one
    // pane asks and the others find it settled.
    {
        let _lock = lockfile::acquire(&repo_root)?;
        let others = discover::from_other_config(&repo_root, &config_files)?;
        if !others.is_empty() {
            use std::io::IsTerminal;
            replace_other_config(
                &others,
                &config_files,
                rebuild,
                std::io::stdin().is_terminal(),
            )?;
        }
    }

    // Before taking the lock or starting anything: refuse an ambiguous repo.
    check_unambiguous(&discover::list(&repo_root, &config_files)?, &repo_root)?;

    let mut args = up_args(&cfg, &repo_cfg);
    args.extend(layout_args(&repo_root, &main_root, rebuild));
    let up_result = {
        let _lock = lockfile::acquire(&repo_root)?;
        // Inside the lock: only the pane that brings the container up asks about
        // a changed repo config; the others wait here and find it settled.
        if let Some(found) = &detection.overlay {
            use std::io::IsTerminal;
            let conflicts =
                overlay::prepare_for(&repo_root, found, std::io::stdin().is_terminal(), shared)?;
            for c in &conflicts {
                eprintln!(
                    "warning: your overlay overrides the repo's dev container config at {}: {} ({})",
                    c.key,
                    c.detail,
                    found.overlay.display()
                );
            }
        }
        up::bring_up(
            &devcontainer_bin,
            &repo_root,
            detection.config_arg.as_deref(),
            &args,
            Duration::from_secs(cfg.up_timeout_secs),
        )?
    };
    Ok(Ready {
        cfg,
        repo_cfg,
        repo_root,
        main_root,
        cwd,
        detection,
        devcontainer_bin,
        up_result,
    })
}

/// `herdr-devc up [--rebuild]`: start the repo's container and exit, for
/// scripts that want it ready before anything attaches (open-code.sh).
/// `--rebuild` removes the existing container first, so new mounts and
/// Features apply; volumes such as personal-state are kept.
pub fn run_up(rebuild: bool) -> Result<(), Error> {
    // Before the (possibly long) bring-up, so it's read while waiting. Not in
    // panes: every new pane would repeat it.
    if let Some(w) = crate::disk::usage().as_ref().and_then(crate::disk::warning) {
        eprintln!("{w}");
    }
    let dir = std::env::current_dir()?;
    if let Some(main) = context::main_worktree_root(&dir) {
        let drift = warn_worktree_drift(&dir, &main);
        // A rebuild is where a config change is meant to apply, so that's where
        // a worktree may switch to its own container. Without a terminal (a
        // script) the warning is all: it stays shared.
        use std::io::IsTerminal;
        if rebuild && !drift.is_empty() && std::io::stdin().is_terminal() {
            ask_own_container(&dir, &main)?;
        }
    }
    let ready = bring_up_repo(rebuild)?;
    warn_missing_project_mount(
        &ready.main_root,
        &discover::same_path_mounts(&ready.up_result.container_id),
    );
    eprintln!(
        "dev container ready for {} ({})",
        ready.repo_root.display(),
        ready
            .up_result
            .container_id
            .get(..12)
            .unwrap_or(&ready.up_result.container_id)
    );
    Ok(())
}

/// `herdr-devc rebuild` / `herdr-devc start`: the menu's Rebuild container
/// (and Start it now) as a herdr tab. The menu is a popup, and herdr popups
/// are session-modal: a build inside one locked you out of switching spaces
/// for minutes. This runs in the focused pane's folder (from herdr's context),
/// asks first for a rebuild, and stays with the result until Enter.
pub fn run_rebuild_pane(rebuild: bool) -> Result<(), Error> {
    use std::io::{BufRead, Write};
    focus_own_tab_soon();
    let ctx = context::load_context();
    let process_cwd = std::env::current_dir()?;
    let cwd = context::pane_cwd(&ctx, &process_cwd).path;
    // herdr starts plugin panes in the plugin's folder.
    std::env::set_current_dir(&cwd)?;
    let wait_enter = || {
        eprint!("— press enter —");
        let _ = std::io::stderr().flush();
        let _ = std::io::stdin().lock().read_line(&mut String::new());
    };
    if rebuild {
        // Prints the config on stdout and a worktree's drift on stderr.
        let config = run_config_path(&cwd)?;
        eprint!(
            "Rebuild the dev container for {} from {}?\n\
             It is removed and created again. Open panes wait and reconnect with a fresh shell \
             (what runs in them now stops); history and caches (volumes) are kept. [y/N] ",
            cwd.display(),
            config
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "?".into())
        );
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            return Ok(());
        }
    }
    // An error is printed and held by main.
    run_up(rebuild)?;
    wait_enter();
    Ok(())
}

/// Opened from a menu popup, this tab loses focus when the popup closes: herdr
/// hands it back to the pane the popup was over, undoing `--focus`. A job in
/// the popup can't fix that (it ends with the popup), so the tab focuses
/// itself, twice in case the popup is slow to close. Best effort, silent.
fn focus_own_tab_soon() {
    let Ok(tab) = std::env::var("HERDR_TAB_ID") else {
        return;
    };
    std::thread::spawn(move || {
        for delay_ms in [400, 800] {
            std::thread::sleep(Duration::from_millis(delay_ms));
            let _ = std::process::Command::new("herdr")
                .args(["tab", "focus", &tab])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    });
}

/// The config `dir`'s container starts from, with the worktree warning; `None`
/// when it has no dev container.
fn run_config_path(dir: &Path) -> Result<Option<PathBuf>, Error> {
    let Some(main_root) = context::main_worktree_root(dir) else {
        return Ok(None);
    };
    let repo_root = context::container_root(&main_root, dir);
    let cfg = config::load()?;
    let detection = match detect::detect(&repo_root, &cfg.repo(&main_root)) {
        Ok(d) => d,
        Err(Error::NoDevcontainerConfig { .. } | Error::DisabledByConfig { .. }) => {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };
    warn_worktree_drift(dir, &main_root);
    Ok(Some(
        detection
            .config_arg
            .or(detection.config_file)
            .unwrap_or_else(|| repo_root.join(".devcontainer").join("devcontainer.json")),
    ))
}

/// The container is built from the main checkout's config, whichever checkout
/// you're in. Warns when `dir`'s checkout has different dev container files,
/// so an edit tried in a task worktree isn't silently ignored. Returns the
/// differing paths, for `config --explain`.
fn warn_worktree_drift(dir: &Path, repo_root: &Path) -> Vec<PathBuf> {
    let Some(checkout) = context::checkout_root(dir) else {
        return Vec::new();
    };
    // A worktree with its own container is built from its own config.
    if context::container_root(repo_root, dir) != repo_root {
        return Vec::new();
    }
    let drift = detect::worktree_config_drift(&checkout, repo_root);
    if !drift.is_empty() {
        let names: Vec<String> = drift.iter().map(|p| p.display().to_string()).collect();
        eprintln!(
            "warning: the container is built from the main checkout's config ({}); this worktree's differs: {}. \
             To use the change, get it into the main checkout's branch and rebuild, \
             or give this worktree its own container (prefix+s → Use this worktree's own container).",
            repo_root.display(),
            names.join(", ")
        );
    }
    drift
}

/// Rebuilding from a worktree whose config differs: the shared container from
/// main's config (as before), or a container of its own from its config.
fn ask_own_container(dir: &Path, main: &Path) -> Result<(), Error> {
    use std::io::{BufRead, Write};
    eprint!(
        "\r\n[s] rebuild the shared container (main's config) · [o] own container for this worktree (its config) · [q] cancel: "
    );
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    match answer.trim() {
        "s" | "S" => Ok(()),
        "o" | "O" => set_own_container(dir, main, true).map(|_| ()),
        _ => Err(Error::Other("cancelled; nothing was changed".into())),
    }
}

/// Marks (or unmarks) `dir`'s worktree for a container of its own. Returns the
/// worktree's folder.
fn set_own_container(dir: &Path, main: &Path, on: bool) -> Result<PathBuf, Error> {
    let checkout = context::checkout_root(dir).ok_or_else(|| Error::NotAGitRepo {
        cwd: dir.display().to_string(),
    })?;
    let marker = context::own_container_marker(&checkout, main).ok_or_else(|| {
        Error::Other(format!(
            "{} is the main checkout: it always has the shared container",
            checkout.display()
        ))
    })?;
    if on {
        std::fs::write(&marker, "")?;
    } else if marker.is_file() {
        // Our own state file, not the user's data.
        std::fs::remove_file(&marker)?;
    }
    Ok(checkout)
}

/// `herdr-devc own-container [on|off|status] [folder]`: whether a task
/// worktree has a container of its own. `on` takes effect at the next start
/// (the menu starts it right away); `off` prints the worktree's folder so the
/// caller can offer removing its container (`devcontainer.local_folder`).
pub fn run_own_container(args: &[String]) -> Result<(), Error> {
    let mut action = "status";
    let mut folder = None;
    for a in args {
        match a.as_str() {
            "on" | "off" | "status" => action = a,
            other if !other.starts_with("--") => folder = Some(PathBuf::from(other)),
            other => return Err(Error::Other(format!("unknown option {other}"))),
        }
    }
    let dir = match folder {
        Some(f) => f,
        None => std::env::current_dir()?,
    };
    let main = context::main_worktree_root(&dir).ok_or_else(|| Error::NotAGitRepo {
        cwd: dir.display().to_string(),
    })?;
    match action {
        "on" => {
            let checkout = set_own_container(&dir, &main, true)?;
            println!("{}", checkout.display());
        }
        "off" => {
            let checkout = set_own_container(&dir, &main, false)?;
            println!("{}", checkout.display());
        }
        _ => {
            let root = context::container_root(&main, &dir);
            println!("{}", if root == main { "shared" } else { "own" });
        }
    }
    Ok(())
}

fn warn_missing_project_mount(repo_root: &Path, mounts: &[PathBuf]) {
    if let Some(project) = context::missing_project_mount(repo_root, mounts) {
        eprintln!(
            "warning: this container doesn't have the project folder {} mounted, so worktrees beside the repo aren't in it. \
             It was probably created or rebuilt from VS Code. Rebuild it from herdr: prefix+s → Rebuild container (herdr-devc up --rebuild).",
            project.display()
        );
    }
}

/// `herdr-devc init [folder] [--image <image>]`: an overlay in ~/devcontainers
/// for the folder's repo (see `overlay::init`), and what to do next.
pub fn run_init(args: &[String]) -> Result<(), Error> {
    use std::io::IsTerminal;
    let mut folder = None;
    let mut image = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--image" => image = it.next().cloned(),
            other if !other.starts_with("--") => folder = Some(PathBuf::from(other)),
            other => return Err(Error::Other(format!("unknown option {other}"))),
        }
    }
    let folder = match folder {
        Some(f) => f,
        None => std::env::current_dir()?,
    };
    let dir = overlay::overlays_dir()
        .ok_or_else(|| Error::Other("HOME is not set, so there is no ~/devcontainers".into()))?;
    let (found, conflicts) = overlay::init(
        &dir,
        &folder,
        image.as_deref(),
        std::io::stdin().is_terminal(),
    )?;
    println!("overlay: {}", found.overlay.display());
    match &found.base {
        Some(base) => println!(
            "merged onto {} into {} (git-excluded) at every start",
            base.display(),
            found.config.display()
        ),
        None => println!("the repo has no config of its own: the overlay is its whole config"),
    }
    for c in &conflicts {
        println!(
            "warning: overrides the repo's config at {}: {}",
            c.key, c.detail
        );
    }
    println!(
        "next: edit the overlay if needed, then open the repo (prefix+a), or prefix+s → Rebuild container if it's already open. A container made from the repo's own config is replaced at that start (a rebuild does it without asking); volumes are kept."
    );
    Ok(())
}

/// `herdr-devc config [--explain] [folder]`: the dev container config the
/// folder's repo starts from, the one place scripts ask instead of looking for
/// `.devcontainer` themselves (an overlay in ~/devcontainers counts). Prints the
/// path; `--explain` also shows the overlay, the accepted repo config, the
/// conflicts and the merged result. Changes nothing. `Ok(false)`: no dev
/// container for this folder. `--root` prints the folder the container belongs
/// to instead (the main checkout, or a worktree with its own container): VS
/// Code addresses a container by that folder and the config.
pub fn run_config(folder: Option<&Path>, explain: bool, root: bool) -> Result<bool, Error> {
    let dir = match folder {
        Some(f) => f.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let Some(main_root) = context::main_worktree_root(&dir) else {
        return Ok(false);
    };
    let repo_root = context::container_root(&main_root, &dir);
    let cfg = config::load()?;
    let detection = match detect::detect(&repo_root, &cfg.repo(&main_root)) {
        Ok(d) => d,
        Err(Error::NoDevcontainerConfig { .. } | Error::DisabledByConfig { .. }) => {
            return Ok(false)
        }
        Err(e) => return Err(e),
    };
    let config_path = detection
        .config_arg
        .clone()
        .or(detection.config_file.clone())
        .unwrap_or_else(|| repo_root.join(".devcontainer").join("devcontainer.json"));
    if root {
        println!("{}", repo_root.display());
        return Ok(true);
    }
    println!("{}", config_path.display());
    // stderr: scripts read the path from stdout, and the menu shows this.
    let drift = warn_worktree_drift(&dir, &main_root);
    if !explain {
        return Ok(true);
    }
    println!("repo:     {}", main_root.display());
    if repo_root != main_root {
        println!(
            "worktree: has its own container, from its own config ({})",
            repo_root.display()
        );
    } else if drift.is_empty() {
        println!("worktree: same dev container files as the main checkout");
    } else {
        let names: Vec<String> = drift.iter().map(|p| p.display().to_string()).collect();
        println!(
            "worktree: differs from the main checkout, not used: {}",
            names.join(", ")
        );
    }
    let Some(found) = &detection.overlay else {
        println!("overlay:  none (the repo's own config)");
        return Ok(true);
    };
    println!("overlay:  {}", found.overlay.display());
    match &found.base {
        Some(base) => println!("base:     {}", base.display()),
        None => println!("base:     none (the overlay is the whole config)"),
    }
    let state = match overlay::check(&repo_root, found)? {
        overlay::Accepted::NoBase => "no repo config to accept".to_string(),
        overlay::Accepted::Unrecorded { now } => {
            format!("not recorded yet; the next start records {now}")
        }
        overlay::Accepted::Same => "unchanged since accepted".to_string(),
        overlay::Accepted::Changed { accepted, now } => {
            format!("CHANGED since accepted ({accepted} → {now}); the next start asks")
        }
    };
    println!("accepted: {state}");
    let (merged, conflicts) = overlay::merged(found)?;
    if conflicts.is_empty() {
        println!("conflicts: none");
    }
    for c in &conflicts {
        println!("conflict: {} — {}", c.key, c.detail);
    }
    println!(
        "merged:\n{}",
        serde_json::to_string_pretty(&merged).unwrap_or_default()
    );
    Ok(true)
}

/// A pane: the container shell (or agent) as a child, kept across rebuilds.
/// When it ends while its container still runs (you exited) or after Stop
/// container, the pane ends with its exit code. When the container is gone (a
/// rebuild, from herdr or VS Code), it waits for the next one and reconnects.
/// Never returns Ok: the process exits with the shell's code, so callers such
/// as default-shell don't go on to start a host shell.
pub fn run_pane(shell: bool) -> Result<(), Error> {
    let mut ready = bring_up_repo(false)?;
    if let Some(unresolved) = &ready.cwd.unresolved {
        eprintln!(
            "note: {unresolved} could not be resolved; starting from {} instead",
            ready.cwd.path.display()
        );
    }
    supervise::catch_hangup();
    let tag = supervise::pane_tag();
    let mut reconnect = false;
    loop {
        // herdr starts plugin panes in the plugin's folder and reports a pane's
        // folder from its processes, so menus and pickers saw the plugin instead
        // of the project. Same-path mounts make the host folder the right one.
        if let Err(e) = std::env::set_current_dir(&ready.cwd.path) {
            eprintln!(
                "note: could not change to {}: {e}",
                ready.cwd.path.display()
            );
        }
        let argv = pane_argv(&ready, shell, reconnect, &tag)?;
        let id = &ready.up_result.container_id;
        let user = ready.up_result.remote_user.as_deref();
        let watcher = agents::Watcher::start(id, user, &tag);
        let code = supervise::run_child(&argv)?;
        // The pane was closed: end what it started in the container too. No
        // release: herdr may be shutting down and keeping the resume command.
        if supervise::hung_up() {
            if let Some(w) = watcher {
                w.stop(false);
            }
            supervise::kill_tagged(id, user, &tag);
            std::process::exit(code);
        }
        // The pane stays in herdr from here on (it closes with the shell, or
        // waits for a rebuild), so nothing may stay reported as running.
        if let Some(w) = watcher {
            w.stop(true);
        }
        if supervise::container_running(id) || supervise::stopped_on_purpose(&ready.repo_root, id) {
            // The shell ended; the watcher (and anything left) goes with it.
            supervise::kill_tagged(id, user, &tag);
            std::process::exit(code);
        }
        let config_files = ready.detection.discovery_config_files(&ready.repo_root);
        if supervise::wait_for_container(&ready.repo_root, &config_files, id)
            == supervise::Wait::GiveUp
        {
            std::process::exit(code);
        }
        // Running again (or you asked to start it): same bring-up as a new pane,
        // which picks up the new container's id, mounts and user.
        ready = bring_up_repo(false)?;
        reconnect = true;
        eprintln!("reconnected to the dev container");
    }
}

/// The `devcontainer exec` argv for this pane.
fn pane_argv(ready: &Ready, shell: bool, reconnect: bool, tag: &str) -> Result<Vec<String>, Error> {
    let Ready {
        cfg,
        repo_cfg,
        repo_root,
        main_root,
        cwd,
        detection,
        devcontainer_bin,
        up_result,
    } = ready;
    let mounts = discover::same_path_mounts(&up_result.container_id);
    let wd = workdir::map_workdir(
        repo_root,
        &cwd.path,
        &up_result.remote_workspace_folder,
        &mounts,
    );
    // Never fall back to the main checkout: an agent there would edit the
    // wrong branch. default-shell turns this into a host shell with a note.
    if wd.outside_repo {
        return Err(Error::NotInContainer {
            cwd: cwd.path.display().to_string(),
            repo_root: repo_root.display().to_string(),
        });
    }
    // Said in every pane, not only a worktree's (which fails above with its own
    // hint), so a VS Code create or rebuild is noticed the first time.
    warn_missing_project_mount(main_root, &mounts);

    let payload = if shell {
        Payload::Shell
    } else if reconnect {
        let agent = exec::agent_name(&Payload::Command(cfg.command.clone()));
        Payload::Command(supervise::reconnect_command(&cfg.command, agent.as_deref()))
    } else {
        Payload::Command(cfg.command.clone())
    };
    // Configured value wins; otherwise ask the container. A probe that cannot
    // answer says so and says why, because the `sh` fallback silently
    // reinstates the missing rc files this exists to load.
    let remote_user = up_result.remote_user.as_deref();
    // A global preference applies only where the image has that shell; a repo's
    // own setting is taken as given.
    let preferred = cfg.shell.as_deref().and_then(|name| {
        let found = shell::lookup(&up_result.container_id, remote_user, name);
        if found.is_none() {
            eprintln!("note: {name} is not installed in this container; using the login shell");
        }
        found
    });
    let exec_shell = match repo_cfg.shell.clone().or(preferred) {
        Some(configured) => configured,
        None => shell::probe(&up_result.container_id, remote_user)
            .unwrap_or_else(|why| {
                eprintln!(
                    "note: could not read the container user's login shell ({why}); using {}, so rc files like ~/.zshrc will not be loaded",
                    shell::FALLBACK_SHELL
                );
                shell::FALLBACK_SHELL.to_string()
            }),
    };
    let colorterm = std::env::var("COLORTERM").ok();
    let mut env = repo_cfg.env.clone();
    env.push(format!("{}={tag}", supervise::PANE_VAR));
    let argv = exec::exec_argv(&exec::ExecSpec {
        devcontainer_bin,
        container_id: &up_result.container_id,
        workspace_folder: repo_root,
        config: detection.config_arg.as_deref(),
        workdir: &wd.path,
        shell: &exec_shell,
        colorterm: colorterm.as_deref(),
        env: &env,
        wait_for: cfg
            .wait_for
            .as_deref()
            .map(|path| (path, cfg.wait_timeout_secs)),
        vscode_session: cfg.keep_container_running,
        payload: &payload,
    });
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discover::Container;
    use std::path::Path;

    fn c(id: &str, state: &str) -> Container {
        Container {
            id: id.to_string(),
            name: format!("{id}_name"),
            state: state.to_string(),
        }
    }

    // Spec wrapper-flow step 4: bring-up must not run when the repo has more
    // than one running dev container — `devcontainer up` would silently pick
    // one, which is exactly the case we refuse.
    #[test]
    fn ambiguous_repos_are_refused_before_bring_up() {
        let err = check_unambiguous(&[c("a", "running"), c("b", "running")], Path::new("/r"))
            .unwrap_err();
        assert!(matches!(err, Error::MultipleRunningContainers { .. }));
    }

    #[test]
    fn a_project_folder_is_mounted_at_its_own_path() {
        let main = Path::new("/u/dev/rentals/rentals");
        assert_eq!(
            layout_args(main, main, false),
            vec![
                "--mount",
                "type=bind,source=/u/dev/rentals,target=/u/dev/rentals"
            ]
        );
        // A worktree's own container gets the same project folder.
        assert_eq!(
            layout_args(Path::new("/u/dev/rentals/rentals-feat"), main, false),
            layout_args(main, main, false)
        );
    }

    #[test]
    fn a_plain_repo_gets_no_mount_and_rebuild_removes_the_container() {
        let main = Path::new("/u/dev/learn/rentals");
        assert!(layout_args(main, main, false).is_empty());
        assert_eq!(
            layout_args(main, main, true),
            vec!["--remove-existing-container"]
        );
    }

    // Without a project folder, a worktree's own container still needs the
    // main checkout (its .git) at the same path for git to work.
    #[test]
    fn a_worktree_container_outside_a_project_folder_mounts_the_main_checkout() {
        let main = Path::new("/u/dev/learn/rentals");
        assert_eq!(
            layout_args(Path::new("/u/wt/feat"), main, false),
            vec![
                "--mount",
                "type=bind,source=/u/dev/learn/rentals,target=/u/dev/learn/rentals"
            ]
        );
    }

    #[test]
    fn a_comma_in_the_project_path_skips_the_mount() {
        let main = Path::new("/u/a,b/x/x");
        assert!(layout_args(main, main, false).is_empty());
    }

    #[test]
    fn zero_or_one_running_proceeds() {
        assert!(check_unambiguous(&[], Path::new("/r")).is_ok());
        assert!(check_unambiguous(&[c("a", "running"), c("b", "exited")], Path::new("/r")).is_ok());
    }
}
