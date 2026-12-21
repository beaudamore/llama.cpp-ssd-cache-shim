//! The one outbound HTTP client, shared by the proxy path, the llama-server control calls and the Open WebUI check.
use std::time::Duration;

/// Longest silence tolerated on a proxied response (a long prefill sends nothing until the first token).
pub const LONG_TIMEOUT: Duration = Duration::from_secs(3600);
pub const SHORT_TIMEOUT: Duration = Duration::from_secs(30);

/// No system proxy (the upstream is on loopback), no redirect following (a proxy passes 3xx through), and no idle
/// connection reuse: one upstream connection per request, as in ssd_cache_shim.py.
pub fn build() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .read_timeout(LONG_TIMEOUT)
        .build()
        .map_err(|e| format!("could not build the HTTP client: {e}"))
}
