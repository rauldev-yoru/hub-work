//! Route table (docs/architecture.md §8.1 S2): every path hub-server served before the
//! module split (main.rs, pizarra, codex, proxy), by method. Probed with `TRACE` (no
//! route uses it): a matched path answers 405 with its `Allow` methods WITHOUT running
//! any handler (no ssh, no git, no PC); an unknown path is 404. The proxy catch-all
//! forwards every method, so it answers 502 from an unreachable upstream.
use crate::modules::{build, App, HubModule};
use axum::{body::Body, http::Request, http::StatusCode, Router};
use hub_core::{config::Config, hub::Hub};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// (pattern, concrete path, methods registered in code). `ANY` = proxy catch-all.
pub const ROUTES: &[(&str, &str, &[&str])] = &[
    ("/api/health", "/api/health", &["GET"]),
    ("/api/projects", "/api/projects", &["GET"]),
    ("/api/active", "/api/active", &["GET"]),
    (
        "/api/active-project",
        "/api/active-project",
        &["GET", "POST"],
    ),
    ("/api/zellij/picker", "/api/zellij/picker", &["GET"]),
    (
        "/api/zellij/layout/base",
        "/api/zellij/layout/base",
        &["GET"],
    ),
    ("/api/zellij/status", "/api/zellij/status", &["GET"]),
    ("/api/zellij/layout", "/api/zellij/layout", &["GET"]),
    (
        "/api/projects/{p}/layout",
        "/api/projects/x/layout",
        &["GET"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/layout",
        "/api/projects/x/worktrees/1/layout",
        &["GET"],
    ),
    (
        "/api/projects/{p}/worktrees",
        "/api/projects/x/worktrees",
        &["GET", "POST"],
    ),
    ("/api/projects/{p}/sync", "/api/projects/x/sync", &["POST"]),
    ("/api/projects/{p}/use", "/api/projects/x/use", &["POST"]),
    (
        "/api/projects/{p}/adopt",
        "/api/projects/x/adopt",
        &["POST"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}",
        "/api/projects/x/worktrees/1",
        &["DELETE"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/dev/start",
        "/api/projects/x/worktrees/1/dev/start",
        &["POST"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/dev/stop",
        "/api/projects/x/worktrees/1/dev/stop",
        &["POST"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/dev/log",
        "/api/projects/x/worktrees/1/dev/log",
        &["GET"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/update",
        "/api/projects/x/worktrees/1/update",
        &["POST"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/open-pc",
        "/api/projects/x/worktrees/1/open-pc",
        &["POST"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/validate",
        "/api/projects/x/worktrees/1/validate",
        &["POST"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/report",
        "/api/projects/x/worktrees/1/report",
        &["GET"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/capture",
        "/api/projects/x/worktrees/1/capture",
        &["POST"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/changeset",
        "/api/projects/x/worktrees/1/changeset",
        &["GET"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/promote",
        "/api/projects/x/worktrees/1/promote",
        &["POST"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/label",
        "/api/projects/x/worktrees/1/label",
        &["PUT", "POST"],
    ),
    (
        "/api/projects/{p}/worktrees/{sel}/label/regenerate",
        "/api/projects/x/worktrees/1/label/regenerate",
        &["POST"],
    ),
    (
        "/api/changesets/{id}/diff",
        "/api/changesets/1/diff",
        &["GET"],
    ),
    ("/api/projects/{p}/base", "/api/projects/x/base", &["GET"]),
    (
        "/api/projects/{p}/base/{side}/update",
        "/api/projects/x/base/wsl/update",
        &["POST"],
    ),
    ("/api/wsl/unlock", "/api/wsl/unlock", &["GET", "POST"]),
    ("/api/activity", "/api/activity", &["GET"]),
    ("/api/activity/roots", "/api/activity/roots", &["GET"]),
    (
        "/api/activity/hook/start",
        "/api/activity/hook/start",
        &["POST"],
    ),
    (
        "/api/activity/hook/end",
        "/api/activity/hook/end",
        &["POST"],
    ),
    (
        "/api/activity/reports/{id}/log",
        "/api/activity/reports/1/log",
        &["GET"],
    ),
    ("/api/opencode/status", "/api/opencode/status", &["GET"]),
    ("/api/opencode/overview", "/api/opencode/overview", &["GET"]),
    ("/api/opencode/ensure", "/api/opencode/ensure", &["POST"]),
    (
        "/api/opencode/sessions",
        "/api/opencode/sessions",
        &["GET", "POST"],
    ),
    (
        "/api/opencode/sessions/{id}",
        "/api/opencode/sessions/1",
        &["GET"],
    ),
    (
        "/api/opencode/sessions/{id}/messages",
        "/api/opencode/sessions/1/messages",
        &["GET"],
    ),
    (
        "/api/opencode/sessions/{id}/prompt",
        "/api/opencode/sessions/1/prompt",
        &["POST"],
    ),
    (
        "/api/opencode/sessions/{id}/wait",
        "/api/opencode/sessions/1/wait",
        &["POST"],
    ),
    (
        "/api/opencode/sessions/{id}/interrupt",
        "/api/opencode/sessions/1/interrupt",
        &["POST"],
    ),
    (
        "/api/opencode/sessions/{id}/diff",
        "/api/opencode/sessions/1/diff",
        &["GET"],
    ),
    (
        "/api/opencode/sessions/{id}/attach",
        "/api/opencode/sessions/1/attach",
        &["GET"],
    ),
    (
        "/api/opencode/sessions/{id}/open-pc",
        "/api/opencode/sessions/1/open-pc",
        &["POST"],
    ),
    ("/api/opencode/vcs", "/api/opencode/vcs", &["GET"]),
    (
        "/api/opencode/permissions",
        "/api/opencode/permissions",
        &["GET"],
    ),
    (
        "/api/opencode/permissions/{rid}/reply",
        "/api/opencode/permissions/r1/reply",
        &["POST"],
    ),
    ("/api/pc/capture", "/api/pc/capture", &["POST"]),
    ("/api/pc/send", "/api/pc/send", &["POST"]),
    ("/api/pizarra/config", "/api/pizarra/config", &["GET"]),
    ("/api/pc/screens", "/api/pc/screens", &["GET"]),
    ("/api/codex/status", "/api/codex/status", &["GET"]),
    ("/api/codex/config", "/api/codex/config", &["GET"]),
    ("/api/codex/connect", "/api/codex/connect", &["POST"]),
    ("/api/codex/threads", "/api/codex/threads", &["GET", "POST"]),
    ("/api/codex/threads/{id}", "/api/codex/threads/1", &["GET"]),
    (
        "/api/codex/threads/{id}/messages",
        "/api/codex/threads/1/messages",
        &["GET"],
    ),
    (
        "/api/codex/threads/{id}/prompt",
        "/api/codex/threads/1/prompt",
        &["POST"],
    ),
    (
        "/api/codex/threads/{id}/wait",
        "/api/codex/threads/1/wait",
        &["POST"],
    ),
    (
        "/api/codex/threads/{id}/interrupt",
        "/api/codex/threads/1/interrupt",
        &["POST"],
    ),
    (
        "/api/codex/threads/{id}/diff",
        "/api/codex/threads/1/diff",
        &["GET"],
    ),
    (
        "/api/codex/threads/{id}/name",
        "/api/codex/threads/1/name",
        &["POST"],
    ),
    (
        "/api/codex/threads/{id}/archive",
        "/api/codex/threads/1/archive",
        &["POST"],
    ),
    (
        "/api/codex/threads/{id}/focus",
        "/api/codex/threads/1/focus",
        &["POST"],
    ),
    ("/api/codex/approvals", "/api/codex/approvals", &["GET"]),
    (
        "/api/codex/approvals/{rid}",
        "/api/codex/approvals/r1",
        &["GET"],
    ),
    (
        "/api/codex/approvals/{rid}/reply",
        "/api/codex/approvals/r1/reply",
        &["POST"],
    ),
    ("/api/codex/usage", "/api/codex/usage", &["GET"]),
    ("/api/codex/overview", "/api/codex/overview", &["GET"]),
    ("/api/codex/events", "/api/codex/events", &["GET"]),
    ("/api/homelab/{*rest}", "/api/homelab/system", &["ANY"]),
    // platform (S5): catalog + profile registry
    ("/api/modules", "/api/modules", &["GET"]),
    ("/api/profiles", "/api/profiles", &["GET"]),
    (
        "/api/profiles/{name}",
        "/api/profiles/default",
        &["GET", "PUT", "DELETE"],
    ),
];

type Built = (
    Arc<crate::platform::Platform>,
    Vec<Arc<dyn HubModule>>,
    std::path::PathBuf,
);

fn modules(tag: &str) -> Built {
    let d = std::env::temp_dir().join(format!("hub-routes-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let cfg = Config::parse(&format!(
        "[projects.x.server]\nrepo_path = \"/r\"\nworktree_root = {:?}\nport_base = 1\n",
        d.join("wt")
    ))
    .unwrap();
    let plat = Arc::new(crate::platform::Platform::new(
        Arc::new(hub_core::profiles::Store::open(&d.join("profiles.toml"))),
        &cfg,
        Box::new(|| {}),
    ));
    let app = App {
        hub: Arc::new(Mutex::new(Hub::new(cfg, &d).unwrap())),
        // nothing listens on the discard port: the proxy answers 502, never a live service
        homelab_upstream: "http://127.0.0.1:9".into(),
        ctx_bus: crate::publisher::ContextBus::new().0,
    };
    (plat, build(&app), d)
}

async fn trace(app: &Router, uri: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method("TRACE")
        .uri(uri)
        .header("host", "127.0.0.1:3400")
        .header("x-hub-action", "1")
        .body(Body::empty())
        .unwrap();
    let r = app.clone().oneshot(req).await.unwrap();
    let allow = r
        .headers()
        .get("allow")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    (r.status(), allow)
}

/// `Allow` axum sends for the registered methods (GET implies HEAD).
fn allow_of(methods: &[&str]) -> String {
    let mut out = vec![];
    for m in methods {
        out.push(*m);
        if *m == "GET" {
            out.push("HEAD");
        }
    }
    out.join(",")
}

#[tokio::test]
async fn every_route_is_served_by_the_module_routers() {
    let (plat, mods, d) = modules("api");
    let app = crate::api(&plat, &mods);
    for (pat, uri, methods) in ROUTES {
        let (st, allow) = trace(&app, uri).await;
        if methods == &["ANY"] {
            assert_eq!(st, StatusCode::BAD_GATEWAY, "{pat}");
        } else {
            assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED, "{pat}");
            assert_eq!(allow, allow_of(methods), "{pat}");
        }
    }
    // control: without the static fallback an unknown path is a 404
    for uri in ["/api/nope", "/api/projects/x/nope", "/api/opencode/nope"] {
        assert_eq!(trace(&app, uri).await.0, StatusCode::NOT_FOUND, "{uri}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn every_route_answers_through_the_full_router() {
    let (plat, mods, d) = modules("full");
    let app = crate::router(&plat, &mods, crate::host::HostGuard::new(3400, &[]));
    for (pat, uri, _) in ROUTES {
        let (st, _) = trace(&app, uri).await;
        assert_ne!(st, StatusCode::NOT_FOUND, "{pat}");
        assert_ne!(st, StatusCode::FORBIDDEN, "{pat}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A new `.route(` anywhere in hub-server must be added to `ROUTES`.
#[test]
fn table_covers_every_route_call() {
    let sources = [
        include_str!("main.rs"),
        include_str!("pizarra.rs"),
        include_str!("codex.rs"),
        include_str!("proxy.rs"),
        include_str!("modules/work.rs"),
        include_str!("modules/opencode.rs"),
        include_str!("modules/zellij.rs"),
        include_str!("modules/pizarra.rs"),
        include_str!("modules/codex.rs"),
        include_str!("modules/system.rs"),
        include_str!("modules/mod.rs"),
        include_str!("platform.rs"),
    ];
    let calls: usize = sources
        .iter()
        // the `tests` modules build their own routers
        .map(|s| {
            s.split("#[cfg(test)]\nmod tests")
                .next()
                .unwrap()
                .matches(".route(")
                .count()
        })
        .sum();
    assert_eq!(calls, ROUTES.len());
    let mut seen = std::collections::BTreeSet::new();
    for (pat, _, _) in ROUTES {
        assert!(seen.insert(pat), "{pat} twice");
    }
}
