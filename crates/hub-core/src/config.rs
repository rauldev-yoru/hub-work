use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::model::Side;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// ssh host alias for the WSL side
    #[serde(default = "default_wsl_host")]
    pub wsl_host: String,
    /// shell lines prepended to every remote WSL script (PATH for nvm, etc.)
    #[serde(default)]
    pub wsl_prelude: Vec<String>,
    /// shell lines prepended to every local (server) script
    #[serde(default)]
    pub server_prelude: Vec<String>,
    /// heavy jobs (validations + hub-started dev servers) allowed at once;
    /// extra validations wait in a FIFO queue, extra dev starts are refused
    #[serde(default = "default_heavy")]
    pub max_heavy_jobs: usize,
    /// change sets kept per project (newest first); older ones are pruned
    #[serde(default = "default_cs_keep")]
    pub changesets_keep: usize,
    /// change sets older than this are pruned (unless their promotion is pending)
    #[serde(default = "default_cs_days")]
    pub changesets_max_days: u32,
    /// VS Code CLI of Raul's PC, run on the WSL side through interop ("Abrir en PC")
    #[serde(default = "default_pc_code")]
    pub pc_code: String,
    /// extra `host[:port]` names hub-server accepts in `Host` (DNS-rebinding
    /// guard), e.g. the `tailscale serve` name; loopback names for the listen
    /// port are always allowed (`hosts::HostAllowlist`)
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectCfg>,
    /// Zellij layouts + status plugin (`hw layout`)
    #[serde(default)]
    pub zellij: crate::zellij::ZellijCfg,
    /// AI labels (title + summary per branch) via a local Ollama
    #[serde(default)]
    pub ai: crate::ai::AiCfg,
    /// OpenCode v2 servers per side (`[opencode.server]` / `[opencode.wsl]`)
    #[serde(default)]
    pub opencode: crate::opencode::OpenCodeCfg,
    /// Pizarra (whiteboard → Windows PC through enishi); absent = not configured
    #[serde(default)]
    pub pizarra: Option<crate::pizarra::PizarraCfg>,
    /// Codex desktop app bridge (personal); absent = not configured
    #[serde(default)]
    pub codex: Option<crate::codex::CodexCfg>,
}

fn default_pc_code() -> String {
    "/mnt/c/Program Files/Microsoft VS Code/bin/code".into()
}

/// Resource containment for heavy jobs of one side (systemd user scopes under
/// `slice`). Empty strings / None = not set. WSL: memory only (no cpu delegation).
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "default_slice")]
    pub slice: String,
    /// per job
    pub memory_high: Option<String>,
    pub memory_max: Option<String>,
    pub cpu_quota: Option<String>,
    pub io_weight: Option<u32>,
    #[serde(default = "default_nice")]
    pub nice: i32,
    /// whole slice (sum of every heavy job)
    pub slice_memory_max: Option<String>,
    pub slice_memory_high: Option<String>,
    pub slice_cpu_quota: Option<String>,
}

fn default_slice() -> String {
    "hub-heavy.slice".into()
}
fn default_nice() -> i32 {
    10
}
fn default_cs_keep() -> usize {
    20
}
fn default_cs_days() -> u32 {
    30
}
fn default_heavy() -> usize {
    2
}

/// cgroup path of a user slice relative to the user manager: `a-b.slice` →
/// `a.slice/a-b.slice` (systemd nests dash-separated slice names).
pub fn slice_path(slice: &str) -> String {
    let stem = slice.strip_suffix(".slice").unwrap_or(slice);
    let parts: Vec<&str> = stem.split('-').collect();
    (1..=parts.len())
        .map(|i| format!("{}.slice", parts[..i].join("-")))
        .collect::<Vec<_>>()
        .join("/")
}

impl Limits {
    fn props(pairs: &[(&str, Option<String>)]) -> String {
        pairs
            .iter()
            .filter_map(|(k, v)| {
                v.as_ref()
                    .filter(|v| !v.is_empty())
                    .map(|v| format!(" -p {k}={v}"))
            })
            .collect()
    }

    /// Shell prefix that runs a command inside a transient scope of the slice.
    /// Falls back to plain `nice` when systemd-run is unusable on that side.
    pub fn prefix(&self, unit: Option<&str>) -> String {
        let p = Self::props(&[
            ("MemoryHigh", self.memory_high.clone()),
            ("MemoryMax", self.memory_max.clone()),
            ("CPUQuota", self.cpu_quota.clone()),
            ("IOWeight", self.io_weight.map(|w| w.to_string())),
        ]);
        let u = unit.map(|u| format!(" --unit={u}")).unwrap_or_default();
        format!(
            "systemd-run --user --scope --quiet --collect{u} --slice={s}{p} nice -n {n}",
            s = self.slice,
            n = self.nice
        )
    }

    /// Idempotent `set-property --runtime` for the slice-wide caps (may be empty).
    pub fn slice_setup(&self) -> String {
        let p: Vec<String> = [
            ("MemoryMax", &self.slice_memory_max),
            ("MemoryHigh", &self.slice_memory_high),
            ("CPUQuota", &self.slice_cpu_quota),
        ]
        .iter()
        .filter_map(|(k, v)| {
            v.as_ref()
                .filter(|v| !v.is_empty())
                .map(|v| format!("{k}={v}"))
        })
        .collect();
        if p.is_empty() {
            return String::new();
        }
        format!(
            "systemctl --user set-property --runtime {} {} >/dev/null 2>&1 || true",
            self.slice,
            p.join(" ")
        )
    }

    /// Wrap `bash -c <cmd>`: scope (named `unit` when given, so it can be
    /// found/stopped later) when systemd-run works, else nice only.
    pub fn wrap(&self, cmd: &str, unit: Option<&str>) -> String {
        let c = crate::exec::q(cmd);
        format!(
            "{setup}; if systemd-run --user --scope --quiet --collect true >/dev/null 2>&1; then {pre} bash -c {c}; else nice -n {n} bash -c {c}; fi",
            setup = if self.slice_setup().is_empty() { "true".into() } else { self.slice_setup() },
            pre = self.prefix(unit),
            n = self.nice
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCfg {
    #[serde(default = "default_max")]
    pub max_worktrees: usize,
    /// policy of the server-side clone: `readonly` (commits/push blocked by the
    /// clone's guard, validation only — Yape) or `normal` (agents may commit and
    /// push on the server — personal projects)
    #[serde(default)]
    pub server_clone: CloneMode,
    pub server: Option<SideCfg>,
    pub wsl: Option<SideCfg>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct SideCfg {
    pub repo_path: String,
    pub worktree_root: String,
    pub port_base: u16,
    #[serde(default)]
    pub node_modules: NodeModules,
    /// gitignored files copied from the main checkout (`repo_path`) into each
    /// new worktree when present there (e.g. `.env`); missing ones are skipped
    #[serde(default)]
    pub env_files: Vec<String>,
    /// hook commands run inside a new worktree after node_modules + env files
    /// (old name `setup`); placeholders {path} {repo} {port}. Failures are warnings.
    #[serde(default, alias = "setup")]
    pub post_create: Vec<String>,
    /// dev server command; placeholders {path} {port}
    pub dev_cmd: Option<String>,
    /// URL of the running dev server; placeholders {port}
    pub app_url: Option<String>,
    /// editor deep link; placeholders {path}
    pub editor_url: Option<String>,
    /// `code --remote` authority used by "Abrir en PC" for worktrees of this side
    /// (default: wsl → `wsl+Ubuntu`, server → `ssh-remote+homelab`)
    #[serde(default)]
    pub editor_remote: Option<String>,
    /// allow `update` (fetch + ff-only). Off for WSL: fetching there is Raul's.
    #[serde(default)]
    pub update: bool,
    /// named checks run by `validate` inside the worktree, in order
    #[serde(default)]
    pub validate: Vec<Check>,
    /// containment for hub-run heavy jobs on this side
    pub limits: Option<Limits>,
    /// move external heavy processes (agents, manual runs) found by the
    /// scanner into the slice (only processes of this user's systemd tree)
    #[serde(default)]
    pub contain_external: bool,
    /// ssh-agent socket used for git over ssh on this side ("Actualizar main");
    /// set when GitHub access there is an ssh key with a passphrase
    #[serde(default)]
    pub agent_socket: Option<String>,
    /// key loaded into that agent (default: first IdentityFile of `ssh -G <origin host>`)
    #[serde(default)]
    pub ssh_key: Option<String>,
    /// ssh host whose identity is the GitHub key (`ssh -G <host>`; default:
    /// host of `origin`, else github.com). Status reports "SSH GitHub" loaded
    /// only when THIS key's fingerprint is in the agent.
    #[serde(default)]
    pub github_host: Option<String>,
    /// tests watch command for the Zellij layout's "tests" pane (pane starts suspended)
    #[serde(default)]
    pub watch_cmd: Option<String>,
}

/// Server clone policy (per project).
#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum CloneMode {
    /// commits/push blocked on the server (push URL DISABLED + failing pre-commit hook)
    #[default]
    Readonly,
    /// a normal checkout: the server may commit and push
    Normal,
}

impl CloneMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CloneMode::Readonly => "readonly",
            CloneMode::Normal => "normal",
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub cmd: String,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum NodeModules {
    /// cp -al <repo>/node_modules (hardlinks; Turbopack rejects symlinks)
    Hardlink,
    #[default]
    None,
}

fn default_max() -> usize {
    5
}
fn default_wsl_host() -> String {
    "wsl-pc".into()
}

impl ProjectCfg {
    pub fn fill(t: &str, path: &str, port: Option<u16>) -> String {
        t.replace("{path}", path)
            .replace("{port}", &port.map(|p| p.to_string()).unwrap_or_default())
    }

    /// Sides that are configured.
    pub fn sides(&self) -> Vec<Side> {
        Side::ALL
            .iter()
            .copied()
            .filter(|s| self.side(*s).is_some())
            .collect()
    }

    pub fn side(&self, side: Side) -> Option<&SideCfg> {
        match side {
            Side::Server => self.server.as_ref(),
            Side::Wsl => self.wsl.as_ref(),
        }
    }
}

impl Config {
    pub fn parse(s: &str) -> Result<Self> {
        let cfg: Config = toml::from_str(s).context("invalid config")?;
        if cfg.max_heavy_jobs == 0 {
            bail!("max_heavy_jobs must be >= 1");
        }
        crate::hosts::validate(&cfg.allowed_hosts)?;
        for (name, p) in &cfg.projects {
            if p.max_worktrees == 0 {
                bail!("project '{name}': max_worktrees must be >= 1");
            }
            if p.server.is_none() && p.wsl.is_none() {
                bail!("project '{name}': needs at least one side (server or wsl)");
            }
        }
        if let Some(p) = &cfg.pizarra {
            p.validate()?;
        }
        if let Some(c) = &cfg.codex {
            c.validate()?;
        }
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&s)
    }

    pub fn project(&self, name: Option<&str>) -> Result<(&str, &ProjectCfg)> {
        self.project_or(name, None)
    }

    /// Like [`Config::project`], falling back to `default` (the active project)
    /// when no name is given and several projects exist.
    pub fn project_or(
        &self,
        name: Option<&str>,
        default: Option<&str>,
    ) -> Result<(&str, &ProjectCfg)> {
        let name = name.or(default.filter(|d| self.projects.contains_key(*d)));
        match name {
            Some(n) => self
                .projects
                .get_key_value(n)
                .map(|(k, v)| (k.as_str(), v))
                .with_context(|| format!("unknown project '{n}'")),
            None if self.projects.len() == 1 => {
                let (k, v) = self.projects.iter().next().unwrap();
                Ok((k.as_str(), v))
            }
            None => bail!("several projects configured and none is active: pass --project (or `hw project use <name>`)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"
[projects.yape.wsl]
repo_path = "~/Yape/app"
worktree_root = "~/Yape/wt"
port_base = 3100
node_modules = "hardlink"
"#;

    #[test]
    fn defaults() {
        let c = Config::parse(OK).unwrap();
        let p = &c.projects["yape"];
        assert_eq!(p.max_worktrees, 5);
        assert_eq!(c.wsl_host, "wsl-pc");
        assert_eq!(p.wsl.as_ref().unwrap().node_modules, NodeModules::Hardlink);
        assert!(p.server.is_none());
    }

    #[test]
    fn validate_checks_parse() {
        let s = format!(
            "{OK}validate = [{{ name = \"tsc\", cmd = \"npm run tsc\" }}, {{ name = \"lint\", cmd = \"npm run lint\" }}]\n"
        );
        let c = Config::parse(&s).unwrap();
        let v = &c.projects["yape"].wsl.as_ref().unwrap().validate;
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].name, "tsc");
        assert!(Config::parse(OK).unwrap().projects["yape"]
            .wsl
            .as_ref()
            .unwrap()
            .validate
            .is_empty());
    }

    #[test]
    fn limits_build_scope_prefix() {
        let s = format!("max_heavy_jobs = 3\n{OK}limits = {{ memory_high = \"6G\", memory_max = \"8G\", cpu_quota = \"600%\", io_weight = 50, slice_memory_max = \"12G\" }}\ncontain_external = true\n");
        let c = Config::parse(&s).unwrap();
        assert_eq!(c.max_heavy_jobs, 3);
        let w = c.projects["yape"].wsl.as_ref().unwrap();
        assert!(w.contain_external);
        let l = w.limits.as_ref().unwrap();
        assert_eq!(
            l.prefix(None),
            "systemd-run --user --scope --quiet --collect --slice=hub-heavy.slice -p MemoryHigh=6G -p MemoryMax=8G -p CPUQuota=600% -p IOWeight=50 nice -n 10"
        );
        assert!(l.slice_setup().contains("hub-heavy.slice MemoryMax=12G"));
        assert!(l
            .wrap("x", Some("hub-dev-3"))
            .contains("--unit=hub-dev-3 --slice"));
        assert_eq!(Config::parse(OK).unwrap().max_heavy_jobs, 2);
    }

    #[test]
    fn nested_slice_path() {
        assert_eq!(slice_path("hub-heavy.slice"), "hub.slice/hub-heavy.slice");
        assert_eq!(slice_path("x.slice"), "x.slice");
    }

    #[test]
    fn needs_a_side() {
        let e = Config::parse("[projects.x]\nmax_worktrees = 3\n").unwrap_err();
        assert!(format!("{e:#}").contains("at least one side"));
    }

    #[test]
    fn zero_cap_rejected() {
        let s = format!("{OK}\n").replace(
            "[projects.yape.wsl]",
            "[projects.yape]\nmax_worktrees = 0\n[projects.yape.wsl]",
        );
        assert!(Config::parse(&s).is_err());
    }

    #[test]
    fn policy_hooks_and_active_default() {
        let s = format!("{OK}post_create = [\"cp -a {{repo}}/.husky/_ .husky/_\"]\nenv_files = [\".env\"]\n[projects.b]\nserver_clone = \"normal\"\n[projects.b.server]\nrepo_path = \"/r\"\nworktree_root = \"/w\"\nport_base = 3300\nsetup = [\"x\"]\n");
        let c = Config::parse(&s).unwrap();
        assert_eq!(c.projects["yape"].server_clone, CloneMode::Readonly);
        assert_eq!(c.projects["b"].server_clone, CloneMode::Normal);
        let w = c.projects["yape"].wsl.as_ref().unwrap();
        assert_eq!(w.env_files, vec![".env"]);
        assert_eq!(w.post_create.len(), 1);
        // old `setup` key still parses
        assert_eq!(
            c.projects["b"].server.as_ref().unwrap().post_create,
            vec!["x"]
        );
        assert!(c.project(None).is_err());
        assert_eq!(c.project_or(None, Some("b")).unwrap().0, "b");
        assert!(c.project_or(None, Some("gone")).is_err());
        assert_eq!(c.project_or(Some("yape"), Some("b")).unwrap().0, "yape");
        assert_eq!(c.projects["b"].sides(), vec![Side::Server]);
    }

    #[test]
    fn single_project_is_default() {
        let c = Config::parse(OK).unwrap();
        assert_eq!(c.project(None).unwrap().0, "yape");
        assert!(c.project(Some("nope")).is_err());
    }
}
