//! HTTP front: the OpenAI-compatible proxy plus the shim's own /shim/* admin endpoints.
use crate::config::Cfg;
use crate::engine::{Engine, SlotGuard};
use crate::keys::{classify, model_of};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use axum::Router;
use futures_util::{stream, Stream, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;

const CHAT_PATHS: [&str; 5] = ["/v1/chat/completions", "/chat/completions", "/v1/completions", "/completions", "/completion"];
/// Headers that belong to one connection and are never forwarded in either direction.
const HOP: [&str; 10] = [
    "connection", "keep-alive", "transfer-encoding", "te", "trailer", "upgrade", "proxy-authorization",
    "proxy-authenticate", "content-length", "host",
];

pub struct App {
    engine: Arc<Engine>,
    client: reqwest::Client,
}

pub fn router(engine: Arc<Engine>, client: reqwest::Client) -> Router {
    Router::new().fallback(handle).with_state(Arc::new(App { engine, client }))
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let mut resp = Response::new(Body::from(body.to_string()));
    *resp.status_mut() = status;
    resp.headers_mut().insert("content-type", "application/json".parse().expect("static header value"));
    resp
}

fn error_response(status: StatusCode, message: String, kind: &str) -> Response {
    json_response(status, &json!({"error": {"message": message, "type": kind}}))
}

async fn handle(State(app): State<Arc<App>>, req: Request) -> Response {
    let target = req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".to_string());
    match (req.method(), target.as_str()) {
        (&Method::GET, "/shim/status") => json_response(StatusCode::OK, &app.engine.status()),
        (&Method::POST, "/shim/flush") => json_response(StatusCode::OK, &json!({"saved": app.engine.flush(0.0).await})),
        (&Method::POST, "/shim/reconcile") => match app.engine.reconcile().await {
            Ok(removed) => json_response(StatusCode::OK, &json!({"removed": removed})),
            Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e, "reconcile_failed"),
        },
        _ => proxy(&app, req, &target).await,
    }
}

/// For a chat/completion request: choose the slot and inject id_slot. None when the body is left alone.
async fn pin(engine: &Arc<Engine>, headers: &HeaderMap, body: &Bytes) -> Result<Option<(Bytes, SlotGuard)>, String> {
    let Ok(Value::Object(mut data)) = serde_json::from_slice::<Value>(body) else { return Ok(None) };
    if data.contains_key("id_slot") {
        return Ok(None);
    }
    let model = model_of(&data, &engine.model_alias);
    let conv = classify(&engine.cfg, headers, &data, &model);
    // Spawned so that an eviction save or a restore runs to its end even if the client disconnects meanwhile.
    let task = {
        let (engine, conv) = (engine.clone(), conv.clone());
        tokio::spawn(async move { engine.acquire(&conv, &model).await })
    };
    let guard = task.await.map_err(|e| format!("slot assignment failed: {e}"))?;
    data.insert("id_slot".to_string(), json!(guard.slot));
    let persist = if conv.persist { "" } else { ", no persist" };
    log!(Debug, "{} -> slot {} ({}{persist})", conv.key, guard.slot, conv.source.as_str());
    Ok(Some((Bytes::from(Value::Object(data).to_string()), guard)))
}

async fn proxy(app: &App, req: Request, target: &str) -> Response {
    let cfg: &Cfg = &app.engine.cfg;
    let (parts, body) = req.into_parts();
    let mut body = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(body) => body,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, format!("could not read the request body: {e}"), "bad_request"),
    };
    let mut guard = None;
    if parts.method == Method::POST && CHAT_PATHS.contains(&parts.uri.path()) && !body.is_empty() {
        match pin(&app.engine, &parts.headers, &body).await {
            Ok(Some((pinned, g))) => (body, guard) = (pinned, Some(g)),
            Ok(None) => {}
            Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, e, "internal"),
        }
    }
    let mut headers = parts.headers;
    for name in HOP {
        headers.remove(name);
    }
    let mut upstream = app
        .client
        .request(parts.method.clone(), format!("{}{}", cfg.upstream_url(), target))
        .headers(headers);
    // A method that carries a payload gets a Content-Length even when the payload is empty.
    if !body.is_empty() || [Method::POST, Method::PUT, Method::PATCH].contains(&parts.method) {
        upstream = upstream.body(body);
    }
    let resp = match upstream.send().await {
        Ok(resp) => resp,
        Err(e) => return error_response(StatusCode::SERVICE_UNAVAILABLE, format!("upstream llama-server error: {e}"), "unavailable"),
    };
    let status = resp.status();
    let mut out = Response::new(Body::empty());
    *out.status_mut() = status;
    for (name, value) in resp.headers() {
        if !HOP.contains(&name.as_str()) {
            out.headers_mut().append(name.clone(), value.clone());
        }
    }
    *out.body_mut() = Body::from_stream(relay(resp, guard, status == StatusCode::OK));
    out
}

/// Pass the upstream body through chunk by chunk. The slot guard travels with the stream: it is released when the
/// body ends or when the client goes away, and counts as a success only after a complete 200 reply.
fn relay(resp: reqwest::Response, guard: Option<SlotGuard>, ok: bool) -> impl Stream<Item = Result<Bytes, reqwest::Error>> + Send {
    stream::unfold((Box::pin(resp.bytes_stream()), guard), move |(mut body, mut guard)| async move {
        match body.next().await {
            Some(Ok(chunk)) => Some((Ok(chunk), (body, guard))),
            Some(Err(e)) => Some((Err(e), (body, None))),
            None => {
                if let Some(g) = guard.as_mut().filter(|_| ok) {
                    g.succeeded();
                }
                None
            }
        }
    })
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
