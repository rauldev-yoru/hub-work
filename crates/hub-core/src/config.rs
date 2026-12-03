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
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectCfg>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCfg {
    #[serde(default = "default_max")]
    pub max_worktrees: usize,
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
    /// commands run inside a new worktree after creation
    #[serde(default)]
    pub setup: Vec<String>,
    /// dev server command; placeholders {path} {port}
    pub dev_cmd: Option<String>,
    /// URL of the running dev server; placeholders {port}
    pub app_url: Option<String>,
    /// editor deep link; placeholders {path}
    pub editor_url: Option<String>,
    /// allow `update` (fetch + ff-only). Off for WSL: fetching there is Raul's.
    #[serde(default)]
    pub update: bool,
    /// named checks run by `validate` inside the worktree, in order
    #[serde(default)]
    pub validate: Vec<Check>,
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
        for (name, p) in &cfg.projects {
            if p.max_worktrees == 0 {
                bail!("project '{name}': max_worktrees must be >= 1");
            }
            if p.server.is_none() && p.wsl.is_none() {
                bail!("project '{name}': needs at least one side (server or wsl)");
            }
        }
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&s)
    }

    pub fn project(&self, name: Option<&str>) -> Result<(&str, &ProjectCfg)> {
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
            None => bail!("several projects configured, pass --project"),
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
    fn single_project_is_default() {
        let c = Config::parse(OK).unwrap();
        assert_eq!(c.project(None).unwrap().0, "yape");
        assert!(c.project(Some("nope")).is_err());
    }
}
