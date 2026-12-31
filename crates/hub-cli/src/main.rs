use anyhow::Result;
use clap::{Parser, Subcommand};
use hub_core::config::Config;
use hub_core::hub::Hub;
use hub_core::model::{Health, Origin, Side};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "hw",
    about = "hub-work: worktrees across server + WSL",
    version
)]
struct Cli {
    /// Config file [env: HUB_WORK_CONFIG] (default ~/.config/hub-work/config.toml)
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// State dir [env: HUB_WORK_STATE] (default ~/.local/state/hub-work)
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    /// Project name (optional when only one is configured)
    #[arg(short, long, global = true)]
    project: Option<String>,
    /// Machine-readable output
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum ProjectCmd {
    /// Detect a repo's stack and propose a project block (dry run; --yes saves it)
    Add {
        /// local path on that side, or a git URL (cloned into ~/work-hub/clones/<name>, server only)
        src: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "server", value_parser = |s: &str| s.parse::<Side>())]
        side: Side,
        /// server clone policy: commits/push blocked on the server (Yape-style)
        #[arg(long)]
        readonly: bool,
        #[arg(long, default_value_t = 5)]
        max: usize,
        /// write the block into config.toml (a backup is kept next to it)
        #[arg(long)]
        yes: bool,
    },
    /// List projects (* = active)
    Ls,
    /// Make a project the active one (default of every command, web, plugin)
    Use { name: String },
    /// Remove a project from config.toml (never deletes files; dry run unless --yes)
    Rm {
        name: String,
        #[arg(long)]
        yes: bool,
    },
    /// Check (or with --fix install) the read-only guard of a readonly project's server clone
    Guard {
        name: Option<String>,
        #[arg(long)]
        fix: bool,
    },
}

#[derive(Subcommand)]
enum Cmd {
    /// Projects: add (stack detection), ls, use, rm, guard
    Project {
        #[command(subcommand)]
        cmd: ProjectCmd,
    },
    /// Discover worktrees on every side; unknown ones are recorded as adopted/unmanaged
    Sync,
    /// List worktrees with live status
    Ls,
    /// Create a managed worktree for an existing branch (never fetches)
    New {
        branch: String,
        #[arg(long, value_parser = |s: &str| s.parse::<Side>())]
        side: Side,
        #[arg(long, default_value = "raul", value_parser = |s: &str| s.parse::<Origin>())]
        origin: Origin,
        /// Create the branch NEW from this ref when it exists neither locally nor in origin
        /// (e.g. `origin/main` after a `git fetch` in the server clone). The hub never fetches.
        #[arg(long)]
        from: Option<String>,
    },
    /// Set the active worktree (id or branch)
    Use { sel: String },
    /// Print the active context
    Where,
    /// Print a Zellij KDL layout for a worktree (tab named after the branch:
    /// shell, dev log, tests watch, lazygit + hub status plugin)
    Layout {
        /// worktree id or branch (omit with --all / --base)
        #[arg(required_unless_present_any = ["all", "base"], conflicts_with_all = ["all", "base"])]
        sel: Option<String>,
        /// the plain `hwz` session layout: one terminal tab, hub bar
        #[arg(long, conflicts_with = "all")]
        base: bool,
        /// every managed worktree (all projects unless -p), one tab each
        #[arg(long)]
        all: bool,
        /// side where Zellij runs (default: [zellij].viewer, i.e. wsl)
        #[arg(long, value_parser = |s: &str| s.parse::<Side>())]
        viewer: Option<Side>,
    },
    /// Turn an adopted worktree into a managed one (counts toward the cap)
    Adopt { sel: String },
    /// Remove a worktree (dry run unless --force; the branch is kept)
    Rm {
        sel: String,
        #[arg(long)]
        force: bool,
        /// Also allow losing uncommitted/unpushed work
        #[arg(long)]
        discard: bool,
    },
    /// Run the side's `validate` checks in the worktree and store a report (exit 1 if any fails)
    Validate { sel: String },
    /// Show the last validation report
    Report { sel: String },
    /// Store the worktree's uncommitted diff of tracked files as a change set
    Capture { sel: String },
    /// Show the last change set of a worktree (--diff prints the patch)
    Changeset {
        sel: String,
        #[arg(long)]
        diff: bool,
    },
    /// Branch label: show it, set a manual title/summary (wins over AI), or ask the AI to regenerate
    Label {
        sel: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        summary: Option<String>,
        /// drop the manual label (AI label shows again)
        #[arg(long)]
        clear: bool,
        /// regenerate the AI label on the hub's next pass
        #[arg(long)]
        regen: bool,
    },
    /// "Promover a WSL": recreate the change set as a new uncommitted branch in a WSL worktree
    Promote {
        sel: String,
        /// When WSL main lacks the base commit but the commit exists in WSL, branch from it
        #[arg(long)]
        at_base: bool,
    },
}

fn print_report(r: &hub_core::model::Report) {
    println!(
        "report {} for #{} @ {}: {}",
        r.id,
        r.worktree_id,
        r.head.as_deref().unwrap_or("?"),
        r.status
    );
    for c in &r.checks {
        println!(
            "  {} {:<8} exit {:<3} {:>7.1}s  {}",
            if c.ok { "✔" } else { "✘" },
            c.name,
            c.code,
            c.duration_ms as f64 / 1000.0,
            c.cmd
        );
    }
    for c in r.checks.iter().filter(|c| !c.ok) {
        println!("--- {} (tail) ---\n{}", c.name, c.tail.trim_end());
    }
}

fn print_changeset(c: &hub_core::model::ChangeSet) {
    println!(
        "change set {} of #{} ({}) on {}: {} file(s) +{} -{}{}",
        c.id,
        c.worktree_id,
        c.branch.as_deref().unwrap_or("detached"),
        &c.base[..c.base.len().min(10)],
        c.files.len(),
        c.insertions,
        c.deletions,
        c.promoted_to
            .map(|t| format!(" — promoted to #{t}"))
            .unwrap_or_default()
    );
    for f in &c.files {
        println!("  {f}");
    }
}

fn tilde(p: &str) -> String {
    match regex_home(p) {
        Some(rest) => format!("~{rest}"),
        None => p.to_string(),
    }
}

/// `/home/<user>(/rest)` → `(/rest)`
fn regex_home(p: &str) -> Option<String> {
    let r = p.strip_prefix("/home/")?;
    let i = r.find('/').unwrap_or(r.len());
    Some(r[i..].to_string())
}

fn project_cmd(hub: &Hub, cfg_path: &std::path::Path, cmd: ProjectCmd, j: bool) -> Result<()> {
    use hub_core::config::CloneMode;
    use hub_core::onboard;
    match cmd {
        ProjectCmd::Ls => {
            let act = hub.active_project();
            let rows: Vec<serde_json::Value> = hub
                .cfg
                .projects
                .iter()
                .map(|(n, p)| {
                    serde_json::json!({
                        "name": n,
                        "active": Some(n) == act.as_ref(),
                        "server_clone": p.server_clone.as_str(),
                        "sides": p.sides(),
                        "max_worktrees": p.max_worktrees,
                        "managed": hub.state.managed_count(n).unwrap_or(0),
                    })
                })
                .collect();
            print(j, &rows, || {
                for r in &rows {
                    println!(
                        "{} {:<12} sides={:<12} clone={:<8} worktrees {}/{}",
                        if r["active"].as_bool() == Some(true) {
                            "*"
                        } else {
                            " "
                        },
                        r["name"].as_str().unwrap_or(""),
                        r["sides"]
                            .as_array()
                            .map(|a| a
                                .iter()
                                .filter_map(|x| x.as_str())
                                .collect::<Vec<_>>()
                                .join(","))
                            .unwrap_or_default(),
                        r["server_clone"].as_str().unwrap_or(""),
                        r["managed"],
                        r["max_worktrees"]
                    );
                }
            })?;
        }
        ProjectCmd::Use { name } => {
            let f = hub.set_active_project(&name)?;
            print(j, &f, || {
                println!(
                    "active project: {}{}",
                    f.project.as_deref().unwrap_or("-"),
                    f.active
                        .as_ref()
                        .map(|a| format!(
                            " (worktree #{} {})",
                            a.worktree_id,
                            a.branch.as_deref().unwrap_or("detached")
                        ))
                        .unwrap_or_else(|| " (no active worktree)".into())
                )
            })?;
        }
        ProjectCmd::Guard { name, fix } => {
            let g = hub.readonly_guard(name.as_deref(), fix)?;
            print(j, &g, || println!("readonly guard: {g:?}"))?;
        }
        ProjectCmd::Rm { name, yes } => {
            let text = std::fs::read_to_string(cfg_path)?;
            let new = onboard::remove_project(&text, &name)?;
            let n = hub.state.managed_count(&name)?;
            if n > 0 {
                anyhow::bail!("project '{name}' still has {n} managed worktree(s): remove them first (`hw -p {name} rm <id> --force`)");
            }
            if !yes {
                println!("dry run: would remove [projects.{name}] (and its sides) from {}; no files are deleted; rerun with --yes", cfg_path.display());
                return Ok(());
            }
            let bak = backup(cfg_path)?;
            std::fs::write(cfg_path, new)?;
            println!(
                "removed project '{name}' from {} (backup {}); repo and worktree files untouched",
                cfg_path.display(),
                bak.display()
            );
        }
        ProjectCmd::Add {
            src,
            name,
            side,
            readonly,
            max,
            yes,
        } => {
            let name = name.unwrap_or_else(|| onboard::default_name(&src));
            if name.is_empty() {
                anyhow::bail!("cannot derive a project name from '{src}': pass --name");
            }
            if hub.cfg.projects.contains_key(&name) {
                anyhow::bail!("project '{name}' already exists (hw project ls)");
            }
            let mode = if readonly {
                CloneMode::Readonly
            } else {
                CloneMode::Normal
            };
            let ex = hub.exec(side);
            let run = |s: &str| -> Result<String> {
                let o = ex.sh(s)?;
                if !o.ok() {
                    anyhow::bail!("exit {}: {}{}", o.code, o.stderr.trim(), o.stdout.trim());
                }
                Ok(o.stdout)
            };
            let url = onboard::is_git_url(&src);
            if url && side != Side::Server {
                anyhow::bail!("git URLs are cloned on the server only (the hub never fetches on WSL): clone it in WSL yourself and pass the path");
            }
            let clone_dir = format!("~/work-hub/clones/{name}");
            let (detect_path, cleanup) = if url && !yes {
                let tmp = run(r#"mktemp -d "${TMPDIR:-/tmp}/hw-add.XXXXXX""#)?
                    .trim()
                    .to_string();
                run(&format!(
                    "GIT_TERMINAL_PROMPT=0 timeout 120 git clone -q --depth 1 {} {}",
                    hub_core::exec::q(&src),
                    hub_core::exec::q(&tmp)
                ))?;
                (tmp.clone(), Some(tmp))
            } else if url {
                run(&format!(
                    r#"d={d}; [ -e "$d" ] && {{ echo "$d exists" >&2; exit 3; }}; mkdir -p "$(dirname "$d")" && GIT_TERMINAL_PROMPT=0 timeout 600 git clone -q {u} "$d""#,
                    d = hub_core::exec::qp(&clone_dir),
                    u = hub_core::exec::q(&src)
                ))?;
                (clone_dir.clone(), None)
            } else {
                run(&format!(
                    "git -C {} rev-parse --show-toplevel >/dev/null",
                    hub_core::exec::qp(&src)
                ))
                .map_err(|e| anyhow::anyhow!("{src} is not a git checkout on {side}: {e:#}"))?;
                (src.clone(), None)
            };
            let out = run(&onboard::detect_script(&detect_path));
            if let Some(t) = &cleanup {
                let _ = run(&format!("rm -rf {}", hub_core::exec::q(t)));
            }
            let det = onboard::parse_detect(&out?);
            let repo_path = if url {
                clone_dir.clone()
            } else {
                tilde(&det.dir)
            };
            let worktree_root = match side {
                Side::Server => format!("~/work-hub/wt/{name}"),
                Side::Wsl => format!("~/wt/{name}"),
            };
            // never collide with the hub, homelab-hub, yomeru's dev unit, vite/next defaults
            let reserved = [3000, 5173, 7788, 8790, 8795, 8796];
            let port_base = onboard::free_port_base(&hub.cfg, 100, &reserved);
            // public name of this server = host part of the first allowed_hosts entry
            let public_host = hub
                .cfg
                .allowed_hosts
                .first()
                .and_then(|h| hub_core::hosts::HostPort::parse(h))
                .map(|h| h.host().to_string());
            let p = onboard::propose(
                &onboard::ProposeArgs {
                    name: &name,
                    side,
                    repo_path: &repo_path,
                    worktree_root: &worktree_root,
                    port_base,
                    server_clone: mode,
                    max_worktrees: max,
                    public_host: public_host.as_deref(),
                },
                &det,
            );
            let text = std::fs::read_to_string(cfg_path)?;
            let new = onboard::append_project(&text, &p)?;
            if j {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({"proposal": p, "saved": yes})
                    )?
                );
            } else {
                println!(
                    "stack: {}",
                    if p.stack.is_empty() {
                        "unknown".into()
                    } else {
                        p.stack.join(" + ")
                    }
                );
                print!("{}", p.toml);
            }
            if !yes {
                if !j {
                    println!("
(dry run) review the block above; rerun with --yes to append it to {} (edit it afterwards as needed)", cfg_path.display());
                }
                return Ok(());
            }
            let bak = backup(cfg_path)?;
            std::fs::write(cfg_path, new)?;
            if mode == CloneMode::Readonly && side == Side::Server {
                let h2 = Hub::new(Config::load(cfg_path)?, &hub.state_dir)?;
                let g = h2.readonly_guard(Some(&name), true)?;
                eprintln!("readonly guard on {repo_path}: {g:?}");
            }
            if !j {
                println!("saved project '{name}' to {} (backup {}); hub-server picks it up automatically", cfg_path.display(), bak.display());
            }
        }
    }
    Ok(())
}

fn backup(p: &std::path::Path) -> Result<PathBuf> {
    // ms + never overwrite: two edits in the same second must keep both backups
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis();
    let mut b = p.with_extension(format!("toml.bak-{ts}"));
    let mut n = 1;
    while b.exists() {
        b = p.with_extension(format!("toml.bak-{ts}-{n}"));
        n += 1;
    }
    std::fs::copy(p, &b)?;
    Ok(b)
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

fn print<T: serde::Serialize>(json: bool, v: &T, human: impl FnOnce()) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(v)?);
    } else {
        human();
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg_path = cli
        .config
        .or_else(|| std::env::var_os("HUB_WORK_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| home().join(".config/hub-work/config.toml"));
    let state_dir = cli
        .state_dir
        .or_else(|| std::env::var_os("HUB_WORK_STATE").map(PathBuf::from))
        .unwrap_or_else(|| home().join(".local/state/hub-work"));
    let hub = Hub::new(Config::load(&cfg_path)?, &state_dir)?;
    let cfg_path = cfg_path.as_path();
    let p = cli.project.as_deref();
    let j = cli.json;

    match cli.cmd {
        Cmd::Sync => {
            let r = hub.sync(p)?;
            print(j, &r, || {
                println!("adopted: {}  updated: {}", r.adopted.len(), r.updated.len());
                for a in &r.adopted {
                    println!("  + {a}");
                }
                for s in &r.offline {
                    println!("  ! {s} offline (skipped)");
                }
            })?;
        }
        Cmd::Ls => {
            let l = hub.ls(p)?;
            print(j, &l, || {
                println!("{} — managed {}/{}", l.project, l.managed, l.max_worktrees);
                println!(
                    "{:<2} {:>3}  {:<6} {:<7} {:<6} {:<8} {:>4}  {:<40} path",
                    "", "id", "side", "kind", "port", "health", "↑", "branch"
                );
                for v in &l.worktrees {
                    let h = match v.health {
                        Health::Clean => "clean",
                        Health::Dirty => "dirty",
                        Health::Missing => "missing",
                        Health::Offline => "offline",
                    };
                    println!(
                        "{:<2} {:>3}  {:<6} {:<7} {:<6} {:<8} {:>4}  {:<40} {}",
                        if v.active { "*" } else { "" },
                        v.wt.id,
                        v.wt.side.as_str(),
                        if v.wt.managed {
                            v.wt.origin.as_str()
                        } else {
                            "adopted"
                        },
                        v.wt.port.map(|p| p.to_string()).unwrap_or("-".into()),
                        h,
                        v.unpushed.map(|n| n.to_string()).unwrap_or("?".into()),
                        v.wt.branch.as_deref().unwrap_or("(detached)"),
                        v.wt.path
                    );
                    if let Some(t) = v.label.as_ref().and_then(|l| l.title.as_deref()) {
                        println!("{:<14}↳ {t}", "");
                    }
                }
                for s in &l.offline {
                    println!("! {s} offline");
                }
            })?;
        }
        Cmd::New {
            branch,
            side,
            origin,
            from,
        } => {
            let c = hub.create_from(p, &branch, side, origin, from.as_deref())?;
            print(j, &c, || {
                println!(
                    "created #{} {}:{} port {}",
                    c.worktree.id,
                    c.worktree.side,
                    c.worktree.path,
                    c.worktree.port.unwrap_or(0)
                );
                for w in &c.warnings {
                    println!("  warning: {w}");
                }
            })?;
        }
        Cmd::Use { sel } => {
            let c = hub.use_(p, &sel)?;
            print(j, &c, || {
                println!(
                    "active: #{} {}:{} ({})",
                    c.worktree_id,
                    c.side,
                    c.path,
                    c.branch.as_deref().unwrap_or("detached")
                )
            })?;
        }
        Cmd::Project { cmd } => project_cmd(&hub, cfg_path, cmd, j)?,
        Cmd::Layout {
            sel,
            all: _,
            base,
            viewer,
        } => {
            let l = if base {
                hub.layout_base()?
            } else {
                hub.layout(cli.project.as_deref(), sel.as_deref(), viewer)?
            };
            print(j, &serde_json::json!({ "layout": l }), || print!("{l}"))?;
        }
        Cmd::Where => {
            let c = hub.where_()?;
            print(j, &c, || match &c {
                Some(c) => println!(
                    "#{} {} {}:{} branch={} port={}",
                    c.worktree_id,
                    c.project,
                    c.side,
                    c.path,
                    c.branch.as_deref().unwrap_or("detached"),
                    c.port.map(|p| p.to_string()).unwrap_or("-".into())
                ),
                None => println!("no active worktree"),
            })?;
        }
        Cmd::Adopt { sel } => {
            let w = hub.adopt(p, &sel)?;
            print(j, &w, || {
                println!("adopted #{} → managed, port {}", w.id, w.port.unwrap_or(0))
            })?;
        }
        Cmd::Rm {
            sel,
            force,
            discard,
        } => {
            let m = hub.rm(p, &sel, force, discard)?;
            print(j, &serde_json::json!({ "message": m }), || println!("{m}"))?;
        }
        Cmd::Validate { sel } => {
            let r = hub.validate(p, &sel)?;
            if r.status == "queued" {
                print(j, &r, || {
                    println!(
                        "queued (report {}): heavy-job limit reached; hub-server starts it when a slot frees — check `hw report`",
                        r.id
                    )
                })?;
                return Ok(());
            }
            print(j, &r, || print_report(&r))?;
            if r.status != "ok" {
                std::process::exit(1);
            }
        }
        Cmd::Capture { sel } => {
            let c = hub.capture(p, &sel)?;
            print(j, &c, || print_changeset(&c))?;
        }
        Cmd::Changeset { sel, diff } => {
            let c = hub.changeset(p, &sel)?;
            if diff {
                let c = c.ok_or_else(|| anyhow::anyhow!("no change set"))?;
                print!("{}", hub.changeset_diff(c.id)?);
                return Ok(());
            }
            print(j, &c, || match &c {
                Some(c) => print_changeset(c),
                None => println!("no change set yet"),
            })?;
        }
        Cmd::Label {
            sel,
            title,
            summary,
            clear,
            regen,
        } => {
            if regen {
                hub.regen_label(p, &sel)?;
            }
            if clear || title.is_some() || summary.is_some() {
                let w = hub.resolve(p, &sel)?;
                let k = hub_core::ai::key(w.branch.as_deref(), &w.path);
                let cur = hub.state.label(&w.project, &k)?.unwrap_or_default();
                let (t, s) = if clear {
                    (None, None)
                } else {
                    (title.or(cur.title), summary.or(cur.summary))
                };
                hub.set_label(p, &sel, t.as_deref(), s.as_deref())?;
            }
            let w = hub.resolve(p, &sel)?;
            let l = hub
                .state
                .label(&w.project, &hub_core::ai::key(w.branch.as_deref(), &w.path))?
                .and_then(|l| l.view(None));
            print(j, &l, || match &l {
                Some(l) => {
                    println!(
                        "{} [{}]",
                        l.title.as_deref().unwrap_or("(sin título)"),
                        l.source.as_deref().unwrap_or("-")
                    );
                    if let Some(s) = &l.summary {
                        println!("{s}");
                    }
                    if let Some(e) = &l.error {
                        println!("! ai: {e}");
                    }
                    if regen {
                        println!("(regeneración pedida: el hub la hace en su próxima pasada)");
                    }
                }
                None => println!("sin etiqueta todavía"),
            })?;
        }
        Cmd::Promote { sel, at_base } => {
            let r = hub.promote(p, &sel, at_base)?;
            print(j, &r, || {
                println!(
                    "promoted change set {} → #{} wsl:{} (branch {} from {}, UNCOMMITTED: review, commit -S and push from WSL)",
                    r.changeset.id,
                    r.worktree.id,
                    r.worktree.path,
                    r.worktree.branch.as_deref().unwrap_or("?"),
                    r.started_from
                );
                for w in &r.warnings {
                    println!("  warning: {w}");
                }
            })?;
        }
        Cmd::Report { sel } => {
            let r = hub.report(p, &sel)?;
            print(j, &r, || match &r {
                Some(r) => print_report(r),
                None => println!("no report yet"),
            })?;
        }
    }
    Ok(())
}
