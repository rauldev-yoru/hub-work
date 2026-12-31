use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::config::{Check, CloneMode, Config, Limits, NodeModules, ProjectCfg};
use crate::exec::{q, qp, Exec, ExecError, LocalExec, SshExec};
use crate::git;
use crate::model::{
    ActiveContext, ChangeSet, CheckResult, Health, Origin, Report, Side, Worktree, WorktreeView,
};
use crate::state::{NewChangeSet, NewWt, State};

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
    /// server clone policy: readonly | normal
    pub server_clone: &'static str,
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

/// `active_project.json`: active project + last active worktree per project.
#[derive(Debug, Serialize, serde::Deserialize, Default)]
struct Focus {
    project: Option<String>,
    #[serde(default)]
    last: std::collections::BTreeMap<String, i64>,
}

#[derive(Debug, Serialize, serde::Deserialize, Clone, PartialEq)]
pub struct ProjectFocus {
    pub project: Option<String>,
    /// active worktree, only when it belongs to `project`
    pub active: Option<ActiveContext>,
}

/// One label (re)generation candidate (see `Hub::label_jobs`).
pub struct LabelJob {
    pub project: String,
    pub key: String,
    pub side: Side,
    pub branch: Option<String>,
    pub path: String,
    pub changeset: Option<String>,
    /// head the stored AI label was generated for
    pub ai_head: Option<String>,
    pub exec: Box<dyn Exec>,
}

impl LabelJob {
    /// Collect git context and, when the head changed, call the model. Runs
    /// WITHOUT the hub lock. Ok(None) = up to date / nothing to label.
    #[allow(clippy::type_complexity)]
    pub fn run(
        &self,
        cfg: &crate::ai::AiCfg,
    ) -> Result<Option<(String, Result<(String, String, i64)>)>> {
        let Some(inp) = crate::ai::collect(&*self.exec, &self.path)? else {
            return Ok(None);
        };
        if self.ai_head.as_deref() == Some(inp.head.as_str()) {
            return Ok(None);
        }
        let p = crate::ai::prompt(self.branch.as_deref(), &inp, self.changeset.as_deref());
        Ok(Some((inp.head, crate::ai::generate(cfg, &p))))
    }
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
            // `wsl_host = "local"`: the WSL side is this machine (tests, single-host setups)
            Side::Wsl if self.cfg.wsl_host == "local" => Box::new(LocalExec {
                prelude: self.cfg.wsl_prelude.clone(),
            }),
            Side::Wsl => Box::new(SshExec {
                host: self.cfg.wsl_host.clone(),
                prelude: self.cfg.wsl_prelude.clone(),
            }),
        }
    }

    /// Named project, else the active project (`hw project use` / web switcher /
    /// last `use`), else the only configured one.
    fn project(&self, name: Option<&str>) -> Result<(String, &ProjectCfg)> {
        let def = if name.is_none() {
            self.active_project()
        } else {
            None
        };
        let (n, p) = self.cfg.project_or(name, def.as_deref())?;
        Ok((n.to_string(), p))
    }

    fn focus_file(&self) -> PathBuf {
        self.state_dir.join("active_project.json")
    }

    fn read_focus(&self) -> Focus {
        std::fs::read_to_string(self.focus_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn write_focus(&self, f: &Focus) -> Result<()> {
        std::fs::create_dir_all(&self.state_dir)?;
        std::fs::write(self.focus_file(), serde_json::to_string_pretty(f)?)?;
        Ok(())
    }

    /// Active project: the stored one if still configured, else the project of
    /// the active worktree, else the only project.
    pub fn active_project(&self) -> Option<String> {
        let f = self.read_focus();
        if let Some(p) = f.project.filter(|p| self.cfg.projects.contains_key(p)) {
            return Some(p);
        }
        if let Ok(Some(id)) = self.state.active() {
            if let Ok(Some(w)) = self.state.get(id) {
                return Some(w.project);
            }
        }
        (self.cfg.projects.len() == 1).then(|| self.cfg.projects.keys().next().unwrap().clone())
    }

    /// Active project + its active worktree (None when the active worktree
    /// belongs to another project or there is none).
    pub fn focus(&self) -> Result<ProjectFocus> {
        let project = self.active_project();
        let active = self
            .where_()?
            .filter(|a| Some(&a.project) == project.as_ref());
        Ok(ProjectFocus { project, active })
    }

    /// Switch the active project (web switcher, `hw project use`). The active
    /// worktree is remembered per project: switching away stores it, switching
    /// back restores it (if it still exists).
    pub fn set_active_project(&self, name: &str) -> Result<ProjectFocus> {
        if !self.cfg.projects.contains_key(name) {
            bail!("unknown project '{name}'");
        }
        let mut f = self.read_focus();
        if let Some(cur) = self.where_()? {
            f.last.insert(cur.project.clone(), cur.worktree_id);
        }
        f.project = Some(name.to_string());
        self.write_focus(&f)?;
        let current = self.where_()?.map(|a| a.project);
        if current.as_deref() != Some(name) {
            let back = f
                .last
                .get(name)
                .copied()
                .and_then(|id| self.state.get(id).ok().flatten())
                .filter(|w| w.project == name);
            match back {
                Some(w) => {
                    self.use_(Some(name), &w.id.to_string())?;
                }
                None => {
                    self.state.clear_active()?;
                    let _ = std::fs::remove_file(self.state_dir.join("active.json"));
                }
            }
        }
        self.focus()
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
                    can_validate: sc.is_some_and(|s| !s.validate.is_empty()),
                    report: self.state.last_report(w.id)?,
                    changeset: self.state.last_changeset(w.id)?,
                    label: self
                        .state
                        .label(&name, &crate::ai::key(w.branch.as_deref(), &w.path))?
                        .and_then(|l| l.view(st.and_then(|s| s.head.as_deref()))),
                });
            }
        }
        views.sort_by_key(|v| (!v.wt.managed, v.wt.side, v.wt.id));
        Ok(Listing {
            project: name.clone(),
            server_clone: p.server_clone.as_str(),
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
        self.create_from(project, branch, side, origin, None)
    }

    /// Create a managed worktree. With `from`, a branch that exists neither
    /// locally nor in origin is created new from that ref (no fetch here).
    pub fn create_from(
        &self,
        project: Option<&str>,
        branch: &str,
        side: Side,
        origin: Origin,
        from: Option<&str>,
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
        match from {
            Some(f) => git::add_from(&*ex, &sc.repo_path, &path, branch, f)?,
            None => git::add(&*ex, &sc.repo_path, &path, branch)?,
        }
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
        let mut warnings = prepare(&*ex, sc, &path, Some(port));
        if side == Side::Server && p.server_clone == CloneMode::Readonly {
            match self.readonly_guard_on(&*ex, &sc.repo_path, true) {
                Ok(GuardState::Ok) => {}
                Ok(GuardState::Repaired) => warnings.push(format!(
                    "readonly guard of {} was incomplete and has been repaired",
                    sc.repo_path
                )),
                Ok(GuardState::Missing) => unreachable!(),
                Err(e) => warnings.push(format!("readonly guard: {e:#}")),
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
        let mut f = self.read_focus();
        f.project = Some(w.project.clone());
        f.last.insert(w.project.clone(), w.id);
        self.write_focus(&f)?;
        let ctx = ActiveContext {
            project: w.project.clone(),
            worktree_id: w.id,
            side: w.side,
            branch: w.branch.clone(),
            path: w.path.clone(),
            port: w.port,
            host: self.exec(w.side).host().to_string(),
            server_clone: self
                .cfg
                .projects
                .get(&w.project)
                .map(|p| p.server_clone.as_str().to_string()),
            title: None,
            summary: None,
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
        let mut c: ActiveContext = serde_json::from_str(&std::fs::read_to_string(f)?)?;
        if let Some(l) = self
            .state
            .label(&c.project, &crate::ai::key(c.branch.as_deref(), &c.path))?
            .and_then(|l| l.view(None))
        {
            c.title = l.title;
            c.summary = l.summary;
        }
        Ok(Some(c))
    }

    /// Manual label (wins over AI). Empty/None fields clear that part.
    pub fn set_label(
        &self,
        project: Option<&str>,
        sel: &str,
        title: Option<&str>,
        summary: Option<&str>,
    ) -> Result<Option<crate::ai::Label>> {
        let w = self.resolve(project, sel)?;
        let k = crate::ai::key(w.branch.as_deref(), &w.path);
        fn nz(s: Option<&str>) -> Option<&str> {
            s.map(str::trim).filter(|s| !s.is_empty())
        }
        let t = nz(title).map(|t| t.chars().take(80).collect::<String>());
        let s = nz(summary).map(|s| s.chars().take(300).collect::<String>());
        self.state
            .label_manual_set(&w.project, &k, t.as_deref(), s.as_deref())?;
        Ok(self.state.label(&w.project, &k)?.and_then(|l| l.view(None)))
    }

    /// Ask the AI worker to regenerate this branch's label on its next pass.
    pub fn regen_label(&self, project: Option<&str>, sel: &str) -> Result<()> {
        let w = self.resolve(project, sel)?;
        self.state
            .label_ai_reset(&w.project, &crate::ai::key(w.branch.as_deref(), &w.path))
    }

    /// Worktrees whose label may need (re)generation, one per project+branch.
    /// DB only (cheap, safe under the hub lock); git runs later without it.
    pub fn label_jobs(&self) -> Result<Vec<LabelJob>> {
        let mut out: Vec<LabelJob> = vec![];
        for name in self.cfg.projects.keys() {
            let mut wts = self.state.list(name)?;
            // server first: the WSL side may be asleep
            wts.sort_by_key(|w| (w.side != Side::Server, !w.managed, w.id));
            for w in wts {
                let key = crate::ai::key(w.branch.as_deref(), &w.path);
                if out.iter().any(|j| j.project == *name && j.key == key) {
                    continue;
                }
                let cs = self.state.last_changeset(w.id)?.map(|c| {
                    format!(
                        "{} archivo(s) (+{} -{}): {}",
                        c.files.len(),
                        c.insertions,
                        c.deletions,
                        c.files
                            .iter()
                            .take(10)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                });
                let row = self.state.label(name, &key)?;
                out.push(LabelJob {
                    project: name.clone(),
                    key,
                    side: w.side,
                    branch: w.branch.clone(),
                    path: w.path.clone(),
                    changeset: cs,
                    ai_head: row.and_then(|r| r.ai_head),
                    exec: self.exec(w.side),
                });
            }
        }
        Ok(out)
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

/// node_modules + env files + post_create hooks for a freshly created
/// worktree; failures are warnings.
fn prepare(
    ex: &dyn Exec,
    sc: &crate::config::SideCfg,
    path: &str,
    port: Option<u16>,
) -> Vec<String> {
    prepare_in(ex, sc, path, port, None)
}

/// `{path}` `{repo}` `{port}` in a post_create hook (paths shell-quoted, `~` expanded on the side).
pub fn fill_hook(cmd: &str, repo: &str, path: &str, port: Option<u16>) -> String {
    cmd.replace("{path}", &qp(path))
        .replace("{repo}", &qp(repo))
        .replace("{port}", &port.map(|p| p.to_string()).unwrap_or_default())
}

/// `prepare` with `npm ci` run inside the side's heavy limits (systemd scope
/// `unit` under the hub slice) when limits are configured.
fn prepare_in(
    ex: &dyn Exec,
    sc: &crate::config::SideCfg,
    path: &str,
    port: Option<u16>,
    unit: Option<&str>,
) -> Vec<String> {
    let mut warnings = vec![];
    let ci = "npm ci --no-audit --no-fund >/dev/null";
    let ci = match (&sc.limits, unit) {
        (Some(l), Some(u)) => l.wrap(ci, Some(u)),
        _ => ci.to_string(),
    };
    if sc.node_modules == NodeModules::Hardlink {
        // Hardlinks are only valid when the branch locks the same deps as the
        // main checkout; otherwise install from the branch's own lockfile.
        let s = format!(
            "if [ ! -e {p}/package-lock.json ] || cmp -s {r}/package-lock.json {p}/package-lock.json; then \
               if [ -d {r}/node_modules ]; then cp -al {r}/node_modules {p}/node_modules; else echo 'no node_modules in repo' >&2; exit 3; fi; \
             else cd {p} && {ci}; fi",
            r = qp(&sc.repo_path),
            p = qp(path)
        );
        if let Err(e) = git_out(ex, &s) {
            warnings.push(format!("node_modules: {e:#}"));
        }
    }
    for f in &sc.env_files {
        let s = format!(
            "if [ -e {r}/{f} ]; then cp -p {r}/{f} {p}/{f}; fi",
            r = qp(&sc.repo_path),
            p = qp(path),
            f = q(f)
        );
        if let Err(e) = git_out(ex, &s) {
            warnings.push(format!("env file `{f}`: {e:#}"));
        }
    }
    for cmd in &sc.post_create {
        let c = fill_hook(cmd, &sc.repo_path, path, port);
        if let Err(e) = git_out(ex, &format!("cd {} && {c}", qp(path))) {
            warnings.push(format!("post_create `{cmd}`: {e:#}"));
        }
    }
    warnings
}

/// State of a read-only clone's guard (push URL DISABLED + failing pre-commit
/// hook reached through an ABSOLUTE core.hooksPath: a relative one resolves
/// inside each worktree, where it doesn't exist, so commits slipped through).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GuardState {
    Ok,
    Missing,
    Repaired,
}

/// Script checking (and with `fix`, installing) the read-only guard of a clone.
pub fn readonly_guard_script(repo: &str, fix: bool) -> String {
    let f = if fix { "true" } else { "false" };
    format!(
        "r={r}; g=$(git -C \"$r\" rev-parse --absolute-git-dir) || exit 3; ok=1; \
         [ \"$(git -C \"$r\" config --get remote.origin.pushurl)\" = DISABLED ] || {{ ok=0; {f} && git -C \"$r\" config remote.origin.pushurl DISABLED; }}; \
         [ -x \"$g/hub-hooks/pre-commit\" ] || {{ ok=0; {f} && mkdir -p \"$g/hub-hooks\" && printf '#!/bin/sh\\necho \"hub-work: read-only clone, commit from WSL\" >&2\\nexit 1\\n' > \"$g/hub-hooks/pre-commit\" && chmod +x \"$g/hub-hooks/pre-commit\"; }}; \
         [ \"$(git -C \"$r\" config --get core.hooksPath)\" = \"$g/hub-hooks\" ] || {{ ok=0; {f} && git -C \"$r\" config core.hooksPath \"$g/hub-hooks\"; }}; \
         echo ok=$ok",
        r = qp(repo)
    )
}

impl Hub {
    fn readonly_guard_on(&self, ex: &dyn Exec, repo: &str, fix: bool) -> Result<GuardState> {
        let out = git_out(ex, &readonly_guard_script(repo, fix))?;
        Ok(match (kv(&out, "ok"), fix) {
            ("1", _) => GuardState::Ok,
            (_, true) => GuardState::Repaired,
            _ => GuardState::Missing,
        })
    }

    /// Check (or with `fix`, install) the read-only guard of a project's
    /// server clone. Refuses for `server_clone = normal` projects.
    pub fn readonly_guard(&self, project: Option<&str>, fix: bool) -> Result<GuardState> {
        let (name, p) = self.project(project)?;
        if p.server_clone != CloneMode::Readonly {
            bail!("project '{name}' has server_clone = normal: no guard to install");
        }
        let sc = p
            .side(Side::Server)
            .with_context(|| format!("project '{name}' has no server side"))?;
        self.readonly_guard_on(&*self.exec(Side::Server), &sc.repo_path, fix)
    }
}

/// Branch the WSL side starts promoted change sets from (never fetched by the hub).
pub const PROMOTE_BASE: &str = "main";

#[derive(Debug, Serialize)]
pub struct Promoted {
    pub worktree: Worktree,
    pub changeset: ChangeSet,
    /// ref the new branch was created from (`main` or the exact base sha)
    pub started_from: String,
    pub warnings: Vec<String>,
}

fn kv<'a>(out: &'a str, k: &str) -> &'a str {
    out.lines()
        .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
        .unwrap_or("")
        .trim()
}

impl Hub {
    /// Store `git diff HEAD` (tracked files, staged or not) of a worktree as a change set.
    pub fn capture(&self, project: Option<&str>, sel: &str) -> Result<ChangeSet> {
        let (w, _) = self.side_wt(project, sel)?;
        let ex = self.exec(w.side);
        let p = qp(&w.path);
        let base = git_out(&*ex, &format!("git -C {p} rev-parse HEAD"))?
            .trim()
            .to_string();
        let patch = git_out(&*ex, &format!("git -C {p} diff --binary HEAD"))?;
        if patch.trim().is_empty() {
            bail!(
                "#{} has no changes in tracked files: nothing to capture",
                w.id
            );
        }
        let numstat = git_out(&*ex, &format!("git -C {p} diff --numstat HEAD"))?;
        let (mut files, mut ins, mut del) = (vec![], 0u64, 0u64);
        for l in numstat.lines() {
            let mut it = l.splitn(3, '\t');
            let (a, d, f) = (it.next(), it.next(), it.next());
            ins += a.and_then(|v| v.parse().ok()).unwrap_or(0);
            del += d.and_then(|v| v.parse().ok()).unwrap_or(0);
            if let Some(f) = f {
                files.push(f.to_string());
            }
        }
        let dir = self.state_dir.join("changesets");
        std::fs::create_dir_all(&dir)?;
        // ms: two captures in the same second must not share (overwrite) a file
        let f = dir.join(format!("{}-{}.patch", w.id, crate::state::now_ms()));
        std::fs::write(&f, &patch)?;
        let id = self.state.changeset_insert(NewChangeSet {
            worktree_id: w.id,
            branch: w.branch.as_deref(),
            base: &base,
            files: &files,
            insertions: ins,
            deletions: del,
            bytes: patch.len() as u64,
            patch_path: &f.to_string_lossy(),
        })?;
        let c = self.state.changeset(id)?.context("change set vanished")?;
        if let Err(e) = self.prune_changesets() {
            eprintln!("change-set pruning: {e:#}");
        }
        Ok(c)
    }

    /// Delete old change sets (row + patch file) per `changesets_keep` /
    /// `changesets_max_days`; promotions pending or of unknown fate are kept
    /// (see [`State::changesets_prunable`]). Returns the deleted ids.
    pub fn prune_changesets(&self) -> Result<Vec<i64>> {
        let (keep, days) = (self.cfg.changesets_keep, self.cfg.changesets_max_days);
        let mut gone = vec![];
        for c in self.state.changesets_prunable(keep, days as i64 * 86400)? {
            let p = Path::new(&c.patch_path);
            // only files the hub wrote
            if p.starts_with(self.state_dir.join("changesets")) {
                let _ = std::fs::remove_file(p);
            }
            self.state.changeset_delete(c.id)?;
            gone.push(c.id);
        }
        Ok(gone)
    }

    /// Last change set of a worktree.
    pub fn changeset(&self, project: Option<&str>, sel: &str) -> Result<Option<ChangeSet>> {
        let w = self.resolve(project, sel)?;
        self.state.last_changeset(w.id)
    }

    /// Patch text of a change set.
    pub fn changeset_diff(&self, id: i64) -> Result<String> {
        let c = self.state.changeset(id)?.context("no such change set")?;
        std::fs::read_to_string(&c.patch_path).with_context(|| format!("reading {}", c.patch_path))
    }

    /// Recreate the last change set of a server worktree as a NEW branch in a
    /// hub-managed WSL worktree, uncommitted (synchronous: CLI). The API uses
    /// [`Hub::promote_start`] + [`PromoteJob::run`] on its own thread.
    pub fn promote(&self, project: Option<&str>, sel: &str, at_base: bool) -> Result<Promoted> {
        self.promote_start(project, sel, at_base)?.run()
    }

    /// Validate a promotion and mark it `running` (quick, no ssh); the returned
    /// job does the WSL work without the hub. Counts as a heavy job (it may run
    /// `npm ci` on WSL inside the side's limits).
    pub fn promote_start(
        &self,
        project: Option<&str>,
        sel: &str,
        at_base: bool,
    ) -> Result<PromoteJob> {
        let (name, p) = self.project(project)?;
        let w = self.resolve(Some(&name), sel)?;
        if w.side != Side::Server {
            bail!(
                "#{} is on {}: only server change sets are promoted",
                w.id,
                w.side
            );
        }
        let cs = self
            .state
            .last_changeset(w.id)?
            .with_context(|| format!("#{} has no change set (run `hw capture` first)", w.id))?;
        if let Some(to) = cs.promoted_to {
            if self.state.get(to)?.is_some() {
                bail!("change set {} was already promoted to #{to}", cs.id);
            }
        }
        let branch = cs.branch.clone().context("change set has no branch name")?;
        let sc = p
            .side(Side::Wsl)
            .with_context(|| format!("project '{name}' has no wsl side"))?
            .clone();
        let n = self.state.managed_count(&name)?;
        if n >= p.max_worktrees {
            bail!("project '{name}' is at its cap ({n}/{})", p.max_worktrees);
        }
        let patch =
            std::fs::read(&cs.patch_path).with_context(|| format!("reading {}", cs.patch_path))?;
        let (h, max) = (self.heavy_running()?, self.cfg.max_heavy_jobs);
        if h >= max {
            bail!("límite de trabajos pesados alcanzado ({h}/{max}): espera a que termine una validación o promoción");
        }
        if !self.state.changeset_promote_start(cs.id)? {
            bail!("change set {} is already being promoted", cs.id);
        }
        Ok(PromoteJob {
            changeset_id: cs.id,
            db: self.state_dir.join("hub.db"),
            exec: self.exec(Side::Wsl),
            project: name,
            sc,
            cs,
            branch,
            at_base,
            patch,
        })
    }
}

/// A promotion detached from the hub (own DB handle), like [`ValidateJob`].
pub struct PromoteJob {
    pub changeset_id: i64,
    db: PathBuf,
    exec: Box<dyn Exec>,
    project: String,
    sc: crate::config::SideCfg,
    cs: ChangeSet,
    branch: String,
    at_base: bool,
    patch: Vec<u8>,
}

impl PromoteJob {
    /// Run it; the outcome (ok + warnings, or the error) is stored on the change set.
    pub fn run(self) -> Result<Promoted> {
        let st = State::open(&self.db)?;
        let id = self.changeset_id;
        let r = self.run_inner(&st);
        match &r {
            Ok(p) => {
                let w = (!p.warnings.is_empty()).then(|| p.warnings.join("\n"));
                st.changeset_promote_end(id, "ok", w.as_deref())?;
            }
            Err(e) => st.changeset_promote_end(id, "fail", Some(&format!("{e:#}")))?,
        }
        r
    }

    fn run_inner(&self, st: &State) -> Result<Promoted> {
        let (sc, cs, branch, ex) = (&self.sc, &self.cs, &self.branch, &*self.exec);
        let step = |s: &str| st.changeset_promote_step(cs.id, s);
        let (r, b) = (qp(&sc.repo_path), q(branch));
        let base = q(&format!("{}^{{commit}}", cs.base));
        let main = q(&format!("refs/heads/{PROMOTE_BASE}"));
        let pre = format!(
            "r={r}; {pf}root=$(mkdir -p {root} && cd {root} && pwd) || exit 3; echo root=$root; \
             echo path_exists=$([ -e \"$root/{dir}\" ] && echo 1 || echo 0); \
             echo branch_exists=$(git -C \"$r\" show-ref --verify --quiet {local} && echo 1 || echo 0); \
             echo main=$(git -C \"$r\" rev-parse -q --verify {main}); \
             echo base_exists=$(git -C \"$r\" rev-parse -q --verify {base} >/dev/null && echo 1 || echo 0); \
             echo base_in_main=$(git -C \"$r\" merge-base --is-ancestor {cb} {main} 2>/dev/null && echo 1 || echo 0)",
            root = qp(&sc.worktree_root),
            dir = sanitize(branch),
            local = q(&format!("refs/heads/{branch}")),
            cb = q(&cs.base),
            pf = crate::base::git_preflight("\"$r\""),
        );
        let out = match ex.sh(&pre) {
            Ok(o) if o.ok() => o.stdout,
            Ok(o) if o.code == crate::base::GIT_CONFIG_BROKEN => bail!(
                "{}",
                crate::base::git_preflight_error(&o.stdout)
                    .unwrap_or_else(|| crate::base::git_config_message(&o.stderr))
            ),
            Ok(o) => bail!("wsl preflight failed ({}): {}", o.code, o.stderr.trim()),
            Err(e @ ExecError::Offline(_)) => {
                bail!("WSL offline ({e}): enciende la PC y reintenta 'Promover a WSL'")
            }
            Err(e) => return Err(e.into()),
        };
        let path = format!("{}/{}", kv(&out, "root"), sanitize(branch));
        if kv(&out, "branch_exists") == "1" {
            bail!("branch '{branch}' already exists in WSL: refusing to touch it");
        }
        if kv(&out, "path_exists") == "1" {
            bail!("{path} already exists in WSL: refusing to touch it");
        }
        let main_sha = kv(&out, "main");
        let short = |s: &str| s.chars().take(10).collect::<String>();
        let start = if kv(&out, "base_in_main") == "1" {
            PROMOTE_BASE.to_string()
        } else if self.at_base && kv(&out, "base_exists") == "1" {
            cs.base.clone()
        } else if kv(&out, "base_exists") == "1" {
            bail!(
                "WSL {PROMOTE_BASE} ({}) no contiene la base {} del cambio: usa 'Actualizar main' (WSL) o haz fetch/pull de {PROMOTE_BASE} en tu terminal, o promueve sobre la base exacta (--at-base), que sí existe en WSL",
                short(main_sha), short(&cs.base)
            );
        } else {
            bail!(
                "WSL {PROMOTE_BASE} ({}) está detrás de la base {} del cambio y ese commit no existe en WSL: usa 'Actualizar main' (WSL) o haz fetch/pull de {PROMOTE_BASE} en tu terminal y reintenta (la promoción nunca hace fetch en WSL)",
                if main_sha.is_empty() { "?".into() } else { short(main_sha) },
                short(&cs.base)
            );
        };
        step("worktree")?;
        let pq = qp(&path);
        git_out(
            ex,
            &format!(
                "git -C {r} worktree add -q --no-track -b {b} {pq} {s}",
                s = q(&start)
            ),
        )?;
        step("apply")?;
        let o = ex.sh_input(
            &format!("cd {pq} && git apply --3way --whitespace=nowarn - && git reset -q"),
            &self.patch,
        )?;
        if !o.ok() {
            let _ = ex.sh(&format!(
                "git -C {r} worktree remove --force {pq}; git -C {r} worktree prune; git -C {r} branch -D {b} >/dev/null"
            ));
            bail!(
                "the change set does not apply on WSL {start}; nothing left behind: {}{}",
                o.stderr.trim(),
                o.stdout.trim()
            );
        }
        let port = st.free_port(&self.project, Side::Wsl, sc.port_base)?;
        let id = st.insert(NewWt {
            project: &self.project,
            side: Side::Wsl,
            branch: Some(branch),
            path: &path,
            origin: Origin::Cron,
            port: Some(port),
            managed: true,
        })?;
        st.changeset_promoted(cs.id, id)?;
        step("node_modules")?;
        let warnings = prepare_in(
            ex,
            sc,
            &path,
            Some(port),
            Some(&format!("hub-prom-{}", cs.id)),
        );
        Ok(Promoted {
            worktree: st.get(id)?.context("worktree vanished")?,
            changeset: st.changeset(cs.id)?.context("change set vanished")?,
            started_from: start,
            warnings,
        })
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
        let cmd = match &sc.limits {
            Some(l) => l.wrap(&cmd, Some(&format!("hub-dev-{}", w.id))),
            None => cmd,
        };
        let (n, max) = (self.heavy_running()?, self.cfg.max_heavy_jobs);
        if n >= max {
            bail!("límite de trabajos pesados alcanzado ({n}/{max}): espera a que termine una validación o para otro dev server");
        }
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
                "f=\"$HOME/.local/state/hub-work/dev/{id}.pid\"; s=not-running; \
                 if [ -f \"$f\" ] && kill -0 \"$(cat \"$f\")\" 2>/dev/null; then kill -TERM -- -\"$(cat \"$f\")\"; s=stopped; fi; rm -f \"$f\"; \
                 if systemctl --user is-active -q hub-dev-{id}.scope 2>/dev/null; then systemctl --user stop hub-dev-{id}.scope && s=stopped; fi; echo $s",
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

/// Seconds the VS Code CLI may take on the PC before "Abrir en PC" gives up.
pub const OPEN_PC_TIMEOUT: u32 = 20;
/// Spanish error shown when the PC/WSL can't be reached.
pub const PC_OFFLINE: &str = "PC apagada o WSL inactivo";

/// Ready-to-run "Abrir en PC": built under the hub lock, run without it.
pub struct OpenPc {
    exec: Box<dyn Exec>,
    script: String,
    pub id: i64,
    pub remote: String,
    pub path: String,
}

impl OpenPc {
    pub fn run(self) -> Result<String> {
        match self.exec.sh(&self.script) {
            Err(ExecError::Offline(_)) => bail!("{PC_OFFLINE}"),
            Err(e) => Err(e.into()),
            Ok(o) if o.code == 124 => {
                bail!("VS Code no respondió en {OPEN_PC_TIMEOUT}s en la PC")
            }
            Ok(o) if o.code == 127 => bail!("no se encontró VS Code en la PC (pc_code)"),
            Ok(o) if !o.ok() => bail!(
                "VS Code falló (exit {}): {}{}",
                o.code,
                o.stderr.trim(),
                o.stdout.trim()
            ),
            Ok(_) => Ok(format!(
                "#{} abierto en VS Code de la PC ({} {})",
                self.id, self.remote, self.path
            )),
        }
    }
}

impl Hub {
    /// Prepare opening a worktree in VS Code on Raul's PC. Always runs on the
    /// WSL side (Windows interop); server worktrees open via `ssh-remote+…`.
    pub fn open_on_pc_prepare(&self, project: Option<&str>, sel: &str) -> Result<OpenPc> {
        let (w, sc) = self.side_wt(project, sel)?;
        let remote = sc.editor_remote.clone().unwrap_or_else(|| {
            match w.side {
                Side::Wsl => "wsl+Ubuntu",
                Side::Server => "ssh-remote+homelab",
            }
            .into()
        });
        // WSL paths may start with ~/: expand on the WSL side; server paths are absolute
        let path = match w.side {
            Side::Wsl => qp(&w.path),
            Side::Server => q(&w.path),
        };
        let script = format!(
            "c={code}; [ -x \"$c\" ] || exit 127; \
             cd /mnt/c 2>/dev/null || cd /; \
             timeout -k 2 {t} \"$c\" --remote {r} {p} </dev/null",
            code = q(&self.cfg.pc_code),
            t = OPEN_PC_TIMEOUT,
            r = q(&remote),
            p = path
        );
        Ok(OpenPc {
            exec: self.exec(Side::Wsl),
            script,
            id: w.id,
            remote,
            path: w.path,
        })
    }

    pub fn open_on_pc(&self, project: Option<&str>, sel: &str) -> Result<String> {
        self.open_on_pc_prepare(project, sel)?.run()
    }
}

/// Lines of output kept per check.
pub const TAIL_LINES: usize = 80;
/// Per-check wall clock limit (seconds).
pub const CHECK_TIMEOUT: u32 = 1800;

/// A validation run detached from the hub: it opens its own DB handle so the
/// caller can release the hub (and its lock) while checks run for minutes.
pub struct ValidateJob {
    pub report_id: i64,
    db: PathBuf,
    exec: Box<dyn Exec>,
    path: String,
    checks: Vec<Check>,
    limits: Option<Limits>,
    log: String,
}

/// Outcome of asking for a validation: started now, or waiting for a heavy-job slot.
pub enum ValidateStart {
    Run(Box<ValidateJob>),
    Queued { report_id: i64, position: usize },
}

/// Live output file of a report on its side (shell expression).
fn run_log(side: Side, state_dir: &Path, report_id: i64) -> String {
    match side {
        Side::Server => qp(&state_dir
            .join(format!("runs/{report_id}.log"))
            .to_string_lossy()),
        Side::Wsl => format!("\"$HOME/.local/state/hub-work/runs/{report_id}.log\""),
    }
}

impl ValidateJob {
    pub fn run(self) -> Result<Report> {
        let st = State::open(&self.db)?;
        let mut done: Vec<CheckResult> = vec![];
        let f = &self.log;
        for c in &self.checks {
            st.report_current(self.report_id, &c.name)?;
            let t = std::time::Instant::now();
            let inner = match &self.limits {
                Some(l) => l.wrap(
                    &c.cmd,
                    Some(&format!("hub-val-{}-{}", self.report_id, done.len())),
                ),
                None => c.cmd.clone(),
            };
            let script = format!(
                "mkdir -p \"$(dirname {f})\"; echo \"== {n} ==\" >> {f}; cd {p} || exit 97; export NO_COLOR=1 FORCE_COLOR=0 CI=1; {{ timeout {CHECK_TIMEOUT} bash -c {c}; }} 2>&1 | tee -a {f} | tail -n {TAIL_LINES}; exit ${{PIPESTATUS[0]}}",
                n = c.name.replace(['"', '$', '`', '\\'], ""),
                p = qp(&self.path),
                c = crate::exec::q(&inner)
            );
            let (code, tail) = match self.exec.sh(&script) {
                Ok(o) => (o.code, format!("{}{}", o.stdout, o.stderr)),
                Err(e) => (-1, format!("{e}")),
            };
            done.push(CheckResult {
                name: c.name.clone(),
                cmd: c.cmd.clone(),
                code,
                ok: code == 0,
                duration_ms: t.elapsed().as_millis() as u64,
                tail,
            });
            st.report_update(self.report_id, "running", &done)?;
        }
        let status = if done.iter().all(|c| c.ok) {
            "ok"
        } else {
            "fail"
        };
        st.report_update(self.report_id, status, &done)?;
        st.report(self.report_id)?.context("report vanished")
    }
}

impl Hub {
    /// Register a validation: `running` with its job when a heavy-job slot is
    /// free, otherwise `queued` (FIFO; the server's scheduler starts it later).
    /// Refuses while another run of the same worktree is running or queued.
    pub fn validate_start(&self, project: Option<&str>, sel: &str) -> Result<ValidateStart> {
        let (w, sc) = self.side_wt(project, sel)?;
        if sc.validate.is_empty() {
            bail!("no `validate` checks configured for the {} side", w.side);
        }
        if let Some(r) = self.state.last_report(w.id)? {
            if r.status == "running" || r.status == "queued" {
                bail!(
                    "#{} is already being validated (report {}, {})",
                    w.id,
                    r.id,
                    r.status
                );
            }
        }
        let ex = self.exec(w.side);
        let head = git_out(
            &*ex,
            &format!("git -C {} rev-parse --short HEAD", qp(&w.path)),
        )
        .with_context(|| format!("#{} not usable at {}", w.id, w.path))?;
        if self.heavy_running()? >= self.cfg.max_heavy_jobs {
            let report_id = self.state.report_queue(w.id, Some(head.trim()))?;
            self.state
                .report_set_planned(report_id, &check_names(&sc))?;
            let position = self.state.queued()?.len();
            return Ok(ValidateStart::Queued {
                report_id,
                position,
            });
        }
        let report_id = self.state.report_start(w.id, Some(head.trim()))?;
        self.state
            .report_set_planned(report_id, &check_names(&sc))?;
        Ok(ValidateStart::Run(Box::new(self.job(report_id, w, sc))))
    }

    fn job(&self, report_id: i64, w: Worktree, sc: crate::config::SideCfg) -> ValidateJob {
        ValidateJob {
            report_id,
            db: self.state_dir.join("hub.db"),
            exec: self.exec(w.side),
            log: run_log(w.side, &self.state_dir, report_id),
            path: w.path,
            checks: sc.validate,
            limits: sc.limits,
        }
    }

    /// Heavy jobs in flight: running validations + hub dev servers alive on the server.
    pub fn heavy_running(&self) -> Result<usize> {
        let mut devs = std::collections::BTreeSet::new();
        if let Ok(rd) = std::fs::read_dir(self.state_dir.join("dev")) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "pid") {
                    let pid = std::fs::read_to_string(&p).unwrap_or_default();
                    let pid = pid.trim();
                    if !pid.is_empty() && Path::new(&format!("/proc/{pid}")).exists() {
                        devs.insert(
                            p.file_stem()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        );
                    }
                }
            }
        }
        // dev scopes outlive hub-server restarts (their launcher shell doesn't)
        for d in self.server_slice_dirs() {
            if let Ok(rd) = std::fs::read_dir(d) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if let Some(id) = n
                        .strip_prefix("hub-dev-")
                        .and_then(|r| r.strip_suffix(".scope"))
                    {
                        devs.insert(id.to_string());
                    }
                }
            }
        }
        Ok(self.state.running_reports()?.len() + self.state.promotes_running()?.len() + devs.len())
    }

    /// cgroup dirs of the server-side heavy slice(s) for this user manager.
    fn server_slice_dirs(&self) -> Vec<PathBuf> {
        let me = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
        let Some(rel) = me.lines().find_map(|l| l.strip_prefix("0::")) else {
            return vec![];
        };
        let Some(i) = rel.find(".service/").filter(|_| rel.contains("/user@")) else {
            return vec![];
        };
        let base = format!("/sys/fs/cgroup{}", &rel[..i + ".service".len()]);
        let mut v: Vec<PathBuf> = self
            .cfg
            .projects
            .values()
            .filter_map(|p| p.server.as_ref()?.limits.as_ref())
            .map(|l| Path::new(&base).join(crate::config::slice_path(&l.slice)))
            .collect();
        v.dedup();
        v
    }

    /// Promote the oldest queued validation if a slot is free (scheduler tick).
    pub fn next_queued(&self) -> Result<Option<ValidateJob>> {
        if self.heavy_running()? >= self.cfg.max_heavy_jobs {
            return Ok(None);
        }
        for r in self.state.queued()? {
            let found = self.state.get(r.worktree_id)?.and_then(|w| {
                let sc = self.cfg.projects.get(&w.project)?.side(w.side)?.clone();
                Some((w, sc))
            });
            let Some((w, sc)) = found else {
                self.state.report_update(r.id, "interrupted", &[])?;
                continue;
            };
            if self.state.report_promote(r.id)? {
                self.state.report_set_planned(r.id, &check_names(&sc))?;
                return Ok(Some(self.job(r.id, w, sc)));
            }
        }
        Ok(None)
    }

    /// Run every configured check synchronously (or queue) and return the stored report.
    pub fn validate(&self, project: Option<&str>, sel: &str) -> Result<Report> {
        match self.validate_start(project, sel)? {
            ValidateStart::Run(j) => j.run(),
            ValidateStart::Queued { report_id, .. } => {
                self.state.report(report_id)?.context("report vanished")
            }
        }
    }

    /// Last lines of a report's live output (validations run by the hub).
    pub fn report_log(&self, report_id: i64, lines: usize) -> Result<String> {
        let r = self.state.report(report_id)?.context("no such report")?;
        let w = self.state.get(r.worktree_id)?.context("worktree gone")?;
        git_out(
            &*self.exec(w.side),
            &format!(
                "tail -n {lines} {} 2>/dev/null || true",
                run_log(w.side, &self.state_dir, report_id)
            ),
        )
    }

    /// Managed worktrees of every project (or one), in a stable order, with
    /// their Zellij tab names (unique across the whole set).
    fn zellij_tabs(&self, project: Option<&str>) -> Result<Vec<(String, Worktree)>> {
        let names: Vec<String> = match project {
            Some(p) => vec![self.project(Some(p))?.0],
            None => self.cfg.projects.keys().cloned().collect(),
        };
        let mut all = vec![];
        for n in names {
            all.extend(self.state.list(&n)?.into_iter().filter(|w| w.managed));
        }
        all.sort_by_key(|w| (w.project.clone(), w.side, w.id));
        let tn = crate::zellij::tab_names(&all);
        Ok(tn.into_iter().zip(all).collect())
    }

    fn tab_spec(&self, name: String, w: Worktree) -> crate::zellij::TabSpec {
        let sc = self
            .cfg
            .projects
            .get(&w.project)
            .and_then(|p| p.side(w.side));
        crate::zellij::TabSpec {
            name,
            watch_cmd: sc.and_then(|s| s.watch_cmd.clone()),
            // PATH lines only for WSL; server_prelude may reference credentials
            prelude: match w.side {
                Side::Wsl => self.cfg.wsl_prelude.clone(),
                Side::Server => vec![],
            },
            wt: w,
        }
    }

    /// Zellij KDL layout: one worktree (`sel`), or every managed worktree when
    /// `sel` is None (focus on the active one). `viewer` overrides `[zellij].viewer`.
    pub fn layout(
        &self,
        project: Option<&str>,
        sel: Option<&str>,
        viewer: Option<Side>,
    ) -> Result<String> {
        let viewer = viewer.unwrap_or(self.cfg.zellij.viewer);
        let (tabs, focus) = match sel {
            Some(sel) => {
                let w = self.resolve(project, sel)?;
                let all = self.zellij_tabs(None)?;
                let name = all
                    .iter()
                    .find(|(_, x)| x.id == w.id)
                    .map(|(n, _)| n.clone())
                    .unwrap_or_else(|| {
                        crate::zellij::tab_names(std::slice::from_ref(&w)).remove(0)
                    });
                let id = w.id;
                (vec![self.tab_spec(name, w)], Some(id))
            }
            None => {
                let tabs: Vec<_> = self
                    .zellij_tabs(project)?
                    .into_iter()
                    .map(|(n, w)| self.tab_spec(n, w))
                    .collect();
                if tabs.is_empty() {
                    bail!("no managed worktrees to lay out");
                }
                (tabs, self.state.active()?)
            }
        };
        let hub_url = self.cfg.zellij.resolve_hub_url(&self.cfg.allowed_hosts)?;
        Ok(crate::zellij::render(
            &tabs,
            focus,
            viewer,
            &self.cfg.zellij,
            &hub_url,
            &self.cfg.wsl_host,
        ))
    }

    /// Cheap snapshot for the Zellij plugin: DB + /proc only (no git, no ssh).
    pub fn zellij_status(&self) -> Result<crate::zellij::ZellijStatus> {
        let mut tabs = vec![];
        for (tab, w) in self.zellij_tabs(None)? {
            tabs.push(crate::zellij::TabMap {
                validation: self.state.last_report(w.id)?.map(|r| r.status),
                tab,
                project: w.project,
                worktree_id: w.id,
                side: w.side,
                branch: w.branch,
            });
        }
        Ok(crate::zellij::ZellijStatus {
            project: self.active_project(),
            active: self.state.active()?,
            heavy_running: self.heavy_running()?,
            max_heavy_jobs: self.cfg.max_heavy_jobs,
            tabs,
        })
    }

    /// Base `hwz` layout: one plain terminal tab.
    pub fn layout_base(&self) -> Result<String> {
        let hub_url = self.cfg.zellij.resolve_hub_url(&self.cfg.allowed_hosts)?;
        Ok(crate::zellij::render_base(&self.cfg.zellij, &hub_url))
    }

    /// Alt+p picker rows: managed worktrees of every project (active project
    /// first) with side, live health and last validation. Offline sides keep
    /// their rows (health `offline`).
    pub fn picker(&self) -> Result<Vec<crate::zellij::PickerItem>> {
        let tabs = self.zellij_tabs(None)?;
        let mut names: Vec<String> = self.cfg.projects.keys().cloned().collect();
        let act = self.active_project();
        names.sort_by_key(|n| (Some(n) != act.as_ref(), n.clone()));
        let mut out = vec![];
        for n in names {
            let l = self.ls(Some(&n))?;
            for v in l.worktrees.into_iter().filter(|v| v.wt.managed) {
                let Some((tab, _)) = tabs.iter().find(|(_, w)| w.id == v.wt.id) else {
                    continue;
                };
                out.push(crate::zellij::PickerItem {
                    project: n.clone(),
                    worktree_id: v.wt.id,
                    side: v.wt.side,
                    branch: v.wt.branch.clone(),
                    tab: tab.clone(),
                    health: match v.health {
                        Health::Clean => "clean",
                        Health::Dirty => "dirty",
                        Health::Missing => "missing",
                        Health::Offline => "offline",
                    }
                    .into(),
                    validation: v.report.map(|r| r.status),
                    active: v.active,
                    dev_running: v.dev_running,
                    title: v.label.as_ref().and_then(|l| l.title.clone()),
                    summary: v.label.as_ref().and_then(|l| l.summary.clone()),
                });
            }
        }
        Ok(out)
    }

    pub fn report(&self, project: Option<&str>, sel: &str) -> Result<Option<Report>> {
        let w = self.resolve(project, sel)?;
        self.state.last_report(w.id)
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

fn check_names(sc: &crate::config::SideCfg) -> Vec<String> {
    sc.validate.iter().map(|c| c.name.clone()).collect()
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
        fx_with(max, "")
    }

    fn fx_with(max: usize, extra: &str) -> Fx {
        fx_top("", max, extra)
    }

    fn fx_top(top: &str, max: usize, extra: &str) -> Fx {
        fx_mode("normal", top, max, extra)
    }

    fn fx_mode(mode: &str, top: &str, max: usize, extra: &str) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        sh(&repo, "git init -q -b main && git -c user.email=a@b -c user.name=t commit -q --allow-empty -m init && git branch a && git branch b && git branch c && git init -q --bare ../origin.git && git remote add origin ../origin.git && git push -q origin --all && mkdir -p node_modules/x && echo 1 > node_modules/x/f && echo node_modules > .git/info/exclude");
        let cfg = Config::parse(&format!(
            "{top}[projects.p]\nmax_worktrees = {max}\nserver_clone = \"{mode}\"\n[projects.p.server]\nrepo_path = {r:?}\nworktree_root = {w:?}\nport_base = 3100\nnode_modules = \"hardlink\"\n{extra}",
            r = repo.to_str().unwrap(),
            w = t.path().join("wt").to_str().unwrap()
        ))
        .unwrap();
        let hub = Hub::new(cfg, &t.path().join("state")).unwrap();
        Fx { _t: t, hub, repo }
    }

    #[test]
    fn oc_overview_jobs_cover_both_sides_and_all_worktrees() {
        let f = fx_top("[opencode.wsl]\nurl = \"http://127.0.0.1:4096\"\n", 3, "");
        let a = f
            .hub
            .create(None, "a", Side::Server, Origin::Agent)
            .unwrap();
        let jobs = f.hub.oc_overview_prepare().unwrap();
        let sides: Vec<_> = jobs.iter().map(|j| (j.side, j.client.is_some())).collect();
        assert_eq!(sides, [(Side::Wsl, true), (Side::Server, false)]);
        assert!(jobs[0].wts.is_empty());
        assert_eq!(jobs[1].wts.len(), 1);
        assert_eq!(jobs[1].wts[0].id, a.worktree.id);
        assert_eq!(jobs[1].wts[0].project, "p");
        assert!(jobs[1].wts[0].managed);
        // no [opencode.server]: reported as not_configured, never an error
        let r = jobs.into_iter().nth(1).unwrap().run();
        assert!(!r.side.configured && !r.side.up);
        assert_eq!(r.side.error, Some(crate::opencode::OvError::NotConfigured));
    }

    #[test]
    fn zellij_layout_and_status_follow_hub_state() {
        let f = fx_top(
            "allowed_hosts = [\"myhost.tailnet-name.ts.net:8796\"]\n",
            3,
            "watch_cmd = \"npx vitest\"\n",
        );
        let a = f
            .hub
            .create(None, "a", Side::Server, Origin::Agent)
            .unwrap();
        let b = f
            .hub
            .create(None, "b", Side::Server, Origin::Agent)
            .unwrap();
        f.hub.use_(None, "b").unwrap();
        // one worktree, default viewer (wsl) -> ssh into the server alias
        let l = f.hub.layout(None, Some("a"), None).unwrap();
        assert_eq!(l.matches("    tab name=").count(), 1);
        assert!(l.contains("tab name=\"a\" focus=true {"));
        assert!(l.contains("\"-t\" \"homelab\""));
        assert!(l.contains("npx vitest"));
        // no [zellij] hub_url: derived from allowed_hosts[0]
        assert!(l.contains("hub_url \"https://myhost.tailnet-name.ts.net:8796\""));
        // all, viewed from the server: local cwd, focus on the active one
        let l = f.hub.layout(None, None, Some(Side::Server)).unwrap();
        assert_eq!(l.matches("    tab name=").count(), 2);
        assert!(l.contains(&format!(
            "tab name=\"b\" cwd={:?} focus=true {{",
            b.worktree.path
        )));
        assert!(l.contains(&format!("tab name=\"a\" cwd={:?} {{", a.worktree.path)));
        assert!(!l.contains("ssh"));
        let st = f.hub.zellij_status().unwrap();
        assert_eq!(st.active, Some(b.worktree.id));
        assert_eq!(st.project.as_deref(), Some("p"));
        let pk = f.hub.picker().unwrap();
        assert_eq!(pk.len(), 2);
        assert!(pk
            .iter()
            .any(|i| i.tab == "b" && i.active && i.health == "clean"));
        assert_eq!(st.max_heavy_jobs, 2);
        let tabs: Vec<_> = st
            .tabs
            .iter()
            .map(|t| (t.tab.as_str(), t.worktree_id))
            .collect();
        assert_eq!(tabs, vec![("a", a.worktree.id), ("b", b.worktree.id)]);
        assert!(st.tabs.iter().all(|t| t.validation.is_none()));
    }

    #[test]
    fn zellij_layouts_need_a_hub_url_source() {
        // no [zellij] hub_url and no allowed_hosts: refuse instead of guessing a host
        let f = fx_with(3, "");
        f.hub
            .create(None, "a", Side::Server, Origin::Agent)
            .unwrap();
        for e in [
            f.hub.layout(None, Some("a"), None).unwrap_err(),
            f.hub.layout_base().unwrap_err(),
        ] {
            let e = e.to_string();
            assert!(e.contains("[zellij] hub_url"), "{e}");
        }
        // explicit [zellij] hub_url alone is enough
        let f = fx_top("[zellij]\nhub_url = \"http://127.0.0.1:8795\"\n", 3, "");
        assert!(f
            .hub
            .layout_base()
            .unwrap()
            .contains("hub_url \"http://127.0.0.1:8795\""));
    }

    #[test]
    fn readonly_guard_blocks_commits_in_worktrees() {
        let f = fx_mode("readonly", "", 3, "");
        assert_eq!(
            f.hub.readonly_guard(None, false).unwrap(),
            GuardState::Missing
        );
        // a relative hooksPath (the old guard) is reported and repaired on create
        sh(
            &f.repo,
            "git config core.hooksPath .git/hub-hooks && git config remote.origin.pushurl DISABLED",
        );
        let a = f
            .hub
            .create(None, "a", Side::Server, Origin::Agent)
            .unwrap();
        assert!(
            a.warnings.iter().any(|w| w.contains("repaired")),
            "{:?}",
            a.warnings
        );
        assert_eq!(f.hub.readonly_guard(None, false).unwrap(), GuardState::Ok);
        let o = LocalExec::default()
            .sh(&format!(
                "cd {} && git -c user.email=a@b -c user.name=t commit -q --allow-empty -m x",
                q(&a.worktree.path)
            ))
            .unwrap();
        assert!(!o.ok(), "commit in a readonly worktree must fail");
        assert!(o.stderr.contains("read-only"), "{}", o.stderr);
    }

    #[test]
    fn normal_clone_commits_and_hooks_run() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        sh(&repo, "git init -q -b main && mkdir -p .husky/_ && echo h > .husky/_/h && echo x > .husky/pre-commit && echo .husky/_ > .gitignore && echo SECRET=1 > .env && echo .env >> .gitignore && git add .gitignore .husky/pre-commit && git -c user.email=a@b -c user.name=t commit -q -m init && git branch a");
        let cfg = Config::parse(&format!(
            "[projects.n]\nserver_clone = \"normal\"\n[projects.n.server]\nrepo_path = {r:?}\nworktree_root = {w:?}\nport_base = 3300\nenv_files = [\".env\", \".env.missing\"]\npost_create = [\"mkdir -p .husky && cp -a {{repo}}/.husky/_ .husky/\", \"echo {{port}} > port.txt\"]\n",
            r = repo.to_str().unwrap(),
            w = t.path().join("wt").to_str().unwrap()
        ))
        .unwrap();
        let hub = Hub::new(cfg, &t.path().join("state")).unwrap();
        let a = hub.create(None, "a", Side::Server, Origin::Agent).unwrap();
        assert!(a.warnings.is_empty(), "{:?}", a.warnings);
        let p = Path::new(&a.worktree.path);
        assert!(p.join(".husky/_/h").exists());
        assert_eq!(
            std::fs::read_to_string(p.join(".env")).unwrap(),
            "SECRET=1\n"
        );
        assert_eq!(
            std::fs::read_to_string(p.join("port.txt")).unwrap().trim(),
            "3300"
        );
        sh(
            p,
            "git -c user.email=a@b -c user.name=t commit -q --allow-empty -m ok",
        );
        assert!(hub.readonly_guard(None, false).is_err());
        assert_eq!(hub.ls(None).unwrap().server_clone, "normal");
    }

    #[test]
    fn active_project_defaults_and_is_remembered() {
        let t = tempfile::tempdir().unwrap();
        let mk = |n: &str| {
            let r = t.path().join(n);
            std::fs::create_dir(&r).unwrap();
            sh(&r, "git init -q -b main && git -c user.email=a@b -c user.name=t commit -q --allow-empty -m i && git branch a && git branch b");
            r
        };
        let (r1, r2) = (mk("one"), mk("two"));
        let cfg = Config::parse(&format!(
            "[projects.one.server]\nrepo_path = {:?}\nworktree_root = {:?}\nport_base = 3100\n[projects.two]\nserver_clone = \"normal\"\n[projects.two.server]\nrepo_path = {:?}\nworktree_root = {:?}\nport_base = 3300\n",
            r1.to_str().unwrap(), t.path().join("w1").to_str().unwrap(),
            r2.to_str().unwrap(), t.path().join("w2").to_str().unwrap()
        ))
        .unwrap();
        let hub = Hub::new(cfg, &t.path().join("state")).unwrap();
        // two projects, none active: must name one
        assert!(hub.ls(None).is_err());
        assert_eq!(hub.focus().unwrap().project, None);
        let a1 = hub
            .create(Some("one"), "a", Side::Server, Origin::Raul)
            .unwrap();
        hub.use_(Some("one"), "a").unwrap();
        assert_eq!(hub.active_project().as_deref(), Some("one"));
        assert_eq!(hub.ls(None).unwrap().project, "one");
        // switch to two: no worktree there yet -> no active worktree
        let f = hub.set_active_project("two").unwrap();
        assert_eq!(f.project.as_deref(), Some("two"));
        assert!(f.active.is_none() && hub.where_().unwrap().is_none());
        assert_eq!(hub.ls(None).unwrap().project, "two");
        let b2 = hub.create(None, "b", Side::Server, Origin::Raul).unwrap();
        assert_eq!(b2.worktree.project, "two");
        hub.use_(None, "b").unwrap();
        // back to one: its last active worktree comes back
        let f = hub.set_active_project("one").unwrap();
        assert_eq!(f.active.unwrap().worktree_id, a1.worktree.id);
        let f = hub.set_active_project("two").unwrap();
        assert_eq!(f.active.unwrap().worktree_id, b2.worktree.id);
        assert!(hub.set_active_project("nope").is_err());
    }

    #[test]
    fn open_on_pc_runs_code_cli_on_wsl_side() {
        let t = tempfile::tempdir().unwrap();
        let fake = t.path().join("code");
        let log = t.path().join("args");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n", log.display()),
        )
        .unwrap();
        sh(t.path(), "chmod +x code");
        let top = format!(
            "wsl_host = \"local\"\npc_code = {:?}\n",
            fake.to_str().unwrap()
        );
        let f = fx_top(&top, 3, "editor_remote = \"ssh-remote+box\"\n");
        let a = f
            .hub
            .create(None, "a", Side::Server, Origin::Agent)
            .unwrap();
        let msg = f.hub.open_on_pc(None, &a.worktree.id.to_string()).unwrap();
        assert!(msg.contains("abierto"), "{msg}");
        let args = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            args,
            format!("--remote\nssh-remote+box\n{}\n", a.worktree.path)
        );
    }

    #[test]
    fn open_on_pc_default_remote_and_missing_cli() {
        let f = fx_top("wsl_host = \"local\"\npc_code = \"/nope/code\"\n", 3, "");
        let a = f
            .hub
            .create(None, "a", Side::Server, Origin::Agent)
            .unwrap();
        let prep = f
            .hub
            .open_on_pc_prepare(None, &a.worktree.id.to_string())
            .unwrap();
        assert_eq!(prep.remote, "ssh-remote+homelab");
        let e = prep.run().unwrap_err();
        assert!(format!("{e:#}").contains("no se encontró VS Code"), "{e:#}");
    }

    #[test]
    fn open_on_pc_offline_is_spanish() {
        let f = fx_top("wsl_host = \"hub-work-no-such-host.invalid\"\n", 3, "");
        let a = f
            .hub
            .create(None, "a", Side::Server, Origin::Agent)
            .unwrap();
        let e = f
            .hub
            .open_on_pc(None, &a.worktree.id.to_string())
            .unwrap_err();
        assert_eq!(format!("{e:#}"), PC_OFFLINE);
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
    fn validate_runs_checks_and_stores_report() {
        let f = fx_with(
            2,
            "validate = [{ name = \"nm\", cmd = \"test -e node_modules/x/f && echo found\" }, { name = \"boom\", cmd = \"seq 1 200; echo err >&2; exit 4\" }]",
        );
        let w = f
            .hub
            .create(None, "a", Side::Server, Origin::Cron)
            .unwrap()
            .worktree;
        assert!(f.hub.report(None, "a").unwrap().is_none());
        let ValidateStart::Run(job) = f.hub.validate_start(None, "a").unwrap() else {
            panic!("expected a free slot")
        };
        // a second run is refused while the first one is pending
        assert!(
            format!("{:#}", f.hub.validate_start(None, "a").err().unwrap()).contains("already")
        );
        let r = job.run().unwrap();
        assert_eq!(r.status, "fail");
        assert_eq!(r.worktree_id, w.id);
        assert!(r.head.is_some() && r.finished_at.is_some());
        assert_eq!(r.checks.len(), 2);
        assert!(r.checks[0].ok && r.checks[0].tail.contains("found"));
        let b = &r.checks[1];
        assert_eq!((b.ok, b.code), (false, 4));
        assert!(b.tail.contains("err") && !b.tail.contains("\n100\n"));
        assert!(b.tail.lines().count() <= TAIL_LINES);
        // visible through ls and report
        let l = f.hub.ls(None).unwrap();
        assert!(l.worktrees[0].can_validate);
        assert_eq!(l.worktrees[0].report.as_ref().unwrap().id, r.id);
        assert_eq!(f.hub.report(None, "a").unwrap().unwrap().status, "fail");
    }

    #[test]
    fn validate_queues_when_heavy_slots_are_full() {
        let mut f = fx_with(
            3,
            "validate = [{ name = \"t\", cmd = \"cat /dev/null > /dev/null\" }]",
        );
        f.hub.cfg.max_heavy_jobs = 1;
        for b in ["a", "b", "c"] {
            f.hub.create(None, b, Side::Server, Origin::Agent).unwrap();
        }
        let ValidateStart::Run(ja) = f.hub.validate_start(None, "a").unwrap() else {
            panic!()
        };
        let ValidateStart::Queued { position, .. } = f.hub.validate_start(None, "b").unwrap()
        else {
            panic!("b should queue")
        };
        assert_eq!(position, 1);
        let ValidateStart::Queued { position, .. } = f.hub.validate_start(None, "c").unwrap()
        else {
            panic!()
        };
        assert_eq!(position, 2);
        // queued counts as in-progress for the same worktree
        assert!(f.hub.validate_start(None, "b").is_err());
        assert_eq!(f.hub.report(None, "b").unwrap().unwrap().status, "queued");
        // no slot while a runs
        assert!(f.hub.next_queued().unwrap().is_none());
        assert_eq!(ja.run().unwrap().status, "ok");
        let jb = f.hub.next_queued().unwrap().expect("b promoted");
        assert_eq!(f.hub.report(None, "b").unwrap().unwrap().status, "running");
        assert_eq!(f.hub.state.queued().unwrap()[0].queue_position, Some(1));
        let r = jb.run().unwrap();
        assert_eq!(r.status, "ok");
        // live log captured the check output header
        assert!(f.hub.report_log(r.id, 10).unwrap().contains("== t =="));
        assert!(f.hub.next_queued().unwrap().is_some());
    }

    #[test]
    fn validate_needs_checks() {
        let f = fx(2);
        f.hub.create(None, "a", Side::Server, Origin::Raul).unwrap();
        assert!(format!("{:#}", f.hub.validate(None, "a").unwrap_err()).contains("no `validate`"));
    }

    /// server clone + a separate "wsl" clone (run locally via wsl_host = "local"),
    /// both cloned from the same bare origin.
    struct Px {
        _t: tempfile::TempDir,
        hub: Hub,
        origin: PathBuf,
        wsl: PathBuf,
    }

    fn px() -> Px {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let seed = root.join("seed");
        std::fs::create_dir(&seed).unwrap();
        sh(&seed, "git init -q -b main && printf '{\\n  \\\"v\\\": 1\\n}\\n' > package.json && printf 'a\\nb\\nc\\n' > notes.txt && git add . && git -c user.email=a@b -c user.name=t commit -q -m init && git init -q --bare -b main ../origin.git && git remote add origin ../origin.git && git push -q origin main");
        sh(
            root,
            "git clone -q origin.git server && git clone -q origin.git wsl",
        );
        let cfg = Config::parse(&format!(
            "wsl_host = \"local\"\n[projects.p]\nmax_worktrees = 4\nserver_clone = \"normal\"\n[projects.p.server]\nrepo_path = {s:?}\nworktree_root = {sw:?}\nport_base = 3200\nupdate = true\n[projects.p.wsl]\nrepo_path = {w:?}\nworktree_root = {ww:?}\nport_base = 3100\n",
            s = root.join("server").to_str().unwrap(),
            sw = root.join("swt").to_str().unwrap(),
            w = root.join("wsl").to_str().unwrap(),
            ww = root.join("wwt").to_str().unwrap(),
        ))
        .unwrap();
        let hub = Hub::new(cfg, &root.join("state")).unwrap();
        Px {
            origin: root.join("origin.git"),
            wsl: root.join("wsl"),
            _t: t,
            hub,
        }
    }

    fn cron_change(x: &Px, branch: &str) -> Worktree {
        let w = x
            .hub
            .create_from(
                None,
                branch,
                Side::Server,
                Origin::Cron,
                Some("origin/main"),
            )
            .unwrap()
            .worktree;
        assert_eq!(w.origin, Origin::Cron);
        sh(
            Path::new(&w.path),
            "sed -i 's/\"v\": 1/\"v\": 2/' package.json && echo new > untracked.txt",
        );
        w
    }

    #[test]
    fn capture_stores_tracked_diff() {
        let x = px();
        let w = cron_change(&x, "rh/deps/bump-1");
        let c = x.hub.capture(None, "rh/deps/bump-1").unwrap();
        assert_eq!(c.files, vec!["package.json".to_string()]);
        assert_eq!((c.insertions, c.deletions), (1, 1));
        assert_eq!(c.base.len(), 40);
        let d = x.hub.changeset_diff(c.id).unwrap();
        assert!(d.contains("+  \"v\": 2") && !d.contains("untracked"));
        let l = x.hub.ls(None).unwrap();
        assert_eq!(l.worktrees[0].changeset.as_ref().unwrap().id, c.id);
        assert_eq!(
            x.hub
                .changeset(None, &w.id.to_string())
                .unwrap()
                .unwrap()
                .id,
            c.id
        );
        // clean worktree → nothing to capture
        let w2 = x
            .hub
            .create_from(
                None,
                "rh/deps/clean",
                Side::Server,
                Origin::Cron,
                Some("origin/main"),
            )
            .unwrap()
            .worktree;
        assert!(
            format!("{:#}", x.hub.capture(None, &w2.id.to_string()).unwrap_err())
                .contains("no changes")
        );
    }

    #[test]
    fn promote_recreates_branch_uncommitted_on_wsl() {
        let x = px();
        let w = cron_change(&x, "rh/deps/bump-2");
        x.hub.capture(None, &w.id.to_string()).unwrap();
        let main_sha = |r: &Path| {
            String::from_utf8(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(r)
                    .args(["rev-parse", "main"])
                    .output()
                    .unwrap()
                    .stdout,
            )
            .unwrap()
        };
        let wsl_head_before = main_sha(&x.wsl);
        let p = x.hub.promote(None, &w.id.to_string(), false).unwrap();
        assert_eq!(p.started_from, "main");
        assert_eq!(p.worktree.side, Side::Wsl);
        assert_eq!(p.worktree.branch.as_deref(), Some("rh/deps/bump-2"));
        assert_eq!(p.changeset.promoted_to, Some(p.worktree.id));
        let wp = Path::new(&p.worktree.path);
        assert!(std::fs::read_to_string(wp.join("package.json"))
            .unwrap()
            .contains("\"v\": 2"));
        // uncommitted and unstaged; WSL main untouched; no fetch (no origin/rh/* refs)
        sh(wp, "test \"$(git status --porcelain)\" = ' M package.json'");
        sh(
            wp,
            "test \"$(git rev-parse HEAD)\" = \"$(git rev-parse main)\"",
        );
        assert_eq!(
            std::fs::read_to_string(x.wsl.join(".git/refs/heads/main")).unwrap(),
            wsl_head_before
        );
        // second promotion refused
        assert!(format!(
            "{:#}",
            x.hub.promote(None, &w.id.to_string(), false).unwrap_err()
        )
        .contains("already promoted"));
    }

    #[test]
    fn promote_refuses_when_wsl_main_is_behind_or_branch_exists() {
        let x = px();
        // origin moves ahead; the server fetches, WSL does not
        let up = x.origin.parent().unwrap().join("up");
        sh(x.origin.parent().unwrap(), "git clone -q origin.git up");
        sh(&up, "echo d >> notes.txt && git -c user.email=a@b -c user.name=t commit -qam more && git push -q origin main");
        let srv = x.origin.parent().unwrap().join("server");
        sh(&srv, "git fetch -q origin main");
        let w = cron_change(&x, "rh/deps/bump-3");
        x.hub.capture(None, &w.id.to_string()).unwrap();
        let e = format!(
            "{:#}",
            x.hub.promote(None, &w.id.to_string(), false).unwrap_err()
        );
        assert!(e.contains("detrás") && e.contains("fetch"), "{e}");
        // --at-base cannot help when the commit is missing in WSL
        assert!(x.hub.promote(None, &w.id.to_string(), true).is_err());
        assert!(!x.wsl.parent().unwrap().join("wwt/rh-deps-bump-3").exists());
        // the base exists in WSL (Raul fetched but did not merge main) → --at-base works
        sh(&x.wsl, "git fetch -q origin");
        let e = format!(
            "{:#}",
            x.hub.promote(None, &w.id.to_string(), false).unwrap_err()
        );
        assert!(e.contains("--at-base"), "{e}");
        let p = x.hub.promote(None, &w.id.to_string(), true).unwrap();
        assert_eq!(p.started_from.len(), 40);
        // existing branch in WSL → refused
        let w4 = cron_change(&x, "rh/deps/bump-4");
        x.hub.capture(None, &w4.id.to_string()).unwrap();
        sh(&x.wsl, "git branch rh/deps/bump-4");
        assert!(format!(
            "{:#}",
            x.hub.promote(None, &w4.id.to_string(), true).unwrap_err()
        )
        .contains("already exists"));
    }

    #[test]
    fn promote_job_runs_detached_and_records_status() {
        let x = px();
        let w = cron_change(&x, "rh/deps/bump-5");
        let c = x.hub.capture(None, &w.id.to_string()).unwrap();
        let job = x.hub.promote_start(None, &w.id.to_string(), false).unwrap();
        // running + counted as a heavy job; a second start is refused
        let cs = x.hub.state.changeset(c.id).unwrap().unwrap();
        assert_eq!(cs.promote_status.as_deref(), Some("running"));
        assert_eq!(x.hub.heavy_running().unwrap(), 1);
        assert!(format!(
            "{:#}",
            x.hub
                .promote_start(None, &w.id.to_string(), false)
                .err()
                .unwrap()
        )
        .contains("already being promoted"));
        let snap = x.hub.activity_snapshot().unwrap();
        assert!(snap.running.iter().any(|i| i.kind == "promote"));
        let p = std::thread::spawn(move || job.run())
            .join()
            .unwrap()
            .unwrap();
        let cs = x.hub.state.changeset(c.id).unwrap().unwrap();
        assert_eq!(cs.promote_status.as_deref(), Some("ok"));
        assert_eq!(cs.promoted_to, Some(p.worktree.id));
        assert_eq!(x.hub.heavy_running().unwrap(), 0);
        let snap = x.hub.activity_snapshot().unwrap();
        let it = snap.recent.iter().find(|i| i.kind == "promote").unwrap();
        assert_eq!(it.status, "ok");
        assert!(it.duration_ms.is_some());
    }

    #[test]
    fn promote_failure_is_recorded_and_retryable() {
        let x = px();
        let up = x.origin.parent().unwrap().join("up");
        sh(x.origin.parent().unwrap(), "git clone -q origin.git up");
        sh(&up, "echo d >> notes.txt && git -c user.email=a@b -c user.name=t commit -qam more && git push -q origin main");
        sh(
            &x.origin.parent().unwrap().join("server"),
            "git fetch -q origin main",
        );
        let w = cron_change(&x, "rh/deps/bump-6");
        let c = x.hub.capture(None, &w.id.to_string()).unwrap();
        assert!(x.hub.promote(None, &w.id.to_string(), false).is_err());
        let cs = x.hub.state.changeset(c.id).unwrap().unwrap();
        assert_eq!(cs.promote_status.as_deref(), Some("fail"));
        assert!(cs.promote_message.unwrap().contains("Actualizar main"));
        // WSL main updated → retry works
        sh(&x.wsl, "git pull -q --ff-only origin main");
        x.hub.promote(None, &w.id.to_string(), false).unwrap();
    }

    #[test]
    fn capture_prunes_old_change_sets_but_keeps_pending() {
        let x = px();
        let w = cron_change(&x, "rh/deps/bump-7");
        // three captures of a worktree that is later removed
        let mut ids = vec![];
        for i in 0..3 {
            sh(Path::new(&w.path), &format!("echo {i} >> notes.txt"));
            ids.push(x.hub.capture(None, &w.id.to_string()).unwrap());
        }
        x.hub.state.delete(w.id).unwrap();
        assert_eq!(x.hub.cfg.changesets_keep, 20);
        let mut hub = x.hub;
        hub.cfg.changesets_keep = 1;
        let gone = hub.prune_changesets().unwrap();
        assert_eq!(gone, vec![ids[0].id, ids[1].id]);
        assert!(!Path::new(&ids[0].patch_path).exists());
        assert!(Path::new(&ids[2].patch_path).exists());
    }

    #[test]
    fn removed_worktree_change_set_never_leaks_into_a_new_one() {
        let x = px();
        let a = cron_change(&x, "rh/deps/old-sim");
        let old = x.hub.capture(None, &a.id.to_string()).unwrap();
        x.hub.rm(None, &a.id.to_string(), true, true).unwrap();
        let b = cron_change(&x, "rh/deps/new-cron");
        assert_ne!(b.id, a.id, "worktree id reused");
        assert!(x.hub.changeset(None, &b.id.to_string()).unwrap().is_none());
        let l = x.hub.ls(None).unwrap();
        let e = l.worktrees.iter().find(|e| e.wt.id == b.id).unwrap();
        assert!(e.changeset.is_none() && e.report.is_none());
        let new = x.hub.capture(None, &b.id.to_string()).unwrap();
        let shown = x.hub.changeset(None, &b.id.to_string()).unwrap().unwrap();
        assert_eq!(
            (shown.id, shown.branch.as_deref()),
            (new.id, Some("rh/deps/new-cron"))
        );
        assert!(Path::new(&old.patch_path).exists(), "old patch kept");
    }

    #[test]
    fn labels_manual_in_ls_and_ai_jobs() {
        let mut f = fx(5);
        let b = f.hub.create(None, "b", Side::Server, Origin::Raul).unwrap();
        let id = b.worktree.id.to_string();
        f.hub.cfg.ai = crate::ai::AiCfg {
            enabled: true,
            url: "http://127.0.0.1:9".into(),
            timeout_s: 3,
            ..Default::default()
        };
        let jobs = f.hub.label_jobs().unwrap();
        let j = jobs.iter().find(|j| j.key == "b").unwrap();
        let (head, res) = j.run(&f.hub.cfg.ai).unwrap().unwrap();
        assert!(res.is_err(), "ollama down → error, no hang");
        f.hub
            .state
            .label_ai_set("p", "b", &head, "Título IA", "resumen", "m", 5)
            .unwrap();
        // same head → nothing to do
        let j = f
            .hub
            .label_jobs()
            .unwrap()
            .into_iter()
            .find(|j| j.key == "b")
            .unwrap();
        assert!(j.run(&f.hub.cfg.ai).unwrap().is_none());
        let lab = |f: &Fx| {
            f.hub
                .ls(None)
                .unwrap()
                .worktrees
                .into_iter()
                .find(|v| v.wt.id == b.worktree.id)
                .unwrap()
                .label
                .unwrap()
        };
        assert_eq!(
            (lab(&f).title.unwrap(), lab(&f).source.unwrap()),
            ("Título IA".into(), "ai".into())
        );
        f.hub.set_label(None, &id, Some(" Mío "), None).unwrap();
        let l = lab(&f);
        assert_eq!(
            (
                l.title.as_deref(),
                l.summary.as_deref(),
                l.source.as_deref()
            ),
            (Some("Mío"), Some("resumen"), Some("manual"))
        );
        f.hub.set_label(None, &id, None, None).unwrap();
        assert_eq!(lab(&f).source.as_deref(), Some("ai"));
        f.hub.regen_label(None, &id).unwrap();
        let j = f
            .hub
            .label_jobs()
            .unwrap()
            .into_iter()
            .find(|j| j.key == "b")
            .unwrap();
        assert!(j.ai_head.is_none());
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
