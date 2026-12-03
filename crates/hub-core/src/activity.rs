//! Activity detection helpers: classify shell commands / process cmdlines into
//! heavy check kinds, build + parse the per-side process scan, and estimate progress.
use serde::Serialize;

/// Kinds the monitor tracks. Dev servers are deliberately excluded.
/// `install` = npm ci / npm install (cron dependency bumps): contained like the rest.
pub const KINDS: [&str; 5] = ["tsc", "lint", "test", "build", "install"];

/// Minimal POSIX-ish word splitter (quotes + backslash), good enough for
/// classifying commands; never fails.
pub fn words(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut has = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\'' => {
                has = true;
                for d in it.by_ref() {
                    if d == '\'' {
                        break;
                    }
                    cur.push(d);
                }
            }
            '"' => {
                has = true;
                while let Some(d) = it.next() {
                    match d {
                        '"' => break,
                        '\\' => {
                            if let Some(e) = it.next() {
                                cur.push(e)
                            }
                        }
                        _ => cur.push(d),
                    }
                }
            }
            '\\' => {
                has = true;
                if let Some(e) = it.next() {
                    cur.push(e)
                }
            }
            ';' | '&' | '|' | '(' | ')' | '\n' => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
                // keep separators as their own token
                let mut sep = c.to_string();
                while let Some(&n) = it.peek() {
                    if (n == '&' || n == '|') && (c == '&' || c == '|') {
                        sep.push(n);
                        it.next();
                    } else {
                        break;
                    }
                }
                out.push(sep);
            }
            c if c.is_whitespace() => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                has = true;
                cur.push(c)
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

fn is_sep(w: &str) -> bool {
    matches!(w, ";" | "&" | "&&" | "|" | "||" | "(" | ")" | "\n")
}

fn base(w: &str) -> &str {
    let b = w.rsplit('/').next().unwrap_or(w);
    b.strip_suffix(".js")
        .or_else(|| b.strip_suffix(".mjs"))
        .or_else(|| b.strip_suffix(".cjs"))
        .unwrap_or(b)
}

fn script_kind(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    if n == "tsc" || n.starts_with("typecheck") || n.starts_with("type-check") || n == "types" {
        Some("tsc")
    } else if n.starts_with("lint") || n == "eslint" {
        Some("lint")
    } else if n.starts_with("test") || n == "t" || n == "vitest" || n == "jest" {
        Some("test")
    } else if n.starts_with("build") {
        Some("build")
    } else {
        None
    }
}

/// Kind of one simple command (argv), recursing into `sh -c`, `ssh host '…'`, `bash -lc`.
fn argv_kind(argv: &[String]) -> Option<&'static str> {
    let mut i = 0;
    // skip env assignments and wrappers
    while i < argv.len() {
        let w = argv[i].as_str();
        let b = base(w);
        let wrapper = matches!(b, "env" | "time" | "exec" | "command" | "nohup" | "setsid");
        if (w.contains('=') && !w.starts_with('-') && !w.starts_with('/')) || wrapper {
            i += 1;
        } else if b == "nice" {
            i += 1;
            while i < argv.len() && argv[i].starts_with('-') {
                i += if argv[i] == "-n" { 2 } else { 1 };
            }
        } else if b == "timeout" {
            i += 1;
            while i < argv.len() && argv[i].starts_with('-') {
                i += 1;
            }
            i += 1; // duration
        } else {
            break;
        }
    }
    let w = argv.get(i)?;
    let rest = &argv[i + 1..];
    let arg = |k: usize| rest.get(k).map(|s| s.as_str());
    match base(w) {
        "sh" | "bash" | "zsh" => {
            let c = rest
                .iter()
                .position(|a| a.starts_with('-') && a.contains('c'))?;
            classify(rest.get(c + 1)?)
        }
        "ssh" => {
            // ssh [opts] host 'remote command'
            let mut k = 0;
            while k < rest.len() && rest[k].starts_with('-') {
                k += if matches!(rest[k].as_str(), "-o" | "-p" | "-i" | "-l" | "-J") {
                    2
                } else {
                    1
                };
            }
            let cmd = rest[k + 1..].join(" ");
            classify(&cmd)
        }
        "npx" | "bunx" | "pnpx" => {
            let t = rest.iter().find(|a| !a.starts_with('-'))?;
            argv_kind(std::slice::from_ref(t)).or_else(|| tool_kind(base(t), &rest[1..]))
        }
        "npm" | "pnpm" | "yarn" | "bun" => match arg(0)? {
            "run" | "run-script" => script_kind(arg(1)?),
            "test" | "t" => Some("test"),
            "ci" | "install" | "i" | "add" | "clean-install" | "install-clean" => Some("install"),
            "exec" | "x" | "dlx" => argv_kind(&rest[1..]),
            s => (base(w) != "npm").then(|| script_kind(s)).flatten(),
        },
        "node" => {
            let t = rest.iter().position(|a| !a.starts_with('-'))?;
            let b = base(&rest[t]);
            tool_kind(b, &rest[t + 1..]).or_else(|| {
                // node …/vitest/vitest.mjs, …/typescript/bin/tsc, …/next/dist/bin/next build
                let p = rest[t].as_str();
                if p.ends_with("/npm-cli.js") {
                    let mut v = vec!["npm".to_string()];
                    v.extend(rest[t + 1..].iter().cloned());
                    return argv_kind(&v);
                }
                if p.contains("/vitest/") || p.contains("/jest/") {
                    Some("test")
                } else if p.contains("/eslint/") {
                    Some("lint")
                } else {
                    None
                }
            })
        }
        b => tool_kind(b, rest),
    }
}

fn tool_kind(b: &str, rest: &[String]) -> Option<&'static str> {
    let sub = rest
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(|s| s.as_str());
    match b {
        "tsc" | "vue-tsc" => Some("tsc"),
        "eslint" => Some("lint"),
        "vitest" | "jest" => Some("test"),
        "next" => match sub {
            Some("build") => Some("build"),
            Some("lint") => Some("lint"),
            _ => None,
        },
        "vite" => (sub == Some("build")).then_some("build"),
        _ => None,
    }
}

/// Kind of a shell command line (first heavy segment wins).
pub fn classify(cmd: &str) -> Option<&'static str> {
    let ws = words(cmd);
    ws.split(|w| is_sep(w))
        .filter(|seg| !seg.is_empty())
        .find_map(argv_kind)
}

/// Directories a command operates in: `cd X` segments, plus the remote side of
/// `ssh <wsl_host> '…'`. Returns (is_wsl, path) pairs, last one is most specific.
pub fn cd_targets(cmd: &str, wsl_host: &str) -> Vec<(bool, String)> {
    let ws = words(cmd);
    let mut out = vec![];
    for seg in ws.split(|w| is_sep(w)) {
        match seg.first().map(|s| s.as_str()) {
            Some("cd") | Some("pushd") => {
                if let Some(p) = seg.get(1) {
                    out.push((false, p.clone()));
                }
            }
            Some("ssh") => {
                let mut k = 1;
                while k < seg.len() && seg[k].starts_with('-') {
                    k += if matches!(seg[k].as_str(), "-o" | "-p" | "-i" | "-l" | "-J") {
                        2
                    } else {
                        1
                    };
                }
                let host = seg.get(k).map(|s| s.as_str()).unwrap_or("");
                let host = host.rsplit('@').next().unwrap_or(host);
                if host == wsl_host {
                    let remote = seg[k + 1..].join(" ");
                    for (_, p) in cd_targets(&remote, wsl_host) {
                        out.push((true, p));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// `/home/<user>/rest` → `~/rest` so WSL and server homes compare by suffix.
pub fn tilde(p: &str) -> String {
    if let Some(r) = p.strip_prefix("/home/") {
        if let Some(i) = r.find('/') {
            return format!("~{}", &r[i..]);
        }
        return "~".into();
    }
    if let Some(r) = p.strip_prefix("/root") {
        return format!("~{r}");
    }
    p.trim_end_matches('/').to_string()
}

/// `path` is `root` or inside it (after `~` normalisation).
pub fn inside(path: &str, root: &str) -> bool {
    let (p, r) = (tilde(path), tilde(root));
    let p = p.trim_end_matches('/');
    let r = r.trim_end_matches('/');
    p == r || p.starts_with(&format!("{r}/"))
}

/// One process found by the scanner.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Proc {
    pub pid: u32,
    pub elapsed_s: i64,
    pub cwd: String,
    pub cmdline: String,
}

/// Bash script listing processes whose cwd is inside one of `roots`.
/// Output lines: pid \t etimes \t cwd \t cmdline.
pub fn scan_script(roots: &[String]) -> String {
    let mut pats = String::new();
    for r in roots {
        let r = r.trim_end_matches('/');
        let q = crate::exec::q(r);
        pats.push_str(&format!("{q}|{q}/*) ;; "));
    }
    format!(
        "find /proc -mindepth 2 -maxdepth 2 -name cwd -printf '%h\\t%l\\n' 2>/dev/null | \
         while IFS=$'\\t' read -r d c; do case \"$c\" in {pats}*) continue;; esac; \
           p=${{d#/proc/}}; a=$(tr '\\0' ' ' < \"$d/cmdline\" 2>/dev/null) || continue; [ -n \"$a\" ] || continue; \
           e=$(ps -o etimes= -p \"$p\" 2>/dev/null | tr -d ' '); [ -n \"$e\" ] || continue; \
           printf '%s\\t%s\\t%s\\t%s\\n' \"$p\" \"$e\" \"$c\" \"$a\"; done; true"
    )
}

pub fn parse_scan(out: &str) -> Vec<Proc> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.splitn(4, '\t');
            Some(Proc {
                pid: it.next()?.trim().parse().ok()?,
                elapsed_s: it.next()?.trim().parse().ok()?,
                cwd: it.next()?.to_string(),
                cmdline: it.next()?.trim().to_string(),
            })
        })
        .collect()
}

/// ETA progress: elapsed / expected, capped below 1 while running.
pub fn progress(elapsed_ms: u64, expected_ms: Option<u64>) -> Option<f64> {
    let e = expected_ms.filter(|e| *e > 0)?;
    Some((elapsed_ms as f64 / e as f64).min(0.99))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_commands() {
        let yes = [
            ("npx tsc --noEmit", "tsc"),
            ("cd /x && npx tsc --noEmit", "tsc"),
            ("npm run tsc", "tsc"),
            ("npm run typecheck", "tsc"),
            ("node /w/node_modules/.bin/tsc --noEmit", "tsc"),
            ("node /w/node_modules/typescript/bin/tsc -p .", "tsc"),
            ("npm run lint -- --fix", "lint"),
            ("npx eslint src", "lint"),
            ("next lint", "lint"),
            ("npx vitest run --reporter=dot", "test"),
            ("CI=1 timeout 600 npx vitest run", "test"),
            ("nice -n 10 npx tsc --noEmit", "tsc"),
            ("node /w/node_modules/vitest/vitest.mjs run", "test"),
            ("npm test", "test"),
            ("npm run build", "build"),
            ("node /w/node_modules/.bin/next build", "build"),
            ("sh -c tsc --noEmit", "tsc"),
            ("ssh wsl-pc 'cd ~/Yape/wt/x && npx tsc --noEmit'", "tsc"),
            ("bash -lc \"cd /a && npm run lint\"", "lint"),
            ("git status; npx tsc", "tsc"),
            ("npm ci", "install"),
            ("rm -rf node_modules && npm ci --no-audit", "install"),
            ("npm install lodash@4.17.21", "install"),
            ("npm i -D vitest", "install"),
            ("pnpm install", "install"),
            (
                "node /usr/lib/node_modules/npm/bin/npm-cli.js ci",
                "install",
            ),
        ];
        for (c, k) in yes {
            assert_eq!(classify(c), Some(k), "{c}");
        }
        let no = [
            "grep -rn tsc src",
            "cat lint.log",
            "npm run dev -- -p 3200",
            "node /w/node_modules/.bin/next dev -p 3200",
            "next-server (v15)",
            "git log --grep test",
            "tsserver",
            "ls",
            "",
        ];
        for c in no {
            assert_eq!(classify(c), None, "{c}");
        }
    }

    #[test]
    fn finds_cd_targets_local_and_wsl() {
        assert_eq!(
            cd_targets("cd /a/b && npx tsc", "wsl-pc"),
            vec![(false, "/a/b".into())]
        );
        assert_eq!(
            cd_targets("ssh wsl-pc 'cd ~/Yape/wt/x && npx tsc'", "wsl-pc"),
            vec![(true, "~/Yape/wt/x".into())]
        );
        assert_eq!(
            cd_targets(
                "ssh -o BatchMode=yes wsl-pc \"cd '/home/r/s t' && ls\"",
                "wsl-pc"
            ),
            vec![(true, "/home/r/s t".into())]
        );
        assert!(cd_targets("ssh other 'cd /x'", "wsl-pc").is_empty());
    }

    #[test]
    fn path_matching_normalises_home() {
        assert!(inside("/home/raul/Yape/wt/x/src", "/home/raul/Yape/wt/x"));
        assert!(inside("~/Yape/wt/x", "/home/raul/Yape/wt/x"));
        assert!(inside("/home/raul/Yape/wt/x/", "/home/raul/Yape/wt/x"));
        assert!(!inside("/home/raul/Yape/wt/xy", "/home/raul/Yape/wt/x"));
    }

    #[test]
    fn scan_finds_own_child_in_root() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().to_str().unwrap().to_string();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .current_dir(&root)
            .spawn()
            .unwrap();
        use crate::exec::Exec;
        let o = crate::exec::LocalExec::default()
            .sh(&scan_script(std::slice::from_ref(&root)))
            .unwrap();
        child.kill().ok();
        child.wait().ok();
        let ps = parse_scan(&o.stdout);
        assert!(
            ps.iter()
                .any(|p| p.pid == child.id() && p.cmdline.starts_with("sleep 30") && p.cwd == root),
            "{ps:?} / {}",
            o.stderr
        );
    }

    #[test]
    fn progress_caps() {
        assert_eq!(progress(5_000, Some(10_000)), Some(0.5));
        assert_eq!(progress(50_000, Some(10_000)), Some(0.99));
        assert_eq!(progress(1, None), None);
    }
}
