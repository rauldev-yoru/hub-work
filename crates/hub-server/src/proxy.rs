//! Same-origin reverse proxy to homelab-hub (FastAPI on loopback):
//! `/api/homelab/*` → `<upstream>/api/*`. Plain HTTP over loopback, so no TLS stack.
use axum::{
    body::Body,
    extract::{Request, State},
    http::{uri::PathAndQuery, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
    Json, Router,
};
use hyper_util::{
    client::legacy::{connect::HttpConnector, Client},
    rt::TokioExecutor,
};
use serde_json::json;
use std::sync::Arc;

#[derive(Clone)]
struct Proxy {
    client: Client<HttpConnector, Body>,
    upstream: Arc<str>,
}

/// Default upstream; override with `HUB_HOMELAB_URL` (e.g. `http://127.0.0.1:8790`).
pub fn upstream_from_env() -> String {
    std::env::var("HUB_HOMELAB_URL").unwrap_or_else(|_| "http://127.0.0.1:8790".into())
}

pub fn router(upstream: &str) -> Router {
    let st = Proxy {
        client: Client::builder(TokioExecutor::new()).build_http(),
        upstream: upstream.trim_end_matches('/').into(),
    };
    Router::new()
        .route("/api/homelab/{*rest}", any(forward))
        .with_state(st)
}

async fn forward(State(p): State<Proxy>, mut req: Request) -> Response {
    let pq = req
        .uri()
        .path_and_query()
        .map(PathAndQuery::as_str)
        .unwrap_or("/");
    let tail = pq.strip_prefix("/api/homelab").unwrap_or(pq);
    let target = format!("{}/api{}", p.upstream, tail);
    let uri: Uri = match target.parse() {
        Ok(u) => u,
        Err(e) => return bad(StatusCode::BAD_REQUEST, format!("bad uri: {e}")),
    };
    *req.uri_mut() = uri;
    req.headers_mut().remove(axum::http::header::HOST);
    match p.client.request(req).await {
        Ok(r) => r.map(Body::new),
        Err(e) => bad(
            StatusCode::BAD_GATEWAY,
            format!("homelab-hub no responde ({}): {e}", p.upstream),
        ),
    }
}

fn bad(code: StatusCode, msg: String) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;

    async fn serve(app: Router) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn get_text(url: &str) -> (StatusCode, String) {
        let c: Client<HttpConnector, Body> = Client::builder(TokioExecutor::new()).build_http();
        let r = c.get(url.parse().unwrap()).await.unwrap();
        let s = r.status();
        let b = axum::body::to_bytes(Body::new(r.into_body()), 1 << 20)
            .await
            .unwrap();
        (s, String::from_utf8_lossy(&b).into_owned())
    }

    #[tokio::test]
    async fn forwards_path_and_query() {
        let up = Router::new().route(
            "/api/status",
            get(|req: Request| async move { format!("up:{}", req.uri()) }),
        );
        let up = serve(up).await;
        let front = serve(router(&up)).await;
        let (s, body) = get_text(&format!("{front}/api/homelab/status?refresh=1")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body, "up:/api/status?refresh=1");
    }

    #[tokio::test]
    async fn upstream_down_is_502() {
        let front = serve(router("http://127.0.0.1:9")).await;
        let (s, body) = get_text(&format!("{front}/api/homelab/status")).await;
        assert_eq!(s, StatusCode::BAD_GATEWAY);
        assert!(body.contains("homelab-hub"));
    }
}
