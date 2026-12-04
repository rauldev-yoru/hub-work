//! "Desbloquear firma" (human-only): unlock the WSL GPG signing key in
//! gpg-agent (and optionally load the ssh key into the ssh-agent) from the web,
//! plus the status/timer of that unlock whether it happened from the hub or
//! from Raul's terminal.
//!
//! * The passphrase reaches `gpg --pinentry-mode loopback --passphrase-fd 0`
//!   on stdin only (never args/env/files/logs/DB). Loopback is allowed by
//!   gpg-agent's default (`no-allow-loopback-pinentry` unset), so no change to
//!   `gpg-agent.conf` is needed.
//! * gpg-agent cannot report the remaining TTL. The real state comes from
//!   `KEYINFO --list` (cached flag of the signing keygrips) and the remaining
//!   time from a timestamp recorded at unlock in WSL
//!   `~/.local/state/hub-work/unlock.json` (written by the hub and by the
//!   `hub-unlock-record` hook in Raul's terminal script).
//! * TTL semantics (gpg-agent cache.c): an entry is dropped when
//!   `accessed + default-cache-ttl < now` (sliding, reset on each use) OR
//!   `created + max-cache-ttl < now` (hard cap from the unlock). Hence
//!   `expiry <= unlock_at + max-cache-ttl`; it is exact when
//!   `default-cache-ttl >= max-cache-ttl` (Raul: both 7200), otherwise it is an
//!   upper bound (idle for `default` seconds expires it earlier).
use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::base::{
    git_preflight_error, key_probe_script, ssh_add_script, KeyProbe, Secret, AGENT_TTL,
};
use crate::exec::{qp, Exec, ExecError};
use crate::hub::Hub;
use crate::model::Side;
use crate::state::now;

/// Default path of the record in WSL (`HUB_UNLOCK_STATE` overrides it: tests).
pub const RECORD_PATH: &str = "$HOME/.local/state/hub-work/unlock.json";

/// POSIX shell function `hub_unlock_record <gpg|ssh> <ttl> <source>`: merges
/// one kind into the record (other kind kept). Shared by the hub scripts and
/// `scripts/hub-unlock-record` (terminal hook). Never fails the caller.
pub const RECORD_FN: &str = r#"hub_unlock_record() {
  f="${HUB_UNLOCK_STATE:-$HOME/.local/state/hub-work/unlock.json}"
  mkdir -p "$(dirname "$f")" 2>/dev/null || return 0
  o=$(cat "$f" 2>/dev/null | tr -d '\n')
  _g() { v=$(printf '%s' "$o" | grep -o "\"$1\":[^,}]*" | head -n1 | cut -d: -f2- | tr -d '"'); case "$v" in null) ;; *) printf '%s' "$v" | tr -cd "$2";; esac; }
  _n() { if [ -n "$1" ]; then printf '%s' "$1"; else printf null; fi; }
  _s() { if [ -n "$1" ]; then printf '"%s"' "$1"; else printf null; fi; }
  t=$(printf '%s' "$2" | tr -cd '0-9'); s=$(printf '%s' "$3" | tr -cd 'a-z'); n=$(date +%s)
  ga=$(_g gpg_at 0-9); gt=$(_g gpg_ttl 0-9); gs=$(_g gpg_source a-z); sa=$(_g ssh_at 0-9); st=$(_g ssh_ttl 0-9); ss=$(_g ssh_source a-z)
  case "$1" in gpg) ga=$n; gt=$t; gs=$s;; ssh) sa=$n; st=$t; ss=$s;; *) return 0;; esac
  printf '{"gpg_at":%s,"gpg_ttl":%s,"gpg_source":%s,"ssh_at":%s,"ssh_ttl":%s,"ssh_source":%s}\n' \
    "$(_n "$ga")" "$(_n "$gt")" "$(_s "$gs")" "$(_n "$sa")" "$(_n "$st")" "$(_s "$ss")" > "$f.tmp" 2>/dev/null \
    && mv -f "$f.tmp" "$f" 2>/dev/null
  return 0
}"#;

/// Record written in WSL at unlock time.
#[derive(Debug, Deserialize, Serialize, Default, Clone, PartialEq)]
pub struct UnlockRecord {
    pub gpg_at: Option<i64>,
    pub gpg_ttl: Option<i64>,
    pub gpg_source: Option<String>,
    pub ssh_at: Option<i64>,
    pub ssh_ttl: Option<i64>,
    pub ssh_source: Option<String>,
}

pub fn parse_record(s: &str) -> Option<UnlockRecord> {
    serde_json::from_str(s.trim()).ok()
}

/// One cache (gpg or ssh) as shown to Raul.
#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct LockState {
    /// "unlocked" (known expiry) | "unknown" (cached, start unknown) | "locked"
    pub state: &'static str,
    /// WSL epoch seconds
    pub expires_at: Option<i64>,
    pub remaining_s: Option<i64>,
    /// false: expiry is an upper bound (sliding default-cache-ttl < max)
    pub exact: bool,
    pub since: Option<i64>,
    pub source: Option<String>,
}

impl LockState {
    fn locked() -> Self {
        LockState {
            state: "locked",
            expires_at: None,
            remaining_s: None,
            exact: true,
            since: None,
            source: None,
        }
    }
    fn unknown() -> Self {
        LockState {
            state: "unknown",
            exact: false,
            ..Self::locked()
        }
    }
}

/// gpg: `cached` = agent says a signing keygrip is cached (the truth);
/// the record only gives the start. A record whose window already ended while
/// the agent is still cached means an unlock we didn't see → unknown.
pub fn compute_gpg(
    now: i64,
    cached: bool,
    rec: Option<&UnlockRecord>,
    default_ttl: i64,
    max_ttl: i64,
) -> LockState {
    if !cached {
        return LockState::locked();
    }
    let Some(at) = rec.and_then(|r| r.gpg_at).filter(|a| *a <= now + 60) else {
        return LockState::unknown();
    };
    let exp = at + max_ttl;
    if exp <= now {
        return LockState::unknown();
    }
    LockState {
        state: "unlocked",
        expires_at: Some(exp),
        remaining_s: Some(exp - now),
        exact: default_ttl >= max_ttl,
        since: Some(at),
        source: rec.and_then(|r| r.gpg_source.clone()),
    }
}

/// ssh: `loaded` = the GitHub key's fingerprint is in `ssh-add -l` (any
/// other identity does not count); the record gives `-t`.
pub fn compute_ssh(now: i64, loaded: bool, rec: Option<&UnlockRecord>) -> LockState {
    if !loaded {
        return LockState::locked();
    }
    let (Some(at), Some(ttl)) = (rec.and_then(|r| r.ssh_at), rec.and_then(|r| r.ssh_ttl)) else {
        return LockState::unknown();
    };
    let exp = at + ttl;
    if exp <= now || at > now + 60 {
        return LockState::unknown();
    }
    LockState {
        state: "unlocked",
        expires_at: Some(exp),
        remaining_s: Some(exp - now),
        exact: true,
        since: Some(at),
        source: rec.and_then(|r| r.ssh_source.clone()),
    }
}

/// `KEYINFO --list` lines: `S KEYINFO <grip> <type> <serial> <idstr> <cached> …`.
/// None when none of `grips` is known to the agent.
pub fn keyinfo_cached(out: &str, grips: &[String]) -> Option<bool> {
    let mut seen = false;
    for l in out.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() >= 7
            && f[0] == "S"
            && f[1] == "KEYINFO"
            && grips.iter().any(|g| g.eq_ignore_ascii_case(f[2]))
        {
            seen = true;
            if f[6] == "1" {
                return Some(true);
            }
        }
    }
    seen.then_some(false)
}

/// `gpgconf --list-options gpg-agent` → (default-cache-ttl, max-cache-ttl):
/// `name:flags:level:desc:type:alt:argname:default:argdef:value`.
pub fn parse_ttls(out: &str) -> (i64, i64) {
    let get = |name: &str, dflt: i64| {
        out.lines()
            .find_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                (f.first() == Some(&name) && f.len() >= 10).then(|| {
                    f[9].parse()
                        .ok()
                        .or_else(|| f[7].parse().ok())
                        .unwrap_or(dflt)
                })
            })
            .unwrap_or(dflt)
    };
    (get("default-cache-ttl", 600), get("max-cache-ttl", 7200))
}

#[derive(Debug, Serialize, Clone)]
pub struct UnlockStatus {
    pub offline: bool,
    pub error: Option<String>,
    /// server epoch seconds of this check (clients count down from here)
    pub checked_at: i64,
    pub key: Option<String>,
    pub gpg: Option<LockState>,
    /// "SSH GitHub": None = no ssh-agent configured for WSL
    pub ssh: Option<LockState>,
    /// GitHub key file checked (WSL path)
    pub ssh_key: Option<String>,
    /// its fingerprint
    pub ssh_fingerprint: Option<String>,
    /// other identities in the agent (info only; they do not count)
    pub ssh_other_keys: Vec<String>,
    pub default_cache_ttl: Option<i64>,
    pub max_cache_ttl: Option<i64>,
    /// human description of the expiry rule applied
    pub rule: Option<String>,
}

impl UnlockStatus {
    fn empty() -> Self {
        UnlockStatus {
            offline: false,
            error: None,
            checked_at: now(),
            key: None,
            gpg: None,
            ssh: None,
            ssh_key: None,
            ssh_fingerprint: None,
            ssh_other_keys: vec![],
            default_cache_ttl: None,
            max_cache_ttl: None,
            rule: None,
        }
    }
}

/// Parse the status script output (`k=v` lines; `ki=` agent lines, `grip=`, `ttl=`).
pub fn parse_status(out: &str, has_agent: bool) -> UnlockStatus {
    let mut s = UnlockStatus::empty();
    let val = |k: &str| {
        out.lines()
            .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let wnow = val("now").and_then(|v| v.parse().ok()).unwrap_or_else(now);
    s.key = val("key").map(str::to_string);
    let grips: Vec<String> = out
        .lines()
        .filter_map(|l| l.strip_prefix("grip="))
        .map(|g| g.trim().to_string())
        .collect();
    let ki: String = out
        .lines()
        .filter_map(|l| l.strip_prefix("ki="))
        .collect::<Vec<_>>()
        .join("\n");
    let ttl: String = out
        .lines()
        .filter_map(|l| l.strip_prefix("ttl="))
        .collect::<Vec<_>>()
        .join("\n");
    let (d, m) = parse_ttls(&ttl);
    s.default_cache_ttl = Some(d);
    s.max_cache_ttl = Some(m);
    s.rule = Some(if d >= m {
        format!("expira exactamente {m} s después del desbloqueo (max-cache-ttl; default-cache-ttl {d} ≥ max)")
    } else {
        format!("expira como máximo {m} s después del desbloqueo (max-cache-ttl), antes si pasa {d} s sin uso (default-cache-ttl)")
    });
    let rec = val("rec").and_then(parse_record);
    if let Some(e) = git_preflight_error(out) {
        s.error = Some(e);
    } else if s.key.is_none() {
        s.error = Some("git no tiene user.signingkey en WSL".into());
    } else if grips.is_empty() {
        s.error = Some("no se encontró la llave secreta de firma en el keyring de WSL".into());
    }
    let cached = keyinfo_cached(&ki, &grips).unwrap_or(false);
    s.gpg = Some(compute_gpg(wnow, cached, rec.as_ref(), d, m));
    if has_agent {
        let kp = KeyProbe::parse(out);
        s.ssh = Some(compute_ssh(wnow, kp.key_loaded(), rec.as_ref()));
        s.ssh_other_keys = kp.others();
        s.ssh_key = kp.key;
        s.ssh_fingerprint = kp.fingerprint;
    }
    s
}

const PRELUDE: &str = "export LC_ALL=C; gpgconf --launch gpg-agent </dev/null >/dev/null 2>&1; \
     k=$(git config --global --get user.signingkey); \
     grips() { [ -n \"$k\" ] && gpg --batch --with-colons --with-keygrip -K \"$k\" 2>/dev/null </dev/null \
       | awk -F: '$1==\"sec\"||$1==\"ssb\"{s=($12 ~ /s/)} $1==\"grp\"&&s{print $10}'; }; ";

/// One round-trip status probe of the WSL signing caches.
pub fn status_script(
    agent_socket: Option<&str>,
    ssh_key: Option<&str>,
    github_host: Option<&str>,
    repo: Option<&str>,
) -> String {
    let r = repo.map(qp).unwrap_or_else(|| "\"$HOME\"".into());
    let ssh = match agent_socket {
        Some(sock) => key_probe_script(sock, ssh_key, github_host),
        None => String::new(),
    };
    format!(
        "r={r}; {pf}{PRELUDE}echo key=$k; echo now=$(date +%s); grips | sed 's/^/grip=/'; \
         gpg-connect-agent 'KEYINFO --list' /bye </dev/null 2>/dev/null | sed 's/^/ki=/'; \
         gpgconf --list-options gpg-agent 2>/dev/null </dev/null | grep -E '^(default|max)-cache-ttl:' | sed 's/^/ttl=/'; \
         {ssh}f=\"${{HUB_UNLOCK_STATE:-{RECORD_PATH}}}\"; [ -f \"$f\" ] && echo \"rec=$(tr -d '\\n' < \"$f\")\"; true",
        pf = crate::base::git_preflight("\"$r\"").replace(
            &format!("exit {}", crate::base::GIT_CONFIG_BROKEN),
            "true"
        )
    )
}

/// Unlock script: the passphrase is the first stdin line, read by gpg itself
/// (`--passphrase-fd 0`). Signs empty data to /dev/null; records the start.
pub fn gpg_unlock_script() -> String {
    format!(
        "{PRELUDE}[ -n \"$k\" ] || {{ echo 'no user.signingkey' >&2; exit 93; }}; {RECORD_FN}\n\
         gpg --batch --yes --no-tty --pinentry-mode loopback --passphrase-fd 0 --local-user \"$k\" -o /dev/null --clearsign /dev/null 2>&1; rc=$?; \
         if [ $rc = 0 ]; then m=$(gpgconf --list-options gpg-agent 2>/dev/null </dev/null | awk -F: '$1==\"max-cache-ttl\"{{print ($10!=\"\"?$10:$8)}}'); \
         hub_unlock_record gpg \"${{m:-7200}}\" hub; fi; exit $rc"
    )
}

#[derive(Debug, Serialize)]
pub struct UnlockResult {
    pub ok: bool,
    pub messages: Vec<String>,
    pub status: UnlockStatus,
}

/// Status probe + unlock, detached from the hub lock.
pub struct UnlockJob {
    exec: Box<dyn Exec>,
    agent_socket: Option<String>,
    ssh_key: Option<String>,
    github_host: Option<String>,
    repo: Option<String>,
}

fn scrub(s: &str, secret: &[u8]) -> String {
    let p = String::from_utf8_lossy(secret).into_owned();
    if p.is_empty() {
        s.to_string()
    } else {
        s.replace(&p, "***")
    }
}

fn zero(v: &mut [u8]) {
    for b in v.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

impl UnlockJob {
    pub fn status(&self) -> UnlockStatus {
        match self.exec.sh(&status_script(
            self.agent_socket.as_deref(),
            self.ssh_key.as_deref(),
            self.github_host.as_deref(),
            self.repo.as_deref(),
        )) {
            Ok(o) => parse_status(&o.stdout, self.agent_socket.is_some()),
            Err(ExecError::Offline(_)) => UnlockStatus {
                offline: true,
                ..UnlockStatus::empty()
            },
            Err(e) => UnlockStatus {
                error: Some(e.to_string()),
                ..UnlockStatus::empty()
            },
        }
    }

    /// `ssh_pass`: Some → also load the ssh key if the agent has none
    /// (an empty secret means "same passphrase as gpg").
    pub fn unlock(&self, pass: Secret, ssh_pass: Option<Secret>) -> Result<UnlockResult> {
        let st = self.status();
        let mut msgs = vec![];
        if st.offline {
            msgs.push("La PC (WSL) está apagada o sin conexión: enciéndela y reintenta.".into());
            return Ok(UnlockResult {
                ok: false,
                messages: msgs,
                status: st,
            });
        }
        let mut ok = true;
        match st.gpg.as_ref().map(|g| g.state) {
            Some("unlocked") | Some("unknown") => msgs.push(
                "La firma GPG ya estaba desbloqueada: no se tocó (el tiempo restante no cambia)."
                    .into(),
            ),
            _ => {
                let mut input = pass.bytes().to_vec();
                input.push(b'\n');
                let r = self.exec.sh_input(&gpg_unlock_script(), &input);
                zero(&mut input);
                match r {
                    Err(ExecError::Offline(_)) => {
                        msgs.push("La PC (WSL) se desconectó durante el desbloqueo.".into());
                        ok = false;
                    }
                    Err(e) => return Err(e.into()),
                    Ok(o) if o.ok() => msgs.push("Firma GPG desbloqueada.".into()),
                    Ok(o) => {
                        ok = false;
                        let out = scrub(&format!("{}{}", o.stdout, o.stderr), pass.bytes());
                        let l = out.to_ascii_lowercase();
                        msgs.push(if o.code == 93 {
                            "git no tiene user.signingkey configurado en WSL.".into()
                        } else if l.contains("bad passphrase") {
                            "Passphrase incorrecta: la firma sigue bloqueada.".into()
                        } else if l.contains("no secret key") {
                            "No se encontró la llave secreta de firma en el keyring de WSL.".into()
                        } else if l.contains("no pinentry") || l.contains("not allowed") || l.contains("loopback") {
                            "gpg-agent rechazó el modo loopback (¿no-allow-loopback-pinentry en gpg-agent.conf?).".into()
                        } else {
                            format!("No se pudo desbloquear la firma.\n\n{}", out.trim())
                        });
                    }
                }
            }
        }
        if let (Some(sp), Some(sock)) = (ssh_pass, &self.agent_socket) {
            if st.ssh.as_ref().map(|s| s.state) != Some("locked") {
                msgs.push(
                    "La llave SSH de GitHub ya estaba cargada en el ssh-agent: no se tocó.".into(),
                );
            } else {
                let src = if sp.bytes().is_empty() { &pass } else { &sp };
                let mut input = src.bytes().to_vec();
                input.push(b'\n');
                let script = format!(
                    "r={}; {}",
                    self.repo
                        .as_deref()
                        .map(qp)
                        .unwrap_or_else(|| "\"$HOME\"".into()),
                    ssh_add_script(
                        sock,
                        self.ssh_key.as_deref(),
                        self.github_host.as_deref(),
                        AGENT_TTL
                    )
                );
                let r = self.exec.sh_input(&script, &input);
                zero(&mut input);
                match r {
                    Err(ExecError::Offline(_)) => {
                        ok = false;
                        msgs.push("La PC (WSL) se desconectó al cargar la llave SSH.".into())
                    }
                    Err(e) => return Err(e.into()),
                    Ok(o) if o.ok() => {
                        msgs.push("Llave SSH de GitHub cargada en el ssh-agent por 2 h.".into())
                    }
                    Ok(o) => {
                        ok = false;
                        let out = scrub(&format!("{}{}", o.stdout, o.stderr), src.bytes());
                        msgs.push(if o.code == 92 {
                            "No se encontró la llave ssh de GitHub en WSL.".into()
                        } else if o.code == 1
                            || o.code == 2
                            || out.to_ascii_lowercase().contains("bad passphrase")
                        {
                            "Passphrase SSH incorrecta: no se cargó la llave.".into()
                        } else {
                            format!("No se pudo cargar la llave SSH.\n\n{}", out.trim())
                        });
                    }
                }
            }
        }
        drop(pass);
        Ok(UnlockResult {
            ok,
            messages: msgs,
            status: self.status(),
        })
    }
}

impl Hub {
    /// Prepare the WSL unlock probe (no I/O). ssh-agent settings come from the
    /// first project whose WSL side has `agent_socket`.
    pub fn unlock_job(&self) -> UnlockJob {
        let sc = self
            .cfg
            .projects
            .values()
            .filter_map(|p| p.wsl.as_ref())
            .find(|s| s.agent_socket.is_some());
        UnlockJob {
            exec: self.exec(Side::Wsl),
            agent_socket: sc.and_then(|s| s.agent_socket.clone()),
            ssh_key: sc.and_then(|s| s.ssh_key.clone()),
            github_host: sc.and_then(|s| s.github_host.clone()),
            repo: sc.map(|s| s.repo_path.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{q, LocalExec};

    const H: i64 = 3600;

    fn rec(gpg_at: Option<i64>, ssh_at: Option<i64>, ssh_ttl: Option<i64>) -> UnlockRecord {
        UnlockRecord {
            gpg_at,
            gpg_ttl: Some(7200),
            gpg_source: Some("hub".into()),
            ssh_at,
            ssh_ttl,
            ssh_source: Some("terminal".into()),
        }
    }

    #[test]
    fn gpg_ttl_rules() {
        let n = 100_000;
        // not cached wins over any record
        assert_eq!(
            compute_gpg(n, false, Some(&rec(Some(n - 60), None, None)), 7200, 7200).state,
            "locked"
        );
        // cached, no record → unknown
        assert_eq!(compute_gpg(n, true, None, 7200, 7200).state, "unknown");
        // hard cap from unlock (Raul: default = max = 7200) → exact
        let g = compute_gpg(
            n,
            true,
            Some(&rec(Some(n - 18 * 60), None, None)),
            7200,
            7200,
        );
        assert_eq!(
            (g.state, g.remaining_s, g.exact),
            ("unlocked", Some(2 * H - 18 * 60), true)
        );
        assert_eq!(g.source.as_deref(), Some("hub"));
        // sliding default < max → upper bound
        assert!(!compute_gpg(n, true, Some(&rec(Some(n - 60), None, None)), 600, 7200).exact);
        // record window over but still cached → an unlock we didn't see
        assert_eq!(
            compute_gpg(n, true, Some(&rec(Some(n - 3 * H), None, None)), 7200, 7200).state,
            "unknown"
        );
        // record from the future (clock jump) ignored
        assert_eq!(
            compute_gpg(n, true, Some(&rec(Some(n + H), None, None)), 7200, 7200).state,
            "unknown"
        );
    }

    #[test]
    fn ssh_rules() {
        let n = 50_000;
        assert_eq!(
            compute_ssh(n, false, Some(&rec(None, Some(n), Some(7200)))).state,
            "locked"
        );
        assert_eq!(compute_ssh(n, true, None).state, "unknown");
        let s = compute_ssh(n, true, Some(&rec(None, Some(n - 100), Some(7200))));
        assert_eq!((s.state, s.remaining_s), ("unlocked", Some(7100)));
        assert_eq!(
            compute_ssh(n, true, Some(&rec(None, Some(n - 8000), Some(7200)))).state,
            "unknown"
        );
    }

    #[test]
    fn parses_keyinfo_ttls_and_record() {
        let g = vec!["C3FA598B3013A4C93C32255AF8F80D079F900CC8".to_string()];
        let ki = "S KEYINFO 818C832BE7E3213AA51024F6BE737E544EE46269 D - - 1 P - - -\nS KEYINFO C3FA598B3013A4C93C32255AF8F80D079F900CC8 D - - - P - - -\nOK";
        // the encryption subkey being cached does not count
        assert_eq!(keyinfo_cached(ki, &g), Some(false));
        assert_eq!(
            keyinfo_cached(&ki.replace("C8 D - - -", "C8 D - - 1"), &g),
            Some(true)
        );
        assert_eq!(keyinfo_cached("OK", &g), None);
        let ttl = "default-cache-ttl:24:0:expire cached PINs after N seconds:3:3:N:600::7200\nmax-cache-ttl:24:2:set maximum PIN cache lifetime to N seconds:3:3:N:7200::";
        assert_eq!(parse_ttls(ttl), (7200, 7200));
        assert_eq!(parse_ttls(""), (600, 7200));
        assert_eq!(parse_record("garbage"), None);
        let r = parse_record(r#"{"gpg_at":5,"gpg_ttl":7200,"gpg_source":"hub","ssh_at":null,"ssh_ttl":null,"ssh_source":null}"#).unwrap();
        assert_eq!((r.gpg_at, r.ssh_at), (Some(5), None));
        // a partial (older/hand-written) record parses too
        assert_eq!(parse_record(r#"{"gpg_at":9}"#).unwrap().gpg_at, Some(9));
    }

    #[test]
    fn parse_status_end_to_end() {
        let out = "key=0A83FEA0D365B0C0\nnow=10000\ngrip=AA\nki=S KEYINFO AA D - - 1 P - - -\nki=OK\n\
                   ttl=default-cache-ttl:24:0:x:3:3:N:600::7200\nttl=max-cache-ttl:24:2:x:3:3:N:7200::7200\n\
                   sshkey=/h/.ssh/id_rsa\nsshfp=SHA256:GH\nsshagent=0\nsshal=256 SHA256:GH raul@pc (RSA)\n\
                   rec={\"gpg_at\":9000,\"gpg_ttl\":7200,\"gpg_source\":\"terminal\",\"ssh_at\":null,\"ssh_ttl\":null,\"ssh_source\":null}\n";
        let s = parse_status(out, true);
        let g = s.gpg.unwrap();
        assert_eq!(
            (g.state, g.remaining_s, g.source.as_deref()),
            ("unlocked", Some(6200), Some("terminal"))
        );
        assert_eq!(s.ssh.unwrap().state, "unknown");
        assert!(s.rule.unwrap().contains("exactamente"));
        assert!(parse_status(out, false).ssh.is_none());
        // only an unrelated key in the agent (real incident) → NOT loaded
        let other = out.replace(
            "sshal=256 SHA256:GH raul@pc (RSA)",
            "sshal=256 SHA256:HL yoru@homelab (ED25519)",
        );
        let s = parse_status(&other, true);
        assert_eq!(s.ssh.unwrap().state, "locked");
        assert_eq!(
            s.ssh_other_keys,
            vec!["yoru@homelab (SHA256:HL)".to_string()]
        );
        assert_eq!(s.ssh_key.as_deref(), Some("/h/.ssh/id_rsa"));
        // unreadable git config is reported in Spanish
        let s = parse_status(&format!("gitcfg_err=fatal: bad config\n{out}"), true);
        assert!(s.error.unwrap().contains("configuración de git"));
    }

    /// `scripts/hub-unlock-record` (terminal hook) carries the same function.
    #[test]
    fn terminal_hook_matches_record_fn() {
        let s = include_str!("../../../scripts/hub-unlock-record");
        assert!(
            s.contains(RECORD_FN),
            "regenerate scripts/hub-unlock-record from RECORD_FN"
        );
    }

    /// The shell recorder merges kinds and its output is what Rust parses.
    #[test]
    fn record_fn_roundtrip() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("st/unlock.json");
        let ex = LocalExec::default();
        let run = |a: &str| {
            let o = ex
                .sh(&format!(
                    "export HUB_UNLOCK_STATE={}; {RECORD_FN}\n{a}",
                    q(f.to_str().unwrap())
                ))
                .unwrap();
            assert!(o.ok(), "{}", o.stderr);
        };
        run("hub_unlock_record gpg 7200 hub");
        let r = parse_record(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(
            (r.gpg_ttl, r.gpg_source.as_deref(), r.ssh_at),
            (Some(7200), Some("hub"), None)
        );
        run("hub_unlock_record ssh 3600 terminal");
        let r2 = parse_record(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!((r2.gpg_at, r2.gpg_ttl), (r.gpg_at, Some(7200)));
        assert_eq!(
            (r2.ssh_ttl, r2.ssh_source.as_deref()),
            (Some(3600), Some("terminal"))
        );
        // garbage file / injection attempts are neutralised
        std::fs::write(&f, "{\"gpg_at\":\"$(touch pwned)\"}").unwrap();
        run("hub_unlock_record ssh 10 hub");
        assert!(!t.path().join("pwned").exists());
        assert!(parse_record(&std::fs::read_to_string(&f).unwrap()).is_some());
    }

    /// Throwaway GPG key with a known passphrase in a private GNUPGHOME:
    /// wrong passphrase → clean Spanish error, right one → cached + recorded
    /// with a timer; the secret never appears in messages, the record or ps.
    #[test]
    fn gpg_loopback_with_throwaway_key() {
        if std::process::Command::new("gpg")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("no gpg: skipped");
            return;
        }
        const PP: &str = "hub-gpg-Test-Passphrase-41d9";
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("gnupg");
        std::fs::create_dir(&home).unwrap();
        std::fs::set_permissions(&home, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let gh = q(home.to_str().unwrap());
        let gitcfg = t.path().join("gitconfig");
        let stf = t.path().join("unlock.json");
        let env = format!(
            "export GNUPGHOME={gh} GIT_CONFIG_GLOBAL={} HUB_UNLOCK_STATE={}",
            q(gitcfg.to_str().unwrap()),
            q(stf.to_str().unwrap())
        );
        let ex = LocalExec {
            prelude: vec![env.clone()],
        };
        let o = ex
            .sh(&format!(
                "gpgconf --launch gpg-agent </dev/null >/dev/null 2>&1; \
                 gpg --batch --pinentry-mode loopback --passphrase {} --quick-gen-key 'Hub Test <t@t>' ed25519 sign never </dev/null >/dev/null 2>&1; \
                 fp=$(gpg --with-colons -K | awk -F: '$1==\"fpr\"{{print $10; exit}}'); git config --global user.signingkey $fp; echo $fp",
                q(PP)
            ))
            .unwrap();
        assert!(o.ok() && !o.stdout.trim().is_empty(), "{}", o.stderr);
        let job = UnlockJob {
            exec: Box::new(LocalExec {
                prelude: vec![env.clone()],
            }),
            agent_socket: None,
            ssh_key: None,
            github_host: None,
            repo: None,
        };
        let st = job.status();
        assert_eq!(st.gpg.as_ref().unwrap().state, "locked", "{st:?}");
        assert!(st.error.is_none(), "{st:?}");

        let r = job.unlock(Secret::new("wrong-one".into()), None).unwrap();
        assert!(!r.ok);
        assert!(
            r.messages[0].contains("Passphrase incorrecta"),
            "{:?}",
            r.messages
        );
        assert_eq!(r.status.gpg.as_ref().unwrap().state, "locked");
        assert!(!stf.exists());

        // leak check while gpg runs: the secret is never in any process args
        let watcher = std::thread::spawn(|| {
            let mut hits = 0;
            for _ in 0..40 {
                let o = std::process::Command::new("ps")
                    .args(["-eww", "-o", "args="])
                    .output()
                    .unwrap();
                if String::from_utf8_lossy(&o.stdout).contains(PP) {
                    hits += 1;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            hits
        });
        let r = job.unlock(Secret::new(PP.into()), None).unwrap();
        assert_eq!(watcher.join().unwrap(), 0, "passphrase visible in ps");
        assert!(r.ok, "{:?}", r.messages);
        let g = r.status.gpg.clone().unwrap();
        assert_eq!(g.state, "unlocked", "{:?}", r.status);
        assert!(g.exact == (r.status.default_cache_ttl >= r.status.max_cache_ttl));
        let rem = g.remaining_s.unwrap();
        assert!(rem > r.status.max_cache_ttl.unwrap() - 30, "{rem}");
        let recf = std::fs::read_to_string(&stf).unwrap();
        assert!(
            !recf.contains(PP) && recf.contains("\"gpg_source\":\"hub\""),
            "{recf}"
        );
        assert!(!format!("{r:?}").contains(PP));
        // already cached → untouched, timer unchanged
        let r2 = job.unlock(Secret::new("whatever".into()), None).unwrap();
        assert!(r2.ok && r2.messages[0].contains("ya estaba"));
        assert_eq!(r2.status.gpg.unwrap().expires_at, g.expires_at);
        let _ = ex.sh("gpgconf --kill gpg-agent </dev/null >/dev/null 2>&1");
    }
}
