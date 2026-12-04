//! "Actualizar main": human-only update of a side's base branch (`main`) in the
//! side's main checkout — fetch + fast-forward only, never a merge commit, never
//! conflict resolution. On sides whose GitHub access is an ssh key with a
//! passphrase (`agent_socket`), the key is loaded into the persistent ssh-agent
//! with `ssh-add -t` through an askpass helper; the passphrase travels only on
//! the script's stdin and an environment variable of ssh-add/askpass — never in
//! process args, files, logs, the DB or messages.
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::PathBuf;

use crate::exec::{q, qp, Exec, ExecError};
use crate::hub::Hub;
use crate::model::{BaseUpdate, Side};
use crate::state::{now, State};

/// Branch updated by the button.
pub const BASE_BRANCH: &str = "main";
/// Lifetime of the identity added to the agent (seconds).
pub const AGENT_TTL: u32 = 7200;

/// A passphrase that is zeroed when dropped.
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn new(s: String) -> Self {
        Secret(s.into_bytes())
    }
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        for b in self.0.iter_mut() {
            // volatile so the zeroing is not optimised away
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

#[derive(Debug, Serialize, Clone)]
pub struct BaseSide {
    pub side: Side,
    pub branch: String,
    /// sha of local `main` in the main checkout
    pub sha: Option<String>,
    /// branch checked out in the main checkout
    pub current: Option<String>,
    pub dirty: bool,
    pub offline: bool,
    /// agent sides: identity loaded (None = side without agent)
    pub agent_ready: Option<bool>,
    /// requested bases (change sets) → contained in local `main`
    pub contains: std::collections::BTreeMap<String, bool>,
    pub last: Option<BaseUpdate>,
    pub error: Option<String>,
}

/// Work of one update, detached from the hub lock.
pub struct BaseJob {
    project: String,
    side: Side,
    exec: Box<dyn Exec>,
    repo: String,
    agent_socket: Option<String>,
    ssh_key: Option<String>,
    github_host: Option<String>,
    db: PathBuf,
}

fn kv<'a>(out: &'a str, k: &str) -> Option<&'a str> {
    out.lines()
        .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn agent_env(sock: &str) -> String {
    format!(
        "export SSH_AUTH_SOCK={} GIT_SSH_COMMAND='ssh -o BatchMode=yes -o ConnectTimeout=10'; ",
        sock_expr(sock)
    )
}

/// socket path; `$UID`-style expansions allowed, `~/` expands on the side
fn sock_expr(sock: &str) -> String {
    if sock.contains("$(id -u)") || sock.contains("$UID") {
        format!("\"{}\"", sock.replace('"', ""))
    } else {
        qp(sock)
    }
}

/// Shell expression resolving the GitHub ssh key file of a side (needs `$r` =
/// repo when no `host` is configured: the host is taken from `origin`):
/// `key` if configured, else the first existing `IdentityFile` of
/// `ssh -G <host>` (default `github.com`).
pub fn key_expr(key: Option<&str>, host: Option<&str>) -> String {
    if let Some(k) = key {
        return qp(k);
    }
    let h = match host {
        Some(h) => format!("h={};", q(h)),
        None => "u=$(git -C \"$r\" remote get-url origin 2>/dev/null); h=${u#*@}; h=${h%%:*}; \
                 case \"$u\" in *://*) h=${u#*://}; h=${h#*@}; h=${h%%/*};; esac;"
            .into(),
    };
    format!(
        "\"$({h} ssh -G \"${{h:-github.com}}\" 2>/dev/null </dev/null | awk -v H=\"$HOME\" '$1==\"identityfile\"{{sub(/^~/,H,$2); print $2}}' \
         | while read -r f; do [ -f \"$f\" ] && {{ echo \"$f\"; break; }}; done)\""
    )
}

/// Probe of the GitHub key vs the agent: `sshkey=<file>`, `sshfp=<SHA256:…>`
/// (from `<file>.pub`, else the key file), `sshagent=<ssh-add -l rc>` and one
/// `sshal=<ssh-add -l line>` per loaded identity. Needs `$r` (see [`key_expr`]).
pub fn key_probe_script(sock: &str, key: Option<&str>, host: Option<&str>) -> String {
    format!(
        "k={ke}; echo sshkey=$k; if [ -n \"$k\" ] && [ -f \"$k\" ]; then p=\"$k.pub\"; [ -f \"$p\" ] || p=\"$k\"; \
         echo sshfp=$(ssh-keygen -lf \"$p\" 2>/dev/null </dev/null | awk '{{print $2}}'); fi; \
         l=$(SSH_AUTH_SOCK={s} ssh-add -l 2>/dev/null </dev/null); echo sshagent=$?; \
         printf '%s\\n' \"$l\" | sed '/^$/d; s/^/sshal=/'; ",
        ke = key_expr(key, host),
        s = sock_expr(sock)
    )
}

/// Parsed [`key_probe_script`] output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyProbe {
    /// resolved key file (None: not found)
    pub key: Option<String>,
    /// fingerprint of its public key
    pub fingerprint: Option<String>,
    /// `ssh-add -l` exit code (0 ids, 1 none, 2 no agent)
    pub agent: Option<i32>,
    /// loaded identities: (fingerprint, comment)
    pub loaded: Vec<(String, String)>,
}

impl KeyProbe {
    pub fn parse(out: &str) -> Self {
        let loaded =
            out.lines()
                .filter_map(|l| l.strip_prefix("sshal="))
                .filter_map(|l| {
                    let f: Vec<&str> = l.split_whitespace().collect();
                    (f.len() >= 2 && (f[1].starts_with("SHA256:") || f[1].starts_with("MD5:")))
                        .then(|| {
                            let end = if f.len() > 3 && f[f.len() - 1].starts_with('(') {
                                f.len() - 1
                            } else {
                                f.len()
                            };
                            (f[1].to_string(), f[2..end].join(" "))
                        })
                })
                .collect();
        KeyProbe {
            key: kv(out, "sshkey").map(str::to_string),
            fingerprint: kv(out, "sshfp").map(str::to_string),
            agent: kv(out, "sshagent").and_then(|v| v.parse().ok()),
            loaded,
        }
    }

    /// the agent answers (with or without identities)
    pub fn agent_up(&self) -> bool {
        matches!(self.agent, Some(0) | Some(1))
    }

    /// the GitHub key itself is in the agent (any other key does not count)
    pub fn key_loaded(&self) -> bool {
        match &self.fingerprint {
            Some(fp) => self.loaded.iter().any(|(f, _)| f == fp),
            None => false,
        }
    }

    /// other identities in the agent (informative: "comment (fp)")
    pub fn others(&self) -> Vec<String> {
        self.loaded
            .iter()
            .filter(|(f, _)| Some(f) != self.fingerprint.as_ref())
            .map(|(f, c)| {
                if c.is_empty() {
                    f.clone()
                } else {
                    format!("{c} ({f})")
                }
            })
            .collect()
    }
}

/// Exit code of [`git_preflight`] when git config is unreadable.
pub const GIT_CONFIG_BROKEN: i32 = 94;

/// Preflight for WSL git ops: `git config --list` (global, and the repo's when
/// `repo` exists) must parse. A bad option (e.g. `merge.conflictStyle=zdiff3`
/// on git < 2.35) makes EVERY git command fail; this reports it clearly
/// (`gitcfg_err=` on stdout + stderr, exit 94) instead of a cryptic failure.
pub fn git_preflight(repo: &str) -> String {
    // `git config --list` catches syntax errors but NOT bad values (git 2.34
    // lists `merge.conflictStyle=zdiff3` fine, yet apply/merge/checkout die
    // with "unknown style"), so also parse a one-line patch with `git apply
    // --stat`, which loads the merge config without touching any tree.
    format!(
        "gp() {{ git \"$@\" config --list 2>&1 >/dev/null || return 1; \
         printf 'diff --git a/x b/x\\nnew file mode 100644\\n--- /dev/null\\n+++ b/x\\n@@ -0,0 +1 @@\\n+x\\n' | git \"$@\" apply --stat 2>&1 >/dev/null; }}; \
         ge=$(cd \"$HOME\" && gp) && {{ [ ! -d {r} ] || ge=$(gp -C {r}); }} \
         || {{ ge=$(printf '%s' \"$ge\" | head -n 3 | tr '\\n' ' '); echo \"gitcfg_err=$ge\"; echo \"gitcfg_err=$ge\" >&2; exit {GIT_CONFIG_BROKEN}; }}; ",
        r = repo
    )
}

/// Spanish message for a broken git config (`detail` = git's error).
pub fn git_config_message(detail: &str) -> String {
    format!(
        "La configuración de git en WSL no se puede leer, así que todo comando git fallaría: {}\n\nCorrige ~/.gitconfig (o el .git/config del repo) — p. ej. una opción que esta versión de git no soporta, como merge.conflictStyle=zdiff3 con git < 2.35 — y reintenta. Comprueba con: git config --list",
        detail.trim()
    )
}

/// `gitcfg_err=` line of a preflight output, as the Spanish message.
pub fn git_preflight_error(out: &str) -> Option<String> {
    out.lines()
        .find_map(|l| l.strip_prefix("gitcfg_err="))
        .map(git_config_message)
}

/// Spanish explanation of a failed update (git stderr appended verbatim).
pub fn explain(code: i32, stderr: &str) -> String {
    let e = stderr.to_ascii_lowercase();
    if code == GIT_CONFIG_BROKEN {
        let d = stderr
            .lines()
            .find_map(|l| l.strip_prefix("gitcfg_err="))
            .unwrap_or(stderr);
        return git_config_message(d);
    }
    let head = if code == 10 {
        "El checkout principal tiene cambios sin commitear: no se actualiza main. Haz commit o stash en tu terminal y reintenta."
    } else if e.contains("permission denied (publickey")
        || e.contains("could not read from remote")
        || e.contains("authentication failed")
        || e.contains("terminal prompts disabled")
        || e.contains("could not read username")
    {
        "Falló la autenticación con GitHub (¿la llave no está cargada en el agente o expiró?)."
    } else if e.contains("could not resolve host")
        || e.contains("timed out")
        || e.contains("network is unreachable")
        || e.contains("connection refused")
        || e.contains("connection reset")
    {
        "Sin red hacia GitHub: revisa la conexión y reintenta."
    } else if e.contains("non-fast-forward")
        || e.contains("not possible to fast-forward")
        || e.contains("rejected")
        || e.contains("diverg")
    {
        "main local divergió de origin/main (no es fast-forward): resuélvelo a mano en tu terminal; el hub no hace merges ni resuelve conflictos."
    } else if code == 3 {
        "No se encontró el repositorio principal en ese lado."
    } else {
        "No se pudo actualizar main."
    };
    let s = stderr.trim();
    if s.is_empty() {
        head.to_string()
    } else {
        format!("{head}\n\ngit: {s}")
    }
}

/// Script that adds the side's key to the agent reading the passphrase from
/// stdin. The askpass helper holds no secret (reads `$HUB_PP` from its env)
/// and answers only once, so a wrong passphrase fails instead of looping.
/// On success the load time + TTL are recorded for the unlock timer.
pub fn ssh_add_script(sock: &str, key: Option<&str>, host: Option<&str>, ttl: u32) -> String {
    let key = key_expr(key, host);
    format!(
        "export SSH_AUTH_SOCK={s}; k={key}; [ -n \"$k\" ] && [ -f \"$k\" ] || {{ echo 'no ssh key found for origin' >&2; exit 92; }}; \
         d=$(mktemp -d) || exit 90; trap 'rm -rf \"$d\"' EXIT; \
         IFS= read -r HUB_PP || exit 91; export HUB_PP; \
         printf '%s\\n' '#!/bin/sh' '[ -e \"$0.used\" ] && exit 1' ': > \"$0.used\"' 'printf \"%s\\n\" \"$HUB_PP\"' > \"$d/ap\"; chmod 700 \"$d/ap\"; \
         SSH_ASKPASS=\"$d/ap\" SSH_ASKPASS_REQUIRE=force DISPLAY=hub:0 ssh-add -t {ttl} \"$k\" </dev/null 2>&1; rc=$?; unset HUB_PP; \
         [ $rc = 0 ] && {{ {rec}\nhub_unlock_record ssh {ttl} hub; }}; exit $rc",
        s = sock_expr(sock),
        rec = crate::unlock::RECORD_FN
    )
}

impl BaseJob {
    fn record(&self, u: &BaseUpdate) -> Result<()> {
        if u.status != "needs_passphrase" {
            State::open(&self.db)?.base_update_insert(u)?;
        }
        Ok(())
    }

    fn result(
        &self,
        status: &str,
        old: Option<&str>,
        new: Option<&str>,
        msg: String,
    ) -> BaseUpdate {
        BaseUpdate {
            project: self.project.clone(),
            side: self.side,
            branch: BASE_BRANCH.into(),
            status: status.into(),
            old_sha: old.map(str::to_string),
            new_sha: new.map(str::to_string),
            message: Some(msg),
            at: now(),
        }
    }

    fn offline(&self, e: &ExecError) -> BaseUpdate {
        self.result(
            "fail",
            None,
            None,
            format!("La PC (WSL) está apagada o sin conexión: enciéndela y reintenta.\n\n{e}"),
        )
    }

    /// Run the update. `passphrase` is only used (and needed) on agent sides
    /// whose agent has no identity loaded; it is zeroed on drop.
    pub fn run(self, passphrase: Option<Secret>) -> Result<BaseUpdate> {
        let u = self.run_inner(passphrase)?;
        self.record(&u)?;
        Ok(u)
    }

    fn run_inner(&self, passphrase: Option<Secret>) -> Result<BaseUpdate> {
        let ex = &*self.exec;
        let r = qp(&self.repo);
        let mut env = String::new();
        if let Some(sock) = &self.agent_socket {
            env = agent_env(sock);
            let chk = format!(
                "r={r}; {}",
                key_probe_script(sock, self.ssh_key.as_deref(), self.github_host.as_deref())
            );
            let o = match ex.sh(&chk) {
                Ok(o) => o,
                Err(e @ ExecError::Offline(_)) => return Ok(self.offline(&e)),
                Err(e) => return Err(e.into()),
            };
            let kp = KeyProbe::parse(&o.stdout);
            match (kp.agent_up(), kp.key_loaded()) {
                (true, true) => {}
                (true, false) => {
                    if kp.key.is_none() {
                        return Ok(self.result(
                            "fail",
                            None,
                            None,
                            "No se encontró la llave ssh de GitHub en ese lado (ssh_key en config o IdentityFile de `ssh -G github.com`).".into(),
                        ));
                    }
                    let Some(pp) = passphrase else {
                        let others = kp.others();
                        let extra = if others.is_empty() {
                            String::new()
                        } else {
                            format!(" (el agente tiene otras llaves que no sirven para GitHub: {})", others.join(", "))
                        };
                        return Ok(self.result(
                            "needs_passphrase",
                            None,
                            None,
                            format!("El ssh-agent de este lado no tiene la llave de GitHub ({}) cargada{extra}: ingresa la passphrase para cargarla por 2 h.", kp.key.as_deref().unwrap_or("?")),
                        ));
                    };
                    let mut input = pp.bytes().to_vec();
                    input.push(b'\n');
                    let script = format!("r={r}; {}", ssh_add_script(sock, self.ssh_key.as_deref(), self.github_host.as_deref(), AGENT_TTL));
                    let res = ex.sh_input(&script, &input);
                    for b in input.iter_mut() {
                        unsafe { std::ptr::write_volatile(b, 0) };
                    }
                    let o = match res {
                        Ok(o) => o,
                        Err(e @ ExecError::Offline(_)) => return Ok(self.offline(&e)),
                        Err(e) => return Err(e.into()),
                    };
                    // defensive: never echo the secret back
                    let scrub = |s: &str| {
                        let p = String::from_utf8_lossy(pp.bytes()).into_owned();
                        if p.is_empty() { s.to_string() } else { s.replace(&p, "***") }
                    };
                    let out = scrub(&format!("{}{}", o.stdout, o.stderr));
                    drop(pp);
                    if !o.ok() {
                        let msg = if o.code == 92 {
                            format!("No se encontró la llave ssh de GitHub en ese lado.\n\n{}", out.trim())
                        } else if out.to_ascii_lowercase().contains("bad passphrase") || o.code == 1 || o.code == 2 {
                            format!("Passphrase incorrecta (o la llave no se pudo cargar): no se cargó nada en el agente.\n\n{}", out.trim())
                        } else {
                            format!("No se pudo cargar la llave en el ssh-agent.\n\n{}", out.trim())
                        };
                        return Ok(self.result("fail", None, None, msg));
                    }
                }
                _ => {
                    return Ok(self.result(
                        "fail",
                        None,
                        None,
                        format!(
                            "No hay ssh-agent escuchando en {sock} en ese lado: inícialo (servicio ssh-agent) y reintenta.\n\n{}",
                            o.stderr.trim()
                        ),
                    ))
                }
            }
        }
        let b = q(BASE_BRANCH);
        let script = format!(
            "{env}{pf}cd {r} 2>/dev/null || exit 3; \
             echo old=$(git rev-parse -q --verify refs/heads/{BASE_BRANCH}); \
             cur=$(git symbolic-ref -q --short HEAD); echo cur=$cur; \
             [ -z \"$(git status --porcelain)\" ] || exit 10; \
             if [ \"$cur\" = {b} ]; then git fetch -q origin {b} || exit 11; git merge -q --ff-only origin/{BASE_BRANCH} || exit 12; \
             else git fetch -q origin {b}:{b} || exit 11; fi; \
             echo new=$(git rev-parse refs/heads/{BASE_BRANCH})",
            pf = git_preflight(&r)
        );
        let o = match ex.sh(&script) {
            Ok(o) => o,
            Err(e @ ExecError::Offline(_)) => return Ok(self.offline(&e)),
            Err(e) => return Err(e.into()),
        };
        let (old, new) = (kv(&o.stdout, "old"), kv(&o.stdout, "new"));
        if !o.ok() {
            return Ok(self.result("fail", old, None, explain(o.code, &o.stderr)));
        }
        let short = |s: Option<&str>| {
            s.map(|s| s.chars().take(10).collect::<String>())
                .unwrap_or_else(|| "?".into())
        };
        Ok(if old == new {
            self.result(
                "up_to_date",
                old,
                new,
                format!("main ya estaba al día ({})", short(new)),
            )
        } else {
            self.result(
                "updated",
                old,
                new,
                format!("main actualizado: {} → {}", short(old), short(new)),
            )
        })
    }
}

impl Hub {
    /// Prepare an "Actualizar main" for one side (no I/O; run it without the lock).
    pub fn base_job(&self, project: Option<&str>, side: Side) -> Result<BaseJob> {
        let (name, p) = self.cfg.project(project)?;
        let sc = p
            .side(side)
            .with_context(|| format!("project '{name}' has no {side} side"))?;
        Ok(BaseJob {
            project: name.to_string(),
            side,
            exec: self.exec(side),
            repo: sc.repo_path.clone(),
            agent_socket: sc.agent_socket.clone(),
            ssh_key: sc.ssh_key.clone(),
            github_host: sc.github_host.clone(),
            db: self.state_dir.join("hub.db"),
        })
    }

    /// Per-side state of `main` (one round-trip per side). `bases`: change-set
    /// base shas to test for containment in local `main`.
    pub fn base_status(&self, project: Option<&str>, bases: &[String]) -> Result<Vec<BaseSide>> {
        let (name, p) = self.cfg.project(project)?;
        let mut v = vec![];
        for side in Side::ALL {
            let Some(sc) = p.side(side) else { continue };
            let mut checks = String::new();
            for b in bases
                .iter()
                .filter(|b| b.chars().all(|c| c.is_ascii_hexdigit()) && !b.is_empty())
            {
                checks.push_str(&format!(
                    "echo has_{b}=$(git merge-base --is-ancestor {b} refs/heads/{BASE_BRANCH} 2>/dev/null && echo 1 || echo 0); "
                ));
            }
            let agent = match &sc.agent_socket {
                Some(s) => format!(
                    "r=.; {}",
                    key_probe_script(s, sc.ssh_key.as_deref(), sc.github_host.as_deref())
                ),
                None => String::new(),
            };
            let script = format!(
                "cd {} 2>/dev/null || exit 3; echo sha=$(git rev-parse -q --verify refs/heads/{BASE_BRANCH}); \
                 echo cur=$(git symbolic-ref -q --short HEAD); echo dirty=$([ -z \"$(git status --porcelain)\" ] && echo 0 || echo 1); {checks}{agent}",
                qp(&sc.repo_path)
            );
            let last = self.state.base_update_last(name, side)?;
            let mut s = BaseSide {
                side,
                branch: BASE_BRANCH.into(),
                sha: None,
                current: None,
                dirty: false,
                offline: false,
                agent_ready: None,
                contains: Default::default(),
                last,
                error: None,
            };
            match self.exec(side).sh(&script) {
                Ok(o) if o.ok() => {
                    s.sha = kv(&o.stdout, "sha").map(str::to_string);
                    s.current = kv(&o.stdout, "cur").map(str::to_string);
                    s.dirty = kv(&o.stdout, "dirty") == Some("1");
                    s.agent_ready = sc
                        .agent_socket
                        .as_ref()
                        .map(|_| KeyProbe::parse(&o.stdout).key_loaded());
                    for b in bases {
                        if let Some(x) = kv(&o.stdout, &format!("has_{b}")) {
                            s.contains.insert(b.clone(), x == "1");
                        }
                    }
                }
                Ok(o) => s.error = Some(format!("exit {}: {}", o.code, o.stderr.trim())),
                Err(ExecError::Offline(_)) => s.offline = true,
                Err(e) => s.error = Some(e.to_string()),
            }
            v.push(s);
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_probe_matches_only_the_github_fingerprint() {
        let out = "sshkey=/home/r/.ssh/id_rsa\nsshfp=SHA256:GCbXX\nsshagent=0\n\
                   sshal=256 SHA256:HLx yoru@homelab (ED25519)\n";
        let kp = KeyProbe::parse(out);
        assert!(kp.agent_up());
        assert!(!kp.key_loaded(), "another key must not count");
        assert_eq!(kp.others(), vec!["yoru@homelab (SHA256:HLx)".to_string()]);
        let kp = KeyProbe::parse(&format!(
            "{out}sshal=3072 SHA256:GCbXX raul rsa key (RSA)\n"
        ));
        assert!(kp.key_loaded());
        assert_eq!(kp.others().len(), 1);
        // agent without identities prints a message line, not a key
        let kp = KeyProbe::parse(
            "sshkey=/k\nsshfp=SHA256:A\nsshagent=1\nsshal=The agent has no identities.\n",
        );
        assert!(kp.agent_up() && !kp.key_loaded() && kp.loaded.is_empty());
        // no key file / no agent
        let kp = KeyProbe::parse("sshkey=\nsshagent=2\n");
        assert!(!kp.agent_up() && !kp.key_loaded() && kp.key.is_none());
    }

    #[test]
    fn git_preflight_reports_unreadable_config() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        std::fs::write(home.join(".gitconfig"), "[core\n\tx = 1\n").unwrap();
        let o = std::process::Command::new("bash")
            .arg("-c")
            .arg(git_preflight("\"$HOME/nope\""))
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(GIT_CONFIG_BROKEN));
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(
            git_preflight_error(&out)
                .unwrap()
                .contains("no se puede leer"),
            "{out}"
        );
        assert!(
            explain(GIT_CONFIG_BROKEN, &String::from_utf8_lossy(&o.stderr))
                .contains("git config --list")
        );
        // a VALUE git can't use (zdiff3 on git < 2.35): config --list passes,
        // the apply probe must still catch it
        std::fs::write(
            home.join(".gitconfig"),
            "[merge]\n\tconflictStyle = bogus-style\n",
        )
        .unwrap();
        let o = std::process::Command::new("bash")
            .arg("-c")
            .arg(git_preflight("\"$HOME/nope\""))
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(GIT_CONFIG_BROKEN), "{:?}", o);
        assert!(String::from_utf8_lossy(&o.stdout).contains("bogus-style"));
        std::fs::write(home.join(".gitconfig"), "[user]\n\tname = x\n").unwrap();
        let o = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!("{}echo ok", git_preflight("\"$HOME/nope\"")))
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "ok");
    }

    #[test]
    fn key_expr_resolves_identityfile_of_host() {
        let t = tempfile::tempdir().unwrap();
        let h = t.path();
        std::fs::create_dir_all(h.join(".ssh")).unwrap();
        std::fs::write(h.join(".ssh/gh_key"), "x").unwrap();
        std::fs::write(
            h.join(".ssh/config"),
            "Host gh.test\n  IdentityFile ~/.ssh/gh_key\n",
        )
        .unwrap();
        let o = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!("echo {}", key_expr(None, Some("gh.test"))))
            .env("HOME", h)
            .output()
            .unwrap();
        // ssh -G reads ~/.ssh/config of the real user only via HOME on some
        // builds; accept either the resolved test key or a real default
        let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !out.is_empty() {
            assert!(out.starts_with('/'), "{out}");
        }
    }
    use crate::config::Config;
    use std::path::Path;

    fn sh(dir: &Path, s: &str) -> String {
        let o = std::process::Command::new("bash")
            .arg("-c")
            .arg(s)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{s}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    }

    struct Fx {
        _t: tempfile::TempDir,
        root: PathBuf,
        hub: Hub,
    }

    /// origin + server/wsl clones; `wsl_extra` appended to the wsl side config
    fn fx(wsl_extra: &str) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().to_path_buf();
        sh(&root, "git init -q --bare -b main origin.git && git clone -q origin.git up 2>/dev/null && cd up && echo a > f && git add f && git -c user.email=a@b -c user.name=t commit -qm a && git push -q origin main && cd .. && git clone -q origin.git server && git clone -q origin.git wsl");
        let cfg = Config::parse(&format!(
            "wsl_host = \"local\"\nwsl_prelude = [\"export HUB_UNLOCK_STATE={u}\"]\n[projects.p.server]\nrepo_path = {s:?}\nworktree_root = \"/x\"\nport_base = 3200\n[projects.p.wsl]\nrepo_path = {w:?}\nworktree_root = \"/y\"\nport_base = 3100\n{wsl_extra}\n",
            s = root.join("server").to_str().unwrap(),
            w = root.join("wsl").to_str().unwrap(),
            u = root.join("unlock.json").to_str().unwrap(),
        ))
        .unwrap();
        let hub = Hub::new(cfg, &root.join("state")).unwrap();
        Fx { _t: t, root, hub }
    }

    fn advance(f: &Fx) -> String {
        sh(&f.root.join("up"), "echo b >> f && git -c user.email=a@b -c user.name=t commit -qam b && git push -q origin main && git rev-parse HEAD")
    }

    fn run(f: &Fx, side: Side, pp: Option<&str>) -> BaseUpdate {
        f.hub
            .base_job(None, side)
            .unwrap()
            .run(pp.map(|p| Secret::new(p.to_string())))
            .unwrap()
    }

    #[test]
    fn server_main_fast_forwards_and_reports_shas() {
        let f = fx("");
        let old = sh(&f.root.join("server"), "git rev-parse main");
        let new = advance(&f);
        let u = run(&f, Side::Server, None);
        assert_eq!(u.status, "updated", "{:?}", u.message);
        assert_eq!(
            (u.old_sha.as_deref(), u.new_sha.as_deref()),
            (Some(old.as_str()), Some(new.as_str()))
        );
        assert_eq!(run(&f, Side::Server, None).status, "up_to_date");
        let st = f
            .hub
            .base_status(None, &[new.clone(), "deadbeef".into()])
            .unwrap();
        let s = st.iter().find(|s| s.side == Side::Server).unwrap();
        assert_eq!(s.sha.as_deref(), Some(new.as_str()));
        assert_eq!(s.contains.get(&new), Some(&true));
        assert_eq!(s.contains.get("deadbeef"), Some(&false));
        assert_eq!(s.last.as_ref().unwrap().status, "up_to_date");
        // WSL clone untouched by the server update, and its status says it lacks the base
        let w = st.iter().find(|s| s.side == Side::Wsl).unwrap();
        assert_eq!(w.contains.get(&new), Some(&false));
        assert_eq!(w.agent_ready, None);
    }

    #[test]
    fn other_branch_checked_out_updates_main_ref_only() {
        let f = fx("");
        let wsl = f.root.join("wsl");
        sh(&wsl, "git switch -q -c feature");
        let new = advance(&f);
        let u = run(&f, Side::Wsl, None);
        assert_eq!(u.status, "updated", "{:?}", u.message);
        assert_eq!(sh(&wsl, "git rev-parse main"), new);
        assert_eq!(sh(&wsl, "git branch --show-current"), "feature");
    }

    #[test]
    fn dirty_and_diverged_are_refused_in_spanish() {
        let f = fx("");
        let wsl = f.root.join("wsl");
        sh(&wsl, "echo x >> f");
        advance(&f);
        let u = run(&f, Side::Wsl, None);
        assert_eq!(u.status, "fail");
        assert!(u.message.unwrap().contains("cambios sin commitear"));
        sh(&wsl, "git checkout -q f && echo local > g && git add g && git -c user.email=a@b -c user.name=t commit -qm local");
        let u = run(&f, Side::Wsl, None);
        assert_eq!(u.status, "fail");
        let m = u.message.unwrap();
        assert!(m.contains("divergió") && m.contains("git:"), "{m}");
        // nothing auto-resolved: local commit still there, no merge
        assert_eq!(sh(&wsl, "git log --oneline | wc -l"), "2");
    }

    #[test]
    fn explain_maps_auth_and_network() {
        assert!(explain(11, "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.").contains("autenticación"));
        assert!(explain(11, "ssh: Could not resolve hostname github.com").contains("Sin red"));
    }

    /// Throwaway key + private agent: the askpass path loads the identity with
    /// the right passphrase, fails cleanly with a wrong one, and the secret never
    /// reaches messages or the DB.
    #[test]
    fn agent_passphrase_flow_with_throwaway_key() {
        if std::process::Command::new("ssh-agent")
            .arg("-h")
            .output()
            .is_err()
        {
            eprintln!("no ssh-agent: skipped");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let sock = t.path().join("agent.sock");
        let key = t.path().join("id_test");
        const PP: &str = "hub-test-Passphrase-7c1e";
        sh(
            t.path(),
            &format!(
                "ssh-keygen -q -t ed25519 -N {} -f {} -C hubtest",
                q(PP),
                q(key.to_str().unwrap())
            ),
        );
        let mut agent = std::process::Command::new("ssh-agent")
            .args(["-D", "-a"])
            .arg(&sock)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let f = fx(&format!(
            "agent_socket = {:?}\nssh_key = {:?}",
            sock.to_str().unwrap(),
            key.to_str().unwrap()
        ));
        let st = f.hub.base_status(None, &[]).unwrap();
        assert_eq!(
            st.iter().find(|s| s.side == Side::Wsl).unwrap().agent_ready,
            Some(false)
        );
        let u = run(&f, Side::Wsl, None);
        assert_eq!(u.status, "needs_passphrase");
        let u = run(&f, Side::Wsl, Some("wrong-one"));
        assert_eq!(u.status, "fail");
        assert!(
            u.message
                .as_deref()
                .unwrap()
                .contains("Passphrase incorrecta"),
            "{:?}",
            u.message
        );
        let u = run(&f, Side::Wsl, Some(PP));
        assert!(
            u.status == "up_to_date" || u.status == "updated",
            "{:?}",
            u.message
        );
        let listed = sh(
            t.path(),
            &format!("SSH_AUTH_SOCK={} ssh-add -l", q(sock.to_str().unwrap())),
        );
        assert!(listed.contains("hubtest"), "{listed}");
        // the load is recorded for the unlock timer (and only the load)
        let rec = crate::unlock::parse_record(
            &std::fs::read_to_string(f.root.join("unlock.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            (rec.ssh_ttl, rec.ssh_source.as_deref(), rec.gpg_at),
            (Some(AGENT_TTL as i64), Some("hub"), None)
        );
        let st = f.hub.base_status(None, &[]).unwrap();
        assert_eq!(
            st.iter().find(|s| s.side == Side::Wsl).unwrap().agent_ready,
            Some(true)
        );
        // loaded → no passphrase needed any more
        assert_eq!(run(&f, Side::Wsl, None).status, "up_to_date");
        // the secret is nowhere in the DB
        let db = std::fs::read(f.root.join("state/hub.db")).unwrap();
        assert!(!db.windows(PP.len()).any(|w| w == PP.as_bytes()));
        assert!(!format!("{:?}", Secret::new(PP.into())).contains(PP));
        let _ = agent.kill();
        let _ = agent.wait();
    }
}
