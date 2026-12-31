//! Zellij integration: KDL layouts per worktree (tab named after the branch,
//! panes shell / dev log / tests watch / lazygit) and the tab ↔ worktree map
//! the `zellij-hub` plugin uses for two-way active sync.
//!
//! Pure functions only; `Hub` glue lives in `hub.rs`.
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::exec::{q, qp};
use crate::model::{Side, Worktree};

/// `[zellij]` section of the config.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ZellijCfg {
    /// side where Zellij runs (Raul: WSL)
    #[serde(default = "default_viewer")]
    pub viewer: Side,
    /// ssh alias that reaches the server *from the viewer* (VS Code Remote-SSH uses `homelab`)
    #[serde(default = "default_server_host")]
    pub server_host: String,
    /// plugin URL as Zellij sees it on the viewer
    #[serde(default = "default_plugin")]
    pub plugin: String,
    /// hub base URL the plugin polls (no trailing slash). Unset: derived
    /// from the first `allowed_hosts` entry (see [`ZellijCfg::resolve_hub_url`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_url: Option<String>,
}

impl Default for ZellijCfg {
    fn default() -> Self {
        Self {
            viewer: default_viewer(),
            server_host: default_server_host(),
            plugin: default_plugin(),
            hub_url: None,
        }
    }
}

fn default_viewer() -> Side {
    Side::Wsl
}
fn default_server_host() -> String {
    "homelab".into()
}
fn default_plugin() -> String {
    "file:~/.config/zellij/plugins/zellij-hub.wasm".into()
}

impl ZellijCfg {
    /// URL the plugin polls: explicit `[zellij] hub_url`, else `https://` +
    /// the first `allowed_hosts` entry (the `tailscale serve` name + https
    /// port the hub already accepts). No built-in host: without either, layouts
    /// fail with a message saying what to configure.
    pub fn resolve_hub_url(&self, allowed_hosts: &[String]) -> Result<String> {
        if let Some(u) = self.hub_url.as_deref().map(str::trim) {
            if !u.is_empty() {
                return Ok(u.to_string());
            }
        }
        match allowed_hosts.first() {
            Some(h) => Ok(format!("https://{h}")),
            None => bail!(
                "falta la URL del hub para Zellij: define [zellij] hub_url (p. ej. \"https://<host>.<tailnet>.ts.net:8796\") o allowed_hosts en config.toml"
            ),
        }
    }
}

/// One tab to render.
#[derive(Debug, Clone)]
pub struct TabSpec {
    pub name: String,
    pub wt: Worktree,
    /// tests watch command of the worktree's side (`watch_cmd`)
    pub watch_cmd: Option<String>,
    /// PATH-like lines run before commands on that side (never secrets)
    pub prelude: Vec<String>,
}

/// Tab names for a set of worktrees, index-aligned. Branch name (or `#id`
/// when detached); a branch present more than once gets ` @side` (and
/// ` #id` if still ambiguous) so every name is unique and stable.
pub fn tab_names(wts: &[Worktree]) -> Vec<String> {
    let base = |w: &Worktree| w.branch.clone().unwrap_or_else(|| format!("#{}", w.id));
    let count = |f: &dyn Fn(&Worktree) -> String, n: &str| wts.iter().filter(|w| f(w) == n).count();
    let with_side = |w: &Worktree| format!("{} @{}", base(w), w.side);
    wts.iter()
        .map(|w| {
            let b = base(w);
            if count(&base, &b) == 1 {
                b
            } else if count(&with_side, &with_side(w)) == 1 {
                with_side(w)
            } else {
                format!("{} #{}", with_side(w), w.id)
            }
        })
        .collect()
}

/// KDL string literal.
fn k(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

struct Ctx<'a> {
    viewer: Side,
    cfg: &'a ZellijCfg,
    wsl_host: &'a str,
}

impl Ctx<'_> {
    fn host(&self, side: Side) -> &str {
        match side {
            Side::Server => &self.cfg.server_host,
            Side::Wsl => self.wsl_host,
        }
    }

    /// `command=… { args … }` running `script` (bash) on the worktree's side.
    fn command(&self, t: &TabSpec, script: &str) -> String {
        let mut s = t.prelude.join("; ");
        if !s.is_empty() {
            s.push_str("; ");
        }
        s.push_str(script);
        let args: Vec<String> = if t.wt.side == self.viewer {
            vec!["bash".into(), "-lic".into(), s]
        } else {
            vec![
                "ssh".into(),
                "-t".into(),
                self.host(t.wt.side).into(),
                format!("bash -lic {}", q(&s)),
            ]
        };
        let rest: Vec<String> = args[1..].iter().map(|a| k(a)).collect();
        format!("command={} {{ args {}; }}", k(&args[0]), rest.join(" "))
    }

    fn tab(&self, t: &TabSpec, focus: bool) -> String {
        let w = &t.wt;
        let local = w.side == self.viewer;
        let p = qp(&w.path);
        let mut out = format!("    tab name={}", k(&t.name));
        if local {
            out.push_str(&format!(" cwd={}", k(&w.path)));
        }
        if focus {
            out.push_str(" focus=true");
        }
        out.push_str(" {\n");
        out.push_str("        pane split_direction=\"vertical\" {\n");
        // shell
        if local {
            out.push_str("            pane name=\"shell\" focus=true size=\"55%\"\n");
        } else {
            out.push_str(&format!(
                "            pane name=\"shell\" focus=true size=\"55%\" command={} {{ args \"-t\" {} {}; }}\n",
                k("ssh"),
                k(self.host(w.side)),
                k(&format!("cd {p} && exec \"$SHELL\" -l"))
            ));
        }
        out.push_str("            pane stacked=true {\n");
        let dev = format!(
            "echo 'dev log #{id} ({side}) — arranca el dev server desde el hub'; tail -n 200 -F \"$HOME/.local/state/hub-work/dev/{id}.log\"",
            id = w.id,
            side = w.side
        );
        out.push_str(&format!(
            "                pane name=\"dev\" expanded=true {}\n",
            self.command(t, &dev)
        ));
        let tests = match &t.watch_cmd {
            Some(c) => format!("cd {p} && {c}"),
            None => format!(
                "cd {p} && echo 'sin watch_cmd para el lado {}: configúralo en el hub'; exec \"$SHELL\" -l",
                w.side
            ),
        };
        out.push_str(&format!(
            "                pane name=\"tests\" start_suspended=true {}\n",
            self.command(t, &tests)
        ));
        let lg = format!(
            "cd {p} && if command -v lazygit >/dev/null; then exec lazygit; else echo 'lazygit no instalado en este lado'; exec \"$SHELL\" -l; fi"
        );
        out.push_str(&format!(
            "                pane name=\"lazygit\" {}\n",
            self.command(t, &lg)
        ));
        out.push_str("            }\n        }\n    }\n");
        out
    }
}

fn template(cfg: &ZellijCfg, hub_url: &str) -> String {
    let mut out = String::from("    default_tab_template {\n");
    out.push_str("        pane size=1 borderless=true {\n            plugin location=\"zellij:tab-bar\"\n        }\n");
    out.push_str("        children\n");
    out.push_str(&format!(
        "        pane size=1 borderless=true {{\n            plugin location={} {{\n                hub_url {}\n            }}\n        }}\n",
        k(&cfg.plugin),
        k(hub_url)
    ));
    out.push_str("    }\n");
    out
}

/// Base layout of `hwz`: ONE plain terminal tab (no worktree tabs until the
/// hub picker opens them). Tabs created later (Alt+t) reuse the template:
/// tab bar on top, hub bar (shortcuts + worktree status) at the bottom.
/// `hub_url` = [`ZellijCfg::resolve_hub_url`].
pub fn render_base(cfg: &ZellijCfg, hub_url: &str) -> String {
    let mut out = String::from(
        "// generated by hub-work (`hw layout --base`); regenerate instead of editing\nlayout {\n",
    );
    out.push_str(&template(cfg, hub_url));
    out.push_str("    tab name=\"terminal\" focus=true {\n        pane\n    }\n}\n");
    out
}

/// Full layout: every tab gets the tab bar on top and the hub status plugin
/// at the bottom. `focus` = worktree id whose tab starts focused; `hub_url`
/// = [`ZellijCfg::resolve_hub_url`].
pub fn render(
    tabs: &[TabSpec],
    focus: Option<i64>,
    viewer: Side,
    cfg: &ZellijCfg,
    hub_url: &str,
    wsl_host: &str,
) -> String {
    let ctx = Ctx {
        viewer,
        cfg,
        wsl_host,
    };
    let mut out = String::from(
        "// generated by hub-work (`hw layout`); regenerate instead of editing\nlayout {\n",
    );
    out.push_str(&template(cfg, hub_url));
    let focus = focus.filter(|f| tabs.iter().any(|t| t.wt.id == *f));
    for (i, t) in tabs.iter().enumerate() {
        let f = match focus {
            Some(id) => t.wt.id == id,
            None => i == 0,
        };
        out.push_str(&ctx.tab(t, f));
    }
    out.push_str("}\n");
    out
}

/// Row of the tab ↔ worktree map served to the plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TabMap {
    pub tab: String,
    pub project: String,
    pub worktree_id: i64,
    pub side: Side,
    pub branch: Option<String>,
    /// status of the last validation (queued|running|ok|fail|interrupted)
    pub validation: Option<String>,
}

/// Row of the Alt+p hub picker (`GET /api/zellij/picker`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PickerItem {
    pub project: String,
    pub worktree_id: i64,
    pub side: Side,
    pub branch: Option<String>,
    /// Zellij tab name (unique across projects)
    pub tab: String,
    /// clean | dirty | missing | offline
    pub health: String,
    pub validation: Option<String>,
    pub active: bool,
    pub dev_running: bool,
    /// branch label (AI or manual), if any
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

/// Cheap snapshot for the plugin (DB + /proc only, no git/ssh).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ZellijStatus {
    /// active project (web switcher / `hw project use` / last `use`)
    #[serde(default)]
    pub project: Option<String>,
    /// worktree id of the hub's active worktree
    pub active: Option<i64>,
    pub heavy_running: usize,
    pub max_heavy_jobs: usize,
    pub tabs: Vec<TabMap>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Origin;

    const HUB: &str = "https://myhost.tailnet-name.ts.net:8796";

    fn wt(id: i64, side: Side, branch: Option<&str>, path: &str) -> Worktree {
        Worktree {
            id,
            project: "p".into(),
            side,
            branch: branch.map(Into::into),
            path: path.into(),
            origin: Origin::Raul,
            port: Some(3100),
            managed: true,
            created_at: 0,
        }
    }

    fn spec(w: Worktree, name: &str) -> TabSpec {
        TabSpec {
            name: name.into(),
            wt: w,
            watch_cmd: Some("npx vitest".into()),
            prelude: vec![],
        }
    }

    #[test]
    fn tab_names_unique_and_stable() {
        let wts = vec![
            wt(1, Side::Wsl, Some("feat/a"), "/a"),
            wt(2, Side::Server, Some("feat/a"), "/b"),
            wt(3, Side::Server, Some("feat/b"), "/c"),
            wt(4, Side::Server, None, "/d"),
            wt(5, Side::Server, Some("feat/b"), "/e"),
        ];
        assert_eq!(
            tab_names(&wts),
            vec![
                "feat/a @wsl",
                "feat/a @server",
                "feat/b @server #3",
                "#4",
                "feat/b @server #5"
            ]
        );
    }

    #[test]
    fn local_tab_uses_cwd_and_bash() {
        let cfg = ZellijCfg::default();
        let t = spec(wt(7, Side::Wsl, Some("feat/x"), "/home/r/wt/x"), "feat/x");
        let l = render(&[t], None, Side::Wsl, &cfg, HUB, "wsl-pc");
        assert!(l.contains("tab name=\"feat/x\" cwd=\"/home/r/wt/x\" focus=true {"));
        assert!(l.contains("pane name=\"shell\" focus=true size=\"55%\"\n"));
        assert!(l.contains("command=\"bash\" { args \"-lic\""));
        assert!(l.contains("hub-work/dev/7.log"));
        assert!(l.contains("cd '/home/r/wt/x' && npx vitest"));
        assert!(!l.contains("ssh"));
        assert!(l.contains("location=\"file:~/.config/zellij/plugins/zellij-hub.wasm\""));
        assert!(l.contains("hub_url \"https://myhost.tailnet-name.ts.net:8796\""));
        assert!(l.contains("start_suspended=true"));
    }

    #[test]
    fn remote_tab_goes_through_ssh_alias() {
        let cfg = ZellijCfg::default();
        let t = spec(wt(19, Side::Server, Some("rh/fix"), "/srv/wt/x"), "rh/fix");
        let l = render(&[t], None, Side::Wsl, &cfg, HUB, "wsl-pc");
        assert!(!l.contains("cwd="));
        assert!(l.contains(
            "command=\"ssh\" { args \"-t\" \"homelab\" \"cd '/srv/wt/x' && exec \\\"$SHELL\\\" -l\"; }"
        ));
        assert!(l.contains("\"ssh\" { args \"-t\" \"homelab\" \"bash -lic "));
        // server viewer looking at a WSL worktree uses wsl_host
        let t = spec(wt(3, Side::Wsl, Some("w"), "~/Yape/wt/w"), "w");
        let l = render(&[t], None, Side::Server, &cfg, HUB, "wsl-pc");
        assert!(l.contains("\"-t\" \"wsl-pc\""));
        assert!(l.contains("cd \\\"$HOME\\\"/'Yape/wt/w'"));
    }

    #[test]
    fn focus_picks_requested_tab_and_kdl_is_balanced() {
        let cfg = ZellijCfg::default();
        let tabs = vec![
            spec(wt(1, Side::Wsl, Some("a"), "/a"), "a"),
            spec(wt(2, Side::Wsl, Some("b\"q"), "/b"), "b\"q"),
        ];
        let l = render(&tabs, Some(2), Side::Wsl, &cfg, HUB, "wsl-pc");
        assert!(l.contains("tab name=\"a\" cwd=\"/a\" {"));
        assert!(l.contains("tab name=\"b\\\"q\" cwd=\"/b\" focus=true {"));
        assert_eq!(l.matches("focus=true {").count(), 1);
        // braces balanced outside string literals
        let (mut depth, mut in_str, mut esc) = (0i32, false, false);
        for c in l.chars() {
            match (in_str, esc, c) {
                (true, true, _) => esc = false,
                (true, false, '\\') => esc = true,
                (_, false, '"') => in_str = !in_str,
                (false, _, '{') => depth += 1,
                (false, _, '}') => depth -= 1,
                _ => {}
            }
            assert!(depth >= 0);
        }
        assert_eq!(depth, 0);
        // unknown focus falls back to the first tab
        let l = render(&tabs, Some(99), Side::Wsl, &cfg, HUB, "wsl-pc");
        assert!(l.contains("tab name=\"a\" cwd=\"/a\" focus=true {"));
    }

    #[test]
    fn base_layout_is_one_plain_tab() {
        let l = render_base(&ZellijCfg::default(), HUB);
        assert_eq!(l.matches("    tab name=").count(), 1);
        assert!(l.contains("tab name=\"terminal\" focus=true {\n        pane\n    }"));
        assert!(l.contains("zellij-hub.wasm") && l.contains("default_tab_template"));
        assert!(!l.contains("ssh") && !l.contains("command="));
    }

    #[test]
    fn prelude_is_prepended() {
        let cfg = ZellijCfg::default();
        let mut t = spec(wt(1, Side::Wsl, Some("a"), "/a"), "a");
        t.prelude = vec!["export PATH=/x:$PATH".into()];
        let l = render(&[t], None, Side::Wsl, &cfg, HUB, "wsl-pc");
        assert!(l.contains("\"export PATH=/x:$PATH; echo 'dev log #1"));
    }

    #[test]
    fn hub_url_explicit_then_allowed_hosts_then_error() {
        let hosts = vec!["myhost.tailnet-name.ts.net:8796".to_string(), "b:1".into()];
        // no [zellij] hub_url: first allowed_hosts entry over https
        let cfg = ZellijCfg::default();
        assert_eq!(cfg.resolve_hub_url(&hosts).unwrap(), HUB);
        // explicit wins (blank counts as unset)
        let cfg = ZellijCfg {
            hub_url: Some("http://127.0.0.1:8795".into()),
            ..ZellijCfg::default()
        };
        assert_eq!(
            cfg.resolve_hub_url(&hosts).unwrap(),
            "http://127.0.0.1:8795"
        );
        let cfg = ZellijCfg {
            hub_url: Some("  ".into()),
            ..ZellijCfg::default()
        };
        assert_eq!(cfg.resolve_hub_url(&hosts).unwrap(), HUB);
        // neither: clear error, never a built-in host
        let e = ZellijCfg::default()
            .resolve_hub_url(&[])
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("[zellij] hub_url") && e.contains("allowed_hosts"),
            "{e}"
        );
        // serde: an absent key stays None (no host baked in)
        let c: ZellijCfg = toml::from_str("viewer = \"wsl\"\n").unwrap();
        assert_eq!(c.hub_url, None);
    }
}
