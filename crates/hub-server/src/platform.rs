//! Platform routes (docs/architecture.md §3.4): module catalog and the profile
//! registry. Not a catalog module: these belong to the hub itself, like
//! `/api/health`. Registry writes are human-only (`X-Hub-Action: 1`, D4) and
//! optimistic (`If-Match: <rev>`).
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use hub_core::{
    config::Config,
    modules::{self, PieceSource, CATALOG},
    profiles::{self, ProfileError, ProfileSpec, Registry, Store},
};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, RwLock},
};

/// Hub-owned state the platform routes need (no work Mutex involved).
pub struct Platform {
    pub store: Arc<Store>,
    /// `/api/modules` `configured`, refreshed by the config reload loop
    configured: RwLock<BTreeMap<&'static str, bool>>,
    /// called after a registry change (API write); the publisher hooks in here
    on_change: Box<dyn Fn() + Send + Sync>,
}

impl Platform {
    pub fn new(store: Arc<Store>, cfg: &Config, on_change: Box<dyn Fn() + Send + Sync>) -> Self {
        let p = Platform {
            store,
            configured: RwLock::new(BTreeMap::new()),
            on_change,
        };
        p.set_config(cfg);
        p
    }

    pub fn set_config(&self, cfg: &Config) {
        let m = CATALOG
            .iter()
            .map(|m| (m.id, modules::configured(m.id, cfg)))
            .collect();
        if let Ok(mut g) = self.configured.write() {
            *g = m;
        }
    }

    pub fn routes(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/api/modules", get(list_modules))
            .route("/api/profiles", get(list_profiles))
            .route(
                "/api/profiles/{name}",
                get(get_profile).put(put_profile).delete(delete_profile),
            )
            .with_state(self.clone())
    }
}

type St = State<Arc<Platform>>;

fn err(code: &'static str, msg: impl Into<String>) -> Response {
    let status = match code {
        "rev_conflict" | "file_invalid" => StatusCode::CONFLICT,
        "not_listed" => StatusCode::NOT_FOUND,
        "io" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    };
    (status, Json(json!({ "error": msg.into(), "code": code }))).into_response()
}

fn perr(e: ProfileError) -> Response {
    err(e.code, e.msg)
}

async fn list_modules(State(p): St) -> Json<Value> {
    let configured = p.configured.read().map(|g| g.clone()).unwrap_or_default();
    let mods: Vec<Value> = CATALOG
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "title": m.title,
                "section": m.section,
                "requires": m.requires,
                "agent_facing": m.agent_facing,
                "server": m.server,
                "tools": m.tools,
                "pieces": m.pieces.iter().map(|pc| json!({
                    "id": pc.id,
                    "default_mode": pc.default_mode.as_str(),
                    "source": pc.source.as_str(),
                    "file": match pc.source { PieceSource::StateFile(f) => Some(f), _ => None },
                    "budget": pc.budget,
                    "max_age_s": pc.max_age_s,
                })).collect::<Vec<_>>(),
                "configured": configured.get(m.id).copied().unwrap_or(true),
            })
        })
        .collect();
    Json(json!({ "modules": mods }))
}

fn snapshot_json(p: &Platform) -> Value {
    let l = p.store.get();
    let profiles: Map<String, Value> = l
        .reg
        .profiles
        .keys()
        .map(|n| (n.clone(), l.reg.resolve(n).to_json()))
        .collect();
    let mut v = json!({
        "rev": l.reg.rev,
        "source": l.source,
        "defaults": l.reg.resolve(profiles::DEFAULTS).to_json(),
        "profiles": profiles,
    });
    if let Some(e) = l.load_error {
        v["load_error"] = e.into();
    }
    v
}

async fn list_profiles(State(p): St) -> Json<Value> {
    Json(snapshot_json(&p))
}

/// `_defaults` or a valid profile name.
fn check_target(name: &str) -> Result<(), Response> {
    if name == profiles::DEFAULTS || profiles::valid_name(name) {
        Ok(())
    } else {
        Err(err(
            "bad_profile_name",
            format!("nombre de perfil inválido «{name}»"),
        ))
    }
}

async fn get_profile(State(p): St, Path(name): Path<String>) -> Response {
    if let Err(r) = check_target(&name) {
        return r;
    }
    let l = p.store.get();
    let mut v = l.reg.resolve(&name).to_json();
    if name == profiles::DEFAULTS {
        v["listed"] = true.into();
    }
    v["rev"] = l.reg.rev.into();
    Json(v).into_response()
}

/// Human-only + optimistic: `X-Hub-Action: 1` and `If-Match: <rev>` (quotes allowed).
fn write_guard(h: &HeaderMap) -> Result<u64, Response> {
    if h.get("x-hub-action").and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(err(
            "action_required",
            "acción humana requerida: falta la cabecera X-Hub-Action",
        ));
    }
    let raw = h.get("if-match").and_then(|v| v.to_str().ok()).map(|s| {
        s.trim()
            .trim_start_matches("W/")
            .trim_matches('"')
            .to_string()
    });
    match raw.as_deref().map(str::parse::<u64>) {
        Some(Ok(rev)) => Ok(rev),
        _ => Err(err(
            "rev_required",
            "falta la cabecera If-Match con el rev actual del registro",
        )),
    }
}

fn module_set(reg: &Registry, name: &str) -> BTreeSet<String> {
    reg.spec(name).0.modules.iter().cloned().collect()
}

/// Tools register at plugin load and Hermes keeps a live session's tools (check_fn
/// gates exposure only): any module change needs a gateway + dashboard restart.
fn written(p: &Platform, before: &Registry, after: &Registry, name: &str) -> Response {
    (p.on_change)();
    let mut prof = after.resolve(name).to_json();
    if name == profiles::DEFAULTS {
        prof["listed"] = true.into();
    }
    Json(json!({
        "rev": after.rev,
        "profile": prof,
        "restart_required": module_set(before, name) != module_set(after, name),
    }))
    .into_response()
}

async fn put_profile(
    State(p): St,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Err(r) = check_target(&name) {
        return r;
    }
    let rev = match write_guard(&headers) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return err("bad_format", "cuerpo JSON {modules, pieces?} requerido");
    };
    let spec = match ProfileSpec::from_json(&name, &body) {
        Ok(s) => s,
        Err(e) => return perr(e),
    };
    let before = p.store.get().reg;
    let n = name.clone();
    match p.store.update(rev, move |r| {
        if n == profiles::DEFAULTS {
            r.defaults = spec;
        } else {
            r.profiles.insert(n, spec);
        }
        Ok(())
    }) {
        Ok(after) => written(&p, &before, &after, &name),
        Err(e) => perr(e),
    }
}

async fn delete_profile(State(p): St, Path(name): Path<String>, headers: HeaderMap) -> Response {
    if name == profiles::DEFAULTS {
        return err("bad_profile_name", "defaults no se borra: edítalo con PUT");
    }
    if let Err(r) = check_target(&name) {
        return r;
    }
    let rev = match write_guard(&headers) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let before = p.store.get().reg;
    let n = name.clone();
    match p.store.update(rev, move |r| match r.profiles.remove(&n) {
        Some(_) => Ok(()),
        None => Err(ProfileError::new(
            "not_listed",
            format!("«{n}» no está en el registro (usa defaults)"),
        )),
    }) {
        Ok(after) => written(&p, &before, &after, &name),
        Err(e) => perr(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    struct T {
        _d: tempfile::TempDir,
        path: std::path::PathBuf,
        app: Router,
        changes: Arc<AtomicUsize>,
    }

    fn setup(initial: Option<&str>) -> T {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("profiles.toml");
        if let Some(t) = initial {
            std::fs::write(&path, t).unwrap();
        }
        let changes = Arc::new(AtomicUsize::new(0));
        let c = changes.clone();
        let cfg = Config::parse("").unwrap();
        let p = Arc::new(Platform::new(
            Arc::new(Store::open(&path)),
            &cfg,
            Box::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            }),
        ));
        T {
            _d: d,
            path,
            app: p.routes(),
            changes,
        }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let req = match body {
            Some(v) => b
                .header("content-type", "application/json")
                .body(Body::from(v.to_string())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let r = app.clone().oneshot(req).await.unwrap();
        let st = r.status();
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    const H: &[(&str, &str)] = &[("x-hub-action", "1"), ("if-match", "0")];

    #[tokio::test]
    async fn catalog_and_seed_reads() {
        let t = setup(None);
        let (st, v) = call(&t.app, "GET", "/api/modules", &[], None).await;
        assert_eq!(st, StatusCode::OK);
        let ids: Vec<&str> = v["modules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, CATALOG.iter().map(|m| m.id).collect::<Vec<_>>());
        let work = &v["modules"][0];
        assert_eq!(work["configured"], false); // no projects in an empty config
        assert_eq!(work["pieces"][0]["file"], "active.json");
        assert_eq!(v["modules"][1]["requires"], json!(["work"]));

        let (st, v) = call(&t.app, "GET", "/api/profiles", &[], None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["source"], "seed");
        assert_eq!(v["rev"], 0);
        assert_eq!(
            v["defaults"]["modules"],
            json!(["work", "opencode", "island"])
        );
        assert!(v.get("load_error").is_none());
        let (_, v) = call(&t.app, "GET", "/api/profiles/someone", &[], None).await;
        assert_eq!(v["listed"], false);
        assert_eq!(
            v["pieces"][0],
            json!({"id": "work.active", "mode": "always"})
        );
        let (st, v) = call(&t.app, "GET", "/api/profiles/_x", &[], None).await;
        assert_eq!(
            (st, v["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("bad_profile_name"))
        );
    }

    #[tokio::test]
    async fn writes_are_human_only_and_optimistic() {
        let t = setup(None);
        let body = json!({"modules": ["island"]});
        let (st, v) = call(
            &t.app,
            "PUT",
            "/api/profiles/p1",
            &[("if-match", "0")],
            Some(body.clone()),
        )
        .await;
        assert_eq!(
            (st, v["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("action_required"))
        );
        let (st, v) = call(
            &t.app,
            "PUT",
            "/api/profiles/p1",
            &[("x-hub-action", "1")],
            Some(body.clone()),
        )
        .await;
        assert_eq!(
            (st, v["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("rev_required"))
        );
        assert!(!t.path.exists(), "nothing written without the headers");

        let (st, v) = call(&t.app, "PUT", "/api/profiles/p1", H, Some(body.clone())).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["rev"], 1);
        assert_eq!(v["profile"]["listed"], true);
        assert_eq!(v["restart_required"], true); // seed set → island only
        assert_eq!(t.changes.load(Ordering::SeqCst), 1);
        let mode = std::fs::metadata(&t.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // stale rev → 409, file untouched
        let before = std::fs::read_to_string(&t.path).unwrap();
        let (st, v) = call(&t.app, "PUT", "/api/profiles/p1", H, Some(body.clone())).await;
        assert_eq!(
            (st, v["code"].as_str()),
            (StatusCode::CONFLICT, Some("rev_conflict"))
        );
        assert_eq!(std::fs::read_to_string(&t.path).unwrap(), before);
        // quoted ETag-style rev accepted; a piece-only change needs no restart
        let (st, v) = call(
            &t.app,
            "PUT",
            "/api/profiles/p2",
            &[("x-hub-action", "1"), ("if-match", "\"1\"")],
            Some(json!({"modules": ["work", "opencode", "island"]})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let (st, v) = call(
            &t.app,
            "PUT",
            "/api/profiles/p2",
            &[("x-hub-action", "1"), ("if-match", "2")],
            Some(json!({"modules": ["work", "opencode", "island"], "pieces": {"work.signing": {"mode": "never"}}})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["restart_required"], false);
        assert_eq!(
            v["profile"]["pieces"][1],
            json!({"id": "work.signing", "mode": "never"})
        );
        // defaults
        let (st, v) = call(
            &t.app,
            "PUT",
            "/api/profiles/_defaults",
            &[("x-hub-action", "1"), ("if-match", "3")],
            Some(json!({"modules": ["island"]})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let (_, v) = call(&t.app, "GET", "/api/profiles", &[], None).await;
        assert_eq!(v["source"], "file");
        assert_eq!(v["rev"], 4);
        assert_eq!(v["defaults"]["modules"], json!(["island"]));
        assert_eq!(
            v["profiles"]["p2"]["modules"],
            json!(["work", "opencode", "island"])
        );
        // delete
        let d = &[("x-hub-action", "1"), ("if-match", "4")];
        let (st, v) = call(&t.app, "DELETE", "/api/profiles/p1", d, None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["profile"]["listed"], false);
        let d = &[("x-hub-action", "1"), ("if-match", "5")];
        let (st, v) = call(&t.app, "DELETE", "/api/profiles/p1", d, None).await;
        assert_eq!(
            (st, v["code"].as_str()),
            (StatusCode::NOT_FOUND, Some("not_listed"))
        );
        let (st, v) = call(&t.app, "DELETE", "/api/profiles/_defaults", d, None).await;
        assert_eq!(
            (st, v["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("bad_profile_name"))
        );
        let (st, _) = call(
            &t.app,
            "DELETE",
            "/api/profiles/p2",
            &[("if-match", "5")],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(t.changes.load(Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn every_validation_code_is_a_400() {
        let t = setup(None);
        let cases = [
            (json!({"modules": ["nope"]}), "unknown_module"),
            (json!({"modules": ["pizarra"]}), "unknown_module"),
            (json!({"modules": ["opencode"]}), "module_requires"),
            (json!({"modules": ["work", "work"]}), "duplicate_module"),
            (
                json!({"modules": ["work"], "pieces": {"work.nope": "always"}}),
                "unknown_piece",
            ),
            (
                json!({"modules": ["island"], "pieces": {"work.active": "always"}}),
                "piece_module_disabled",
            ),
            (
                json!({"modules": ["work"], "pieces": {"work.active": "maybe"}}),
                "bad_mode",
            ),
            (json!({"modules": "work"}), "bad_format"),
            (json!({"modules": ["work"], "extra": 1}), "bad_format"),
        ];
        for (body, code) in cases {
            let (st, v) = call(&t.app, "PUT", "/api/profiles/p", H, Some(body.clone())).await;
            assert_eq!(
                (st, v["code"].as_str()),
                (StatusCode::BAD_REQUEST, Some(code)),
                "{body}"
            );
            assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()));
        }
        let (st, v) = call(
            &t.app,
            "PUT",
            "/api/profiles/_bad",
            H,
            Some(json!({"modules": []})),
        )
        .await;
        assert_eq!(
            (st, v["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("bad_profile_name"))
        );
        assert!(!t.path.exists());
        assert_eq!(t.changes.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn invalid_hand_edit_is_reported_and_blocks_writes() {
        let t = setup(Some(
            "version = 1\nrev = 2\n[defaults]\nmodules = [\"island\"]\n",
        ));
        std::fs::write(&t.path, "[defaults]\nmodules = [\"opencode\"]\n").unwrap();
        // what the reload loop does every 3 s
        let store = Store::open(&t.path); // invalid at start: not publishable
        assert!(!store.get().publishable);
        let p = Arc::new(Platform::new(
            Arc::new(Store::open(&t.path)),
            &Config::parse("").unwrap(),
            Box::new(|| {}),
        ));
        let app = p.routes();
        let (_, v) = call(&app, "GET", "/api/profiles", &[], None).await;
        assert!(
            v["load_error"].as_str().unwrap().contains("necesita"),
            "{v}"
        );
        let (st, v) = call(
            &app,
            "PUT",
            "/api/profiles/x",
            &[("x-hub-action", "1"), ("if-match", "0")],
            Some(json!({"modules": []})),
        )
        .await;
        assert_eq!(
            (st, v["code"].as_str()),
            (StatusCode::CONFLICT, Some("file_invalid"))
        );
    }
}
