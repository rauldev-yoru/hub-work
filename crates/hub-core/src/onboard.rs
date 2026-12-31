//! `hw project add`: detect a repository's stack (node npm/pnpm/yarn, rust,
//! python uv, mixed monorepos one level deep) and propose a `[projects.<name>]`
//! block; plus text edits of config.toml that keep Raul's comments
//! (append a block, remove a project's tables).
//!
//! Detection runs one shell script on the side ([`detect_script`]); the rest
//! is pure and unit-tested.
use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::Value;

use crate::config::{CloneMode, Config};
use crate::exec::qp;
use crate::model::Side;

/// Marker files looked for at the root and one directory down.
const MARKERS: &[&str] = &[
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    ".nvmrc",
    "Cargo.toml",
    "pyproject.toml",
    "uv.lock",
    "requirements.txt",
];

/// Shell script printing `F <dir>/<file>` for markers, `P <dir>` + one line of
/// package.json per node package, `N <ver>` for `.nvmrc`, `W <dir>` for cargo
/// workspaces and `D <dir>` for the resolved repo path.
pub fn detect_script(path: &str) -> String {
    format!(
        "cd {p} || exit 3; echo \"D $(pwd)\"; \
         for d in . */; do d=${{d%/}}; case \"$d\" in node_modules|target|.venv|dist|build|.git) continue;; esac; \
           for f in {m}; do [ -f \"$d/$f\" ] && echo \"F $d/$f\"; done; \
           if [ -f \"$d/package.json\" ]; then echo \"P $d\"; tr '\\n\\r' '  ' < \"$d/package.json\"; echo; fi; \
           if [ -f \"$d/.nvmrc\" ]; then echo \"N $d $(head -n1 \"$d/.nvmrc\")\"; fi; \
           if [ -f \"$d/Cargo.toml\" ] && grep -q '^\\[workspace\\]' \"$d/Cargo.toml\"; then echo \"W $d\"; fi; \
           if [ -f \"$d/pyproject.toml\" ]; then echo \"Y $d $(grep -oE '\\b(pytest|ruff)\\b' \"$d/pyproject.toml\" | sort -u | tr '\\n' ' ')\"; fi; \
         done",
        p = qp(path),
        m = MARKERS.join(" ")
    )
}

/// One stack component found in a directory of the repo (`.` = root).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Component {
    Node {
        dir: String,
        pm: String,
        scripts: Vec<String>,
        deps: Vec<String>,
        nvmrc: Option<String>,
    },
    Rust {
        dir: String,
        workspace: bool,
    },
    Python {
        dir: String,
        uv: bool,
        tools: Vec<String>,
    },
}

impl Component {
    pub fn dir(&self) -> &str {
        match self {
            Component::Node { dir, .. }
            | Component::Rust { dir, .. }
            | Component::Python { dir, .. } => dir,
        }
    }

    pub fn label(&self) -> String {
        let (k, d) = match self {
            Component::Node { pm, dir, .. } => (format!("node/{pm}"), dir),
            Component::Rust { dir, .. } => ("rust".into(), dir),
            Component::Python { uv, dir, .. } => {
                (if *uv { "python/uv" } else { "python" }.into(), dir)
            }
        };
        if d == "." {
            k
        } else {
            format!("{k} ({d}/)")
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Detected {
    /// repo path as resolved on the side
    pub dir: String,
    pub components: Vec<Component>,
}

/// Parse the output of [`detect_script`].
pub fn parse_detect(out: &str) -> Detected {
    let mut det = Detected::default();
    let mut files: Vec<String> = vec![];
    let mut pkgs: Vec<(String, Value)> = vec![];
    let mut nvm: Vec<(String, String)> = vec![];
    let mut ws: Vec<String> = vec![];
    let mut py: Vec<(String, Vec<String>)> = vec![];
    let mut lines = out.lines();
    while let Some(l) = lines.next() {
        if let Some(d) = l.strip_prefix("D ") {
            det.dir = d.trim().to_string();
        } else if let Some(f) = l.strip_prefix("F ") {
            files.push(f.trim().to_string());
        } else if let Some(d) = l.strip_prefix("P ") {
            let j = lines
                .next()
                .and_then(|j| serde_json::from_str(j).ok())
                .unwrap_or(Value::Null);
            pkgs.push((d.trim().to_string(), j));
        } else if let Some(r) = l.strip_prefix("N ") {
            let mut it = r.splitn(2, ' ');
            if let (Some(d), Some(v)) = (it.next(), it.next()) {
                nvm.push((d.to_string(), v.trim().to_string()));
            }
        } else if let Some(d) = l.strip_prefix("W ") {
            ws.push(d.trim().to_string());
        } else if let Some(r) = l.strip_prefix("Y ") {
            let mut it = r.split_whitespace();
            if let Some(d) = it.next() {
                py.push((d.to_string(), it.map(String::from).collect()));
            }
        }
    }
    let has = |d: &str, f: &str| files.iter().any(|x| x == &format!("{d}/{f}"));
    let mut dirs: Vec<String> = files
        .iter()
        .filter_map(|f| f.rsplit_once('/').map(|(d, _)| d.to_string()))
        .collect();
    dirs.sort_by_key(|d| (d != ".", d.clone()));
    dirs.dedup();
    for d in dirs {
        if has(&d, "Cargo.toml") {
            det.components.push(Component::Rust {
                workspace: ws.contains(&d),
                dir: d.clone(),
            });
        }
        if has(&d, "pyproject.toml") || has(&d, "requirements.txt") {
            det.components.push(Component::Python {
                uv: has(&d, "uv.lock"),
                tools: py
                    .iter()
                    .find(|(x, _)| *x == d)
                    .map(|(_, t)| t.clone())
                    .unwrap_or_default(),
                dir: d.clone(),
            });
        }
        if has(&d, "package.json") {
            let j = pkgs
                .iter()
                .find(|(x, _)| *x == d)
                .map(|(_, j)| j.clone())
                .unwrap_or(Value::Null);
            let keys = |k: &str| -> Vec<String> {
                j.get(k)
                    .and_then(Value::as_object)
                    .map(|o| o.keys().cloned().collect())
                    .unwrap_or_default()
            };
            let mut deps = keys("dependencies");
            deps.extend(keys("devDependencies"));
            let pm = if has(&d, "pnpm-lock.yaml") {
                "pnpm"
            } else if has(&d, "yarn.lock") {
                "yarn"
            } else {
                "npm"
            };
            det.components.push(Component::Node {
                pm: pm.into(),
                scripts: keys("scripts"),
                deps,
                nvmrc: nvm.iter().find(|(x, _)| *x == d).map(|(_, v)| v.clone()),
                dir: d.clone(),
            });
        }
    }
    // a root package.json that only orchestrates sub-packages adds nothing when
    // it has no scripts we use; keep it anyway (install may matter)
    det
}

/// What `hw project add` proposes (and writes with `--yes`).
#[derive(Debug, Clone, Serialize)]
pub struct Proposal {
    pub name: String,
    pub side: Side,
    pub repo_path: String,
    pub worktree_root: String,
    pub port_base: u16,
    pub server_clone: CloneMode,
    pub stack: Vec<String>,
    pub toml: String,
}

fn tq(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn in_dir(dir: &str, cmd: &str) -> String {
    if dir == "." {
        cmd.to_string()
    } else {
        format!("cd {dir} && {cmd}")
    }
}

/// Port base for a new project: first multiple of 100 from 3100 whose
/// `[base, base+span)` overlaps no existing side's range and no `reserved` port.
pub fn free_port_base(cfg: &Config, span: u16, reserved: &[u16]) -> u16 {
    let used: Vec<(u16, u16)> = cfg
        .projects
        .values()
        .flat_map(|p| {
            let n = p.max_worktrees.max(1) as u16;
            [p.server.as_ref(), p.wsl.as_ref()]
                .into_iter()
                .flatten()
                .map(move |s| (s.port_base, s.port_base.saturating_add(n.max(span))))
        })
        .collect();
    let mut b = 3100u16;
    loop {
        let e = b.saturating_add(span);
        let clash = used.iter().any(|(s, x)| b < *x && *s < e)
            || reserved.iter().any(|r| (b..e).contains(r));
        if !clash || b > 60000 {
            return b;
        }
        b += 100;
    }
}

pub struct ProposeArgs<'a> {
    pub name: &'a str,
    pub side: Side,
    pub repo_path: &'a str,
    pub worktree_root: &'a str,
    pub port_base: u16,
    pub server_clone: CloneMode,
    pub max_worktrees: usize,
    /// public host name of this server (host part of the first `allowed_hosts`
    /// entry): server-side `app_url` uses it so the app opens from other devices
    pub public_host: Option<&'a str>,
}

/// Build the proposed config block from what was detected.
pub fn propose(a: &ProposeArgs, det: &Detected) -> Proposal {
    let mut checks: Vec<(String, String)> = vec![];
    let mut post: Vec<String> = vec![];
    let mut dev: Option<String> = None;
    let mut watch: Option<String> = None;
    let mut notes: Vec<String> = vec![];
    let multi = det.components.len() > 1;
    let label = |c: &Component, n: &str| {
        if multi && c.dir() != "." {
            format!("{}:{n}", c.dir())
        } else if multi {
            format!("{}:{n}", short_kind(c))
        } else {
            n.to_string()
        }
    };
    let target = format!("CARGO_TARGET_DIR=\"$HOME/work-hub/target/{}\"", a.name);
    for c in &det.components {
        let d = c.dir();
        match c {
            Component::Rust { workspace, .. } => {
                let all = if *workspace { " --workspace" } else { "" };
                checks.push((label(c, "fmt"), in_dir(d, "cargo fmt --all --check")));
                checks.push((
                    label(c, "clippy"),
                    in_dir(
                        d,
                        &format!("{target} cargo clippy{all} --all-targets -- -D warnings"),
                    ),
                ));
                checks.push((
                    label(c, "test"),
                    in_dir(d, &format!("{target} cargo test{all}")),
                ));
                notes.push(format!(
                    "rust: one shared target dir per project ($HOME/work-hub/target/{}) so worktrees reuse builds",
                    a.name
                ));
            }
            Component::Python { uv, tools, .. } => {
                let run = if *uv { "uv run" } else { "python -m" };
                if *uv {
                    post.push(in_dir(d, "uv sync --locked -q"));
                } else {
                    notes.push(format!(
                        "python in {d}/ without uv.lock: install deps yourself (post_create)"
                    ));
                }
                if tools.iter().any(|t| t == "ruff") {
                    checks.push((label(c, "ruff"), in_dir(d, &format!("{run} ruff check ."))));
                }
                if tools.iter().any(|t| t == "pytest") || *uv {
                    checks.push((label(c, "pytest"), in_dir(d, &format!("{run} pytest -q"))));
                }
            }
            Component::Node {
                pm,
                scripts,
                deps,
                nvmrc,
                ..
            } => {
                let install = match pm.as_str() {
                    "pnpm" => "pnpm install --frozen-lockfile",
                    "yarn" => "yarn install --frozen-lockfile",
                    _ => "npm ci --no-audit --no-fund",
                };
                post.push(in_dir(d, install));
                let has = |s: &str| scripts.iter().any(|x| x == s);
                let dep = |s: &str| deps.iter().any(|x| x == s);
                let run = |s: &str| format!("{pm} run {s}");
                for s in ["typecheck", "tsc"] {
                    if has(s) {
                        checks.push((label(c, s), in_dir(d, &run(s))));
                        break;
                    }
                }
                if has("lint") {
                    checks.push((label(c, "lint"), in_dir(d, &run("lint"))));
                }
                if has("test") {
                    let t = if dep("vitest") {
                        format!("{pm} test -- --reporter=dot")
                    } else {
                        format!("{pm} test")
                    };
                    checks.push((label(c, "test"), in_dir(d, &t)));
                }
                if has("build") {
                    checks.push((label(c, "build"), in_dir(d, &run("build"))));
                }
                if has("dev") && dev.is_none() {
                    let flag = if dep("next") {
                        "-p {port}"
                    } else {
                        "--port {port} --strictPort"
                    };
                    let sep = if pm == "npm" { " -- " } else { " " };
                    dev = Some(in_dir(d, &format!("{pm} run dev{sep}{flag}")));
                }
                if watch.is_none() {
                    if dep("vitest") {
                        watch = Some(in_dir(d, "npx vitest"));
                    } else if dep("jest") {
                        watch = Some(in_dir(d, "npx jest --watch"));
                    }
                }
                if let Some(v) = nvmrc {
                    notes.push(format!(
                        "{d}/.nvmrc wants node {v}: make sure that node is first on PATH ({}_prelude)",
                        a.side
                    ));
                }
            }
        }
    }
    if det.components.is_empty() {
        notes.push("no known stack detected: add validate checks by hand".into());
    }
    if dev.is_none() && !det.components.is_empty() {
        notes.push(
            "no dev_cmd guessed: set one with {port} (e.g. `uv run uvicorn app:app --port {port}`)"
                .into(),
        );
    }
    let mut t = String::new();
    t.push_str(&format!(
        "\n# ── {name} (proposed by `hw project add`; stack: {stack}) ──\n",
        name = a.name,
        stack = if det.components.is_empty() {
            "unknown".into()
        } else {
            det.components
                .iter()
                .map(Component::label)
                .collect::<Vec<_>>()
                .join(" + ")
        }
    ));
    if a.side == Side::Server && dev.is_some() && a.public_host.is_none() {
        notes.push(
            "app_url points at 127.0.0.1 (no allowed_hosts, so no public name): edit it to open the app from other devices"
                .into(),
        );
    }
    for n in &notes {
        t.push_str(&format!("# note: {n}\n"));
    }
    t.push_str(&format!(
        "[projects.{name}]\nmax_worktrees = {max}\nserver_clone = {sc}\n\n[projects.{name}.{side}]\nrepo_path = {rp}\nworktree_root = {wr}\nport_base = {pb}\n",
        name = a.name,
        max = a.max_worktrees,
        sc = tq(a.server_clone.as_str()),
        side = a.side,
        rp = tq(a.repo_path),
        wr = tq(a.worktree_root),
        pb = a.port_base,
    ));
    if a.side == Side::Server {
        t.push_str("update = true\n");
    }
    if !post.is_empty() {
        t.push_str("post_create = [\n");
        for p in &post {
            t.push_str(&format!("  {},\n", tq(p)));
        }
        t.push_str("]\n");
    }
    if let Some(d) = &dev {
        t.push_str(&format!("dev_cmd = {}\n", tq(d)));
        if a.side == Side::Server {
            let host = a.public_host.unwrap_or("127.0.0.1");
            t.push_str(&format!("app_url = \"http://{host}:{{port}}\"\n"));
        } else {
            t.push_str("app_url = \"http://localhost:{port}\"\n");
        }
    }
    if let Some(w) = &watch {
        t.push_str(&format!("watch_cmd = {}\n", tq(w)));
    }
    if a.side == Side::Server {
        t.push_str("limits = { memory_high = \"6G\", memory_max = \"8G\", cpu_quota = \"600%\", io_weight = 50, slice_memory_max = \"12G\", slice_cpu_quota = \"1000%\" }\n");
    } else {
        t.push_str(
            "limits = { memory_high = \"6G\", memory_max = \"8G\", slice_memory_max = \"10G\" }\n",
        );
    }
    if !checks.is_empty() {
        t.push_str("validate = [\n");
        for (n, c) in &checks {
            t.push_str(&format!("  {{ name = {}, cmd = {} }},\n", tq(n), tq(c)));
        }
        t.push_str("]\n");
    }
    Proposal {
        name: a.name.to_string(),
        side: a.side,
        repo_path: a.repo_path.to_string(),
        worktree_root: a.worktree_root.to_string(),
        port_base: a.port_base,
        server_clone: a.server_clone,
        stack: det.components.iter().map(Component::label).collect(),
        toml: t,
    }
}

fn short_kind(c: &Component) -> &'static str {
    match c {
        Component::Node { .. } => "node",
        Component::Rust { .. } => "rust",
        Component::Python { .. } => "py",
    }
}

/// Project name from a path or git URL (`.../foo.git` → `foo`), sanitized.
pub fn default_name(src: &str) -> String {
    let s = src.trim_end_matches('/');
    let last = s.rsplit(['/', ':']).next().unwrap_or(s);
    let last = last.strip_suffix(".git").unwrap_or(last);
    last.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

pub fn is_git_url(s: &str) -> bool {
    s.starts_with("https://")
        || s.starts_with("http://")
        || s.starts_with("ssh://")
        || s.starts_with("git@")
}

fn header_project(line: &str) -> Option<String> {
    let l = line.trim();
    let inner = l.strip_prefix('[')?.strip_suffix(']')?;
    let rest = inner.trim().strip_prefix("projects.")?;
    Some(rest.split('.').next().unwrap_or(rest).trim().to_string())
}

/// Append a proposal to the config text; the result must parse.
pub fn append_project(cfg_text: &str, p: &Proposal) -> Result<String> {
    let cur = Config::parse(cfg_text)?;
    if cur.projects.contains_key(&p.name) {
        bail!("project '{}' already exists in the config", p.name);
    }
    let mut out = cfg_text.trim_end().to_string();
    out.push('\n');
    out.push_str(&p.toml);
    Config::parse(&out)?;
    Ok(out)
}

/// Remove every `[projects.<name>…]` table (and the marker comment block
/// right above it); the rest of the file, comments included, is kept.
pub fn remove_project(cfg_text: &str, name: &str) -> Result<String> {
    let cur = Config::parse(cfg_text)?;
    if !cur.projects.contains_key(name) {
        bail!("unknown project '{name}'");
    }
    let lines: Vec<&str> = cfg_text.lines().collect();
    let mut keep = vec![true; lines.len()];
    let mut skipping = false;
    for (i, l) in lines.iter().enumerate() {
        if l.trim_start().starts_with('[') {
            skipping = header_project(l).as_deref() == Some(name);
            if skipping {
                // drop the comment lines directly above this table
                let mut j = i;
                while j > 0 && lines[j - 1].trim_start().starts_with('#') {
                    j -= 1;
                    keep[j] = false;
                }
            }
        }
        if skipping {
            keep[i] = false;
        }
    }
    let mut out: Vec<&str> = vec![];
    for (i, l) in lines.iter().enumerate() {
        if keep[i] {
            // collapse runs of blank lines left behind
            if l.trim().is_empty() && out.last().is_some_and(|p| p.trim().is_empty()) {
                continue;
            }
            out.push(l);
        }
    }
    let mut s = out.join("\n");
    s = s.trim_end().to_string();
    s.push('\n');
    let c = Config::parse(&s)?;
    if c.projects.contains_key(name) {
        bail!("could not remove project '{name}' from the config text");
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    const YOMERU: &str = "D /home/u/projects/yomeru\nF backend/pyproject.toml\nF backend/uv.lock\nY backend pytest ruff \nF frontend/package.json\nF frontend/package-lock.json\nP frontend\n{ \"scripts\": { \"dev\": \"vite\", \"build\": \"tsc && vite build\", \"test\": \"vitest run\" }, \"devDependencies\": { \"vitest\": \"1\" } }\n";

    fn args(name: &str) -> ProposeArgs<'_> {
        ProposeArgs {
            name,
            side: Side::Server,
            repo_path: "/r",
            worktree_root: "~/work-hub/wt/x",
            port_base: 3300,
            server_clone: CloneMode::Normal,
            max_worktrees: 5,
            public_host: Some("myhost.tailnet-name.ts.net"),
        }
    }

    #[test]
    fn detects_mixed_uv_and_npm_monorepo() {
        let d = parse_detect(YOMERU);
        assert_eq!(d.dir, "/home/u/projects/yomeru");
        let labels: Vec<_> = d.components.iter().map(Component::label).collect();
        assert_eq!(labels, vec!["python/uv (backend/)", "node/npm (frontend/)"]);
        let p = propose(&args("yomeru"), &d);
        let t = &p.toml;
        assert!(t.contains("\"cd backend && uv sync --locked -q\""), "{t}");
        assert!(t.contains("\"cd frontend && npm ci --no-audit --no-fund\""));
        assert!(t.contains("name = \"backend:pytest\", cmd = \"cd backend && uv run pytest -q\""));
        assert!(t.contains("name = \"backend:ruff\""));
        assert!(t.contains("name = \"frontend:build\", cmd = \"cd frontend && npm run build\""));
        assert!(t.contains("cd frontend && npm test -- --reporter=dot"));
        assert!(
            t.contains("dev_cmd = \"cd frontend && npm run dev -- --port {port} --strictPort\"")
        );
        assert!(t.contains("watch_cmd = \"cd frontend && npx vitest\""));
        assert!(t.contains("server_clone = \"normal\""));
        // server app_url = the public host from allowed_hosts
        assert!(t.contains("app_url = \"http://myhost.tailnet-name.ts.net:{port}\""));
        // the block is valid config
        let c = Config::parse(&format!("{}\n", t)).unwrap();
        let s = c.projects["yomeru"].server.as_ref().unwrap();
        assert_eq!(s.post_create.len(), 2);
        assert_eq!(c.projects["yomeru"].server_clone, CloneMode::Normal);
        // no allowed_hosts: loopback + a note, never a built-in host
        let mut a = args("yomeru");
        a.public_host = None;
        let t = propose(&a, &d).toml;
        assert!(t.contains("app_url = \"http://127.0.0.1:{port}\""), "{t}");
        assert!(t.contains("# note: app_url points at 127.0.0.1"), "{t}");
        assert!(!t.contains("ts.net"), "{t}");
    }

    #[test]
    fn detects_rust_workspace_with_web() {
        let out = "D /p/hub-work\nF ./Cargo.toml\nW .\nF web/package.json\nF web/package-lock.json\nP web\n{\"scripts\":{\"build\":\"vite build\",\"dev\":\"vite\"}}\n";
        let d = parse_detect(out);
        let labels: Vec<_> = d.components.iter().map(Component::label).collect();
        assert_eq!(labels, vec!["rust", "node/npm (web/)"]);
        let p = propose(&args("hub-work"), &d);
        assert!(
            p.toml
                .contains("name = \"rust:fmt\", cmd = \"cargo fmt --all --check\""),
            "{}",
            p.toml
        );
        assert!(p
            .toml
            .contains("cargo clippy --workspace --all-targets -- -D warnings"));
        assert!(p.toml.contains("work-hub/target/hub-work"));
        assert!(p.toml.contains("name = \"web:build\""));
        Config::parse(&p.toml).unwrap();
    }

    #[test]
    fn pnpm_next_and_nvmrc() {
        let out = "D /x\nF ./package.json\nF ./pnpm-lock.yaml\nF ./.nvmrc\nP .\n{\"scripts\":{\"dev\":\"next dev\",\"lint\":\"next lint\",\"typecheck\":\"tsc\"},\"dependencies\":{\"next\":\"15\"}}\nN . v22\n";
        let d = parse_detect(out);
        let p = propose(&args("n"), &d);
        assert!(p.toml.contains("pnpm install --frozen-lockfile"));
        assert!(
            p.toml.contains("dev_cmd = \"pnpm run dev -p {port}\""),
            "{}",
            p.toml
        );
        assert!(p
            .toml
            .contains("name = \"typecheck\", cmd = \"pnpm run typecheck\""));
        assert!(p.toml.contains("node v22"));
    }

    #[test]
    fn script_is_shell_safe() {
        let s = detect_script("~/projects/a b");
        assert!(s.starts_with("cd \"$HOME\"/'projects/a b'"));
    }

    #[test]
    fn names_and_urls() {
        assert_eq!(
            default_name("https://github.com/x/Hub-Work.git"),
            "hub-work"
        );
        assert_eq!(default_name("git@github.com:x/yomeru.git"), "yomeru");
        assert_eq!(default_name("/home/u/projects/yomeru/"), "yomeru");
        assert!(is_git_url("git@github.com:x/y.git") && !is_git_url("~/p"));
    }

    const BASE: &str = "wsl_host = \"wsl-pc\"\n# yape keeps its comments\n[projects.yape]\nmax_worktrees = 10\n\n[projects.yape.wsl]\nrepo_path = \"~/Y\"\nworktree_root = \"~/Y/wt\"\nport_base = 3100\n# trailing comment of yape wsl\n\n[zellij]\nviewer = \"wsl\"\n";

    #[test]
    fn append_then_remove_keeps_other_text() {
        let d = parse_detect(YOMERU);
        let c = Config::parse(BASE).unwrap();
        let base = free_port_base(&c, 100, &[7788]);
        assert_eq!(base, 3200);
        let mut a = args("yomeru");
        a.port_base = base;
        let p = propose(&a, &d);
        let added = append_project(BASE, &p).unwrap();
        assert!(added.starts_with(BASE.trim_end()));
        assert!(append_project(&added, &p).is_err(), "duplicate refused");
        let c2 = Config::parse(&added).unwrap();
        assert_eq!(c2.projects.len(), 2);
        assert_eq!(free_port_base(&c2, 100, &[]), 3300);
        let back = remove_project(&added, "yomeru").unwrap();
        assert_eq!(back.trim_end(), BASE.trim_end());
        // removing yape keeps [zellij] and the top-level keys
        let r = remove_project(BASE, "yape").unwrap();
        assert!(r.contains("[zellij]") && r.contains("wsl_host") && !r.contains("~/Y"));
        assert!(!r.contains("yape keeps its comments"));
        assert!(remove_project(BASE, "nope").is_err());
    }

    #[test]
    fn port_base_skips_reserved() {
        let c = Config::parse("").unwrap();
        assert_eq!(free_port_base(&c, 100, &[3150]), 3200);
    }
}
