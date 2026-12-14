use herdr_devcontainer::error::Error;
use herdr_devcontainer::{default_shell, open, pane};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result: Result<(), Error> = match args.first().map(String::as_str) {
        Some("pane") => pane::run_pane(args.iter().any(|a| a == "--shell")),
        Some("stop") => {
            let result = herdr_devcontainer::stop::run_stop();
            if result.is_ok() {
                hold();
            }
            result
        }
        Some("open") => open::run_open(args.get(1).map(String::as_str)),
        Some("up") => pane::run_up(args.iter().any(|a| a == "--rebuild")),
        // The menu's Rebuild container / Start it now, as a herdr tab.
        Some("rebuild") => pane::run_rebuild_pane(true),
        Some("start") => pane::run_rebuild_pane(false),
        // For the menu header: Docker's disk use in percent; nothing if unknown.
        Some("disk") => {
            if let Some(u) = herdr_devcontainer::disk::usage() {
                println!("{}", u.used_percent);
            }
            std::process::exit(0);
        }
        Some("init") => pane::run_init(&args[1..]),
        // "<repo>\t<config>" per overlay in ~/devcontainers: one call for many repos.
        Some("overlays") => {
            if let Some(dir) = herdr_devcontainer::overlay::overlays_dir() {
                for (repo, found) in herdr_devcontainer::overlay::list(&dir) {
                    println!("{}\t{}", repo.display(), found.config.display());
                }
            }
            std::process::exit(0);
        }
        // For scripts: never holds, exit 1 when the folder has no dev container.
        Some("config") => {
            let explain = args.iter().any(|a| a == "--explain");
            let root = args.iter().any(|a| a == "--root");
            let folder = args[1..].iter().find(|a| !a.starts_with("--"));
            match pane::run_config(folder.map(std::path::Path::new), explain, root) {
                Ok(true) => std::process::exit(0),
                Ok(false) => std::process::exit(1),
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        // For scripts (the menu): never holds.
        Some("own-container") => match pane::run_own_container(&args[1..]) {
            Ok(()) => std::process::exit(0),
            Err(err) => {
                eprintln!("error: {err}");
                std::process::exit(1);
            }
        },
        // Never returns, and never holds: it always ends in some shell.
        Some("default-shell") => default_shell::run(&args[1..]),
        _ => {
            eprintln!(
                "usage: herdr-devc <pane [--shell] | up [--rebuild] | rebuild | start | disk | init [folder] [--image <image>] | config [--explain|--root] [folder] | own-container [on|off|status] [folder] | overlays | stop | open <entrypoint> | default-shell [shell args]>"
            );
            std::process::exit(2);
        }
    };
    if let Err(err) = result {
        eprintln!("error: {err}");
        if let Some(hint) = err.hint() {
            eprintln!("hint: {hint}");
        }
        hold();
        std::process::exit(1);
    }
}

/// Herdr may close the pane the moment its command exits; keep the message
/// on screen until the user acknowledges it.
fn hold() {
    eprintln!("press Enter to close");
    let mut buf = String::new();
    let _ = std::io::stdin().read_line(&mut buf);
}
