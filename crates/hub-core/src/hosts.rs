//! Host-header allowlist for hub-server (DNS-rebinding guard).
//!
//! A browser on the server could be DNS-rebound to the hub's loopback port and
//! talk to it "same-origin"; its requests still carry the attacker's hostname
//! in `Host`, so only names we know are accepted.
//!
//! Matching: case-insensitive, `host[:port]` compared exactly (no wildcards,
//! no suffix match). IPv6 literals are bracketed (`[::1]:8795`). A missing
//! port means the scheme default: it matches an explicit `:80` or `:443` on
//! the other side (the hub can't tell whether the client used http or https
//! behind a proxy, and both are defaults of names we own).
use anyhow::{bail, Result};

/// One parsed `host[:port]`, host lowercased (brackets kept for IPv6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPort {
    host: String,
    port: Option<u16>,
}

impl HostPort {
    /// Parse a Host header / config entry; `None` when malformed.
    pub fn parse(s: &str) -> Option<Self> {
        if s.is_empty() || s.len() > 255 {
            return None;
        }
        let s = s.to_ascii_lowercase();
        let port = |p: &str| -> Option<u16> {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse().ok()
        };
        let (host, port) = if let Some(rest) = s.strip_prefix('[') {
            let (inside, after) = rest.split_once(']')?;
            if inside.is_empty()
                || !inside
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
            {
                return None;
            }
            let p = match after {
                "" => None,
                a => Some(port(a.strip_prefix(':')?)?),
            };
            (format!("[{inside}]"), p)
        } else {
            let (h, p) = match s.split_once(':') {
                Some((h, p)) => (h, Some(port(p)?)),
                None => (s.as_str(), None),
            };
            let ok = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_';
            if h.is_empty() || !h.bytes().all(ok) {
                return None;
            }
            (h.to_string(), p)
        };
        Some(HostPort { host, port })
    }

    /// Host part (lowercased; IPv6 keeps its brackets).
    pub fn host(&self) -> &str {
        &self.host
    }

    fn matches(&self, o: &Self) -> bool {
        self.host == o.host
            && match (self.port, o.port) {
                (a, b) if a == b => true,
                (None, Some(p)) | (Some(p), None) => p == 80 || p == 443,
                _ => false,
            }
    }
}

/// Effective allowlist: loopback names for the listen port + configured names.
#[derive(Debug, Clone, Default)]
pub struct HostAllowlist(Vec<HostPort>);

impl HostAllowlist {
    /// `127.0.0.1:<port>`, `localhost:<port>`, `[::1]:<port>` plus `configured`
    /// (`allowed_hosts` in config.toml, already validated by [`validate`]).
    pub fn new(listen_port: u16, configured: &[String]) -> Self {
        let mut v: Vec<HostPort> = ["127.0.0.1", "localhost", "[::1]"]
            .iter()
            .map(|h| HostPort {
                host: (*h).into(),
                port: Some(listen_port),
            })
            .collect();
        v.extend(configured.iter().filter_map(|s| HostPort::parse(s.trim())));
        HostAllowlist(v)
    }

    /// Is this Host header value (or HTTP/2 `:authority`) allowed?
    pub fn allows(&self, host: &str) -> bool {
        HostPort::parse(host).is_some_and(|h| self.0.iter().any(|a| a.matches(&h)))
    }
}

/// Config-time check: every `allowed_hosts` entry must be a plain `host[:port]`.
pub fn validate(entries: &[String]) -> Result<()> {
    for e in entries {
        if HostPort::parse(e.trim()).is_none() {
            bail!("allowed_hosts: invalid entry {e:?} (expected host[:port], IPv6 as [addr]:port)");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(cfg: &[&str]) -> HostAllowlist {
        HostAllowlist::new(8795, &cfg.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn loopback_defaults_follow_the_listen_port() {
        let l = list(&[]);
        for h in [
            "127.0.0.1:8795",
            "localhost:8795",
            "[::1]:8795",
            "LOCALHOST:8795",
        ] {
            assert!(l.allows(h), "{h}");
        }
        for h in [
            "127.0.0.1:3400",
            "127.0.0.1",
            "localhost",
            "[::1]",
            "::1",
            "0.0.0.0:8795",
            "localhost.:8795",
            "127.0.0.1.:8795",
        ] {
            assert!(!l.allows(h), "{h}");
        }
        assert!(HostAllowlist::new(3400, &[]).allows("127.0.0.1:3400"));
    }

    #[test]
    fn configured_names_match_exactly_case_insensitive() {
        let l = list(&["MyHost.tailnet-name.ts.net:8796", "box.example"]);
        assert!(l.allows("myhost.tailnet-name.ts.net:8796"));
        assert!(l.allows("MYHOST.TAILNET-NAME.TS.NET:8796"));
        // other port, no port (443 ≠ 8796), suffix tricks, rebinding names
        for h in [
            "myhost.tailnet-name.ts.net:8797",
            "myhost.tailnet-name.ts.net",
            "evil.myhost.tailnet-name.ts.net:8796",
            "myhost.tailnet-name.ts.net.evil.com:8796",
            "attacker.example:8795",
            // trailing dot (other origin in browsers), stray spaces
            "myhost.tailnet-name.ts.net.:8796",
            " myhost.tailnet-name.ts.net:8796",
            "myhost.tailnet-name.ts.net:8796 ",
        ] {
            assert!(!l.allows(h), "{h:?}");
        }
        let l6 = list(&["[FD7A::1]:8796"]);
        assert!(l6.allows("[fd7a::1]:8796"));
        assert!(!l6.allows("[fd7a::2]:8796") && !l6.allows("[fd7a::1]:8795"));
    }

    #[test]
    fn missing_port_means_scheme_default() {
        let l = list(&["box.example", "secure.example:443"]);
        for h in [
            "box.example",
            "box.example:80",
            "box.example:443",
            "secure.example",
        ] {
            assert!(l.allows(h), "{h}");
        }
        assert!(!l.allows("box.example:8080"));
        assert!(!l.allows("secure.example:80"));
    }

    #[test]
    fn malformed_or_missing_hosts_are_denied() {
        let l = list(&["box.example"]);
        for h in [
            "",
            "box.example:",
            "box.example:x",
            "box.example:99999",
            "box example",
            "[::1",
            "[]:8795",
            "u@box.example",
        ] {
            assert!(!l.allows(h), "{h:?}");
        }
        assert!(validate(&["host:1".into(), "[fd7a::1]:8796".into()]).is_ok());
        assert!(validate(&["*.ts.net".into()]).is_err());
        assert!(validate(&["".into()]).is_err());
    }
}
