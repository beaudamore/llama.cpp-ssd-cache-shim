//! HTTP client for the llama-server control endpoints the shim uses: /props and /slots/N?action=...
use crate::config::Cfg;
use crate::httpclient::{LONG_TIMEOUT, SHORT_TIMEOUT};
use serde_json::{json, Value};
use std::time::Duration;

pub struct Upstream {
    client: reqwest::Client,
    base: String,
    key: String,
}

impl Upstream {
    pub fn new(cfg: &Cfg, client: reqwest::Client) -> Upstream {
        Upstream {
            client,
            base: cfg.upstream_url(),
            key: cfg.upstream_api_key.clone(),
        }
    }

    /// Returns (status, parsed JSON body). An empty body is {}; a body that is not JSON is {"raw": text}.
    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>, timeout: Duration) -> Result<(u16, Value), reqwest::Error> {
        let mut req = self
            .client
            .request(method, format!("{}{}", self.base, path))
            .header("Content-Type", "application/json")
            .timeout(timeout);
        if !self.key.is_empty() {
            req = req.bearer_auth(&self.key);
        }
        if let Some(body) = body {
            req = req.body(body.to_string());
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let data = resp.bytes().await?;
        let parsed = if data.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&data).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&data) }))
        };
        Ok((status, parsed))
    }

    pub async fn props(&self) -> Result<(u16, Value), reqwest::Error> {
        self.call(reqwest::Method::GET, "/props", None, SHORT_TIMEOUT).await
    }

    /// action: save | restore. Both take a bare filename inside llama-server's --slot-save-path.
    pub async fn slot(&self, id_slot: usize, action: &str, filename: &str) -> Result<(u16, Value), reqwest::Error> {
        let path = format!("/slots/{id_slot}?action={action}");
        self.call(reqwest::Method::POST, &path, Some(json!({ "filename": filename })), LONG_TIMEOUT).await
    }
}
