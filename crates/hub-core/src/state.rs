use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::Path;

use crate::model::{Origin, Side, Worktree};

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
    fn unique_path_per_side() {
        let s = State::memory().unwrap();
        s.insert(nw("/a", true, None)).unwrap();
        assert!(s.insert(nw("/a", true, None)).is_err());
    }
}
