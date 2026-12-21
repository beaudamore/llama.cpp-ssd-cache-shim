//! End-to-end tests of the shim against a mock llama-server (which also plays Open WebUI) on loopback ports picked
//! by the OS, with a temporary SLOT_SAVE_DIR. Nothing here touches a real service.
use super::*;
use crate::config::Env;
use crate::httpclient;
use std::path::PathBuf;
use std::sync::Mutex;

struct Mock {
    dir: PathBuf,
    /// "save 0 name.bin" / "restore 1 name.bin", in the order llama-server was asked.
    calls: Mutex<Vec<String>>,
}

async fn mock(State(m): State<Arc<Mock>>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let auth = req.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let body = axum::body::to_bytes(req.into_body(), usize::MAX).await.unwrap();
    let data: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let reply = |status: u16, v: Value| json_response(StatusCode::from_u16(status).unwrap(), &v);
    if path == "/props" {
        return reply(200, json!({"total_slots": 2, "model_alias": "test", "model_path": "/m/test.gguf",
                                 "default_generation_settings": {"n_ctx": 8192}}));
    }
    if let Some(id) = path.strip_prefix("/slots/") {
        let action = query.strip_prefix("action=").unwrap();
        let name = data["filename"].as_str().unwrap();
        if action == "save" {
            std::fs::write(m.dir.join(name), b"state").unwrap();
        }
        m.calls.lock().unwrap().push(format!("{action} {id} {name}"));
        return reply(200, json!({"n_saved": 5, "n_written": 7, "n_restored": 5, "timings": {"save_ms": 1.0, "restore_ms": 1.0}}));
    }
    if path == "/v1/chat/completions" {
        return reply(200, json!({"id_slot": data["id_slot"], "model": data["model"]}));
    }
    if path == "/v1/models" {
        return reply(200, json!({"data": [{"id": "test"}]}));
    }
    if path == "/api/v1/chats/" {
        return reply(if auth == "Bearer good" { 200 } else { 401 }, json!([]));
    }
    if let Some(id) = path.strip_prefix("/api/v1/chats/") {
        return reply(if id == "A" { 200 } else { 401 }, json!({}));
    }
    reply(404, json!({}))
}

struct Harness {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    mock: Arc<Mock>,
    client: reqwest::Client,
    url: String,
}

async fn parsed(resp: reqwest::Response) -> Value {
    serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap()
}

async fn serve(app: Router) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

/// Mock upstream + shim. `openwebui_key` turns the Open WebUI check on with that key ("good" is the valid one).
async fn start(openwebui_key: Option<&str>) -> Harness {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let mock_state = Arc::new(Mock { dir: dir.clone(), calls: Mutex::new(Vec::new()) });
    let mock_port = serve(Router::new().fallback(mock).with_state(mock_state.clone())).await;
    let mut env = Env::from([
        ("SLOT_SAVE_DIR".to_string(), dir.to_str().unwrap().to_string()),
        ("UPSTREAM_PORT".to_string(), mock_port.to_string()),
    ]);
    if let Some(key) = openwebui_key {
        env.insert("OPENWEBUI_URL".to_string(), format!("http://127.0.0.1:{mock_port}"));
        env.insert("OPENWEBUI_API_KEY".to_string(), key.to_string());
    }
    let client = httpclient::build().unwrap();
    let engine = Engine::connect(Cfg::from_env(&env).unwrap(), client.clone()).await.unwrap();
    let port = serve(router(engine, client.clone())).await;
    Harness { _dir: tmp, dir, mock: mock_state, client, url: format!("http://127.0.0.1:{port}") }
}

impl Harness {
    async fn chat(&self, chat_id: &str, task: Option<&str>) -> Value {
        let mut req = self
            .client
            .post(format!("{}/v1/chat/completions", self.url))
            .header("X-OpenWebUI-Chat-Id", chat_id)
            .body(json!({"model": "test", "messages": [{"role": "user", "content": "hi"}]}).to_string());
        if let Some(task) = task {
            req = req.header("X-OpenWebUI-Task", task);
        }
        let resp = req.send().await.unwrap();
        assert_eq!(resp.status(), 200);
        parsed(resp).await
    }

    async fn admin(&self, method: Method, path: &str) -> (u16, Value) {
        let resp = self.client.request(method, format!("{}{}", self.url, path)).send().await.unwrap();
        let status = resp.status().as_u16();
        (status, parsed(resp).await)
    }

    fn calls(&self) -> Vec<String> {
        self.mock.calls.lock().unwrap().clone()
    }

    fn bins(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".bin"))
            .collect();
        names.sort();
        names
    }
}

#[tokio::test]
async fn evicts_with_a_save_and_restores_on_return() {
    let h = start(None).await;
    assert_eq!(h.chat("A", None).await["id_slot"], 0);
    assert_eq!(h.chat("B", None).await["id_slot"], 1);
    assert_eq!(h.chat("A", None).await["id_slot"], 0, "a conversation on the GPU keeps its slot");
    assert!(h.calls().is_empty());

    assert_eq!(h.chat("C", None).await["id_slot"], 1, "B is the least recently used");
    assert_eq!(h.calls(), ["save 1 test__B.bin"]);

    assert_eq!(h.chat("B", None).await["id_slot"], 0, "A is now the least recently used");
    assert_eq!(h.calls(), ["save 1 test__B.bin", "save 0 test__A.bin", "restore 0 test__B.bin"]);

    let (st, status) = h.admin(Method::GET, "/shim/status").await;
    assert_eq!(st, 200);
    assert_eq!(status["model"], "test");
    assert_eq!(status["slots"]["0"]["key"], "test__B");
    assert_eq!(status["slots"]["1"]["key"], "test__C");
    assert_eq!(status["slots"]["0"]["busy"], 0);
    assert_eq!(status["ssd"]["files"], 2);
    assert_eq!(status["ssd"]["bytes"], 14);
}

#[tokio::test]
async fn tasks_take_a_slot_but_are_never_written() {
    let h = start(None).await;
    h.chat("A", None).await;
    h.chat("B", None).await;
    assert_eq!(h.chat("A", Some("title_generation")).await["id_slot"], 0);
    assert_eq!(h.calls(), ["save 0 test__A.bin"], "the evicted chat is saved, the task is not");

    let (st, flushed) = h.admin(Method::POST, "/shim/flush").await;
    assert_eq!((st, &flushed["saved"]), (200, &json!(1)));
    assert_eq!(h.calls(), ["save 0 test__A.bin", "save 1 test__B.bin"]);
    assert_eq!(h.bins(), ["test__A.bin", "test__B.bin"]);

    let (_, again) = h.admin(Method::POST, "/shim/flush").await;
    assert_eq!(again["saved"], 0, "a saved slot is clean until its next reply");
}

#[tokio::test]
async fn a_request_with_its_own_id_slot_and_other_paths_pass_through() {
    let h = start(None).await;
    let resp = h
        .client
        .post(format!("{}/v1/chat/completions", h.url))
        .body(json!({"model": "test", "id_slot": 7}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(parsed(resp).await["id_slot"], 7);
    let (_, status) = h.admin(Method::GET, "/shim/status").await;
    assert!(status["slots"]["0"]["key"].is_null() && status["slots"]["1"]["key"].is_null());

    let (st, models) = h.admin(Method::GET, "/v1/models").await;
    assert_eq!((st, &models["data"][0]["id"]), (200, &json!("test")));
    let (st, _) = h.admin(Method::GET, "/nope").await;
    assert_eq!(st, 404);
}

#[tokio::test]
async fn reconcile_deletes_files_of_chats_open_webui_no_longer_has() {
    let h = start(Some("good")).await;
    for id in ["A", "B", "C"] {
        h.chat(id, None).await;
    }
    h.admin(Method::POST, "/shim/flush").await;
    assert_eq!(h.bins(), ["test__A.bin", "test__B.bin", "test__C.bin"]);

    let (st, out) = h.admin(Method::POST, "/shim/reconcile").await;
    assert_eq!(st, 200);
    assert_eq!(out["removed"], json!(["test__B.bin", "test__C.bin"]));
    assert_eq!(h.bins(), ["test__A.bin"]);
    let (_, status) = h.admin(Method::GET, "/shim/status").await;
    for slot in ["0", "1"] {
        assert_eq!(status["slots"][slot]["persist"], false, "a deleted chat still on the GPU is never written back");
    }
}

#[tokio::test]
async fn reconcile_fails_closed_on_a_rejected_key() {
    let h = start(Some("revoked")).await;
    h.chat("B", None).await;
    h.admin(Method::POST, "/shim/flush").await;
    let (st, out) = h.admin(Method::POST, "/shim/reconcile").await;
    assert_eq!(st, 500);
    assert!(out["error"]["message"].as_str().unwrap().contains("rejected the API key"));
    assert_eq!(h.bins(), ["test__B.bin"]);
}
