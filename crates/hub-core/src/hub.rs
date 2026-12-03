use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::config::{Config, NodeModules, ProjectCfg};
use crate::exec::{qp, Exec, ExecError, LocalExec, SshExec};
use crate::git;
use crate::model::{ActiveContext, Health, Origin, Side, Worktree, WorktreeView};
use crate::state::{NewWt, State};

pub struct Hub {
    pub cfg: Config,
    pub state: State,
    pub state_dir: PathBuf,
}

#[derive(Debug, Serialize, Default)]
pub struct SyncReport {
    pub adopted: Vec<String>,
    pub updated: Vec<String>,
    pub offline: Vec<Side>,
}

#[derive(Debug, Serialize)]
pub struct Listing {
    pub project: String,
    pub max_worktrees: usize,
    pub managed: usize,
    pub offline: Vec<Side>,
    pub worktrees: Vec<WorktreeView>,
}

#[derive(Debug, Serialize)]
pub struct Created {
    pub worktree: Worktree,
    pub warnings: Vec<String>,
}

pub fn sanitize(branch: &str) -> String {
    branch
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

impl Hub {
    pub fn new(cfg: Config, state_dir: &Path) -> Result<Self> {
        let state = State::open(&state_dir.join("hub.db"))?;
        Ok(Self {
            cfg,
            state,
            state_dir: state_dir.to_path_buf(),
        })
    }

    pub fn exec(&self, side: Side) -> Box<dyn Exec> {
        match side {
            Side::Server => Box::new(LocalExec {
                prelude: self.cfg.server_prelude.clone(),
            }),
            Side::Wsl => Box::new(SshExec {
                host: self.cfg.wsl_host.clone(),
                prelude: self.cfg.wsl_prelude.clone(),
            }),
        }
    }

    fn project(&self, name: Option<&str>) -> Result<(String, &ProjectCfg)> {
        let (n, p) = self.cfg.project(name)?;
        Ok((n.to_string(), p))
    }

    pub fn sync(&self, project: Option<&str>) -> Result<SyncReport> {
        let (name, p) = self.project(project)?;
        let mut rep = SyncReport::default();
        for side in Side::ALL {
            let Some(sc) = p.side(side) else { continue };
            let ex = self.exec(side);
            let top = match git::toplevel(&*ex, &sc.repo_path) {
                Ok(t) => t,
                Err(e) if is_offline(&e) => {
                    rep.offline.push(side);
                    continue;
                }
                Err(e) => return Err(e),
            };
            for w in git::list(&*ex, &sc.repo_path)? {
                if w.path == top {
                    continue;
                }
                match self.state.find_by_path(&name, side, &w.path)? {
                    Some(rec) if rec.branch != w.branch => {
                        self.state.update_branch(rec.id, w.branch.as_deref())?;
                        rep.updated.push(format!("{side}:{}", w.path));
                    }
                    Some(_) => {}
                    None => {
                        self.state.insert(NewWt {
                            project: &name,
                            side,
                            branch: w.branch.as_deref(),
                            path: &w.path,
                            origin: Origin::Adopted,
                            port: None,
                            managed: false,
                        })?;
                        rep.adopted.push(format!("{side}:{}", w.path));
                    }
                }
            }
        }
        Ok(rep)
    }

    pub fn ls(&self, project: Option<&str>) -> Result<Listing> {
        let (name, p) = self.project(project)?;
        let wts = self.state.list(&name)?;
        let active = self.state.active()?;
        let mut offline = vec![];
        let mut views = Vec::with_capacity(wts.len());
        for side in Side::ALL {
            let mine: Vec<&Worktree> = wts.iter().filter(|w| w.side == side).collect();
            if mine.is_empty() {
                continue;
            }
            let paths: Vec<String> = mine.iter().map(|w| w.path.clone()).collect();
            let sc = p.side(side);
            let sts = match git::status_and_ports(&*self.exec(side), &paths) {
                Ok(s) => Some(s),
                Err(e) if is_offline(&e) => {
                    offline.push(side);
                    None
                }
                Err(e) => return Err(e),
            };
            for (i, w) in mine.into_iter().enumerate() {
                let st = sts.as_ref().and_then(|s| s.0.get(i));
                let listening = |port: Option<u16>| {
                    port.zip(sts.as_ref())
                        .is_some_and(|(p, s)| s.1.contains(&p))
                };
                let tpl = |t: Option<&String>| t.map(|t| ProjectCfg::fill(t, &w.path, w.port));
                let health = match st {
                    None => Health::Offline,
                    Some(s) if s.missing => Health::Missing,
                    Some(s) if s.dirty => Health::Dirty,
                    Some(_) => Health::Clean,
                };
                views.push(WorktreeView {
                    wt: w.clone(),
                    health,
                    head: st.and_then(|s| s.head.clone()),
                    unpushed: st.filter(|s| !s.missing).map(|s| s.unpushed),
                    active: active == Some(w.id),
                    dev_running: w.managed && listening(w.port),
                    app_url: w.port.and(sc.and_then(|s| tpl(s.app_url.as_ref()))),
                    editor_url: sc.and_then(|s| tpl(s.editor_url.as_ref())),
                    can_dev: w.managed && sc.is_some_and(|s| s.dev_cmd.is_some()),
                    can_update: sc.is_some_and(|s| s.update),
                });
            }
        }
        views.sort_by_key(|v| (!v.wt.managed, v.wt.side, v.wt.id));
        Ok(Listing {
            project: name.clone(),
            max_worktrees: p.max_worktrees,
            managed: self.state.managed_count(&name)?,
            offline,
            worktrees: views,
        })
    }

    pub fn create(
        &self,
        project: Option<&str>,
        branch: &str,
        side: Side,
        origin: Origin,
    ) -> Result<Created> {
        let (name, p) = self.project(project)?;
        let sc = p
            .side(side)
            .with_context(|| format!("project '{name}' has no {side} side"))?;
        let n = self.state.managed_count(&name)?;
        if n >= p.max_worktrees {
            bail!(
                "project '{name}' is at its cap ({n}/{}): remove or free one first",
                p.max_worktrees
            );
        }
        let ex = self.exec(side);
        let root = git_out(
            &*ex,
            &format!("mkdir -p {r} && cd {r} && pwd", r = qp(&sc.worktree_root)),
        )?;
        let path = format!("{}/{}", root.trim(), sanitize(branch));
        git::add(&*ex, &sc.repo_path, &path, branch)?;
        let port = self.state.free_port(&name, side, sc.port_base)?;
        let id = self.state.insert(NewWt {
            project: &name,
            side,
            branch: Some(branch),
            path: &path,
            origin,
            port: Some(port),
            managed: true,
        })?;
        let mut warnings = vec![];
        if sc.node_modules == NodeModules::Hardlink {
            // Hardlinks are only valid when the branch locks the same deps as the
            // main checkout; otherwise install from the branch's own lockfile.
            let s = format!(
                "if [ ! -e {p}/package-lock.json ] || cmp -s {r}/package-lock.json {p}/package-lock.json; then \
                   if [ -d {r}/node_modules ]; then cp -al {r}/node_modules {p}/node_modules; else echo 'no node_modules in repo' >&2; exit 3; fi; \
                 else cd {p} && npm ci --no-audit --no-fund >/dev/null; fi",
                r = qp(&sc.repo_path),
                p = qp(&path)
            );
            if let Err(e) = git_out(&*ex, &s) {
                warnings.push(format!("node_modules: {e:#}"));
            }
        }
        for cmd in &sc.setup {
            if let Err(e) = git_out(&*ex, &format!("cd {} && {cmd}", qp(&path))) {
                warnings.push(format!("setup `{cmd}`: {e:#}"));
            }
        }
        Ok(Created {
            worktree: self.state.get(id)?.unwrap(),
            warnings,
        })
    }

    /// Resolve a selector: numeric id, or branch name (must be unique).
    pub fn resolve(&self, project: Option<&str>, sel: &str) -> Result<Worktree> {
        let (name, _) = self.project(project)?;
        if let Ok(id) = sel.parse::<i64>() {
            if let Some(w) = self.state.get(id)?.filter(|w| w.project == name) {
                return Ok(w);
            }
        }
        let hits: Vec<Worktree> = self
            .state
            .list(&name)?
            .into_iter()
            .filter(|w| w.branch.as_deref() == Some(sel))
            .collect();
        match hits.len() {
            1 => Ok(hits.into_iter().next().unwrap()),
            0 => bail!("no worktree matches '{sel}' (try `hw sync` / `hw ls`)"),
            _ => bail!(
                "'{sel}' exists on several sides, use the id: {:?}",
                hits.iter().map(|w| w.id).collect::<Vec<_>>()
            ),
        }
    }

    pub fn use_(&self, project: Option<&str>, sel: &str) -> Result<ActiveContext> {
        let w = self.resolve(project, sel)?;
        self.state.set_active(w.id)?;
        let ctx = ActiveContext {
            project: w.project.clone(),
            worktree_id: w.id,
            side: w.side,
            branch: w.branch.clone(),
            path: w.path.clone(),
            port: w.port,
            host: self.exec(w.side).host().to_string(),
        };
        let f = self.state_dir.join("active.json");
        std::fs::write(&f, serde_json::to_string_pretty(&ctx)?)?;
        Ok(ctx)
    }

    pub fn where_(&self) -> Result<Option<ActiveContext>> {
        let f = self.state_dir.join("active.json");
        if self.state.active()?.is_none() || !f.exists() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&std::fs::read_to_string(f)?)?))
    }

    pub fn adopt(&self, project: Option<&str>, sel: &str) -> Result<Worktree> {
        let (name, p) = self.project(project)?;
        let w = self.resolve(Some(&name), sel)?;
        if w.managed {
            bail!("worktree {} is already managed", w.id);
        }
        let n = self.state.managed_count(&name)?;
        if n >= p.max_worktrees {
            bail!("project '{name}' is at its cap ({n}/{})", p.max_worktrees);
        }
        let sc = p.side(w.side).context("side not configured")?;
        let port = self.state.free_port(&name, w.side, sc.port_base)?;
        self.state.set_managed(w.id, port)?;
        Ok(self.state.get(w.id)?.unwrap())
    }

    /// Remove a worktree. Without `force` it only reports what would happen.
    /// Dirty or unpushed work is refused unless `discard`.
    pub fn rm(
        &self,
        project: Option<&str>,
        sel: &str,
        force: bool,
        discard: bool,
    ) -> Result<String> {
        let (name, p) = self.project(project)?;
        let w = self.resolve(Some(&name), sel)?;
        let sc = p.side(w.side).context("side not configured")?;
        let ex = self.exec(w.side);
        let st = git::status_many(&*ex, std::slice::from_ref(&w.path))?.remove(0);
        let label = format!(
            "#{} {}:{} ({})",
            w.id,
            w.side,
            w.path,
            w.branch.as_deref().unwrap_or("detached")
        );
        if !st.missing && (st.dirty || st.unpushed > 0) && !discard {
            bail!(
                "refusing to remove {label}: dirty={} unpushed_commits={} — rerun with --force --discard to lose them",
                st.dirty, st.unpushed
            );
        }
        if !force {
            return Ok(format!("dry run: would remove {label} (dirty={}, unpushed={}, missing={}); rerun with --force", st.dirty, st.unpushed, st.missing));
        }
        if !st.missing {
            git::remove(&*ex, &sc.repo_path, &w.path)?;
        } else {
            let _ = git_out(
                &*ex,
                &format!("git -C {} worktree prune", qp(&sc.repo_path)),
            );
        }
        let was_active = self.state.active()? == Some(w.id);
        self.state.delete(w.id)?;
        if was_active {
            let _ = std::fs::remove_file(self.state_dir.join("active.json"));
        }
        Ok(format!("removed {label} (branch kept)"))
    }
}

impl Hub {
    fn side_wt(
        &self,
        project: Option<&str>,
        sel: &str,
    ) -> Result<(Worktree, crate::config::SideCfg)> {
        let (name, p) = self.project(project)?;
        let w = self.resolve(Some(&name), sel)?;
        let sc = p.side(w.side).context("side not configured")?.clone();
        Ok((w, sc))
    }

    /// Start the dev server detached (own process group); logs go to the side's state dir.
    pub fn dev_start(&self, project: Option<&str>, sel: &str) -> Result<String> {
        let (w, sc) = self.side_wt(project, sel)?;
        if !w.managed {
            bail!("adopt #{} first: dev servers need an assigned port", w.id);
        }
        let cmd = sc
            .dev_cmd
            .as_ref()
            .context("no dev_cmd configured for this side")?;
        let cmd = ProjectCfg::fill(cmd, &w.path, w.port);
        let port = w.port.unwrap_or(0);
        let ex = self.exec(w.side);
        let busy = git_out(&*ex, &format!("ss -ltnH 'sport = :{port}' | wc -l"))?;
        if busy.trim() != "0" {
            bail!("port {port} is already listening on {}", w.side);
        }
        git_out(
            &*ex,
            &format!(
                "d=\"$HOME/.local/state/hub-work/dev\"; mkdir -p \"$d\"; cd {p}; \
                 setsid nohup bash -c {c} >\"$d/{id}.log\" 2>&1 </dev/null & echo $! >\"$d/{id}.pid\"",
                p = qp(&w.path),
                c = crate::exec::q(&cmd),
                id = w.id
            ),
        )?;
        Ok(format!(
            "dev server for #{} starting on port {port} ({})",
            w.id, w.side
        ))
    }

    pub fn dev_stop(&self, project: Option<&str>, sel: &str) -> Result<String> {
        let (w, _) = self.side_wt(project, sel)?;
        let out = git_out(
            &*self.exec(w.side),
            &format!(
                "f=\"$HOME/.local/state/hub-work/dev/{id}.pid\"; \
                 if [ -f \"$f\" ] && kill -0 \"$(cat \"$f\")\" 2>/dev/null; then kill -TERM -- -\"$(cat \"$f\")\"; rm -f \"$f\"; echo stopped; \
                 else rm -f \"$f\"; echo not-running; fi",
                id = w.id
            ),
        )?;
        Ok(format!("#{}: {}", w.id, out.trim()))
    }

    pub fn dev_log(&self, project: Option<&str>, sel: &str, lines: usize) -> Result<String> {
        let (w, _) = self.side_wt(project, sel)?;
        git_out(
            &*self.exec(w.side),
            &format!(
                "tail -n {lines} \"$HOME/.local/state/hub-work/dev/{}.log\" 2>/dev/null || true",
                w.id
            ),
        )
    }

    /// Fetch + fast-forward. Only where the side allows it (server clone).
    pub fn update(&self, project: Option<&str>, sel: &str) -> Result<String> {
        let (w, sc) = self.side_wt(project, sel)?;
        if !sc.update {
            bail!(
                "update is disabled on {} (fetch/merge there is done by Raul)",
                w.side
            );
        }
        let branch = w
            .branch
            .as_deref()
            .context("detached worktree: nothing to update")?;
        let ex = self.exec(w.side);
        let st = git::status_many(&*ex, std::slice::from_ref(&w.path))?.remove(0);
        if st.dirty {
            bail!("#{} has local changes; not updating", w.id);
        }
        let out = git_out(
            &*ex,
            &format!(
                "git -C {r} fetch -q origin {b} && git -C {p} merge -q --ff-only {u} && git -C {p} rev-parse --short HEAD",
                r = qp(&sc.repo_path),
                p = qp(&w.path),
                b = crate::exec::q(branch),
                u = crate::exec::q(&format!("origin/{branch}"))
            ),
        )?;
        Ok(format!("#{} at {}", w.id, out.trim()))
    }
}

fn git_out(ex: &dyn Exec, script: &str) -> Result<String> {
    let o = ex.sh(script)?;
    if !o.ok() {
        bail!("exit {}: {}{}", o.code, o.stderr.trim(), o.stdout.trim());
    }
    Ok(o.stdout)
}

fn is_offline(e: &anyhow::Error) -> bool {
    e.downcast_ref::<ExecError>()
        .is_some_and(|e| matches!(e, ExecError::Offline(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::q;

    struct Fx {
        _t: tempfile::TempDir,
        hub: Hub,
        repo: PathBuf,
    }

    fn sh(dir: &Path, s: &str) {
        let o = LocalExec::default()
            .sh(&format!("cd {} && {}", q(dir.to_str().unwrap()), s))
            .unwrap();
        assert!(o.ok(), "{s}: {}", o.stderr);
    }

    fn fx(max: usize) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        sh(&repo, "git init -q -b main && git -c user.email=a@b -c user.name=t commit -q --allow-empty -m init && git branch a && git branch b && git branch c && git init -q --bare ../origin.git && git remote add origin ../origin.git && git push -q origin --all && mkdir -p node_modules/x && echo 1 > node_modules/x/f && echo node_modules > .git/info/exclude");
        let cfg = Config::parse(&format!(
            "[projects.p]\nmax_worktrees = {max}\n[projects.p.server]\nrepo_path = {r:?}\nworktree_root = {w:?}\nport_base = 3100\nnode_modules = \"hardlink\"\n",
            r = repo.to_str().unwrap(),
            w = t.path().join("wt").to_str().unwrap()
        ))
        .unwrap();
        let hub = Hub::new(cfg, &t.path().join("state")).unwrap();
        Fx { _t: t, hub, repo }
    }

    #[test]
    fn create_cap_use_rm() {
        let f = fx(2);
        let a = f
            .hub
            .create(None, "a", Side::Server, Origin::Agent)
            .unwrap();
        assert!(a.warnings.is_empty(), "{:?}", a.warnings);
        assert_eq!(a.worktree.port, Some(3100));
        assert!(Path::new(&a.worktree.path)
            .join("node_modules/x/f")
            .exists());
        let b = f.hub.create(None, "b", Side::Server, Origin::Raul).unwrap();
        assert_eq!(b.worktree.port, Some(3101));
        let e = f
            .hub
            .create(None, "c", Side::Server, Origin::Raul)
            .unwrap_err();
        assert!(format!("{e:#}").contains("cap"));

        let ctx = f.hub.use_(None, "a").unwrap();
        assert_eq!(ctx.port, Some(3100));
        assert_eq!(
            f.hub.where_().unwrap().unwrap().branch.as_deref(),
            Some("a")
        );

        // dry run without --force
        let msg = f.hub.rm(None, "a", false, false).unwrap();
        assert!(msg.starts_with("dry run"));
        assert!(Path::new(&a.worktree.path).exists());

        // dirty → refused even with --force
        sh(Path::new(&a.worktree.path), "echo x > dirty.txt");
        assert!(f.hub.rm(None, "a", true, false).is_err());
        f.hub.rm(None, "a", true, true).unwrap();
        assert!(!Path::new(&a.worktree.path).exists());
        assert!(f.hub.where_().unwrap().is_none());
        // branch survives
        sh(&f.repo, "git show-ref --verify refs/heads/a");
        // slot freed
        assert_eq!(
            f.hub
                .create(None, "c", Side::Server, Origin::Raul)
                .unwrap()
                .worktree
                .port,
            Some(3100)
        );
    }

    #[test]
    fn sync_adopts_foreign_and_ls_reports() {
        let f = fx(5);
        let foreign = f.repo.parent().unwrap().join("foreign");
        sh(
            &f.repo,
            &format!("git worktree add -q {} b", q(foreign.to_str().unwrap())),
        );
        let rep = f.hub.sync(None).unwrap();
        assert_eq!(rep.adopted.len(), 1);
        assert!(f.hub.sync(None).unwrap().adopted.is_empty()); // idempotent
        let l = f.hub.ls(None).unwrap();
        assert_eq!(l.managed, 0);
        let w = &l.worktrees[0];
        assert!(!w.wt.managed && w.wt.origin == Origin::Adopted && w.health == Health::Clean);
        let adopted = f.hub.adopt(None, "b").unwrap();
        assert!(adopted.managed && adopted.port == Some(3100));
    }
}
