//! Pizarra routes: whiteboard ↔ Windows PC through enishi (hub-core `pizarra`).
//! The config is cloned under the hub lock; enishi runs without it.
use crate::{require_action, Shared};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use hub_core::pizarra::{self, PcError, PizarraCfg};
use serde::Deserialize;
use serde_json::json;

fn err(e: PcError) -> Response {
    let st = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_GATEWAY);
    (
        st,
        Json(json!({ "error": e.to_string(), "code": e.code() })),
    )
        .into_response()
}

fn cfg(h: &Shared) -> Result<PizarraCfg, PcError> {
    h.lock()
        .map_err(|_| PcError::Failed("hub lock poisoned".into()))?
        .cfg
        .pizarra
        .clone()
        .ok_or(PcError::NotConfigured)
}

/// Run a PC operation on a blocking thread (it waits on enishi for seconds).
async fn on_pc<T, F>(h: Shared, f: F) -> Result<T, Response>
where
    F: FnOnce(&PizarraCfg) -> Result<T, PcError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(move || f(&cfg(&h)?))
        .await
        .map_err(|e| err(PcError::Failed(format!("{e}"))))?
        .map_err(err)
}

/// Human-action routes (capture screenshots the PC, send writes to it): check
/// `X-Hub-Action: 1` BEFORE any extractor reads the (up to 30 MiB) body.
async fn action_header(req: Request, next: Next) -> Response {
    if let Err(e) = require_action(req.headers()) {
        return e.into_response();
    }
    next.run(req).await
}

/// `{configured:false}` or `{configured, default_target, save_dir, targets[]}`.
async fn config(State(h): State<Shared>) -> Response {
    match cfg(&h) {
        Ok(c) => Json(c.public()).into_response(),
        Err(PcError::NotConfigured) => Json(json!({ "configured": false })).into_response(),
        Err(e) => err(e),
    }
}

/// Monitors (spatial layout) + capturable windows (excluded ones hidden).
async fn screens(State(h): State<Shared>) -> Response {
    match on_pc(h, pizarra::screens).await {
        Ok(s) => Json(s).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum CaptureReq {
    Monitor { index: u32 },
    Window { hwnd: i64 },
}

/// PNG body + `x-capture-{width,height,slug}` headers.
async fn capture(State(h): State<Shared>, Json(r): Json<CaptureReq>) -> Response {
    let res = on_pc(h, move |c| match r {
        CaptureReq::Monitor { index } => pizarra::capture_monitor(c, index),
        CaptureReq::Window { hwnd } => pizarra::capture_window(c, hwnd),
    })
    .await;
    match res {
        Ok(cap) => (
            [
                (header::CONTENT_TYPE, "image/png".to_string()),
                (header::CACHE_CONTROL, "no-store".to_string()),
                (
                    header::HeaderName::from_static("x-capture-width"),
                    cap.width.to_string(),
                ),
                (
                    header::HeaderName::from_static("x-capture-height"),
                    cap.height.to_string(),
                ),
                (header::HeaderName::from_static("x-capture-slug"), cap.slug),
            ],
            cap.png,
        )
            .into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize, Default)]
struct SendQ {
    target: Option<String>,
    slug: Option<String>,
}

/// "Enviar a PC": body `image/png` → saved in `save_dir` + clipboard per target.
async fn send(State(h): State<Shared>, Query(q): Query<SendQ>, body: Bytes) -> Response {
    // non-PNG bodies are refused by pizarra::send (400 bad_request)
    let res = on_pc(h, move |c| {
        let target = q.target.unwrap_or_else(|| c.default_target.clone());
        pizarra::send(c, &body, &target, q.slug.as_deref().unwrap_or("boceto"))
    })
    .await;
    match res {
        Ok(r) => Json(r).into_response(),
        Err(r) => r,
    }
}

pub fn router() -> Router<Shared> {
    let actions = Router::new()
        .route("/api/pc/capture", post(capture))
        .route(
            "/api/pc/send",
            post(send).layer(DefaultBodyLimit::max(pizarra::MAX_PNG_BYTES)),
        )
        .route_layer(middleware::from_fn(action_header));
    Router::new()
        .route("/api/pizarra/config", get(config))
        .route("/api/pc/screens", get(screens))
        .merge(actions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use hub_core::{config::Config, hub::Hub};
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000IHDR\0\0\0\x01\0\0\0\x01";

    /// Hub whose enishi is a stub that always answers "peer offline" (exit 255).
    fn hub(pizarra: bool) -> (Shared, std::path::PathBuf) {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "hub-pizarra-srv-{}-{n}-{pizarra}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let stub = d.join("enishi");
        std::fs::write(
            &stub,
            "#!/bin/sh\n[ \"$1\" = mcp ] || cat >/dev/null\necho 'enishi: peer offline' >&2\nexit 255\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        // a fork in another test thread may briefly hold the write fd (ETXTBSY)
        for _ in 0..100 {
            let r = std::process::Command::new(&stub)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            if r.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let mut s = format!(
            "[projects.x.server]\nrepo_path = \"/r\"\nworktree_root = {:?}\nport_base = 1\n",
            d.join("wt")
        );
        if pizarra {
            s.push_str(&format!(
                "[pizarra]\nenishi_bin = {:?}\ndevice = \"pc\"\nsave_dir = 'C:\\B'\ndefault_target = \"chat\"\ntimeout_s = 5\n[[pizarra.targets]]\nid = \"chat\"\nlabel = \"Chat\"\nclipboard = [\"image\", \"file\"]\n",
                stub
            ));
        }
        let cfg = Config::parse(&s).unwrap();
        (Arc::new(Mutex::new(Hub::new(cfg, &d).unwrap())), d)
    }

    async fn call(h: &Shared, req: Request<Body>) -> (StatusCode, serde_json::Value) {
        let r = router().with_state(h.clone()).oneshot(req).await.unwrap();
        let st = r.status();
        let b = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            st,
            serde_json::from_slice(&b).unwrap_or(serde_json::Value::Null),
        )
    }

    fn post_png(uri: &str, action: bool, ct: &str, body: Vec<u8>) -> Request<Body> {
        let mut b = Request::post(uri).header("content-type", ct);
        if action {
            b = b.header("x-hub-action", "1");
        }
        b.body(Body::from(body)).unwrap()
    }

    #[tokio::test]
    async fn config_route_reports_configured_or_not() {
        let (h, d) = hub(false);
        let (st, v) = call(
            &h,
            Request::get("/api/pizarra/config")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(v, json!({ "configured": false }));
        let (st, v) = call(
            &h,
            Request::get("/api/pc/screens").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(
            (st.as_u16(), v["code"].as_str()),
            (404, Some("not_configured"))
        );
        let _ = std::fs::remove_dir_all(d);

        let (h, d) = hub(true);
        let (st, v) = call(
            &h,
            Request::get("/api/pizarra/config")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(v["configured"], true);
        assert_eq!(v["default_target"], "chat");
        assert_eq!(v["save_dir"], "C:\\B");
        assert_eq!(v["targets"][0]["clipboard"], json!(["image", "file"]));
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn pc_offline_maps_to_503() {
        let (h, d) = hub(true);
        let (st, v) = call(
            &h,
            Request::get("/api/pc/screens").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!((st.as_u16(), v["code"].as_str()), (503, Some("pc_offline")));
        let req = Request::post("/api/pc/capture")
            .header("content-type", "application/json")
            .header("x-hub-action", "1")
            .body(Body::from(r#"{"kind":"monitor","index":1}"#))
            .unwrap();
        let (st, v) = call(&h, req).await;
        assert_eq!((st.as_u16(), v["code"].as_str()), (503, Some("pc_offline")));
        let (st, v) = call(
            &h,
            post_png(
                "/api/pc/send?target=chat&slug=blanco",
                true,
                "image/png",
                PNG.to_vec(),
            ),
        )
        .await;
        assert_eq!((st.as_u16(), v["code"].as_str()), (503, Some("pc_offline")));
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn send_guards_header_type_target_and_size() {
        let (h, d) = hub(true);
        let (st, v) = call(
            &h,
            post_png("/api/pc/send", false, "image/png", PNG.to_vec()),
        )
        .await;
        assert_eq!(st, 400);
        assert!(v["error"].as_str().unwrap().contains("X-Hub-Action"));
        let req = Request::post("/api/pc/capture")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"kind":"window","hwnd":5}"#))
            .unwrap();
        assert_eq!(call(&h, req).await.0, 400, "capture needs the header too");
        // #8: the header is checked BEFORE the body is read/parsed
        let (st, v) = call(
            &h,
            post_png(
                "/api/pc/send",
                false,
                "image/png",
                vec![0u8; pizarra::MAX_PNG_BYTES + 1],
            ),
        )
        .await;
        assert_eq!(st, 400, "missing header wins over the 413 body limit");
        assert!(v["error"].as_str().unwrap().contains("X-Hub-Action"));
        let req = Request::post("/api/pc/capture")
            .header("content-type", "text/plain")
            .body(Body::from("not json"))
            .unwrap();
        let (st, v) = call(&h, req).await;
        assert_eq!(st, 400, "missing header wins over the JSON extractor");
        assert!(v["error"].as_str().unwrap().contains("X-Hub-Action"));
        let (st, v) = call(
            &h,
            post_png("/api/pc/send", true, "image/jpeg", b"GIF89a....".to_vec()),
        )
        .await;
        assert_eq!(
            (st.as_u16(), v["code"].as_str()),
            (400, Some("bad_request")),
            "non-PNG body"
        );
        assert!(v["error"].as_str().unwrap().contains("PNG"));
        let (st, v) = call(
            &h,
            post_png("/api/pc/send?target=nope", true, "image/png", PNG.to_vec()),
        )
        .await;
        assert_eq!(
            (st.as_u16(), v["code"].as_str()),
            (400, Some("bad_request"))
        );
        let big = vec![0u8; pizarra::MAX_PNG_BYTES + 1];
        let (st, _) = call(&h, post_png("/api/pc/send", true, "image/png", big)).await;
        assert_eq!(st, 413);
        let _ = std::fs::remove_dir_all(d);
    }
}
