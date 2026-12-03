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
enum Cmd {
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
        /// worktree id or branch (omit with --all)
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        sel: Option<String>,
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
        Cmd::Layout {
            sel,
            all: _,
            viewer,
        } => {
            let l = hub.layout(cli.project.as_deref(), sel.as_deref(), viewer)?;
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
