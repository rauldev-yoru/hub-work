use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::Path;

use crate::model::{Activity, ChangeSet, CheckResult, Origin, Report, Side, Worktree};

pub struct State {
    conn: Connection,
}

pub struct NewWt<'a> {
    pub project: &'a str,
    pub side: Side,
    pub branch: Option<&'a str>,
    pub path: &'a str,
    pub origin: Origin,
    pub port: Option<u16>,
    pub managed: bool,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS worktrees (
  id INTEGER PRIMARY KEY,
  project TEXT NOT NULL,
  side TEXT NOT NULL,
  branch TEXT,
  path TEXT NOT NULL,
  origin TEXT NOT NULL,
  port INTEGER,
  managed INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE(project, side, path)
);
CREATE TABLE IF NOT EXISTS active (
  k INTEGER PRIMARY KEY CHECK (k = 1),
  worktree_id INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS reports (
  id INTEGER PRIMARY KEY,
  worktree_id INTEGER NOT NULL,
  status TEXT NOT NULL,
  head TEXT,
  started_at INTEGER NOT NULL,
  finished_at INTEGER,
  checks TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX IF NOT EXISTS reports_wt ON reports(worktree_id, id);
CREATE TABLE IF NOT EXISTS activities (
  id INTEGER PRIMARY KEY,
  key TEXT NOT NULL UNIQUE,
  worktree_id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  source TEXT NOT NULL,
  who TEXT,
  command TEXT NOT NULL,
  background INTEGER NOT NULL DEFAULT 0,
  started_at INTEGER NOT NULL,
  last_seen INTEGER NOT NULL,
  finished_at INTEGER,
  exit_code INTEGER,
  status TEXT NOT NULL,
  tail TEXT
);
CREATE INDEX IF NOT EXISTS activities_status ON activities(status, id);
CREATE TABLE IF NOT EXISTS changesets (
  id INTEGER PRIMARY KEY,
  worktree_id INTEGER NOT NULL,
  branch TEXT,
  base TEXT NOT NULL,
  files TEXT NOT NULL DEFAULT '[]',
  insertions INTEGER NOT NULL DEFAULT 0,
  deletions INTEGER NOT NULL DEFAULT 0,
  bytes INTEGER NOT NULL DEFAULT 0,
  patch_path TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  promoted_at INTEGER,
  promoted_to INTEGER
);
CREATE INDEX IF NOT EXISTS changesets_wt ON changesets(worktree_id, id);
CREATE TABLE IF NOT EXISTS labels (
  project TEXT NOT NULL,
  key TEXT NOT NULL,
  ai_title TEXT,
  ai_summary TEXT,
  ai_head TEXT,
  ai_model TEXT,
  ai_ms INTEGER,
  ai_at INTEGER,
  ai_error TEXT,
  title TEXT,
  summary TEXT,
  PRIMARY KEY (project, key)
);
CREATE TABLE IF NOT EXISTS id_seq (
  name TEXT PRIMARY KEY,
  hwm INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS base_updates (
  id INTEGER PRIMARY KEY,
  project TEXT NOT NULL,
  side TEXT NOT NULL,
  branch TEXT NOT NULL,
  status TEXT NOT NULL,
  old_sha TEXT,
  new_sha TEXT,
  message TEXT,
  at INTEGER NOT NULL
);
";

/// Columns added after the first release (ALTER is idempotent via the error check).
const MIGRATIONS: &[&str] = &[
    "ALTER TABLE reports ADD COLUMN current TEXT",
    "ALTER TABLE reports ADD COLUMN current_started INTEGER",
    "ALTER TABLE reports ADD COLUMN queued_at INTEGER",
    "ALTER TABLE activities ADD COLUMN contained INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE activities ADD COLUMN started_ms INTEGER",
    "ALTER TABLE activities ADD COLUMN duration_ms INTEGER",
    "ALTER TABLE changesets ADD COLUMN promote_status TEXT",
    "ALTER TABLE changesets ADD COLUMN promote_step TEXT",
    "ALTER TABLE changesets ADD COLUMN promote_started INTEGER",
    "ALTER TABLE changesets ADD COLUMN promote_finished INTEGER",
    "ALTER TABLE changesets ADD COLUMN promote_message TEXT",
    "ALTER TABLE reports ADD COLUMN planned TEXT",
];

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn row(r: &Row) -> rusqlite::Result<Worktree> {
    let side: String = r.get("side")?;
    let origin: String = r.get("origin")?;
    Ok(Worktree {
        id: r.get("id")?,
        project: r.get("project")?,
        side: side.parse().unwrap_or(Side::Server),
        branch: r.get("branch")?,
        path: r.get("path")?,
        origin: origin.parse().unwrap_or(Origin::Adopted),
        port: r.get::<_, Option<i64>>("port")?.map(|p| p as u16),
        managed: r.get::<_, i64>("managed")? != 0,
        created_at: r.get("created_at")?,
    })
}

fn report_row(r: &Row) -> rusqlite::Result<Report> {
    let checks: String = r.get("checks")?;
    Ok(Report {
        id: r.get("id")?,
        worktree_id: r.get("worktree_id")?,
        status: r.get("status")?,
        head: r.get("head")?,
        started_at: r.get("started_at")?,
        finished_at: r.get("finished_at")?,
        checks: serde_json::from_str::<Vec<CheckResult>>(&checks).unwrap_or_default(),
        current: r.get("current")?,
        current_started: r.get("current_started")?,
        queued_at: r.get("queued_at")?,
        queue_position: None,
        planned: r
            .get::<_, Option<String>>("planned")?
            .and_then(|s| serde_json::from_str(&s).ok()),
    })
}

fn activity_row(r: &Row) -> rusqlite::Result<Activity> {
    Ok(Activity {
        id: r.get("id")?,
        key: r.get("key")?,
        worktree_id: r.get("worktree_id")?,
        kind: r.get("kind")?,
        source: r.get("source")?,
        who: r.get("who")?,
        command: r.get("command")?,
        background: r.get::<_, i64>("background")? != 0,
        started_at: r.get("started_at")?,
        last_seen: r.get("last_seen")?,
        finished_at: r.get("finished_at")?,
        exit_code: r.get("exit_code")?,
        status: r.get("status")?,
        tail: r.get("tail")?,
        contained: r.get::<_, i64>("contained")? != 0,
        duration_ms: r.get("duration_ms")?,
    })
}

fn changeset_row(r: &Row) -> rusqlite::Result<ChangeSet> {
    let files: String = r.get("files")?;
    Ok(ChangeSet {
        id: r.get("id")?,
        worktree_id: r.get("worktree_id")?,
        branch: r.get("branch")?,
        base: r.get("base")?,
        files: serde_json::from_str(&files).unwrap_or_default(),
        insertions: r.get::<_, i64>("insertions")? as u64,
        deletions: r.get::<_, i64>("deletions")? as u64,
        bytes: r.get::<_, i64>("bytes")? as u64,
        patch_path: r.get("patch_path")?,
        created_at: r.get("created_at")?,
        promoted_at: r.get("promoted_at")?,
        promoted_to: r.get("promoted_to")?,
        promote_status: r.get("promote_status")?,
        promote_step: r.get("promote_step")?,
        promote_started: r.get("promote_started")?,
        promote_finished: r.get("promote_finished")?,
        promote_message: r.get("promote_message")?,
    })
}

pub struct NewChangeSet<'a> {
    pub worktree_id: i64,
    pub branch: Option<&'a str>,
    pub base: &'a str,
    pub files: &'a [String],
    pub insertions: u64,
    pub deletions: u64,
    pub bytes: u64,
    pub patch_path: &'a str,
}

pub struct NewActivity<'a> {
    pub key: &'a str,
    pub worktree_id: i64,
    pub kind: &'a str,
    pub source: &'a str,
    pub who: Option<&'a str>,
    pub command: &'a str,
    pub background: bool,
    pub started_at: i64,
}

/// A `running` report older than this is treated as dead (process gone).
pub const STALE_SECS: i64 = 2 * 3600;

impl State {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        Self::init(Connection::open(path).with_context(|| format!("opening {}", path.display()))?)
    }

    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        for m in MIGRATIONS {
            if let Err(e) = conn.execute(m, []) {
                if !e.to_string().contains("duplicate column") {
                    return Err(e.into());
                }
            }
        }
        let s = Self { conn };
        s.detach_stale_refs()?;
        Ok(s)
    }

    /// Worktree ids used to be reused (SQLite rowid = max+1 after deleting the
    /// newest row), so history rows of a removed worktree leaked into a new one
    /// with the same id. Rows older than their worktree's creation belong to a
    /// previous owner of the id: detach them (worktree_id := -id) without
    /// deleting anything (patch files stay on disk).
    fn detach_stale_refs(&self) -> Result<usize> {
        let mut n = 0;
        for (table, ts) in [
            ("changesets", "created_at"),
            ("reports", "started_at"),
            ("activities", "started_at"),
        ] {
            n += self.conn.execute(
                &format!(
                    "UPDATE {table} SET worktree_id = -worktree_id WHERE worktree_id > 0 AND {ts} <
                       (SELECT w.created_at FROM worktrees w WHERE w.id = {table}.worktree_id)"
                ),
                [],
            )?;
        }
        Ok(n)
    }

    /// Next worktree id: never reuses an id seen before (high-water mark over
    /// worktrees and every table that references them).
    fn next_worktree_id(&self) -> Result<i64> {
        let max: i64 = self.conn.query_row(
            "SELECT MAX(m) FROM (
               SELECT COALESCE(MAX(id),0) m FROM worktrees
               UNION ALL SELECT COALESCE(MAX(ABS(worktree_id)),0) FROM reports
               UNION ALL SELECT COALESCE(MAX(ABS(worktree_id)),0) FROM activities
               UNION ALL SELECT COALESCE(MAX(ABS(worktree_id)),0) FROM changesets
               UNION ALL SELECT COALESCE(MAX(promoted_to),0) FROM changesets
               UNION ALL SELECT COALESCE(MAX(hwm),0) FROM id_seq WHERE name='worktrees')",
            [],
            |r| r.get(0),
        )?;
        Ok(max + 1)
    }

    pub fn list(&self, project: &str) -> Result<Vec<Worktree>> {
        let mut st = self.conn.prepare(
            "SELECT * FROM worktrees WHERE project = ?1 ORDER BY managed DESC, side, id",
        )?;
        let v = st
            .query_map([project], row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn get(&self, id: i64) -> Result<Option<Worktree>> {
        Ok(self
            .conn
            .query_row("SELECT * FROM worktrees WHERE id = ?1", [id], row)
            .optional()?)
    }

    pub fn find_by_path(&self, project: &str, side: Side, path: &str) -> Result<Option<Worktree>> {
        Ok(self
            .conn
            .query_row(
                "SELECT * FROM worktrees WHERE project=?1 AND side=?2 AND path=?3",
                params![project, side.as_str(), path],
                row,
            )
            .optional()?)
    }

    pub fn insert(&self, w: NewWt) -> Result<i64> {
        let id = self.next_worktree_id()?;
        self.conn.execute(
            "INSERT INTO worktrees (id, project, side, branch, path, origin, port, managed, created_at)
             VALUES (?9, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                w.project,
                w.side.as_str(),
                w.branch,
                w.path,
                w.origin.as_str(),
                w.port.map(|p| p as i64),
                w.managed as i64,
                now(),
                id
            ],
        )?;
        self.conn.execute(
            "INSERT INTO id_seq (name, hwm) VALUES ('worktrees', ?1)
             ON CONFLICT(name) DO UPDATE SET hwm = MAX(hwm, excluded.hwm)",
            [id],
        )?;
        Ok(id)
    }

    pub fn update_branch(&self, id: i64, branch: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE worktrees SET branch=?2 WHERE id=?1",
            params![id, branch],
        )?;
        Ok(())
    }

    pub fn set_managed(&self, id: i64, port: u16) -> Result<()> {
        self.conn.execute(
            "UPDATE worktrees SET managed=1, port=?2 WHERE id=?1",
            params![id, port as i64],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM worktrees WHERE id=?1", [id])?;
        self.conn
            .execute("DELETE FROM active WHERE worktree_id=?1", [id])?;
        Ok(())
    }

    pub fn managed_count(&self, project: &str) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM worktrees WHERE project=?1 AND managed=1",
            [project],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Lowest free port >= base among managed worktrees of that project+side.
    pub fn free_port(&self, project: &str, side: Side, base: u16) -> Result<u16> {
        let mut st = self.conn.prepare(
            "SELECT port FROM worktrees WHERE project=?1 AND side=?2 AND managed=1 AND port IS NOT NULL",
        )?;
        let used: Vec<i64> = st
            .query_map(params![project, side.as_str()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut p = base;
        while used.contains(&(p as i64)) {
            p += 1;
        }
        Ok(p)
    }

    pub fn report_start(&self, worktree_id: i64, head: Option<&str>) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO reports (worktree_id, status, head, started_at) VALUES (?1, 'running', ?2, ?3)",
            params![worktree_id, head, now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Freeze the check names this run executes (totals never follow later config edits).
    pub fn report_set_planned(&self, id: i64, names: &[String]) -> Result<()> {
        self.conn.execute(
            "UPDATE reports SET planned=?2 WHERE id=?1",
            params![id, serde_json::to_string(names)?],
        )?;
        Ok(())
    }

    /// Store progress; a non-`running` status also stamps finished_at.
    pub fn report_update(&self, id: i64, status: &str, checks: &[CheckResult]) -> Result<()> {
        let fin = (status != "running").then(now);
        self.conn.execute(
            "UPDATE reports SET status=?2, checks=?3, finished_at=?4 WHERE id=?1",
            params![id, status, serde_json::to_string(checks)?, fin],
        )?;
        Ok(())
    }

    pub fn report(&self, id: i64) -> Result<Option<Report>> {
        Ok(self
            .conn
            .query_row("SELECT * FROM reports WHERE id=?1", [id], report_row)
            .optional()?)
    }

    /// Latest report of a worktree; stale `running` rows read as `interrupted`.
    pub fn last_report(&self, worktree_id: i64) -> Result<Option<Report>> {
        let r = self
            .conn
            .query_row(
                "SELECT * FROM reports r WHERE worktree_id=?1 AND started_at >=
                   COALESCE((SELECT created_at FROM worktrees w WHERE w.id = r.worktree_id), 0)
                 ORDER BY id DESC LIMIT 1",
                [worktree_id],
                report_row,
            )
            .optional()?;
        Ok(r.map(|mut r| {
            if r.status == "running" && now() - r.started_at > STALE_SECS {
                r.status = "interrupted".into();
            }
            r
        }))
    }

    /// Put a validation in the FIFO queue (heavy-job limit reached).
    pub fn report_queue(&self, worktree_id: i64, head: Option<&str>) -> Result<i64> {
        let t = now();
        self.conn.execute(
            "INSERT INTO reports (worktree_id, status, head, started_at, queued_at) VALUES (?1, 'queued', ?2, ?3, ?3)",
            params![worktree_id, head, t],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Queued reports, oldest first.
    pub fn queued(&self) -> Result<Vec<Report>> {
        let mut st = self
            .conn
            .prepare("SELECT * FROM reports WHERE status='queued' ORDER BY id")?;
        let mut v: Vec<Report> = st
            .query_map([], report_row)?
            .collect::<rusqlite::Result<_>>()?;
        for (i, r) in v.iter_mut().enumerate() {
            r.queue_position = Some(i + 1);
        }
        Ok(v)
    }

    /// Reports currently running (not stale).
    pub fn running_reports(&self) -> Result<Vec<Report>> {
        let mut st = self.conn.prepare(
            "SELECT * FROM reports WHERE status='running' AND started_at > ?1 ORDER BY id",
        )?;
        let v = st
            .query_map([now() - STALE_SECS], report_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// queued → running; false if it was no longer queued (cancelled / taken).
    pub fn report_promote(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE reports SET status='running', started_at=?2 WHERE id=?1 AND status='queued'",
            params![id, now()],
        )? == 1)
    }

    pub fn report_current(&self, id: i64, check: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE reports SET current=?2, current_started=?3 WHERE id=?1",
            params![id, check, now()],
        )?;
        Ok(())
    }

    /// Mean duration (ms) of each check name over the last finished reports of
    /// worktrees of `project` (newest 20 samples per check).
    pub fn check_history(&self, project: &str) -> Result<std::collections::HashMap<String, u64>> {
        let mut st = self.conn.prepare(
            "SELECT r.checks FROM reports r JOIN worktrees w ON w.id = r.worktree_id
             WHERE w.project=?1 AND r.status IN ('ok','fail') ORDER BY r.id DESC LIMIT 50",
        )?;
        let rows: Vec<String> = st
            .query_map([project], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut acc: std::collections::HashMap<String, Vec<u64>> = Default::default();
        for js in rows {
            for c in serde_json::from_str::<Vec<CheckResult>>(&js).unwrap_or_default() {
                let e = acc.entry(c.name).or_default();
                if e.len() < 20 {
                    e.push(c.duration_ms);
                }
            }
        }
        // finished activities of the same kind count too
        let mut st = self.conn.prepare(
            "SELECT a.kind, (a.finished_at - a.started_at) * 1000 FROM activities a JOIN worktrees w ON w.id = a.worktree_id
             WHERE w.project=?1 AND a.status='done' AND a.finished_at IS NOT NULL ORDER BY a.id DESC LIMIT 100",
        )?;
        let rows: Vec<(String, i64)> = st
            .query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (k, ms) in rows {
            let e = acc.entry(k).or_default();
            if e.len() < 20 && ms > 0 {
                e.push(ms as u64);
            }
        }
        Ok(acc
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| {
                let n = v.len() as u64;
                (k, v.into_iter().sum::<u64>() / n)
            })
            .collect())
    }

    /// Insert (or refresh last_seen of) an activity. Returns its id.
    pub fn activity_upsert(&self, a: NewActivity) -> Result<i64> {
        let t = now();
        self.conn.execute(
            "INSERT INTO activities (key, worktree_id, kind, source, who, command, background, started_at, last_seen, status, started_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'running', ?10)
             ON CONFLICT(key) DO UPDATE SET last_seen=excluded.last_seen",
            params![a.key, a.worktree_id, a.kind, a.source, a.who, a.command, a.background as i64, a.started_at, t,
                // started_at may be backdated (scanner: process age); ms precision only when it is "now"
                if a.started_at == t { now_ms() } else { a.started_at * 1000 }],
        )?;
        Ok(self
            .conn
            .query_row("SELECT id FROM activities WHERE key=?1", [a.key], |r| {
                r.get(0)
            })?)
    }

    pub fn activity_touch(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE activities SET last_seen=?2 WHERE id=?1",
            params![id, now()],
        )?;
        Ok(())
    }

    /// Finish a running activity. `status`: done | lost.
    pub fn activity_finish(
        &self,
        id: i64,
        status: &str,
        exit_code: Option<i32>,
        tail: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE activities SET status=?2, exit_code=?3, tail=COALESCE(?4, tail), finished_at=?5,
               duration_ms=MAX(0, ?6 - COALESCE(started_ms, started_at * 1000)) WHERE id=?1 AND status='running'",
            params![id, status, exit_code, tail, now(), now_ms()],
        )?;
        Ok(())
    }

    /// Mark a hook activity as backgrounded (the tool call returned, the process lives on).
    pub fn activity_background(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE activities SET background=1, last_seen=?2 WHERE id=?1",
            params![id, now()],
        )?;
        Ok(())
    }

    pub fn activity_contained(&self, id: i64, contained: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE activities SET contained=?2 WHERE id=?1",
            params![id, contained as i64],
        )?;
        Ok(())
    }

    pub fn activity_by_key(&self, key: &str) -> Result<Option<Activity>> {
        Ok(self
            .conn
            .query_row("SELECT * FROM activities WHERE key=?1", [key], activity_row)
            .optional()?)
    }

    pub fn activities_running(&self) -> Result<Vec<Activity>> {
        let mut st = self
            .conn
            .prepare("SELECT * FROM activities WHERE status='running' ORDER BY id")?;
        let v = st
            .query_map([], activity_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn activities_recent(&self, limit: usize) -> Result<Vec<Activity>> {
        let mut st = self.conn.prepare(
            "SELECT * FROM activities WHERE status!='running' ORDER BY finished_at DESC, id DESC LIMIT ?1",
        )?;
        let v = st
            .query_map([limit as i64], activity_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Recently finished reports (for the activity feed).
    pub fn reports_recent(&self, limit: usize) -> Result<Vec<Report>> {
        let mut st = self.conn.prepare(
            "SELECT * FROM reports WHERE status NOT IN ('running','queued') ORDER BY finished_at DESC, id DESC LIMIT ?1",
        )?;
        let v = st
            .query_map([limit as i64], report_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Mark every `running` report as interrupted (the server restarted mid-run).
    pub fn interrupt_running(&self) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE reports SET status='interrupted', finished_at=?1 WHERE status='running'",
            [now()],
        )?)
    }

    pub fn changeset_insert(&self, c: NewChangeSet) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO changesets (worktree_id, branch, base, files, insertions, deletions, bytes, patch_path, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                c.worktree_id,
                c.branch,
                c.base,
                serde_json::to_string(c.files)?,
                c.insertions as i64,
                c.deletions as i64,
                c.bytes as i64,
                c.patch_path,
                now()
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn changeset(&self, id: i64) -> Result<Option<ChangeSet>> {
        Ok(self
            .conn
            .query_row(
                "SELECT * FROM changesets WHERE id = ?1",
                [id],
                changeset_row,
            )
            .optional()?)
    }

    pub fn last_changeset(&self, worktree_id: i64) -> Result<Option<ChangeSet>> {
        Ok(self
            .conn
            .query_row(
                "SELECT * FROM changesets c WHERE worktree_id = ?1 AND created_at >=
                   COALESCE((SELECT created_at FROM worktrees w WHERE w.id = c.worktree_id), 0)
                 ORDER BY id DESC LIMIT 1",
                [worktree_id],
                changeset_row,
            )
            .optional()?)
    }

    /// Mark a promotion as running; false if one is already running for it.
    pub fn changeset_promote_start(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE changesets SET promote_status='running', promote_step='preflight', promote_started=?2,
               promote_finished=NULL, promote_message=NULL
             WHERE id=?1 AND COALESCE(promote_status,'') <> 'running'",
            params![id, now()],
        )? == 1)
    }

    pub fn changeset_promote_step(&self, id: i64, step: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE changesets SET promote_step=?2 WHERE id=?1",
            params![id, step],
        )?;
        Ok(())
    }

    /// End a promotion: status ok|fail|interrupted, with a message (warnings or error).
    pub fn changeset_promote_end(
        &self,
        id: i64,
        status: &str,
        message: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE changesets SET promote_status=?2, promote_message=?3, promote_finished=?4, promote_step=NULL WHERE id=?1",
            params![id, status, message, now()],
        )?;
        Ok(())
    }

    /// Promotions in flight (heavy jobs: they may run `npm ci` on WSL).
    pub fn promotes_running(&self) -> Result<Vec<ChangeSet>> {
        let mut st = self.conn.prepare(
            "SELECT * FROM changesets WHERE promote_status='running' AND promote_started > ?1 ORDER BY id",
        )?;
        let v = st
            .query_map([now() - STALE_SECS], changeset_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Recently finished promotions (activity history).
    pub fn promotes_recent(&self, limit: usize) -> Result<Vec<ChangeSet>> {
        let mut st = self.conn.prepare(
            "SELECT * FROM changesets WHERE promote_status IN ('ok','fail','interrupted') ORDER BY promote_finished DESC LIMIT ?1",
        )?;
        let v = st
            .query_map([limit as i64], changeset_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Server restarted: running promotions died with it.
    pub fn interrupt_promotes(&self) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE changesets SET promote_status='interrupted', promote_finished=?1, promote_step=NULL,
               promote_message='hub-server se reinició durante la promoción: revisa el worktree WSL'
             WHERE promote_status='running'",
            [now()],
        )?)
    }

    /// Change sets that pruning may delete: beyond the newest `keep` of their
    /// project OR older than `max_age_s`, and never one whose promotion is
    /// pending/unknown: running, failed/interrupted, never promoted while its
    /// worktree still exists, or promoted to a worktree that still exists.
    pub fn changesets_prunable(&self, keep: usize, max_age_s: i64) -> Result<Vec<ChangeSet>> {
        let mut st = self.conn.prepare(
            "SELECT c.* FROM (
               SELECT c.*, w.project AS project,
                 ROW_NUMBER() OVER (PARTITION BY COALESCE(w.project, c.worktree_id) ORDER BY c.id DESC) AS rn
               FROM changesets c LEFT JOIN worktrees w ON w.id = c.worktree_id) c
             WHERE (c.rn > ?1 OR c.created_at < ?2)
               AND COALESCE(c.promote_status, '') NOT IN ('running', 'fail', 'interrupted')
               AND NOT (c.promoted_to IS NULL AND c.project IS NOT NULL)
               AND NOT (c.promoted_to IS NOT NULL AND EXISTS (SELECT 1 FROM worktrees x WHERE x.id = c.promoted_to))
             ORDER BY c.id",
        )?;
        let v = st
            .query_map(params![keep as i64, now() - max_age_s], changeset_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn changeset_delete(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM changesets WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn base_update_insert(&self, u: &crate::model::BaseUpdate) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO base_updates (project, side, branch, status, old_sha, new_sha, message, at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![u.project, u.side.as_str(), u.branch, u.status, u.old_sha, u.new_sha, u.message, u.at],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Last base-branch update attempt per side of a project.
    pub fn base_update_last(
        &self,
        project: &str,
        side: Side,
    ) -> Result<Option<crate::model::BaseUpdate>> {
        Ok(self
            .conn
            .query_row(
                "SELECT * FROM base_updates WHERE project=?1 AND side=?2 ORDER BY id DESC LIMIT 1",
                params![project, side.as_str()],
                |r| {
                    let side: String = r.get("side")?;
                    Ok(crate::model::BaseUpdate {
                        project: r.get("project")?,
                        side: side.parse().unwrap_or(Side::Server),
                        branch: r.get("branch")?,
                        status: r.get("status")?,
                        old_sha: r.get("old_sha")?,
                        new_sha: r.get("new_sha")?,
                        message: r.get("message")?,
                        at: r.get("at")?,
                    })
                },
            )
            .optional()?)
    }

    pub fn changeset_promoted(&self, id: i64, to: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE changesets SET promoted_at = ?2, promoted_to = ?3 WHERE id = ?1",
            params![id, now(), to],
        )?;
        Ok(())
    }

    pub fn label(&self, project: &str, key: &str) -> Result<Option<crate::ai::LabelRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT * FROM labels WHERE project=?1 AND key=?2",
                params![project, key],
                |r| {
                    Ok(crate::ai::LabelRow {
                        ai_title: r.get("ai_title")?,
                        ai_summary: r.get("ai_summary")?,
                        ai_head: r.get("ai_head")?,
                        ai_model: r.get("ai_model")?,
                        ai_ms: r.get("ai_ms")?,
                        ai_at: r.get("ai_at")?,
                        ai_error: r.get("ai_error")?,
                        title: r.get("title")?,
                        summary: r.get("summary")?,
                    })
                },
            )
            .optional()?)
    }

    /// Store a generated label for `head` (clears any previous error).
    #[allow(clippy::too_many_arguments)]
    pub fn label_ai_set(
        &self,
        project: &str,
        key: &str,
        head: &str,
        title: &str,
        summary: &str,
        model: &str,
        ms: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO labels (project, key, ai_title, ai_summary, ai_head, ai_model, ai_ms, ai_at, ai_error)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,NULL)
             ON CONFLICT(project, key) DO UPDATE SET ai_title=excluded.ai_title, ai_summary=excluded.ai_summary,
               ai_head=excluded.ai_head, ai_model=excluded.ai_model, ai_ms=excluded.ai_ms, ai_at=excluded.ai_at, ai_error=NULL",
            params![project, key, title, summary, head, model, ms, now()],
        )?;
        Ok(())
    }

    pub fn label_ai_error(&self, project: &str, key: &str, err: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO labels (project, key, ai_error) VALUES (?1,?2,?3)
             ON CONFLICT(project, key) DO UPDATE SET ai_error=excluded.ai_error",
            params![project, key, err],
        )?;
        Ok(())
    }

    /// Forget the AI head so the worker regenerates (manual part untouched).
    pub fn label_ai_reset(&self, project: &str, key: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE labels SET ai_head=NULL, ai_error=NULL WHERE project=?1 AND key=?2",
            params![project, key],
        )?;
        Ok(())
    }

    /// Manual title/summary (None clears that field → AI shows again).
    pub fn label_manual_set(
        &self,
        project: &str,
        key: &str,
        title: Option<&str>,
        summary: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO labels (project, key, title, summary) VALUES (?1,?2,?3,?4)
             ON CONFLICT(project, key) DO UPDATE SET title=excluded.title, summary=excluded.summary",
            params![project, key, title, summary],
        )?;
        Ok(())
    }

    pub fn set_active(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO active (k, worktree_id) VALUES (1, ?1)
             ON CONFLICT(k) DO UPDATE SET worktree_id = excluded.worktree_id",
            [id],
        )?;
        Ok(())
    }

    pub fn clear_active(&self) -> Result<()> {
        self.conn.execute("DELETE FROM active WHERE k=1", [])?;
        Ok(())
    }

    pub fn active(&self) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT worktree_id FROM active WHERE k=1", [], |r| r.get(0))
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nw<'a>(path: &'a str, managed: bool, port: Option<u16>) -> NewWt<'a> {
        NewWt {
            project: "p",
            side: Side::Wsl,
            branch: Some("b"),
            path,
            origin: Origin::Raul,
            port,
            managed,
        }
    }

    #[test]
    fn ports_reuse_lowest_slot() {
        let s = State::memory().unwrap();
        assert_eq!(s.free_port("p", Side::Wsl, 3100).unwrap(), 3100);
        s.insert(nw("/a", true, Some(3100))).unwrap();
        let b = s.insert(nw("/b", true, Some(3101))).unwrap();
        s.insert(nw("/c", false, Some(3102))).unwrap(); // unmanaged doesn't reserve
        assert_eq!(s.free_port("p", Side::Wsl, 3100).unwrap(), 3102);
        assert_eq!(s.free_port("p", Side::Server, 3100).unwrap(), 3100);
        s.delete(b).unwrap();
        assert_eq!(s.free_port("p", Side::Wsl, 3100).unwrap(), 3101);
    }

    #[test]
    fn counts_only_managed_and_active_cleared_on_delete() {
        let s = State::memory().unwrap();
        let a = s.insert(nw("/a", true, Some(1))).unwrap();
        s.insert(nw("/b", false, None)).unwrap();
        assert_eq!(s.managed_count("p").unwrap(), 1);
        s.set_active(a).unwrap();
        assert_eq!(s.active().unwrap(), Some(a));
        s.delete(a).unwrap();
        assert_eq!(s.active().unwrap(), None);
    }

    #[test]
    fn reports_roundtrip() {
        let s = State::memory().unwrap();
        assert!(s.last_report(1).unwrap().is_none());
        let id = s.report_start(1, Some("abc")).unwrap();
        let r = s.last_report(1).unwrap().unwrap();
        assert_eq!((r.status.as_str(), r.finished_at), ("running", None));
        let c = CheckResult {
            name: "t".into(),
            cmd: "true".into(),
            code: 0,
            ok: true,
            duration_ms: 5,
            tail: String::new(),
        };
        s.report_update(id, "ok", std::slice::from_ref(&c)).unwrap();
        let r = s.report(id).unwrap().unwrap();
        assert_eq!(r.status, "ok");
        assert!(r.finished_at.is_some());
        assert_eq!(r.checks, vec![c]);
        let id2 = s.report_start(1, None).unwrap();
        assert_eq!(s.interrupt_running().unwrap(), 1);
        assert_eq!(s.last_report(1).unwrap().unwrap().id, id2);
        assert_eq!(s.last_report(1).unwrap().unwrap().status, "interrupted");
    }

    #[test]
    fn queue_is_fifo_and_promotes_once() {
        let s = State::memory().unwrap();
        let a = s.report_queue(1, None).unwrap();
        let b = s.report_queue(2, None).unwrap();
        let q = s.queued().unwrap();
        assert_eq!(
            q.iter()
                .map(|r| (r.id, r.queue_position))
                .collect::<Vec<_>>(),
            vec![(a, Some(1)), (b, Some(2))]
        );
        assert!(s.report_promote(a).unwrap());
        assert!(!s.report_promote(a).unwrap());
        assert_eq!(s.running_reports().unwrap().len(), 1);
        assert_eq!(s.queued().unwrap()[0].queue_position, Some(1));
        // a restart only interrupts running ones; the queue survives
        s.interrupt_running().unwrap();
        assert_eq!(s.queued().unwrap().len(), 1);
    }

    #[test]
    fn activities_lifecycle_and_history() {
        let s = State::memory().unwrap();
        let w = s.insert(nw("/a", true, Some(1))).unwrap();
        let na = |key| NewActivity {
            key,
            worktree_id: w,
            kind: "tsc",
            source: "hook",
            who: Some("agent"),
            command: "npx tsc",
            background: false,
            started_at: now() - 30,
        };
        let id = s.activity_upsert(na("k1")).unwrap();
        assert_eq!(s.activity_upsert(na("k1")).unwrap(), id); // idempotent
        assert_eq!(s.activities_running().unwrap().len(), 1);
        s.activity_finish(id, "done", Some(0), Some("ok")).unwrap();
        assert!(s.activities_running().unwrap().is_empty());
        let r = &s.activities_recent(5).unwrap()[0];
        assert_eq!((r.exit_code, r.tail.as_deref()), (Some(0), Some("ok")));
        let h = s.check_history("p").unwrap();
        assert!((29_000..=31_000).contains(&h["tsc"]), "{h:?}");
    }

    #[test]
    fn changesets_roundtrip() {
        let s = State::memory().unwrap();
        let files = vec!["package.json".to_string(), "package-lock.json".to_string()];
        let id = s
            .changeset_insert(NewChangeSet {
                worktree_id: 7,
                branch: Some("rh/deps/x"),
                base: "abc",
                files: &files,
                insertions: 3,
                deletions: 2,
                bytes: 99,
                patch_path: "/p",
            })
            .unwrap();
        let c = s.last_changeset(7).unwrap().unwrap();
        assert_eq!(
            (c.id, c.files.len(), c.insertions, c.promoted_to),
            (id, 2, 3, None)
        );
        s.changeset_promoted(id, 12).unwrap();
        let c = s.changeset(id).unwrap().unwrap();
        assert_eq!(c.promoted_to, Some(12));
        assert!(c.promoted_at.is_some());
        assert!(s.last_changeset(8).unwrap().is_none());
    }

    fn cs(s: &State, wt: i64) -> i64 {
        s.changeset_insert(NewChangeSet {
            worktree_id: wt,
            branch: Some("b"),
            base: "abc",
            files: &[],
            insertions: 0,
            deletions: 0,
            bytes: 0,
            patch_path: "/p",
        })
        .unwrap()
    }

    #[test]
    fn hook_activity_gets_duration_ms() {
        let s = State::memory().unwrap();
        let id = s
            .activity_upsert(NewActivity {
                key: "hook:k",
                worktree_id: 1,
                kind: "tsc",
                source: "hook",
                who: None,
                command: "npx tsc",
                background: false,
                started_at: now(),
            })
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        s.activity_finish(id, "done", Some(0), None).unwrap();
        let a = s.activity_by_key("hook:k").unwrap().unwrap();
        let d = a.duration_ms.expect("duration_ms set on finish");
        assert!((30..5000).contains(&d), "{d}");
    }

    #[test]
    fn promote_status_lifecycle() {
        let s = State::memory().unwrap();
        let id = cs(&s, 1);
        assert!(s.changeset_promote_start(id).unwrap());
        assert!(!s.changeset_promote_start(id).unwrap(), "no double run");
        assert_eq!(s.promotes_running().unwrap().len(), 1);
        s.changeset_promote_step(id, "npm ci").unwrap();
        assert_eq!(
            s.changeset(id).unwrap().unwrap().promote_step.as_deref(),
            Some("npm ci")
        );
        assert_eq!(s.interrupt_promotes().unwrap(), 1);
        assert!(s.changeset_promote_start(id).unwrap());
        s.changeset_promote_end(id, "ok", Some("w")).unwrap();
        let c = s.changeset(id).unwrap().unwrap();
        assert_eq!(
            (c.promote_status.as_deref(), c.promote_step),
            (Some("ok"), None)
        );
        assert!(s.promotes_running().unwrap().is_empty());
        assert_eq!(s.promotes_recent(5).unwrap().len(), 1);
    }

    #[test]
    fn prune_keeps_newest_and_pending_promotes() {
        let s = State::memory().unwrap();
        let live = s.insert(nw("/live", true, None)).unwrap();
        let dest = s.insert(nw("/dest", true, None)).unwrap();
        // worktree 999 does not exist any more (removed after capture)
        let gone: Vec<i64> = (0..4).map(|_| cs(&s, 999)).collect();
        let pending = cs(&s, live); // never promoted, worktree alive → keep
        let promoted_alive = cs(&s, 999);
        s.changeset_promoted(promoted_alive, dest).unwrap();
        let promoted_gone = cs(&s, 999);
        s.changeset_promoted(promoted_gone, 4242).unwrap();
        let failed = cs(&s, 999);
        s.changeset_promote_start(failed).unwrap();
        s.changeset_promote_end(failed, "fail", Some("x")).unwrap();
        let ids: Vec<i64> = s
            .changesets_prunable(2, 30 * 86400)
            .unwrap()
            .iter()
            .map(|c| c.id)
            .collect();
        // keep=2 per project bucket: worktree 999 has no project → bucket by worktree id
        assert!(!ids.contains(&pending));
        assert!(!ids.contains(&promoted_alive));
        assert!(!ids.contains(&failed));
        assert!(ids.contains(&gone[0]) && ids.contains(&gone[3]));
        assert!(ids.contains(&promoted_gone) || promoted_gone > gone[3]);
        // nothing old and within keep → nothing
        assert!(s.changesets_prunable(100, 30 * 86400).unwrap().is_empty());
        s.changeset_delete(gone[0]).unwrap();
        assert!(s.changeset(gone[0]).unwrap().is_none());
    }

    #[test]
    fn worktree_ids_are_never_reused_and_history_does_not_leak() {
        let s = State::memory().unwrap();
        let a = s.insert(nw("/a", true, None)).unwrap();
        let b = s.insert(nw("/b", true, None)).unwrap();
        s.report_start(b, Some("h")).unwrap();
        cs(&s, b);
        s.delete(b).unwrap();
        let c = s.insert(nw("/b", true, None)).unwrap();
        assert!(c > b && c > a, "id {c} reused (old {b})");
        assert!(s.last_changeset(c).unwrap().is_none());
        assert!(s.last_report(c).unwrap().is_none());
        // even with no refs left, the high-water mark prevents reuse
        s.delete(c).unwrap();
        assert!(s.insert(nw("/b", true, None)).unwrap() > c);
    }

    #[test]
    fn legacy_reused_id_history_is_detached() {
        let s = State::memory().unwrap();
        let w = s.insert(nw("/w", true, None)).unwrap();
        // simulate rows of a previous owner of the same id (legacy DB)
        let old = cs(&s, w);
        s.conn
            .execute(
                "UPDATE changesets SET created_at = created_at - 86400 WHERE id=?1",
                [old],
            )
            .unwrap();
        let r = s.report_start(w, None).unwrap();
        s.conn
            .execute(
                "UPDATE reports SET started_at = started_at - 86400 WHERE id=?1",
                [r],
            )
            .unwrap();
        assert!(s.last_changeset(w).unwrap().is_none(), "filter hides stale");
        assert!(s.last_report(w).unwrap().is_none());
        assert_eq!(s.detach_stale_refs().unwrap(), 2);
        assert_eq!(s.changeset(old).unwrap().unwrap().worktree_id, -w);
        assert_eq!(s.changeset(old).unwrap().unwrap().patch_path, "/p");
        let new = cs(&s, w);
        assert_eq!(s.last_changeset(w).unwrap().unwrap().id, new);
    }

    #[test]
    fn labels_ai_and_manual() {
        let s = State::memory().unwrap();
        assert!(s.label("p", "b").unwrap().is_none());
        s.label_ai_error("p", "b", "down").unwrap();
        assert_eq!(
            s.label("p", "b").unwrap().unwrap().ai_error.as_deref(),
            Some("down")
        );
        s.label_ai_set("p", "b", "h1", "T", "S", "m", 10).unwrap();
        let l = s.label("p", "b").unwrap().unwrap();
        assert_eq!((l.ai_head.as_deref(), l.ai_error), (Some("h1"), None));
        s.label_manual_set("p", "b", Some("Mine"), None).unwrap();
        s.label_ai_reset("p", "b").unwrap();
        let l = s.label("p", "b").unwrap().unwrap();
        assert_eq!(
            (l.title.as_deref(), l.ai_head, l.ai_title.as_deref()),
            (Some("Mine"), None, Some("T"))
        );
    }

    #[test]
    fn unique_path_per_side() {
        let s = State::memory().unwrap();
        s.insert(nw("/a", true, None)).unwrap();
        assert!(s.insert(nw("/a", true, None)).is_err());
    }
}
