//! ssd-cache-shim: an OpenAI-compatible proxy in front of one llama-server that keeps conversation KV state on SSD.
//! Rust variant of ssd_cache_shim.py: same .env keys, same HTTP surface, same index file. See ../docs/rust.md.
//!
//! Modules: args (flags), config (.env), httpclient (outbound client), upstream (llama-server control calls),
//! openwebui (deletion oracle), store (SSD index), slots (slot table), keys (conversation keys), engine (policy),
//! server (HTTP front), admin (CLI calls to a running shim), shutdown (signals), shimlog (logging), clock, digest
//! and pycompat (shared helpers).
#[macro_use]
mod shimlog;
mod admin;
mod args;
mod clock;
mod config;
mod digest;
mod engine;
mod httpclient;
mod keys;
mod openwebui;
mod pycompat;
mod server;
mod shutdown;
mod slots;
mod store;
mod upstream;

use config::Cfg;
use engine::Engine;
use std::process::exit;

fn die(message: impl std::fmt::Display) -> ! {
    eprintln!("{message}");
    exit(1);
}

#[tokio::main]
async fn main() {
    let args = args::parse(std::env::args().skip(1)).unwrap_or_else(|e| {
        eprintln!("{e}\n{}", args::USAGE);
        exit(2);
    });
    if args.help {
        println!("{}", args::USAGE);
        return;
    }
    let cfg = Cfg::from_env(&config::load_env(&args.env_path())).unwrap_or_else(|e| die(e));
    shimlog::set_level(&cfg.log_level);
    let client = httpclient::build().unwrap_or_else(|e| die(e));

    if args.is_admin() {
        exit(admin::run(&args, cfg, client).await.unwrap_or_else(|e| die(e)));
    }

    let engine = Engine::connect(cfg, client.clone()).await.unwrap_or_else(|e| die(e));
    let cfg = &engine.cfg;
    tokio::spawn(engine.clone().idle_saver());
    tokio::spawn(engine.clone().reconciler());
    let listener = tokio::net::TcpListener::bind((cfg.listen_host.as_str(), cfg.listen_port))
        .await
        .unwrap_or_else(|e| die(format!("cannot listen on {}:{}: {e}", cfg.listen_host, cfg.listen_port)));
    log!(
        Info,
        "listening on {}:{} -> {}:{}; SSD dir {}; idle save {}s; max {:.0} GiB / {} days; reconcile every {} min{}",
        cfg.listen_host,
        cfg.listen_port,
        cfg.upstream_host,
        cfg.upstream_port,
        cfg.slot_save_dir,
        cfg.idle_save_seconds,
        cfg.max_bytes as f64 / 1073741824.0,
        cfg.max_age_days,
        cfg.reconcile_minutes,
        if cfg.openwebui_api_key.is_empty() { " (age/size only; no OPENWEBUI_API_KEY)" } else { " (Open WebUI check on)" }
    );
    tokio::select! {
        result = axum::serve(listener, server::router(engine.clone(), client)) => {
            if let Err(e) = result {
                die(format!("server stopped: {e}"));
            }
        }
        name = shutdown::signal() => {
            log!(Info, "{name}: saving dirty slots before exit");
            engine.flush(0.0).await;
            exit(0);
        }
    }
}
