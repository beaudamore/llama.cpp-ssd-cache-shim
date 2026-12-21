//! The CLI side of --status, --flush and --reconcile: ask the running shim, or (reconcile only) sweep directly.
use crate::args::Args;
use crate::config::Cfg;
use crate::engine::Engine;
use reqwest::Method;

/// Call a running shim's /shim/* endpoint. Returns (status, body text).
async fn call(cfg: &Cfg, client: &reqwest::Client, method: Method, path: &str) -> Result<(u16, String), reqwest::Error> {
    let resp = client.request(method, format!("http://127.0.0.1:{}{}", cfg.listen_port, path)).send().await?;
    let status = resp.status().as_u16();
    Ok((status, resp.text().await?))
}

/// Prints the answer and returns the process exit code, or the message to die with.
pub async fn run(args: &Args, cfg: Cfg, client: reqwest::Client) -> Result<i32, String> {
    let (method, path) = if args.status {
        (Method::GET, "/shim/status")
    } else if args.flush {
        (Method::POST, "/shim/flush")
    } else {
        (Method::POST, "/shim/reconcile")
    };
    match call(&cfg, &client, method, path).await {
        Ok((status, body)) => {
            println!("{body}");
            return Ok(if status == 200 { 0 } else { 1 });
        }
        Err(_) if !args.reconcile => return Err(format!("shim not running on 127.0.0.1:{}", cfg.listen_port)),
        Err(_) => {} // shim is down: sweep the directory directly
    }
    let removed = Engine::connect(cfg, client).await?.reconcile().await?;
    println!("{}", serde_json::json!({ "removed": removed }));
    Ok(0)
}
