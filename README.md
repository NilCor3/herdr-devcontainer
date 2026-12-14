# herdr-devcontainer — Dev Container panes for Herdr

> **Fork of [gambtho/herdr-devcontainer](https://github.com/gambtho/herdr-devcontainer)** (v0.2.1) with:
> macOS support; entering containers with `devcontainer exec` (remoteUser and the merged
> `remoteEnv` as in VS Code, `TERM=xterm-256color`, `COLORTERM`, `SHELL`); agents in
> container panes reported to herdr (state, resume after a restart) through their own
> hooks and a per-pane relay; a project-folder layout whose worktrees
> are mounted into the repo's container, and panes at the host path wherever it is
> mounted; global `shell` and
> `host_shell` settings; `default-shell` for herdr's `default_shell`; `herdr-devc up [--rebuild]`;
> panes that survive a container rebuild and reconnect;
> and Features and dotfiles read from VS Code's settings. The rest of this
> README is upstream's, updated where these changes apply.

<p align="center">
  <a href="https://herdr.dev/plugins"><img alt="Herdr plugin" src="https://img.shields.io/badge/herdr-plugin-76e6a3"></a>
  <a href="https://herdr.dev/docs/plugins/"><img alt="Requires Herdr 0.8.0 or newer" src="https://img.shields.io/badge/herdr-%E2%89%A50.8.0-6db8ff"></a>
  <img alt="Linux, WSL2 and macOS" src="https://img.shields.io/badge/platform-Linux%20%7C%20WSL2%20%7C%20macOS-f2c66d">
  <a href="LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/license-MIT-blue"></a>
</p>

<p align="center">
  <img
    src="docs/assets/herdr-devcontainer-hero.svg"
    alt="herdr-devcontainer takes a repository's devcontainer.json through the official Dev Containers CLI and opens Herdr shell or coding-agent panes inside the resulting container."
    width="100%"
  >
</p>

Run [Herdr](https://herdr.dev) shells and coding-agent panes inside the **Dev
Container the repository already defines**. The plugin uses the official
[Dev Containers CLI](https://github.com/devcontainers/cli), keeps
`devcontainer.json` as the source of truth, and requires no editor.

Point it at a repository that carries a Dev Container configuration and it
resolves the repository, brings the container up, maps your current directory to
the matching path inside the container, and runs `devcontainer exec` in the
foreground — so the pane you get is an ordinary interactive shell or agent
session, just on the other side of the container boundary, and it reconnects
when the container is rebuilt. There is no second container format
and nothing here re-implements `devcontainer.json`.

> **Current boundary:** Linux, including WSL2, and macOS (Docker Desktop) — the
> manifest declares `platforms = ["linux", "macos"]`. Installing from GitHub compiles the Rust plugin
> locally, so a Rust toolchain must be present. The target directory must be a
> Git repository with a Dev Container configuration, unless that repository is
> explicitly forced on in plugin config.

## Requirements

| | |
|---|---|
| [Herdr](https://herdr.dev) | **0.8.0 or newer** (`min_herdr_version` in the manifest) |
| Platform | Linux, WSL2 or macOS |
| Git | any recent version; the plugin shells out to `git worktree list` |
| Docker | with a reachable daemon |
| [Dev Containers CLI](https://github.com/devcontainers/cli) | `npm install -g @devcontainers/cli` |
| Rust and Cargo | **1.74 or newer** (`rust-version` in `Cargo.toml`) |

Rust is required because the plugin manifest's build hook runs:

```sh
cargo build --release
```

The committed `Cargo.lock` is resolved against that minimum rather than against
the newest published dependencies, so a 1.74 toolchain builds this checkout as
it stands. CI verifies the declared minimum on every change, so the number above
cannot drift away from what actually compiles.

## Install

Install the latest reviewed release:

```sh
herdr plugin install NilCor3/herdr-devcontainer --ref v0.3.0
```

Herdr clones the tagged source and runs the manifest's `cargo build --release`
hook before registering the plugin. Pass `--yes` to skip the confirmation
prompt.

To follow current development on `main` instead — which is not a release:

```sh
herdr plugin install NilCor3/herdr-devcontainer
```

Verify what got registered:

```sh
herdr plugin list --plugin devcontainer
herdr plugin action list --plugin devcontainer
```

For local development, build once yourself first — `herdr plugin link` does
**not** run the manifest build hook:

```sh
cargo build --release
herdr plugin link /path/to/herdr-devcontainer
```

## Entrypoints

Three panes, and one action per pane that opens it from anywhere:

| Pane id | Action id | What it does |
|---|---|---|
| `shell` | `devcontainer.open-shell` | The container user's shell, interactive, inside the repository's Dev Container |
| `command` | `devcontainer.open-command` | Runs the configured `command` payload through that same interactive shell; default `claude`. When it ends, the pane drops to that shell instead of closing |
| `stop` | `devcontainer.open-stop` | Popup that identifies the repository's container — and, for a Compose-based Dev Container, every service alongside it — names them, asks for confirmation, and stops them |
| `rebuild` | — | Tab that names the config, warns about a worktree's differing one and a full Docker disk, asks, then rebuilds the container (`herdr-devc rebuild`) |
| `start` | — | Tab that starts the container (`herdr-devc start`), e.g. a worktree's own container just switched on |

Open a pane directly:

```sh
herdr plugin pane open --plugin devcontainer --entrypoint shell
herdr plugin pane open --plugin devcontainer --entrypoint command
```

Or invoke the equivalent action. The CLI takes the bare action id, with
`--plugin` to disambiguate:

```sh
herdr plugin action invoke open-shell --plugin devcontainer
herdr plugin action invoke open-command --plugin devcontainer
herdr plugin action invoke open-stop --plugin devcontainer
```

Opening a shell or command pane is the explicit lifecycle trigger. Container
lifecycle is never attached to repository events, nothing is stopped
automatically, and the plugin never runs `docker rm` — `stop` stops containers,
it does not remove them.

For a Compose-based Dev Container, stop takes down the **whole Compose
project**, not just the service the pane runs in. That is what
`devcontainer.json`'s default `shutdownAction` of `stopCompose` asks for, and
stopping the app while its database and cache keep running is rarely what
"stop the Dev Container" meant. Project membership is read from the container's
own `com.docker.compose.project` label — the same label Compose itself uses —
so nothing here re-derives the project name from `devcontainer.json`. The
confirmation lists every container it will stop, by service, name, and id.

Containers started by `docker compose run` are left alone, matching
`docker compose stop`. The Dev Container's own service is stopped and waited on
before the rest, so it releases its database connections first. If the Dev
Container has exited on its own while its services keep running, stop says so
and offers to stop what is left — an absent Dev Container is not an absent
project.

## Why use it

- **One development environment.** Shells and agents see the same tools,
  dependencies, users, and workspace path the repository's Dev Container already
  defines for everyone else.
- **No duplicated configuration.** The plugin delegates to `devcontainer up`; it
  does not parse or reinterpret `devcontainer.json`.
- **Visible bring-up.** Build and lifecycle-hook output stays in the new pane
  instead of disappearing behind an editor.
- **No editor required.** The official CLI is the only interpreter involved.
- **Serialized startup.** A per-repository `flock` means two panes opened at
  once cannot race through bring-up.
- **Deterministic container selection.** If more than one running container
  claims the repository, the plugin lists them and refuses to guess.
- **Explicit, confirmed shutdown.** Stop is its own action, names every
  container it will stop — the whole Compose project, where there is one — and
  proceeds only on `y` or `yes`.

## Container shells for every new pane

Point herdr's default shell at `scripts/default-shell` (it must be an
executable, not a command line):

```toml
[terminal]
default_shell = "/path/to/herdr-devcontainer/scripts/default-shell"
```

Every new pane (splits, a new workspace's first pane, worktree workspaces) then
opens a shell inside the project's Dev Container when its directory is inside a
project with a Dev Container config, and the host shell (`host_shell`, else
`$SHELL`) everywhere else. A repo with `enabled = "false"` gets the host shell,
and any failure prints a note and falls back to the host shell, so a pane is
never left broken. The check outside projects is a file lookup (tens of
milliseconds).

## Starting the container without a pane

`herdr-devc up`, run in a repository, brings its Dev Container up the same way a
pane does (same lock, same `up_args`, VS Code settings and project-folder mount)
and exits. For scripts that want the container ready before anything opens, such
as opening VS Code on it. `herdr-devc up --rebuild` removes the existing
container first (`--remove-existing-container`), so changed mounts and Features
apply; volumes are kept.

Only herdr-devc adds the project-folder mount, so a container created or rebuilt
by VS Code lacks it. Every pane and `herdr-devc up` then print `warning: this
container doesn't have the project folder … mounted` with the fix: rebuild it
from herdr.

`herdr-devc rebuild` and `herdr-devc start` do the same from a herdr tab (the
`rebuild` and `start` panes): they run in the focused pane's folder, the
rebuild asks first, and both stay with the result until Enter. Use them from a
menu instead of running a build in a popup, which herdr makes session-modal.

Before building, `up` warns when Docker's disk has under 5 GB free or is over
90% used (read with `df /` in any running container: on Docker Desktop they
all share one disk). `herdr-devc disk` prints the percentage, for menus.

When `wait_for` names a file whose first line starts with `failed` (e.g.
`failed: exit 1 at chezmoi apply; log: …`), every pane prints `warning:
personal setup failed: …`. The file is meant to be written on any exit, so
panes never wait for nothing; this is how a failure still gets noticed.

## Panes survive a rebuild

A pane runs the container shell (or agent) as a child and stays in between, in
place of replacing itself with it. When that child ends, the pane decides:

| What happened | The pane |
|---|---|
| You ended the shell (`exit`, Ctrl-D) and the container still runs | closes, with the shell's exit code |
| herdr closed the pane (SIGHUP) | ends what the pane started in the container, then exits. `docker exec` doesn't pass the hangup on, so without this the shell (and a `claude`) kept running until the container stopped. Every process a pane starts carries `HERDR_DEVC_PANE=<tag>`; the pane finds them by it, as the container user (root can't read other users' environments without `CAP_SYS_PTRACE`), sends SIGHUP, and SIGKILL a second later |
| Stop container stopped this container | closes |
| The container is gone or stopped any other way: a rebuild from herdr-devc or VS Code, `docker stop`, Docker restarting | prints `dev container … is gone (rebuilding?)`, waits for the project's next running container, and starts a fresh shell at the same folder (`reconnected to the dev container`) |

While waiting: `r` + Enter starts the container now (for a stop nobody will undo),
Enter alone closes the pane. Nothing in the old container survives (the shell's
state, jobs, servers); the pane and its scrollback do. An agent pane running
`claude` restarts as `claude --continue`, which resumes its latest conversation
in that folder (or a fresh `claude` when there is none).

- **Stop container** records the ids it stops (in the state dir, `stopping/`), so
  only panes in *those* containers close; a later stop by anything else waits.
- **Job control:** the child runs in its own process group and owns the
  terminal, as a job in an interactive shell does. Ctrl-C and Ctrl-Z reach only
  the container shell.
- The waiting pane polls docker every two seconds.

## Personal overlays (`~/devcontainers`)

Your own additions to a repo's dev container (an agent's Feature, a volume, env,
extensions) live outside the repo, in `~/devcontainers/<project>/`
(`HERDR_DEVC_OVERLAYS` overrides the folder):

| File | What it is |
|---|---|
| `config.json` | `{"repo": "<main checkout>"}`: how the overlay is found (`~/` allowed); the folder name is only for you |
| `devcontainer.json` | the overlay: only your additions (JSONC). For a repo without a config of its own, the whole config |

At bring-up the overlay is merged onto the repo's config into
`.herdr-devc/devcontainer.json` beside it (the CLI's `--config` accepts no file
name but `devcontainer.json`), added to the repo's `.git/info/exclude`, and
passed as `devcontainer up --config`. Being one folder down, the repo config's
relative paths are rewritten (`build.dockerfile`, `build.context`, which a
Dockerfile build without one gets as `..`, `dockerFile`/`context`,
`dockerComposeFile`, local Features `./x` → `../x`). Paths in your overlay are
not rewritten: use absolute ones. Merge rules:

- `features`, `containerEnv`, `remoteEnv`, `portsAttributes`, and
  `customizations.<tool>.settings`: merged by key.
- `mounts`, `forwardPorts`, `runArgs`, `capAdd`, `securityOpt`, and
  `customizations.<tool>.extensions`: yours are added.
- Lifecycle commands: both run, in object form (`{"repo": …, "overlay": …}`;
  the spec runs an object's commands in parallel).
- Anything else: yours wins.

Where yours overrides what the repo sets (a single value, an env var or setting
with another value, a Feature with other options, a mount to the same target),
every pane prints `warning: your overlay overrides …` with the key; it doesn't
stop the start.

**The accepted repo config.** The overlay's first line records the version of
the repo's config you accepted: `// repo-config: <git blob id> (accepted
<date>)`. The first start writes it. When the repo's config differs later, the
start stops and asks (in the pane that brings the container up; the others wait
on the lock): `[d] diff · [s] start anyway · [a] accept and start · [q]
cancel`. The diff reads the accepted version from git's objects, so no snapshot
is kept. Without a terminal (a script), it refuses instead.

`herdr-devc config [--explain] [folder]` prints the config the folder's repo
starts from (exit 1: no dev container); `--explain` adds the overlay, the
accepted state, the conflicts and the merged result, and changes nothing.
Scripts use it instead of looking for `.devcontainer` themselves.
The config is always the main checkout's: from a task worktree whose
`.devcontainer` files differ, `config` and `up` print a warning on stderr
listing them, so an edit tried there isn't silently ignored.
A task worktree can have a container of its own instead, built from its own
config: `herdr-devc own-container on|off|status [folder]` (a marker in the
worktree's git dir, gone with the worktree), or `o` at the question
`up --rebuild` asks when the configs differ. Its container is keyed on the
worktree folder (`devcontainer.local_folder`), mounts the main checkout (or
project folder) at its host path so git works, and merges your overlay onto
the worktree's config without recording it. `config --root [folder]` prints
the folder a container belongs to, which is what VS Code addresses it by.
`herdr-devc overlays` lists every overlay as `<repo>\t<config>`, for scripts
that check many repos at once.

**Setting one up:** `herdr-devc init [folder] [--image <image>]` creates
`~/devcontainers/<name>/` for the folder's repo (`<name>` is the main
checkout's folder name, `-2`… when taken) with `config.json` and an overlay
from `_templates/overlay.json`, the repo's config recorded as accepted. A repo
without a config of its own gets `_templates/standalone.json` with `${IMAGE}`
(asked for, or `--image`). Templates may use `${NAME}` and `${USER}`, the
container user from the repo config's `remoteUser`/`containerUser`, else by
image (`node` for Microsoft's Node images, else `vscode`). Without templates,
built-in minimal ones are used. It refuses a repo that already has an overlay,
validates the merge, and adds the exclude entry.

A repo moved onto an overlay (or off one) gets a new container once, since the
config path is part of its identity, and a new personal-state volume. The CLI
finds containers by folder *and* config, so it would make the new one beside
the old one; bring-up therefore looks for the repo's containers made from
another config first and replaces them (`docker rm -f`, named volumes stay):
without asking on a rebuild, after `[r] replace it · [q] cancel` on any other
start, and not at all without a terminal (it refuses and points at the
rebuild). Panes in the old container reconnect to the new one.

## Agents in container panes

herdr finds agents by their process on the host. In a container pane that
process is `devcontainer exec`, so herdr can't see a `claude` inside it. The
pane relays instead, so container agents get the sidebar status, `prefix+o` and
resume-after-restart that host agents have:

1. Every process a pane starts carries `HERDR_DEVC_PANE=<tag>` (the same tag the
   close cleanup uses). The agent's own hooks, in the container, append one line
   per lifecycle event to `/tmp/herdr-devc/<tag>`: `<agent> <event> [session]`.
   herdr's CLI and socket exist only on the host, so the hooks can't report
   themselves.
2. For each connection the pane starts a watcher in the container (one
   `docker exec`, tagged too): it follows that file and, once a second, scans
   `/proc` for the known agent processes carrying the tag.
3. The pane turns each line into a herdr call, as source `herdr-devc`:

   | Event | herdr |
   |---|---|
   | `SessionStart` | `report-agent --state idle -- claude --resume <session>` |
   | `UserPromptSubmit`, `PostToolUse` | `report-agent --state working` |
   | `Stop` | `report-agent --state idle` |
   | `Notification` (permission prompt, question) | `report-agent --state blocked` |
   | `SessionEnd`, or the process gone without it | `release-agent` |

Facts this rests on (herdr 0.9.5, checked by hand; herdr's guide is
<https://herdr.dev/tui/docs/add-herdr-support/>):

- A report is authoritative: herdr does no detection of its own for the pane,
  so every state is reported, and the release is explicit (herdr doesn't see the
  container prompt come back).
- `--seq` must grow with every call from the source, across processes, so it is
  the time in nanoseconds. `release-agent` wants the pane id before its flags.
- After a herdr restart, herdr restores the pane with the default shell (here
  the container shell, through `default-shell`) and types the reported resume
  command into it, so `claude --resume <session>` runs in the container.
- The agent is labelled `claude-devc`, not herdr's own `claude`, which belongs
  to herdr's integration.
- No release on a hangup: herdr may be shutting down and saving the resume
  command. On a rebuild or a normal exit, what is still reported is released.

The agent pane (`command`) runs the configured command in the container shell
and then that shell again, so quitting the agent leaves a prompt. Typing the
agent's command in a shell pane works the same.

### Adding an agent

1. A row in `AGENTS` (`src/agents.rs`): the key its hooks write, the label herdr
   shows (not herdr's own name for it), its process name (`/proc/<pid>/comm`)
   and its resume command.
2. Hooks in the agent's own config, in the container only, appending
   `<key> <event> <session>` to `/tmp/herdr-devc/$HERDR_DEVC_PANE` for start,
   prompt, tool use, done, needs-input and end; map its event names in
   `Tracker::handle`.
3. An agent without hooks (or before its hooks are installed) is still tracked
   from the `/proc` scan alone: reported idle when it appears, released when it
   ends; no working/idle and no resume.

## Keybindings

Bind the fully qualified action id (`<plugin id>.<action id>`):

```toml
[[keys.command]]
key = "prefix+d"
type = "plugin_action"
command = "devcontainer.open-shell"
description = "dev container shell"

[[keys.command]]
key = "prefix+shift+s"
type = "plugin_action"
command = "devcontainer.open-stop"
description = "stop dev container"
```

`prefix+shift+s` for stop is deliberate: Herdr's default `close_workspace`
binding is `prefix+shift+d`, so binding stop to `prefix+D` would put a
destructive plugin action on top of a destructive built-in one.

These are examples, not reserved defaults. Check what your own map already uses
before adopting them — `prefix+?` opens Herdr's help, and `herdr config check`
validates `config.toml` and prints diagnostics.

## Configuration

Optional, at `$XDG_CONFIG_HOME/herdr-devcontainer/config.toml`, falling back to
`~/.config/herdr-devcontainer/config.toml` when `XDG_CONFIG_HOME` is unset or
empty:

```toml
# Any command available inside the container: claude, codex, opencode, ...
command = "claude"

# Preferred shell for every repo, used when the container has it.
shell = "zsh"

# Ceiling for `devcontainer up`, in seconds.
up_timeout_secs = 300

# Extra arguments appended to every `devcontainer up`.
up_args = ["--log-level", "debug"]

# Give started containers VS Code's default Features and dotfiles.
vscode_settings = true
dotfiles_over_ssh = true

# Wait for personal setup (e.g. a dotfiles install) in a fresh container.
wait_for = "~/.local/state/dotfiles-ready"
wait_timeout_secs = 180

# Don't let closing VS Code stop the container under open panes.
keep_container_running = true

[repos."/home/you/workspace/foo"]
enabled = "auto"                                 # "auto" (default) | "true" | "false"
config = ".devcontainer/alt/devcontainer.json"   # repo-relative
shell = "/bin/zsh"                               # default: the container user's login shell
env = ["ANTHROPIC_BASE_URL=http://proxy:8080"]   # passed as `docker exec -e`
up_args = ["--mount", "type=bind,source=/data,target=/data"]   # appended after the global ones
```

| Setting | Meaning |
|---|---|
| `command` | Payload for the `command` pane; default `claude` |
| `host_shell` | Shell `default-shell` uses outside Dev Container projects; default `$SHELL` |
| `shell` (global) | Shell (name or path) for every repo, used when the container has it (looked up on the user's PATH); otherwise the probed login shell. A repo's `shell` wins |
| `up_timeout_secs` | Bring-up timeout in seconds; default `300` |
| `up_args` (global) | Extra arguments appended to `devcontainer up` for every repository |
| `vscode_settings` | `true` (VS Code's user `settings.json` for the OS) or a path (`~/` = home): read each time a pane starts a container, and its `dev.containers.defaultFeatures` and `dotfiles.repository`/`installCommand`/`targetPath` become `--additional-features` and `--dotfiles-*` before `up_args`. So the container gets the same personal setup as one VS Code starts, from the one list in VS Code. Comments and trailing commas are fine. A file that can't be read or parsed warns and the container starts without them. Default: off |
| `dotfiles_over_ssh` | `true`: a GitHub `dotfiles.repository` (`owner/repo` or `https://github.com/…`) is cloned from `git@github.com:owner/repo.git`. VS Code clones with its forwarded credentials, which a container started here doesn't have, so a private repo needs SSH and an agent in the container. Default `false` |
| `wait_for` | A file in the container (`~/` = the container user's home) that personal setup creates when done. If it is missing and the container started less than `wait_timeout_secs` ago, the pane prints "waiting for …" and waits for it before starting the shell; then starts anyway. Unset: no waiting |
| `wait_timeout_secs` | How long after container start `wait_for` is waited for; default `180` |
| `keep_container_running` | `true`: panes carry `VSCODE_REMOTE_CONTAINERS_SESSION=herdr-devcontainer`. VS Code stops a container ~10 s after its last window closes unless a process in it belongs to another VS Code session; with this, open panes count as one, so they (and agents in them) survive closing VS Code. Undocumented VS Code behaviour (Dev Containers 0.486), hence opt-in; default `false` |
| `enabled = "auto"` | Require a Dev Container config at a standard or explicitly configured path |
| `enabled = "true"` | Skip detection entirely and let `devcontainer up` decide what is valid |
| `enabled = "false"` | Refuse to open container panes for that repository |
| `config` | Alternate repo-relative `devcontainer.json` path |
| `shell` | Shell to exec into, overriding the one probed from the container |
| `env` | `KEY=value` assignments passed to `docker exec -e` |
| `up_args` (per repo) | Extra arguments appended to `devcontainer up` after the global `up_args` |

An `env` entry that is not `KEY=value` is dropped with a warning rather than
forwarded: `docker exec -e NAME` with no `=` exports the *host's* variable of
that name into the container, which is never what the setting asked for.

`up_args` is an array of separate arguments, not a shell string: write `["--log-level", "debug"]`, not `["--log-level debug"]`.
Each entry is passed as-is, with no shell expansion.
An `up_args` list that contains a non-string, an empty string, or one of `--workspace-folder`, `--config`, or `--id-label` is ignored as a whole with a warning.
The reserved flags' camelCase aliases (`--workspaceFolder`, `--idLabel`) and `--flag=value` forms are rejected too.
The plugin sets the first two itself, and `--id-label` would replace the labels it uses to find and stop the container.
With `vscode_settings` on, `up_args` that also set `--additional-features` or `--dotfiles-*` get a warning: that is a second list to keep in step.

Why `wait_for`: VS Code installs dotfiles *after* the container starts, and a pane that
opens in that window starts a shell with the image's rc files (say, oh-my-zsh instead
of yours), with nothing to tell you. VS Code's own `.dotfilesMarker` is written when the
install starts, so it can't serve as a "done" signal; have your install script create
the file as its last step (e.g. from an `EXIT` trap). The container's age comes from
`/proc/1`, so an older container without the file never waits.

Under `auto`, detection checks, in order:

```text
.devcontainer/devcontainer.json
.devcontainer.json
```

Repo keys are matched against the **canonicalized** repo root. A `config` value
is repo-relative by contract: absolute paths and `..` traversal are rejected in
every mode, including `enabled = "true"`.

Guarantees worth knowing:

- A missing config file means defaults.
- An unreadable one is an **error**, not a silent fallback — a permission or I/O
  failure can never quietly re-enable a repo you set to `enabled = "false"`.
- Unknown keys are warnings, not errors.

## Repository and worktree behavior

The plugin resolves the **main Git worktree** and uses that canonical path as
repository and container identity. That matches the `devcontainer.local_folder`
label the Dev Containers CLI writes itself, and it means every linked worktree
of a repository shares one Dev Container rather than racing to create
independent ones that would collide on ports and similar resources.

That label only matches when the CLI created the container. Labels are written
once, at creation, and VS Code on Windows writes `local_folder` as the host's
UNC view of the WSL path — `\\wsl.localhost\Ubuntu\home\you\repo` — which no
POSIX repository root can equal. Nothing rewrites it afterward: Docker Compose
reuses containers by its own project name, so a container VS Code created stays
reachable through `devcontainer up` while carrying a label the plugin cannot
match. Discovery therefore also looks containers up by `devcontainer.config_file`,
which the CLI resolves from inside WSL and so holds a POSIX path on those same
containers. Both are exact-match lookups; the plugin never guesses at how a host
renders a path.

That also defines the main limitation:

> A linked worktree is only in the container when it is under one of its mounts.
> When the current directory isn't, the pane refuses (`... is not in the dev
> container of ...`) instead of starting in the main checkout, where an agent
> would edit the wrong branch. Through `default-shell` that becomes a host shell
> with a note.

Two layouts put worktrees in the container:

- **Project folder:** the main checkout in a folder of the same name,
  `<project>/<repo>`, and worktrees beside it (`<project>/<repo>-<branch>`). The
  plugin then adds `--mount type=bind,source=<project>,target=<project>` to
  `devcontainer up`, so every checkout is in the container at its host path. Only
  that folder is mounted; the name check keeps a repo's parent (say `~/source`)
  from ever being mounted by accident. Mounts apply when the container is created:
  run `herdr-devc up --rebuild` once for a container made before.
- **Inside the repository** (for example `<repo>/.worktrees/<branch>`, listed in
  `.git/info/exclude`): under the default workspace mount.

Either way git needs the repository at its host path in the container, because a
worktree's `.git` file holds the absolute host path of the repository's `.git`.
The project mount provides it; for the second layout a Feature that bind-mounts
`${localWorkspaceFolder}` at `${localWorkspaceFolder}` does (for example
[host-path](https://github.com/NilCor3/devcontainer-features/tree/main/src/host-path)).

**Working directory.** When the container has a bind mount at its own host path
(source equal to target, read with `docker inspect`) that holds the current
directory, the pane starts at that same path, so paths inside and outside agree.
Otherwise, for a current directory underneath the main repository root, the relative host
path is appended to the container's `remoteWorkspaceFolder` and used as the
`docker exec` working directory. That directory comes from Herdr's invocation
context (the focused pane, then the workspace), not from the wrapper's own
working directory — Herdr runs a plugin pane from the *plugin root*, so reading
the process cwd would report every launch as an out-of-repo checkout.

## Environment inside the pane

Panes exec the container user's shell **interactively** — the shell from the
container's passwd entry, `sh` (with a printed note) when that cannot be read or
names `nologin`/`false`. Interactive is the part that matters: `~/.zshrc` and
`~/.bashrc` are sourced only by an interactive shell, and that is where Dev
Container setup scripts put `PATH` entries and API endpoints. A login-only shell
reads `~/.zprofile` and stops, which is how an agent in a container silently
bypasses a configured proxy.

Shells are also started as **login** shells, so `/etc/profile` and `~/.zprofile`
apply — except bash, which is the one shell that reads `~/.bashrc` *only* when
interactive and **not** a login shell. Images that ship a `~/.bashrc` and no
profile file at all are common enough (`devcontainers/base` is one) that adding
`-l` for bash would lose exactly the environment this is here to collect, so
bash gets `-i`/`-ic` and every other known shell gets `-li`/`-lic`.

"Known" is literal: sh, ash, dash, busybox, zsh, ksh, mksh, pdksh, yash, and
fish are each verified to accept those combined flags. A shell outside that list
is driven with bare `-c` instead, because not every shell takes them —
`tcsh -lic` fails with "Unknown option", which would produce a pane that never
opens. That fallback is the one case where a command pane is **not** interactive
and no startup file is guaranteed: an unknown shell is run plainly and left to
its own rc conventions. Name it in `shell` and it is used as given, but the flag
rules above still apply to it by basename.

Set `shell` for a repository to override the probe.

One consequence worth knowing: rc files run, so an rc file that changes
directory wins over the mapped working directory. `docker exec -w` still puts
the shell in the right place — a `cd /app` in `~/.zshrc` (some images bake one
in) simply runs afterwards. If subdirectory panes matter more than that `cd`,
make the rc line conditional; there is nothing this plugin can do from outside
without discarding the rc file's environment along with it.

What this does **not** do is apply `remoteEnv` from `devcontainer.json`. That
value is a merge of the config file, every Feature's contributed metadata, and
the image's `devcontainer.metadata` label, and `devcontainer up` does not report
the resolved result — so parsing the config file alone would produce a partial
environment that looks authoritative. A pane's environment therefore comes from
three places only: what the image itself sets, what the shell's startup files
add, and what you list in `env`. Often the shell covers what `remoteEnv` would
have, because the same setup scripts write both — but that is a coincidence of
how a repository is built, not a guarantee. Anything you actually depend on
belongs in `env`.

## How it works

For a shell or command pane, the wrapper:

1. resolves the repository's main Git worktree from Herdr context, falling back
   to Git on the pane and process working directories;
2. detects the repository's Dev Container configuration;
3. verifies the Dev Containers CLI is on `PATH` and the Docker daemon answers;
4. discovers existing containers by the `devcontainer.local_folder` and
   `devcontainer.config_file` labels;
5. refuses to continue when more than one of them is running;
6. acquires a per-repository lock;
7. runs `devcontainer up` and validates its success result;
8. maps the pane's directory into `remoteWorkspaceFolder`;
9. probes the container user's login shell; and
10. runs `devcontainer exec` as a foreground child, and when it ends because
    the container went away, waits and starts again from step 7 ("Panes survive
    a rebuild").

Two rules run through the whole implementation. Host-side subprocesses are
invoked as direct argv arrays with no shell in between, so repository-controlled
paths cannot inject host commands — only the configured payload is interpreted,
by the container's own shell **inside** the container. And uncertainty is never
absence: a Docker check that fails, or a `docker ps` line that will not parse,
is an error, never "there is no container."

The shell probe is the one deliberate exception, because a container that will
not name its user's shell is still a container worth opening. It degrades to
`sh` rather than failing — but it says so, and says why, so the degraded pane is
never mistaken for a working one.

The full design, including the wrapper flow step by step, is in
[`docs/superpowers/specs/2026-08-11-herdr-devcontainer-plugin-design.md`](docs/superpowers/specs/2026-08-11-herdr-devcontainer-plugin-design.md).

## Trust and security

This plugin is not a security boundary, and opening a Dev Container is not
sandboxing.

- Installing a Herdr plugin runs its build and runtime commands as your user.
  Review [`herdr-plugin.toml`](herdr-plugin.toml) and the source before
  installing code you do not trust.
- `devcontainer up` executes repository-controlled build and lifecycle code —
  `Dockerfile` steps, `postCreateCommand`, and the rest. Opening a Dev Container
  for a repository you do not trust runs that repository's code, exactly as it
  does in VS Code Dev Containers. This plugin inherits that trust model and does
  not add to it.
- What a Dev Container does give you is a *consistent* environment, not an
  isolated one.
- The pane payload never comes from repository content. It is either a plain
  login shell or the command in your own plugin config.

## Development and tests

```sh
cargo build --release
cargo test
cargo test --test integration -- --ignored
```

The ignored integration suite performs a real container bring-up and requires
Docker, the Dev Containers CLI, and `script(1)`.

Nothing in this repository parses `herdr-plugin.toml`, so a green Rust test run
says nothing about the manifest being valid. That is only verified by linking or
installing the plugin into a real Herdr and exercising all three entrypoints.

## Status

This fork's version is `v0.3.0` (upstream's last release is
[`v0.2.1`](https://github.com/gambtho/herdr-devcontainer/releases/tag/v0.2.1)),
matching the version in both `Cargo.toml` and the plugin manifest. Pin to it
with `--ref` to install a reviewed revision:

```sh
herdr plugin install NilCor3/herdr-devcontainer --ref v0.3.0
```

An install without `--ref` follows the current default branch instead.

## License

MIT. See [LICENSE](LICENSE).
