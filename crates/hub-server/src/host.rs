//! Host allowlist middleware (DNS-rebinding guard) for EVERY route: API, the
//! static web, the homelab proxy and Pizarra. A page rebound to our loopback
//! port still sends its own hostname, so unknown names get 403 before routing.
//! The list lives outside the hub Mutex (handlers hold it across ssh/git) and
//! is swapped by the config hot-reload.
use axum::{
    extract::{Request, State},
    http::{header, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use hub_core::hosts::HostAllowlist;
use serde_json::json;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, RwLock,
};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub struct HostGuard {
    port: u16,
    list: Arc<RwLock<HostAllowlist>>,
}

impl HostGuard {
    pub fn new(listen_port: u16, configured: &[String]) -> Self {
        HostGuard {
            port: listen_port,
            list: Arc::new(RwLock::new(HostAllowlist::new(listen_port, configured))),
        }
    }

    /// Config hot-reload: replace the configured names (loopback stays).
    pub fn set(&self, configured: &[String]) {
        if let Ok(mut l) = self.list.write() {
            *l = HostAllowlist::new(self.port, configured);
        }
    }

    fn allows(&self, host: &str) -> bool {
        self.list.read().is_ok_and(|l| l.allows(host))
    }
}

/// Log-safe copy of an untrusted header value: printable ASCII, max 80 chars.
fn sanitize(s: &[u8]) -> String {
    let mut out: String = s
        .iter()
        .take(80)
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect();
    if s.len() > 80 {
        out.push('…');
    }
    out
}

/// Every authority the request names must be allowed: the URI authority
/// (HTTP/2 `:authority`, HTTP/1.1 absolute-form) and the single `Host` header;
/// at least one must exist.
pub async fn check(State(g): State<HostGuard>, req: Request, next: Next) -> Response {
    let mut seen: Vec<&[u8]> = Vec::new();
    if let Some(a) = req.uri().authority() {
        seen.push(a.as_str().as_bytes());
    }
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let host = hosts.next();
    let dup = hosts.next().is_some();
    if let Some(h) = host {
        seen.push(h.as_bytes());
    }
    let bad = if dup || seen.is_empty() {
        Some(seen.first().copied().unwrap_or(b"<none>"))
    } else {
        seen.iter()
            .copied()
            .find(|v| !std::str::from_utf8(v).is_ok_and(|s| g.allows(s)))
    };
    if let Some(v) = bad {
        warn(format_args!(
            "host not allowed: {:?}{} {} {}",
            sanitize(v),
            if dup { " (duplicate Host)" } else { "" },
            req.method(),
            sanitize(req.uri().path().as_bytes()),
        ));
        return forbidden(
            "Solicitud bloqueada: este host no está permitido (añádelo a allowed_hosts en config.toml)",
            "host_not_allowed",
        );
    }
    if cross_site(&req) {
        let site = req.headers().get("sec-fetch-site").map(|v| v.as_bytes());
        warn(format_args!(
            "cross-site request blocked: sec-fetch-site={:?} {} {}",
            sanitize(site.unwrap_or_default()),
            req.method(),
            sanitize(req.uri().path().as_bytes()),
        ));
        return forbidden("Solicitud bloqueada: petición de otro origen", "cross_site");
    }
    next.run(req).await
}

/// Rejection log limiter: at most one line per wall-clock second (shared by
/// both rejection kinds); lines skipped meanwhile are counted and reported on
/// the next one, so a rebound page in a loop can't flood the journal.
struct LogLimit {
    last: AtomicU64,
    suppressed: AtomicU64,
}

impl LogLimit {
    const fn new() -> Self {
        LogLimit {
            last: AtomicU64::new(0),
            suppressed: AtomicU64::new(0),
        }
    }

    /// `Some(lines suppressed since the last one)` when this event may be logged.
    fn admit(&self, now_s: u64) -> Option<u64> {
        if self.last.swap(now_s, Ordering::Relaxed) != now_s {
            Some(self.suppressed.swap(0, Ordering::Relaxed))
        } else {
            self.suppressed.fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

static LOG: LogLimit = LogLimit::new();

fn warn(msg: std::fmt::Arguments) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    match LOG.admit(now) {
        Some(0) => eprintln!("warn: {msg}"),
        Some(n) => eprintln!("warn: {msg} (+{n} suppressed)"),
        None => {}
    }
}

fn forbidden(error: &str, code: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": error, "code": code })),
    )
        .into_response()
}

/// Browser-only CSRF guard: an unsafe method whose `Sec-Fetch-Site` exists and
/// isn't `same-origin` came from another site (a simple no-cors POST needs no
/// preflight and carries an allowed Host). Non-browser clients (urllib, curl,
/// Zellij) send no such header and pass; the web only does same-origin fetches.
fn cross_site(req: &Request) -> bool {
    !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS)
        && req
            .headers()
            .get("sec-fetch-site")
            .is_some_and(|v| v.as_bytes() != b"same-origin")
}

#[cfg(test)]
mod tests {
    use crate::{router, Shared};
    use axum::{body::Body, http::Request, http::StatusCode};
    use hub_core::{config::Config, hub::Hub};
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;

    /// Router on listen port 3400 + `myhost.tailnet-name.ts.net:8796` configured.
    fn app(tag: &str) -> (axum::Router, super::HostGuard, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("hub-host-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let cfg = Config::parse(&format!(
            "allowed_hosts = [\"myhost.tailnet-name.ts.net:8796\"]\n[projects.x.server]\nrepo_path = \"/r\"\nworktree_root = {:?}\nport_base = 1\n",
            d.join("wt")
        ))
        .unwrap();
        let guard = super::HostGuard::new(3400, &cfg.allowed_hosts);
        let plat = Arc::new(crate::platform::Platform::new(
            Arc::new(hub_core::profiles::Store::open(&d.join("profiles.toml"))),
            &cfg,
            Box::new(|| {}),
        ));
        let hub: Shared = Arc::new(Mutex::new(Hub::new(cfg, &d).unwrap()));
        let app = crate::modules::App {
            hub,
            homelab_upstream: "http://127.0.0.1:9".into(),
            ctx_bus: crate::publisher::ContextBus::new().0,
        };
        (
            router(&plat, &crate::modules::build(&app), guard.clone()),
            guard,
            d,
        )
    }

    /// `headers` are appended in order (two `host` entries = duplicate Host).
    async fn send(
        app: &axum::Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, Option<serde_json::Value>) {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let req = b.header("x-hub-action", "1").body(Body::empty()).unwrap();
        let r = app.clone().oneshot(req).await.unwrap();
        let st = r.status();
        let b = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        (st, serde_json::from_slice::<serde_json::Value>(&b).ok())
    }

    #[test]
    fn rejection_log_is_limited_to_one_line_per_second() {
        let l = super::LogLimit::new();
        assert_eq!(l.admit(5), Some(0));
        assert_eq!(l.admit(5), None);
        assert_eq!(l.admit(5), None);
        assert_eq!(l.admit(6), Some(2));
        assert_eq!(l.admit(7), Some(0));
    }

    #[tokio::test]
    async fn cross_site_unsafe_methods_are_refused() {
        let (app, _, d) = app("xsite");
        let lo = ("host", "127.0.0.1:3400");
        // a POST route without Json/X-Hub-Action requirements
        for site in ["cross-site", "same-site", "none"] {
            let (st, v) = send(
                &app,
                "POST",
                "/api/projects/x/sync",
                &[lo, ("sec-fetch-site", site)],
            )
            .await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{site}");
            assert_eq!(v.unwrap()["code"], "cross_site");
        }
        // same-origin (the web) and no header (urllib/curl/zellij) reach the handler
        for h in [vec![lo, ("sec-fetch-site", "same-origin")], vec![lo]] {
            let (st, v) = send(&app, "POST", "/api/projects/x/sync", &h).await;
            assert_ne!(st, StatusCode::FORBIDDEN, "{h:?} {v:?}");
        }
        // safe methods are not affected
        let (st, _) = send(
            &app,
            "GET",
            "/api/health",
            &[lo, ("sec-fetch-site", "cross-site")],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn unknown_hosts_get_403_on_every_kind_of_route() {
        let (app, guard, d) = app("host");
        let call = |method: &'static str, uri: &'static str, host: Option<&'static str>| {
            let app = app.clone();
            async move {
                let h: Vec<(&str, &str)> = host.map(|h| ("host", h)).into_iter().collect();
                send(&app, method, uri, &h).await
            }
        };
        // duplicate Host (even with an allowed first one), X-Forwarded-Host ignored
        let (st, _) = send(
            &app,
            "GET",
            "/api/health",
            &[
                ("host", "127.0.0.1:3400"),
                ("host", "attacker.example:3400"),
            ],
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = send(
            &app,
            "GET",
            "/api/health",
            &[
                ("host", "attacker.example:3400"),
                ("x-forwarded-host", "127.0.0.1:3400"),
            ],
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        // API, static web (fallback), Pizarra (PC capture), homelab proxy
        let routes = [
            ("GET", "/api/health"),
            ("GET", "/"),
            ("POST", "/api/pc/capture"),
            ("GET", "/api/homelab/system"),
        ];
        for (m, u) in routes {
            for host in [Some("attacker.example:3400"), None] {
                let (st, v) = call(m, u, host).await;
                assert_eq!(st, StatusCode::FORBIDDEN, "{m} {u} {host:?}");
                assert_eq!(v.unwrap()["code"], "host_not_allowed");
            }
        }
        // absolute-form URI naming another authority is checked too
        let (st, _) = call(
            "GET",
            "http://attacker.example:3400/api/health",
            Some("127.0.0.1:3400"),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        // loopback for the listen port and the configured name pass
        let (st, v) = call("GET", "/api/health", Some("127.0.0.1:3400")).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v.unwrap()["ok"], true);
        let (st, _) = call(
            "GET",
            "/api/health",
            Some("MyHost.tailnet-name.ts.net:8796"),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        // Pizarra behind the guard still reaches its handler
        let (st, v) = call("GET", "/api/pizarra/config", Some("localhost:3400")).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v.unwrap()["configured"], false);
        // hot reload drops the configured name
        guard.set(&[]);
        let (st, _) = call(
            "GET",
            "/api/health",
            Some("myhost.tailnet-name.ts.net:8796"),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let _ = std::fs::remove_dir_all(&d);
    }
}
