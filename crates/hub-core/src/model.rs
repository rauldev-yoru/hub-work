use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Server,
    Wsl,
}

impl Side {
    pub const ALL: [Side; 2] = [Side::Server, Side::Wsl];
    pub fn as_str(&self) -> &'static str {
        match self {
            Side::Server => "server",
            Side::Wsl => "wsl",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Side {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "server" => Ok(Side::Server),
            "wsl" => Ok(Side::Wsl),
            o => Err(format!("unknown side '{o}' (server|wsl)")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Raul,
    Agent,
    Cron,
    Adopted,
}

impl Origin {
    pub fn as_str(&self) -> &'static str {
        match self {
            Origin::Raul => "raul",
            Origin::Agent => "agent",
            Origin::Cron => "cron",
            Origin::Adopted => "adopted",
        }
    }
}

impl FromStr for Origin {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "raul" => Ok(Origin::Raul),
            "agent" => Ok(Origin::Agent),
            "cron" => Ok(Origin::Cron),
            "adopted" => Ok(Origin::Adopted),
            o => Err(format!("unknown origin '{o}'")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Worktree {
    pub id: i64,
    pub project: String,
    pub side: Side,
    pub branch: Option<String>,
    pub path: String,
    pub origin: Origin,
    pub port: Option<u16>,
    pub managed: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Clean,
    Dirty,
    Missing,
    Offline,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeView {
    #[serde(flatten)]
    pub wt: Worktree,
    pub health: Health,
    pub head: Option<String>,
    pub unpushed: Option<u32>,
    pub active: bool,
    /// dev server port is listening on that side
    pub dev_running: bool,
    pub app_url: Option<String>,
    pub editor_url: Option<String>,
    pub can_dev: bool,
    pub can_update: bool,
    /// configured validate checks exist for this side
    pub can_validate: bool,
    /// last validation report, if any
    pub report: Option<Report>,
    /// last captured change set (diff of tracked files), if any
    #[serde(default)]
    pub changeset: Option<ChangeSet>,
    /// short human title + summary of the branch (manual wins over AI)
    #[serde(default)]
    pub label: Option<crate::ai::Label>,
}

/// A diff captured from a worktree (typically a server cron run) that can be
/// re-applied elsewhere ("Promover a WSL"). The patch lives in the hub's state dir.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChangeSet {
    pub id: i64,
    pub worktree_id: i64,
    pub branch: Option<String>,
    /// full sha the diff applies on (HEAD of the worktree when captured)
    pub base: String,
    pub files: Vec<String>,
    pub insertions: u64,
    pub deletions: u64,
    pub bytes: u64,
    pub patch_path: String,
    pub created_at: i64,
    pub promoted_at: Option<i64>,
    /// worktree id created by the promotion
    pub promoted_to: Option<i64>,
    /// background promotion: running | ok | fail | interrupted (None = never tried)
    #[serde(default)]
    pub promote_status: Option<String>,
    /// current step while running (preflight, worktree, apply, node_modules, setup)
    #[serde(default)]
    pub promote_step: Option<String>,
    #[serde(default)]
    pub promote_started: Option<i64>,
    #[serde(default)]
    pub promote_finished: Option<i64>,
    /// error (fail) or warnings (ok)
    #[serde(default)]
    pub promote_message: Option<String>,
}

/// One "Actualizar main" attempt on a side (human-only action from the web).
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BaseUpdate {
    pub project: String,
    pub side: Side,
    pub branch: String,
    /// updated | up_to_date | needs_passphrase | fail
    pub status: String,
    pub old_sha: Option<String>,
    pub new_sha: Option<String>,
    /// Spanish message (with git stderr on failure); never contains secrets
    pub message: Option<String>,
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActiveContext {
    pub project: String,
    pub worktree_id: i64,
    pub side: Side,
    pub branch: Option<String>,
    pub path: String,
    pub port: Option<u16>,
    pub host: String,
    /// project's server clone policy (readonly | normal); the plugin tells
    /// agents whether they may commit on the server
    #[serde(default)]
    pub server_clone: Option<String>,
    /// branch label (filled on read, never stored in active.json)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CheckResult {
    pub name: String,
    pub cmd: String,
    pub code: i32,
    pub ok: bool,
    pub duration_ms: u64,
    /// last lines of combined stdout+stderr
    pub tail: String,
}

/// status: queued | running | ok | fail | interrupted
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Report {
    pub id: i64,
    pub worktree_id: i64,
    pub status: String,
    pub head: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub checks: Vec<CheckResult>,
    /// check being executed right now (running only)
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub current_started: Option<i64>,
    #[serde(default)]
    pub queued_at: Option<i64>,
    /// 1-based FIFO position while `queued`
    #[serde(default)]
    pub queue_position: Option<usize>,
    /// check names fixed when the run was queued/started (None = rows before this column)
    #[serde(default)]
    pub planned: Option<Vec<String>>,
}

/// A tsc/lint/test/build run seen inside a known worktree.
/// source: hook (Hermes plugin) | scan (process scanner); status: running | done | lost
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Activity {
    pub id: i64,
    pub key: String,
    pub worktree_id: i64,
    pub kind: String,
    pub source: String,
    pub who: Option<String>,
    pub command: String,
    pub background: bool,
    pub started_at: i64,
    pub last_seen: i64,
    pub finished_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub status: String,
    pub tail: Option<String>,
    /// moved into the hub's resource slice by the scanner
    #[serde(default)]
    pub contained: bool,
    /// wall time of a finished run (ms precision for hook-recorded runs)
    #[serde(default)]
    pub duration_ms: Option<i64>,
}
