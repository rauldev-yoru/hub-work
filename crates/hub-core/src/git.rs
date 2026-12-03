use anyhow::{bail, Result};

use crate::exec::{q, qp, Exec};

#[derive(Debug, Clone, PartialEq)]
pub struct WtInfo {
    pub path: String,
    pub head: String,
    pub branch: Option<String>,
}

pub fn parse_worktree_list(s: &str) -> Vec<WtInfo> {
    let mut out = vec![];
    for block in s.split("\n\n") {
        let mut path = None;
        let mut head = String::new();
        let mut branch = None;
        let mut bare = false;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(p.to_string());
            } else if let Some(h) = line.strip_prefix("HEAD ") {
                head = h.to_string();
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.trim_start_matches("refs/heads/").to_string());
            } else if line == "bare" {
                bare = true;
            }
        }
        if let (Some(path), false) = (path, bare) {
            out.push(WtInfo { path, head, branch });
        }
    }
    out
}

fn run(ex: &dyn Exec, script: &str) -> Result<String> {
    let o = ex.sh(script)?;
    if !o.ok() {
        let first = script
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && *l != "set -e")
            .unwrap_or("");
        bail!(
            "[{}] git failed ({}): {} — {}",
            ex.host(),
            o.code,
            o.stderr.trim(),
            first
        );
    }
    Ok(o.stdout)
}

/// Absolute path of the repo (resolves ~ on the target side).
pub fn toplevel(ex: &dyn Exec, repo: &str) -> Result<String> {
    Ok(run(
        ex,
        &format!("git -C {} rev-parse --show-toplevel", qp(repo)),
    )?
    .trim()
    .to_string())
}

pub fn list(ex: &dyn Exec, repo: &str) -> Result<Vec<WtInfo>> {
    Ok(parse_worktree_list(&run(
        ex,
        &format!("git -C {} worktree list --porcelain", qp(repo)),
    )?))
}

/// Create a worktree for `branch` from an existing local branch, or from
/// origin/<branch> as a tracking branch. Never fetches.
pub fn add(ex: &dyn Exec, repo: &str, path: &str, branch: &str) -> Result<()> {
    let (r, p, b) = (qp(repo), qp(path), q(branch));
    let local = q(&format!("refs/heads/{branch}"));
    let remote = q(&format!("refs/remotes/origin/{branch}"));
    let up = q(&format!("origin/{branch}"));
    run(
        ex,
        &format!(
            "set -e
if git -C {r} show-ref --verify --quiet {local}; then
  git -C {r} worktree add -q {p} {b}
elif git -C {r} show-ref --verify --quiet {remote}; then
  git -C {r} worktree add -q --track -b {b} {p} {up}
else
  echo {b}': not found locally nor in origin (the hub never fetches)' >&2; exit 2
fi"
        ),
    )?;
    Ok(())
}

/// Like [`add`], but when `branch` exists neither locally nor in origin it is
/// created as a NEW local branch (no upstream) from the `from` ref. Never fetches.
pub fn add_from(ex: &dyn Exec, repo: &str, path: &str, branch: &str, from: &str) -> Result<()> {
    let (r, p, b, f) = (qp(repo), qp(path), q(branch), q(from));
    let local = q(&format!("refs/heads/{branch}"));
    let remote = q(&format!("refs/remotes/origin/{branch}"));
    let commit = q(&format!("{from}^{{commit}}"));
    let exists = format!(
        "git -C {r} show-ref --verify --quiet {local} || git -C {r} show-ref --verify --quiet {remote}"
    );
    if ex.sh(&exists)?.ok() {
        return add(ex, repo, path, branch);
    }
    run(
        ex,
        &format!(
            "set -e
git -C {r} check-ref-format --branch {b} >/dev/null
if ! git -C {r} rev-parse -q --verify {commit} >/dev/null; then
  echo {f}': base ref not found (the hub never fetches here)' >&2; exit 2
fi
git -C {r} worktree add -q --no-track -b {b} {p} {f}"
        ),
    )?;
    Ok(())
}

pub fn remove(ex: &dyn Exec, repo: &str, path: &str) -> Result<()> {
    run(
        ex,
        &format!(
            "git -C {} worktree remove --force {} && git -C {0} worktree prune",
            qp(repo),
            qp(path)
        ),
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub missing: bool,
    pub dirty: bool,
    pub unpushed: u32,
    pub head: Option<String>,
}

/// Status for many worktree paths in a single round-trip.
pub fn status_many(ex: &dyn Exec, paths: &[String]) -> Result<Vec<Status>> {
    let script: String = paths.iter().map(|p| status_snippet(p)).collect();
    let out = run(ex, &script)?;
    Ok(parse_status_many(&out))
}

fn status_snippet(p: &str) -> String {
    let p = qp(p);
    format!(
        "echo @@; if git -C {p} rev-parse --git-dir >/dev/null 2>&1; then \
echo head=$(git -C {p} rev-parse --short HEAD 2>/dev/null); \
echo dirty=$(git -C {p} status --porcelain --untracked-files=normal | wc -l); \
echo unpushed=$(git -C {p} rev-list --count HEAD --not --remotes 2>/dev/null || echo 0); \
else echo missing; fi\n"
    )
}

/// Status for many paths plus the set of TCP ports listening on that side, in one round-trip.
pub fn status_and_ports(
    ex: &dyn Exec,
    paths: &[String],
) -> Result<(Vec<Status>, std::collections::HashSet<u16>)> {
    let mut script = String::new();
    for p in paths {
        script.push_str(&status_snippet(p));
    }
    script.push_str("echo @@PORTS; ss -ltnH 2>/dev/null | awk '{print $4}'\n");
    let out = run(ex, &script)?;
    let (st, ports) = out.split_once("@@PORTS\n").unwrap_or((&out, ""));
    Ok((parse_status_many(st), parse_ports(ports)))
}

pub fn parse_ports(s: &str) -> std::collections::HashSet<u16> {
    s.lines()
        .filter_map(|l| l.trim().rsplit(':').next()?.parse().ok())
        .collect()
}

pub fn parse_status_many(out: &str) -> Vec<Status> {
    out.split("@@\n")
        .skip(1)
        .map(|blk| {
            let mut st = Status {
                missing: false,
                dirty: false,
                unpushed: 0,
                head: None,
            };
            for l in blk.lines() {
                if l == "missing" {
                    st.missing = true;
                } else if let Some(v) = l.strip_prefix("head=") {
                    st.head = (!v.is_empty()).then(|| v.to_string());
                } else if let Some(v) = l.strip_prefix("dirty=") {
                    st.dirty = v.trim().parse::<u32>().unwrap_or(0) > 0;
                } else if let Some(v) = l.strip_prefix("unpushed=") {
                    st.unpushed = v.trim().parse().unwrap_or(0);
                }
            }
            st
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::LocalExec;

    #[test]
    fn parses_ports() {
        let p = parse_ports("0.0.0.0:3100\n[::]:8795\n*:22\n127.0.0.1:x\n");
        assert!(p.contains(&3100) && p.contains(&8795) && p.contains(&22) && p.len() == 3);
    }

    #[test]
    fn parses_porcelain() {
        let s = "worktree /a\nHEAD 111\nbranch refs/heads/main\n\nworktree /b\nHEAD 222\ndetached\n\nworktree /c\nHEAD 333\nbranch refs/heads/rh/fix/x\nprunable gitdir file points to non-existent location\n";
        let v = parse_worktree_list(s);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].branch.as_deref(), Some("main"));
        assert_eq!(v[1].branch, None);
        assert_eq!(v[2].branch.as_deref(), Some("rh/fix/x"));
    }

    fn sh(dir: &std::path::Path, s: &str) {
        let o = LocalExec::default()
            .sh(&format!("cd {} && {}", q(dir.to_str().unwrap()), s))
            .unwrap();
        assert!(o.ok(), "{s}: {}", o.stderr);
    }

    #[test]
    fn add_status_remove_real_repo() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        sh(&repo, "git init -q -b main && git -c user.email=a@b -c user.name=t commit -q --allow-empty -m init && git branch rh/feat/x");
        let r = repo.to_str().unwrap();
        let wt = t.path().join("wt-x");
        let w = wt.to_str().unwrap();

        add(&LocalExec::default(), r, w, "rh/feat/x").unwrap();
        assert!(add(&LocalExec::default(), r, &format!("{w}2"), "nope").is_err());
        let l = list(&LocalExec::default(), r).unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l[1].branch.as_deref(), Some("rh/feat/x"));

        sh(&wt, "touch new.txt");
        let st = status_many(
            &LocalExec::default(),
            &[w.to_string(), "/definitely/missing".into()],
        )
        .unwrap();
        assert!(st[0].dirty && !st[0].missing);
        assert_eq!(st[0].unpushed, 1); // no remotes: the init commit counts
        assert!(st[1].missing);

        remove(&LocalExec::default(), r, w).unwrap();
        assert_eq!(list(&LocalExec::default(), r).unwrap().len(), 1);
    }

    #[test]
    fn add_from_creates_new_branch_or_reuses_existing() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        sh(&repo, "git init -q -b main && git -c user.email=a@b -c user.name=t commit -q --allow-empty -m init && git branch old");
        let r = repo.to_str().unwrap();
        let ex = LocalExec::default();
        let w1 = t.path().join("n").to_str().unwrap().to_string();
        add_from(&ex, r, &w1, "rh/deps/bump-x", "main").unwrap();
        sh(
            &repo,
            "git show-ref --verify --quiet refs/heads/rh/deps/bump-x",
        );
        // new branch has no upstream
        sh(
            &repo,
            "! git rev-parse -q --verify rh/deps/bump-x@{upstream}",
        );
        // existing branch: reused, `from` ignored
        let w2 = t.path().join("o").to_str().unwrap().to_string();
        add_from(&ex, r, &w2, "old", "nope").unwrap();
        // unknown base ref → error, nothing created
        let w3 = t.path().join("z").to_str().unwrap().to_string();
        let e = add_from(&ex, r, &w3, "rh/x", "origin/main").unwrap_err();
        assert!(format!("{e:#}").contains("base ref not found"));
        assert!(!std::path::Path::new(&w3).exists());
    }
}
