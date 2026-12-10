//! Activity monitor: hook-reported runs, process scanning (server + WSL),
//! optional containment into the heavy-job slice, and the merged snapshot.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use crate::activity::{cd_targets, classify, inside, parse_scan, progress, scan_script, Proc};
use crate::exec::{q, Exec, ExecError};
use crate::hub::Hub;
use crate::model::{Activity, ChangeSet, Report, Side, Worktree};
use crate::state::{now, NewActivity, STALE_SECS};

/// A background hook activity is closed once the scanner stops seeing it for this long.
pub const BG_GRACE_SECS: i64 = 20;

#[derive(Debug, Deserialize)]
pub struct HookStart {
    pub key: String,
    pub command: String,
    /// working directory of the call (terminal `workdir` / process cwd)
    pub cwd: Option<String>,
    pub who: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HookEnd {
    pub key: String,
    pub exit_code: Option<i32>,
    pub tail: Option<String>,
    /// the tool call returned but the process keeps running (terminal background=true)
    #[serde(default)]
    pub background: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct Root {
    pub worktree_id: i64,
    pub side: Side,
    pub path: String,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct SliceUsage {
    pub side: Option<Side>,
    pub slice: String,
    pub memory_current: Option<u64>,
    pub memory_max: Option<u64>,
    pub memory_high: Option<u64>,
    pub cpu_usage_nsec: Option<u64>,
    pub tasks: Option<u64>,
    /// filled by the server from two samples
    pub cpu_percent: Option<f64>,
}

/// One heavy-process group found on a side: (worktree, kind) → oldest pid.
#[derive(Debug, Clone)]
pub struct Group {
    pub worktree_id: i64,
    pub kind: &'static str,
    pub oldest: Proc,
    pub pids: Vec<u32>,
    pub contained: bool,
}

pub struct SidePlan {
    side: Side,
    exec: Box<dyn Exec>,
    roots: Vec<Root>,
    contain: bool,
    slice: String,
    memory_max: Option<String>,
}

/// Everything a scan needs, built under the hub lock and run without it.
pub struct ScanPlan {
    sides: Vec<SidePlan>,
}

pub struct SideScan {
    pub side: Side,
    pub offline: bool,
    pub groups: Vec<Group>,
    pub slice: Option<SliceUsage>,
}

pub struct ScanResult {
    pub sides: Vec<SideScan>,
}

#[derive(Debug, Serialize, Clone)]
pub struct Item {
    pub key: String,
    /// validate | promote | tsc | lint | test | build | install
    pub kind: String,
    /// hub (validation run by the hub) | hook (Hermes plugin) | scan (process scanner)
    pub source: String,
    pub who: Option<String>,
    pub command: String,
    pub worktree_id: i64,
    pub project: Option<String>,
    pub branch: Option<String>,
    pub side: Option<Side>,
    /// queued | running | done | lost | ok | fail | interrupted
    pub status: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub elapsed_ms: u64,
    /// wall time of a finished run (None while running)
    pub duration_ms: Option<u64>,
    pub expected_ms: Option<u64>,
    pub progress: Option<f64>,
    pub exit_code: Option<i32>,
    pub tail: Option<String>,
    /// full live output is available (GET /api/activity/reports/{id}/log)
    pub live_log: bool,
    pub queue_position: Option<usize>,
    pub report_id: Option<i64>,
    pub current: Option<String>,
    pub checks_done: Option<usize>,
    pub checks_total: Option<usize>,
    pub contained: bool,
    pub background: bool,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub running: Vec<Item>,
    pub queued: Vec<Item>,
    pub recent: Vec<Item>,
    pub heavy_running: usize,
    pub max_heavy_jobs: usize,
    pub offline: Vec<Side>,
    pub slices: Vec<SliceUsage>,
    pub scanned_at: Option<i64>,
}

/// "8G" / "512M" / "100%" / bytes → bytes (for D-Bus MemoryMax).
pub fn bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    let (n, m) = match s.chars().last()? {
        'K' | 'k' => (&s[..s.len() - 1], 1u64 << 10),
        'M' | 'm' => (&s[..s.len() - 1], 1 << 20),
        'G' | 'g' => (&s[..s.len() - 1], 1 << 30),
        'T' | 't' => (&s[..s.len() - 1], 1 << 40),
        _ => (s, 1),
    };
    n.trim().parse::<f64>().ok().map(|v| (v * m as f64) as u64)
}

/// Group classified processes by (worktree, kind); oldest pid identifies the run.
pub fn group(procs: &[Proc], roots: &[Root]) -> Vec<Group> {
    let mut m: HashMap<(i64, &'static str), Group> = HashMap::new();
    for p in procs {
        let Some(kind) = classify(&p.cmdline) else {
            continue;
        };
        // most specific root wins (nested worktrees)
        let Some(r) = roots
            .iter()
            .filter(|r| inside(&p.cwd, &r.path))
            .max_by_key(|r| r.path.len())
        else {
            continue;
        };
        let g = m.entry((r.worktree_id, kind)).or_insert_with(|| Group {
            worktree_id: r.worktree_id,
            kind,
            oldest: p.clone(),
            pids: vec![],
            contained: false,
        });
        g.pids.push(p.pid);
        if p.elapsed_s > g.oldest.elapsed_s
            || (p.elapsed_s == g.oldest.elapsed_s && p.pid < g.oldest.pid)
        {
            g.oldest = p.clone();
        }
    }
    // label with the most specific process: skip shell wrappers when possible
    for g in m.values_mut() {
        let shell = |c: &str| {
            let b = c.split_whitespace().next().unwrap_or("");
            matches!(
                b.rsplit('/').next().unwrap_or(b),
                "sh" | "bash" | "zsh" | "dash"
            )
        };
        if shell(&g.oldest.cmdline) {
            if let Some(p) = procs
                .iter()
                .filter(|p| g.pids.contains(&p.pid) && !shell(&p.cmdline))
                .max_by_key(|p| p.elapsed_s)
            {
                g.oldest = Proc {
                    pid: g.oldest.pid,
                    ..p.clone()
                };
            }
        }
    }
    let mut v: Vec<Group> = m.into_values().collect();
    v.sort_by_key(|g| (g.worktree_id, g.kind));
    v
}

fn slice_script(slice: &str) -> String {
    format!(
        "systemctl --user show {s} -p MemoryCurrent -p MemoryMax -p MemoryHigh -p CPUUsageNSec -p TasksCurrent 2>/dev/null || true",
        s = q(slice)
    )
}

fn parse_slice(side: Side, slice: &str, out: &str) -> SliceUsage {
    let mut u = SliceUsage {
        side: Some(side),
        slice: slice.to_string(),
        ..Default::default()
    };
    for l in out.lines() {
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        let n = v.trim().parse::<u64>().ok().filter(|n| *n < u64::MAX / 2);
        match k {
            "MemoryCurrent" => u.memory_current = n,
            "MemoryMax" => u.memory_max = n,
            "MemoryHigh" => u.memory_high = n,
            "CPUUsageNSec" => u.cpu_usage_nsec = n,
            "TasksCurrent" => u.tasks = n,
            _ => {}
        }
    }
    u
}

/// Move `pids` (only this user's systemd-managed processes) into a transient
/// scope of the slice. Prints `<pid> in|no` per pid; never fails the scan.
fn contain_script(pids: &[u32], slice: &str, memory_max: Option<u64>) -> String {
    let list = pids
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let (np, mm) = match memory_max {
        Some(b) => (3, format!(" MemoryMax t {b}")),
        None => (2, String::new()),
    };
    format!(
        "u=$(id -u); ok=(); for p in {list}; do cg=$(cat /proc/$p/cgroup 2>/dev/null) || continue; \
           case \"$cg\" in *{sl}*) echo \"$p in\";; *\"/user@$u.service/\"*) [ \"$(stat -c %u /proc/$p)\" = \"$u\" ] && ok+=($p) || echo \"$p no\";; *) echo \"$p no\";; esac; done; \
         if [ ${{#ok[@]}} -gt 0 ]; then \
           if busctl --user call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager StartTransientUnit \
              'ssa(sv)a(sa(sv))' \"hub-ext-${{ok[0]}}-$RANDOM.scope\" fail {np} PIDs au ${{#ok[@]}} ${{ok[@]}} Slice s {sl}{mm} 0 >/dev/null 2>&1; \
           then for p in ${{ok[@]}}; do echo \"$p in\"; done; else for p in ${{ok[@]}}; do echo \"$p no\"; done; fi; fi; true",
        sl = q(slice)
    )
}

impl ScanPlan {
    /// Drop a side (e.g. WSL while it is known to be offline).
    pub fn without(mut self, side: Side) -> Self {
        self.sides.retain(|s| s.side != side);
        self
    }

    /// Run the scans (one round-trip per side), contain where configured.
    pub fn run(self) -> ScanResult {
        let mut sides = vec![];
        for sp in self.sides {
            let paths: Vec<String> = {
                let mut v: Vec<String> = sp.roots.iter().map(|r| r.path.clone()).collect();
                v.sort();
                v.dedup();
                v
            };
            let script = format!(
                "{}\necho @@SLICE@@\n{}",
                scan_script(&paths),
                slice_script(&sp.slice)
            );
            let out = match sp.exec.sh(&script) {
                Ok(o) => o.stdout,
                Err(ExecError::Offline(_)) => {
                    sides.push(SideScan {
                        side: sp.side,
                        offline: true,
                        groups: vec![],
                        slice: None,
                    });
                    continue;
                }
                Err(_) => String::new(),
            };
            let (procs, slice) = out.split_once("@@SLICE@@").unwrap_or((&out, ""));
            let mut groups = group(&parse_scan(procs), &sp.roots);
            let all: Vec<u32> = groups.iter().flat_map(|g| g.pids.clone()).collect();
            if !all.is_empty() {
                // already inside the slice? (cheap check even when not containing)
                let script = if sp.contain {
                    contain_script(&all, &sp.slice, sp.memory_max.as_deref().and_then(bytes))
                } else {
                    format!(
                        "for p in {}; do grep -q {} /proc/$p/cgroup 2>/dev/null && echo \"$p in\"; done; true",
                        all.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(" "),
                        q(&sp.slice)
                    )
                };
                if let Ok(o) = sp.exec.sh(&script) {
                    let inn: HashSet<u32> = o
                        .stdout
                        .lines()
                        .filter_map(|l| l.strip_suffix(" in")?.trim().parse().ok())
                        .collect();
                    for g in &mut groups {
                        g.contained = inn.contains(&g.oldest.pid);
                    }
                }
            }
            sides.push(SideScan {
                side: sp.side,
                offline: false,
                groups,
                slice: Some(parse_slice(sp.side, &sp.slice, slice)),
            });
        }
        ScanResult { sides }
    }
}

impl Hub {
    fn all_worktrees(&self) -> Result<Vec<Worktree>> {
        let mut v = vec![];
        for p in self.cfg.projects.keys() {
            v.extend(self.state.list(p)?);
        }
        Ok(v)
    }

    /// Every known worktree path (managed + externos), for hooks and scanner.
    pub fn roots(&self) -> Result<Vec<Root>> {
        Ok(self
            .all_worktrees()?
            .into_iter()
            .map(|w| Root {
                worktree_id: w.id,
                side: w.side,
                path: w.path,
            })
            .collect())
    }

    fn resolve_dir(&self, side: Side, dir: &str) -> Result<Option<Worktree>> {
        Ok(self
            .all_worktrees()?
            .into_iter()
            .filter(|w| w.side == side && inside(dir, &w.path))
            .max_by_key(|w| w.path.len()))
    }

    /// Hook start: records the run if it is a heavy check inside a known worktree.
    pub fn hook_start(&self, h: HookStart) -> Result<Option<i64>> {
        let Some(kind) = classify(&h.command) else {
            return Ok(None);
        };
        let mut cands: Vec<(Side, String)> = vec![];
        let base = h.cwd.clone().unwrap_or_default();
        for (wsl, p) in cd_targets(&h.command, &self.cfg.wsl_host) {
            let abs = if p.starts_with('/') || p.starts_with('~') || wsl {
                p
            } else {
                format!("{}/{p}", base.trim_end_matches('/'))
            };
            cands.push((if wsl { Side::Wsl } else { Side::Server }, abs));
        }
        if let Some(c) = &h.cwd {
            cands.insert(0, (Side::Server, c.clone()));
        }
        let mut wt = None;
        for (side, p) in cands.iter().rev() {
            if let Some(w) = self.resolve_dir(*side, p)? {
                wt = Some(w);
                break;
            }
        }
        let Some(w) = wt else { return Ok(None) };
        let id = self.state.activity_upsert(NewActivity {
            key: &format!("hook:{}", h.key),
            worktree_id: w.id,
            kind,
            source: "hook",
            who: h.who.as_deref(),
            command: &h.command,
            background: false,
            started_at: now(),
        })?;
        Ok(Some(id))
    }

    pub fn hook_end(&self, h: HookEnd) -> Result<bool> {
        let Some(a) = self.state.activity_by_key(&format!("hook:{}", h.key))? else {
            return Ok(false);
        };
        if h.background {
            self.state.activity_background(a.id)?;
        } else {
            let tail = h.tail.as_deref().map(tail_lines);
            self.state
                .activity_finish(a.id, "done", h.exit_code, tail.as_deref())?;
        }
        Ok(true)
    }

    pub fn scan_plan(&self) -> Result<ScanPlan> {
        let roots = self.roots()?;
        let mut sides = vec![];
        for side in Side::ALL {
            let r: Vec<Root> = roots.iter().filter(|r| r.side == side).cloned().collect();
            if r.is_empty() {
                continue;
            }
            // containment/slice settings: first project side config that has limits
            let sc = self
                .cfg
                .projects
                .values()
                .filter_map(|p| p.side(side))
                .find(|s| s.limits.is_some());
            let lim = sc.and_then(|s| s.limits.clone());
            sides.push(SidePlan {
                side,
                exec: self.exec(side),
                roots: r,
                contain: sc.is_some_and(|s| s.contain_external),
                slice: lim
                    .as_ref()
                    .map(|l| l.slice.clone())
                    .unwrap_or_else(|| "hub-heavy.slice".into()),
                memory_max: lim.and_then(|l| l.memory_max),
            });
        }
        Ok(ScanPlan { sides })
    }

    /// Merge a scan into the activity table (dedupe with hooks + hub validations).
    pub fn apply_scan(&self, r: &ScanResult) -> Result<()> {
        let t = now();
        let wts: HashMap<i64, Worktree> = self
            .all_worktrees()?
            .into_iter()
            .map(|w| (w.id, w))
            .collect();
        let validating: HashSet<i64> = self
            .state
            .running_reports()?
            .iter()
            .map(|r| r.worktree_id)
            .collect();
        let running = self.state.activities_running()?;
        for s in &r.sides {
            if s.offline {
                continue;
            }
            let mut seen: HashSet<String> = HashSet::new();
            for g in &s.groups {
                if validating.contains(&g.worktree_id) {
                    continue; // the hub's own validation processes
                }
                if let Some(h) = running.iter().find(|a| {
                    a.source == "hook" && a.worktree_id == g.worktree_id && a.kind == g.kind
                }) {
                    self.state.activity_touch(h.id)?;
                    self.state.activity_contained(h.id, g.contained)?;
                    continue;
                }
                let key = format!("scan:{}:{}", s.side, g.oldest.pid);
                let id = self.state.activity_upsert(NewActivity {
                    key: &key,
                    worktree_id: g.worktree_id,
                    kind: g.kind,
                    source: "scan",
                    who: None,
                    command: &g.oldest.cmdline,
                    background: true,
                    started_at: t - g.oldest.elapsed_s,
                })?;
                self.state.activity_contained(id, g.contained)?;
                seen.insert(key);
            }
            for a in &running {
                let side = wts.get(&a.worktree_id).map(|w| w.side);
                if side != Some(s.side) {
                    continue;
                }
                let gone_scan = a.source == "scan" && !seen.contains(&a.key);
                let gone_bg = a.source == "hook"
                    && a.background
                    && self
                        .state
                        .activity_by_key(&a.key)?
                        .is_some_and(|x| t - x.last_seen > BG_GRACE_SECS);
                if gone_scan || gone_bg {
                    self.state.activity_finish(a.id, "done", None, None)?;
                }
            }
        }
        // hooks whose end never arrived
        for a in &running {
            if a.source == "hook" && t - a.started_at > STALE_SECS {
                self.state.activity_finish(a.id, "lost", None, None)?;
            }
            if !wts.contains_key(&a.worktree_id) {
                self.state.activity_finish(a.id, "lost", None, None)?;
            }
        }
        Ok(())
    }

    pub fn activity_snapshot(&self) -> Result<Snapshot> {
        let t = now();
        let wts: HashMap<i64, Worktree> = self
            .all_worktrees()?
            .into_iter()
            .map(|w| (w.id, w))
            .collect();
        let mut hist: HashMap<String, HashMap<String, u64>> = HashMap::new();
        let mut h = |project: &str| -> HashMap<String, u64> {
            hist.entry(project.to_string())
                .or_insert_with(|| self.state.check_history(project).unwrap_or_default())
                .clone()
        };
        let mut running = vec![];
        for r in self.state.running_reports()? {
            running.push(self.report_item(&r, wts.get(&r.worktree_id), &mut h, t));
        }
        for a in self.state.activities_running()? {
            running.push(activity_item(&a, wts.get(&a.worktree_id), &mut h, t));
        }
        for c in self.state.promotes_running()? {
            running.push(promote_item(&c, wts.get(&c.worktree_id), t));
        }
        let queued: Vec<Item> = self
            .state
            .queued()?
            .iter()
            .map(|r| self.report_item(r, wts.get(&r.worktree_id), &mut h, t))
            .collect();
        let mut recent: Vec<Item> = self
            .state
            .activities_recent(15)?
            .iter()
            .map(|a| activity_item(a, wts.get(&a.worktree_id), &mut h, t))
            .collect();
        for r in self.state.reports_recent(10)? {
            recent.push(self.report_item(&r, wts.get(&r.worktree_id), &mut h, t));
        }
        for c in self.state.promotes_recent(5)? {
            recent.push(promote_item(&c, wts.get(&c.worktree_id), t));
        }
        recent.sort_by_key(|i| std::cmp::Reverse(i.finished_at.unwrap_or(i.started_at)));
        recent.truncate(15);
        Ok(Snapshot {
            running,
            queued,
            recent,
            heavy_running: self.heavy_running()?,
            max_heavy_jobs: self.cfg.max_heavy_jobs,
            offline: vec![],
            slices: vec![],
            scanned_at: None,
        })
    }

    fn report_item(
        &self,
        r: &Report,
        w: Option<&Worktree>,
        h: &mut impl FnMut(&str) -> HashMap<String, u64>,
        t: i64,
    ) -> Item {
        let sc = w.and_then(|w| self.cfg.projects.get(&w.project)?.side(w.side));
        let names = report_checks(r, sc);
        let hist = w.map(|w| h(&w.project)).unwrap_or_default();
        let expected = (!names.is_empty() && names.iter().all(|n| hist.contains_key(n)))
            .then(|| names.iter().map(|n| hist[n]).sum::<u64>());
        let fin = r.finished_at;
        let elapsed = (fin.unwrap_or(t) - r.started_at).max(0) as u64 * 1000;
        let run = r.status == "running";
        Item {
            key: format!("report:{}", r.id),
            kind: "validate".into(),
            source: "hub".into(),
            who: None,
            command: names.join(" → "),
            worktree_id: r.worktree_id,
            project: w.map(|w| w.project.clone()),
            branch: w.and_then(|w| w.branch.clone()),
            side: w.map(|w| w.side),
            status: r.status.clone(),
            started_at: r.started_at,
            finished_at: fin,
            elapsed_ms: if r.status == "queued" { 0 } else { elapsed },
            duration_ms: (fin.is_some() && !run && r.status != "queued").then_some(elapsed),
            expected_ms: expected,
            progress: if run {
                progress(elapsed, expected)
            } else {
                None
            },
            exit_code: None,
            tail: r
                .checks
                .iter()
                .rfind(|c| !c.ok)
                .or(r.checks.last())
                .map(|c| tail_lines(&c.tail)),
            live_log: run,
            queue_position: r.queue_position,
            report_id: Some(r.id),
            current: if run { r.current.clone() } else { None },
            checks_done: Some(r.checks.len()),
            checks_total: Some(names.len()),
            contained: sc.is_some_and(|s| s.limits.is_some()),
            background: true,
        }
    }
}

/// Check names of a report: the list frozen at start; old rows fall back to the
/// stored results once finished, else to the current config (still running).
fn report_checks(r: &Report, sc: Option<&crate::config::SideCfg>) -> Vec<String> {
    if let Some(p) = &r.planned {
        return p.clone();
    }
    let stored = || r.checks.iter().map(|c| c.name.clone()).collect();
    if r.finished_at.is_some() && r.status != "running" && r.status != "queued" {
        return stored();
    }
    sc.map(|s| s.validate.iter().map(|c| c.name.clone()).collect())
        .unwrap_or_else(stored)
}

/// "Promover a WSL" run as an activity item (key `promote:<changeset>`).
fn promote_item(c: &ChangeSet, w: Option<&Worktree>, t: i64) -> Item {
    let start = c.promote_started.unwrap_or(c.created_at);
    let run = c.promote_status.as_deref() == Some("running");
    let elapsed = (c.promote_finished.unwrap_or(t) - start).max(0) as u64 * 1000;
    Item {
        key: format!("promote:{}", c.id),
        kind: "promote".into(),
        source: "hub".into(),
        who: None,
        command: format!("Promover a WSL · {}", c.branch.as_deref().unwrap_or("?")),
        worktree_id: c.worktree_id,
        project: w.map(|w| w.project.clone()),
        branch: c
            .branch
            .clone()
            .or_else(|| w.and_then(|w| w.branch.clone())),
        side: Some(Side::Wsl),
        status: c.promote_status.clone().unwrap_or_default(),
        started_at: start,
        finished_at: c.promote_finished,
        elapsed_ms: elapsed,
        duration_ms: (!run).then_some(elapsed),
        expected_ms: None,
        progress: None,
        exit_code: None,
        tail: c.promote_message.clone(),
        live_log: false,
        queue_position: None,
        report_id: None,
        current: if run { c.promote_step.clone() } else { None },
        checks_done: None,
        checks_total: None,
        contained: true,
        background: true,
    }
}

fn tail_lines(s: &str) -> String {
    let v: Vec<&str> = s.lines().collect();
    v[v.len().saturating_sub(60)..].join("\n")
}

fn activity_item(
    a: &Activity,
    w: Option<&Worktree>,
    h: &mut impl FnMut(&str) -> HashMap<String, u64>,
    t: i64,
) -> Item {
    let expected = w.and_then(|w| h(&w.project).get(&a.kind).copied());
    let elapsed = (a.finished_at.unwrap_or(t) - a.started_at).max(0) as u64 * 1000;
    let run = a.status == "running";
    Item {
        key: a.key.clone(),
        kind: a.kind.clone(),
        source: a.source.clone(),
        who: a.who.clone(),
        command: a.command.clone(),
        worktree_id: a.worktree_id,
        project: w.map(|w| w.project.clone()),
        branch: w.and_then(|w| w.branch.clone()),
        side: w.map(|w| w.side),
        status: a.status.clone(),
        started_at: a.started_at,
        finished_at: a.finished_at,
        elapsed_ms: elapsed,
        duration_ms: (!run).then(|| a.duration_ms.map(|d| d.max(0) as u64).unwrap_or(elapsed)),
        expected_ms: expected,
        progress: if run {
            progress(elapsed, expected)
        } else {
            None
        },
        exit_code: a.exit_code,
        tail: a.tail.clone(),
        live_log: false,
        queue_position: None,
        report_id: None,
        current: None,
        checks_done: None,
        checks_total: None,
        contained: a.contained,
        background: a.background,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::model::Origin;
    use crate::state::NewWt;

    fn hub() -> (tempfile::TempDir, Hub, i64) {
        let t = tempfile::tempdir().unwrap();
        let cfg = Config::parse(
            "[projects.p.server]\nrepo_path = \"/r\"\nworktree_root = \"/wt\"\nport_base = 3100\n[projects.p.wsl]\nrepo_path = \"~/r\"\nworktree_root = \"~/wt\"\nport_base = 3100\n",
        )
        .unwrap();
        let h = Hub::new(cfg, t.path()).unwrap();
        let id = h
            .state
            .insert(NewWt {
                project: "p",
                side: Side::Server,
                branch: Some("a"),
                path: "/wt/a",
                origin: Origin::Agent,
                port: Some(3100),
                managed: true,
            })
            .unwrap();
        h.state
            .insert(NewWt {
                project: "p",
                side: Side::Wsl,
                branch: Some("b"),
                path: "/home/raul/wt/b",
                origin: Origin::Adopted,
                port: None,
                managed: false,
            })
            .unwrap();
        (t, h, id)
    }

    fn cr(name: &str) -> crate::model::CheckResult {
        crate::model::CheckResult {
            name: name.into(),
            cmd: "true".into(),
            code: 0,
            ok: true,
            duration_ms: 1,
            tail: String::new(),
        }
    }

    #[test]
    fn finished_report_totals_come_from_the_report_not_config() {
        // config of this hub has NO validate checks (as if edited later)
        let (_t, h, id) = hub();
        let names: Vec<String> = ["tsc", "lint", "test", "build"].map(String::from).into();
        // new row: planned list frozen at start
        let a = h.state.report_start(id, None).unwrap();
        h.state.report_set_planned(a, &names).unwrap();
        let done: Vec<_> = names.iter().map(|n| cr(n)).collect();
        h.state.report_update(a, "passed", &done).unwrap();
        // legacy row (no planned): 3 stored results while config now has 4
        let b = h.state.report_start(id, None).unwrap();
        h.state.report_update(b, "passed", &done[..3]).unwrap();
        // worktree removed afterwards
        h.state.delete(id).unwrap();
        let s = h.activity_snapshot().unwrap();
        for (rid, n) in [(a, 4), (b, 3)] {
            let it = s
                .recent
                .iter()
                .find(|i| i.report_id == Some(rid))
                .expect("report listed");
            assert_eq!(it.checks_done, Some(n), "report {rid}");
            assert_eq!(it.checks_total, Some(n), "report {rid}");
        }
        assert_eq!(h.state.report(a).unwrap().unwrap().planned, Some(names));
    }

    fn hs(key: &str, command: &str, cwd: Option<&str>) -> HookStart {
        HookStart {
            key: key.into(),
            command: command.into(),
            cwd: cwd.map(Into::into),
            who: Some("agent".into()),
        }
    }

    #[test]
    fn hook_matches_cd_workdir_and_ssh() {
        let (_t, h, id) = hub();
        assert_eq!(h.state.get(id).unwrap().unwrap().path, "/wt/a");
        assert!(h
            .hook_start(hs("1", "cd /wt/a && npx tsc --noEmit", None))
            .unwrap()
            .is_some());
        assert!(h
            .hook_start(hs("2", "npm run lint", Some("/wt/a/src")))
            .unwrap()
            .is_some());
        assert!(h
            .hook_start(hs("3", "ssh wsl-pc 'cd ~/wt/b && npx vitest run'", None))
            .unwrap()
            .is_some());
        // not heavy / not in a worktree
        assert!(h
            .hook_start(hs("4", "cd /wt/a && ls", None))
            .unwrap()
            .is_none());
        assert!(h
            .hook_start(hs("5", "cd /tmp && npx tsc", None))
            .unwrap()
            .is_none());
        // a server path must not match the wsl worktree
        assert!(h
            .hook_start(hs("6", "cd ~/wt/b && npx tsc", None))
            .unwrap()
            .is_none());
        let s = h.activity_snapshot().unwrap();
        assert_eq!(s.running.len(), 3);
        assert!(h
            .hook_end(HookEnd {
                key: "1".into(),
                exit_code: Some(2),
                tail: Some("err".into()),
                background: false
            })
            .unwrap());
        let s = h.activity_snapshot().unwrap();
        assert_eq!(s.running.len(), 2);
        assert_eq!(s.recent[0].exit_code, Some(2));
        assert_eq!(s.recent[0].tail.as_deref(), Some("err"));
        assert!(
            s.recent[0].duration_ms.is_some(),
            "finished hook item carries duration_ms"
        );
        assert!(s.running.iter().all(|i| i.duration_ms.is_none()));
        // npm ci inside a worktree is tracked (kind install)
        assert!(h
            .hook_start(hs("7", "cd /wt/a && npm ci", None))
            .unwrap()
            .is_some());
    }

    fn proc(pid: u32, e: i64, cwd: &str, cmd: &str) -> Proc {
        Proc {
            pid,
            elapsed_s: e,
            cwd: cwd.into(),
            cmdline: cmd.into(),
        }
    }

    #[test]
    fn scan_merges_dedupes_and_closes() {
        let (_t, h, id) = hub();
        let roots = h.roots().unwrap();
        let ps = vec![
            proc(9, 31, "/wt/a", "zsh -c cd /wt/a && npm run tsc"),
            proc(10, 30, "/wt/a", "npm run tsc"),
            proc(11, 29, "/wt/a", "sh -c tsc --noEmit"),
            proc(
                12,
                29,
                "/wt/a/sub",
                "node /wt/a/node_modules/.bin/tsc --noEmit",
            ),
            proc(
                13,
                50,
                "/wt/a",
                "node /wt/a/node_modules/.bin/next dev -p 3100",
            ),
            proc(14, 5, "/elsewhere", "npx tsc"),
        ];
        let g = group(&ps, &roots);
        assert_eq!(g.len(), 1);
        assert_eq!(
            (g[0].worktree_id, g[0].kind, g[0].oldest.pid),
            (id, "tsc", 9)
        );
        // key stays on the oldest pid, label on the first non-shell command
        assert_eq!(g[0].oldest.cmdline, "npm run tsc");
        assert_eq!(g[0].pids.len(), 4);
        let res = |groups: Vec<Group>| ScanResult {
            sides: vec![
                SideScan {
                    side: Side::Server,
                    offline: false,
                    groups,
                    slice: None,
                },
                SideScan {
                    side: Side::Wsl,
                    offline: true,
                    groups: vec![],
                    slice: None,
                },
            ],
        };
        h.apply_scan(&res(g.clone())).unwrap();
        h.apply_scan(&res(g.clone())).unwrap(); // idempotent
        let s = h.activity_snapshot().unwrap();
        assert_eq!(s.running.len(), 1);
        assert_eq!(
            (s.running[0].source.as_str(), s.running[0].kind.as_str()),
            ("scan", "tsc")
        );
        assert!(s.running[0].elapsed_ms >= 29_000);
        // a hook for the same run absorbs the scan from then on
        h.apply_scan(&res(vec![])).unwrap();
        assert!(h.activity_snapshot().unwrap().running.is_empty());
        h.hook_start(hs("k", "cd /wt/a && npx tsc", None)).unwrap();
        h.apply_scan(&res(g)).unwrap();
        let s = h.activity_snapshot().unwrap();
        assert_eq!(s.running.len(), 1);
        assert_eq!(s.running[0].source, "hook");
        // history now feeds the ETA
        assert!(s.running[0].expected_ms.is_some());
    }

    #[test]
    fn units() {
        assert_eq!(bytes("8G"), Some(8 << 30));
        assert_eq!(bytes("512M"), Some(512 << 20));
        assert_eq!(bytes("100"), Some(100));
        let u = parse_slice(
            Side::Server,
            "s",
            "MemoryCurrent=1024\nMemoryMax=infinity\nCPUUsageNSec=5\n",
        );
        assert_eq!(
            (u.memory_current, u.memory_max, u.cpu_usage_nsec),
            (Some(1024), None, Some(5))
        );
    }
}
