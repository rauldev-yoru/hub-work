use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use crate::model::Side;
use crate::modules::ModuleInfo;

/// Parsed config of a module that claims its own section (`ModuleInfo::config_parse`).
pub type ModuleCfg = Arc<dyn Any + Send + Sync>;
/// Parser of a claimed section: the raw TOML value in, the module's validated type out.
pub type ConfigParse = fn(toml::Value) -> Result<ModuleCfg>;

/// Sections claimed by modules, by module id (empty while every module section is
/// still a typed field below).
#[derive(Clone, Default)]
pub struct ModuleCfgs(BTreeMap<&'static str, ModuleCfg>);

impl ModuleCfgs {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for ModuleCfgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

#[derive(Deserialize)]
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
    /// sections claimed by modules through the catalog (two-phase parse, see
    /// [`Config::parse`]); read with [`Config::module`]
    #[serde(skip)]
    pub modules: ModuleCfgs,
}

/// Same text as a derived `Debug` (the hub logs and tests compare it); `modules`
/// only appears when a module claimed a section.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // exhaustive on purpose: a new field fails to compile until it is printed here
        let Config {
            wsl_host,
            wsl_prelude,
            server_prelude,
            max_heavy_jobs,
            changesets_keep,
            changesets_max_days,
            pc_code,
            allowed_hosts,
            projects,
            zellij,
            ai,
            opencode,
            pizarra,
            codex,
            modules,
        } = self;
        let mut d = f.debug_struct("Config");
        d.field("wsl_host", wsl_host)
            .field("wsl_prelude", wsl_prelude)
            .field("server_prelude", server_prelude)
            .field("max_heavy_jobs", max_heavy_jobs)
            .field("changesets_keep", changesets_keep)
            .field("changesets_max_days", changesets_max_days)
            .field("pc_code", pc_code)
            .field("allowed_hosts", allowed_hosts)
            .field("projects", projects)
            .field("zellij", zellij)
            .field("ai", ai)
            .field("opencode", opencode)
            .field("pizarra", pizarra)
            .field("codex", codex);
        if !modules.is_empty() {
            d.field("modules", modules);
        }
        d.finish()
    }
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
    /// Two-phase parse. Phase 1: each catalog module with a `config_parse` claims its
    /// `config_key` section and parses/validates its own type. Phase 2: the core takes
    /// the rest into the typed struct, which still rejects any leftover top-level key.
    /// Without a claimed section present the file is parsed exactly as before (same
    /// result, same error texts with line/column).
    pub fn parse(s: &str) -> Result<Self> {
        Self::parse_with(s, crate::modules::CATALOG)
    }

    fn parse_with(s: &str, catalog: &[&ModuleInfo]) -> Result<Self> {
        let claims: Vec<(&'static str, &'static str, ConfigParse)> = catalog
            .iter()
            .filter_map(|m| Some((m.id, m.config_key?, m.config_parse?)))
            .collect();
        let mut table = match claims.is_empty() {
            true => None,
            false => toml::from_str::<toml::Table>(s).ok(),
        };
        let mut modules = ModuleCfgs::default();
        if let Some(t) = table.as_mut() {
            for (id, key, parse) in &claims {
                if let Some(v) = t.remove(*key) {
                    let c = parse(v).with_context(|| format!("invalid config: section [{key}]"))?;
                    modules.0.insert(id, c);
                }
            }
        }
        let mut cfg: Config = match table {
            Some(t) if !modules.is_empty() => {
                toml::Value::Table(t).try_into().context("invalid config")?
            }
            _ => toml::from_str(s).context("invalid config")?,
        };
        cfg.modules = modules;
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

    /// Config of a module that claimed its section (`None` = section absent).
    pub fn module<T: Any + Send + Sync>(&self, id: &str) -> Option<&T> {
        self.modules.0.get(id)?.downcast_ref()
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

    // ── module section claiming (two-phase parse) ─────────────────────────────
    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(deny_unknown_fields)]
    struct DemoCfg {
        n: u32,
    }

    fn demo_parse(v: toml::Value) -> Result<ModuleCfg> {
        let c: DemoCfg = v.try_into()?;
        if c.n == 0 {
            bail!("n must be >= 1");
        }
        Ok(Arc::new(c))
    }

    const DEMO: ModuleInfo = ModuleInfo {
        id: "demo",
        title: "Demo",
        requires: &[],
        agent_facing: false,
        server: true,
        config_key: Some("demo"),
        config_parse: Some(demo_parse),
        tools: &[],
        pieces: &[],
        section: "sistema",
    };

    /// Typed sections of the core struct (module sections not migrated yet).
    const TYPED_SECTIONS: &[&str] = &["zellij", "ai", "opencode", "pizarra", "codex"];

    #[test]
    fn claimed_section_is_parsed_by_its_module() {
        let c = Config::parse_with(&format!("{OK}[demo]\nn = 3\n"), &[&DEMO]).unwrap();
        assert_eq!(c.module::<DemoCfg>("demo"), Some(&DemoCfg { n: 3 }));
        assert_eq!(
            c.module::<String>("demo"),
            None,
            "typed getter checks the type"
        );
        assert_eq!(c.projects["yape"].wsl.as_ref().unwrap().port_base, 3100);
        assert!(format!("{c:?}").contains("modules: {\"demo\"}"));
        // absent section = not configured, never an error
        let c = Config::parse_with(OK, &[&DEMO]).unwrap();
        assert!(c.module::<DemoCfg>("demo").is_none() && c.modules.is_empty());
        // the module validates its own type; the error names the section
        for bad in [
            "[demo]\nn = 0\n",
            "[demo]\nn = \"x\"\n",
            "[demo]\nn = 1\nm = 2\n",
        ] {
            let e = Config::parse_with(&format!("{OK}{bad}"), &[&DEMO]).unwrap_err();
            assert!(format!("{e:#}").contains("section [demo]"), "{e:#}");
        }
    }

    #[test]
    fn leftover_sections_are_still_rejected() {
        let unknown = format!("{OK}[nosuch]\nx = 1\n");
        for catalog in [&[][..], &[&DEMO][..]] {
            let e = Config::parse_with(&unknown, catalog).unwrap_err();
            assert!(format!("{e:#}").contains("unknown field `nosuch`"), "{e:#}");
        }
        // with a claimed section present the rest is still strict
        let e = Config::parse_with(&format!("{OK}[demo]\nn = 1\n[nosuch]\nx = 1\n"), &[&DEMO])
            .unwrap_err();
        assert!(format!("{e:#}").contains("unknown field `nosuch`"), "{e:#}");
        let e =
            Config::parse_with(&format!("bogus = 1\n[demo]\nn = 1\n{OK}"), &[&DEMO]).unwrap_err();
        assert!(format!("{e:#}").contains("unknown field `bogus`"), "{e:#}");
        // a section nobody claims is unknown, even when it is some module's key
        let e = Config::parse_with(&format!("{OK}[demo]\nn = 1\n"), &[]).unwrap_err();
        assert!(format!("{e:#}").contains("unknown field `demo`"), "{e:#}");
        // core validation still runs on the claimed path
        let e = Config::parse_with(
            &format!("max_heavy_jobs = 0\n[demo]\nn = 1\n{OK}"),
            &[&DEMO],
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("max_heavy_jobs"), "{e:#}");
    }

    /// Without claimed sections the two-phase parse IS the old single serde parse:
    /// same Debug text (no `modules` field) and same error text (with line/column).
    #[test]
    fn example_config_parses_like_the_single_phase_parse() {
        let ex = include_str!("../../../examples/config.toml");
        let legacy: Config = toml::from_str(ex).unwrap();
        for catalog in [crate::modules::CATALOG, &[&DEMO][..]] {
            let c = Config::parse_with(ex, catalog).unwrap();
            assert_eq!(format!("{c:?}"), format!("{legacy:?}"));
            assert_eq!(format!("{c:#?}"), format!("{legacy:#?}"));
            assert!(!format!("{c:?}").contains(", modules: "));
        }
        let bad = format!("{OK}allowed_hosts = [\"x\"]\n");
        let legacy = toml::from_str::<Config>(&bad).unwrap_err().to_string();
        let e = Config::parse(&bad).unwrap_err();
        assert!(
            format!("{e:#}").contains(&legacy) && legacy.contains("TOML parse error at line"),
            "{e:#}"
        );
    }

    #[test]
    fn every_module_section_has_one_owner() {
        for m in crate::modules::CATALOG {
            let Some(k) = m.config_key else { continue };
            assert_eq!(
                TYPED_SECTIONS.contains(&k),
                m.config_parse.is_none(),
                "[{k}] of {} must be a typed core field XOR claimed by the module",
                m.id
            );
        }
        for k in TYPED_SECTIONS {
            assert!(crate::modules::CATALOG
                .iter()
                .any(|m| m.config_key == Some(k)));
        }
    }
}
