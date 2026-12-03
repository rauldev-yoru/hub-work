use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::Path;

use crate::model::{CheckResult, Origin, Report, Side, Worktree};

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
";

fn now() -> i64 {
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
    })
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
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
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
        self.conn.execute(
            "INSERT INTO worktrees (project, side, branch, path, origin, port, managed, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                w.project,
                w.side.as_str(),
                w.branch,
                w.path,
                w.origin.as_str(),
                w.port.map(|p| p as i64),
                w.managed as i64,
                now()
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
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
                "SELECT * FROM reports WHERE worktree_id=?1 ORDER BY id DESC LIMIT 1",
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

    /// Mark every `running` report as interrupted (the server restarted mid-run).
    pub fn interrupt_running(&self) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE reports SET status='interrupted', finished_at=?1 WHERE status='running'",
            [now()],
        )?)
    }

    pub fn set_active(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO active (k, worktree_id) VALUES (1, ?1)
             ON CONFLICT(k) DO UPDATE SET worktree_id = excluded.worktree_id",
            [id],
        )?;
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
    fn unique_path_per_side() {
        let s = State::memory().unwrap();
        s.insert(nw("/a", true, None)).unwrap();
        assert!(s.insert(nw("/a", true, None)).is_err());
    }
}
