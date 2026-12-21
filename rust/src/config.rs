//! Configuration: a .env file (KEY=VALUE) with real environment variables overriding it.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::str::FromStr;

pub type Env = HashMap<String, String>;
pub type ModelSlots = BTreeMap<String, BTreeSet<usize>>;

/// KEY=VALUE lines; '#' comments; optional quotes. A real environment variable overrides a key that the file sets
/// (same rule as config.py: a variable for a key the file does not mention is not read).
pub fn load_env(path: &Path) -> Env {
    load_env_with(path, |k| std::env::var(k).ok())
}

pub fn load_env_with(path: &Path, real: impl Fn(&str) -> Option<String>) -> Env {
    let mut out = Env::new();
    if let Ok(bytes) = std::fs::read(path) {
        for line in String::from_utf8_lossy(&bytes).lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let mut v = v.split(" #").next().unwrap_or("").trim();
            let b = v.as_bytes();
            if b.len() >= 2 && b[0] == b[b.len() - 1] && (b[0] == b'"' || b[0] == b'\'') {
                v = &v[1..v.len() - 1];
            }
            out.insert(k.trim().to_string(), v.to_string());
        }
    }
    for (k, v) in out.iter_mut() {
        if let Some(r) = real(k) {
            *v = r;
        }
    }
    out
}

/// '50G', '512M', '1T', or a plain number of bytes.
pub fn parse_bytes(s: &str) -> Result<u64, String> {
    let bad = || format!("bad size: {s}");
    let mut t = s.trim().to_ascii_uppercase();
    if t.ends_with('B') {
        t.pop();
    }
    let power = match t.chars().last().and_then(|c| "KMGT".find(c)) {
        Some(i) => {
            t.pop();
            i as i32 + 1
        }
        None => 0,
    };
    let number = t.trim_end();
    let mut parts = number.split('.');
    let digits = |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()));
    let whole_ok = digits(parts.next());
    let frac = parts.next();
    if !whole_ok || (frac.is_some() && !digits(frac)) || parts.next().is_some() {
        return Err(bad());
    }
    let value: f64 = number.parse().map_err(|_| bad())?;
    Ok((value * 1024f64.powi(power)) as u64)
}

/// 'model-a:2,model-b:3' -> {'model-a': {2}, 'model-b': {3}}. List a model twice to give it two slots.
pub fn parse_model_slots(s: &str) -> Result<ModelSlots, String> {
    let mut out = ModelSlots::new();
    for item in s.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let Some((model, slot)) = item.rsplit_once(':') else {
            return Err(format!("bad MODEL_SLOTS entry (want model:slot): {item}"));
        };
        let slot: usize = slot.trim().parse().map_err(|_| format!("bad MODEL_SLOTS slot number: {item}"))?;
        out.entry(model.trim().to_string()).or_default().insert(slot);
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub struct Cfg {
    pub listen_host: String,
    pub listen_port: u16,
    pub upstream_host: String,
    pub upstream_port: u16,
    pub upstream_api_key: String,
    pub slot_save_dir: String,
    pub chat_id_header: String,
    pub task_header: String,
    pub persist_fallback: bool,
    pub model_slots: ModelSlots,
    pub save_on_evict: bool,
    pub idle_save_seconds: f64,
    pub max_age_days: f64,
    pub max_bytes: u64,
    pub reconcile_minutes: f64,
    pub openwebui_url: String,
    pub openwebui_api_key: String,
    pub log_level: String,
}

impl Cfg {
    /// Base URL of the llama-server this shim fronts.
    pub fn upstream_url(&self) -> String {
        format!("http://{}:{}", self.upstream_host, self.upstream_port)
    }

    pub fn from_env(env: &Env) -> Result<Cfg, String> {
        let g = |key: &str, default: &str| env.get(key).cloned().unwrap_or_else(|| default.to_string());
        fn num<T: FromStr>(key: &str, value: String) -> Result<T, String> {
            value.trim().parse().map_err(|_| format!("{key}: bad value {value:?}"))
        }
        let truthy = |key: &str, default: &str| g(key, default).to_lowercase() == "true";
        let cfg = Cfg {
            listen_host: g("LISTEN_HOST", "0.0.0.0"),
            listen_port: num("LISTEN_PORT", g("LISTEN_PORT", "8090"))?,
            upstream_host: g("UPSTREAM_HOST", "127.0.0.1"),
            upstream_port: num("UPSTREAM_PORT", g("UPSTREAM_PORT", "8080"))?,
            upstream_api_key: g("UPSTREAM_API_KEY", ""),
            slot_save_dir: g("SLOT_SAVE_DIR", ""),
            chat_id_header: g("CHAT_ID_HEADER", "X-OpenWebUI-Chat-Id").to_lowercase(),
            task_header: g("TASK_HEADER", "X-OpenWebUI-Task").to_lowercase(),
            persist_fallback: truthy("PERSIST_FALLBACK", "true"),
            model_slots: parse_model_slots(&g("MODEL_SLOTS", ""))?,
            save_on_evict: truthy("SAVE_ON_EVICT", "true"),
            idle_save_seconds: num::<i64>("IDLE_SAVE_SECONDS", g("IDLE_SAVE_SECONDS", "120"))? as f64,
            max_age_days: num("MAX_AGE_DAYS", g("MAX_AGE_DAYS", "30"))?,
            max_bytes: parse_bytes(&g("MAX_BYTES", "50G"))?,
            reconcile_minutes: num("RECONCILE_INTERVAL_MINUTES", g("RECONCILE_INTERVAL_MINUTES", "60"))?,
            openwebui_url: g("OPENWEBUI_URL", "").trim_end_matches('/').to_string(),
            openwebui_api_key: g("OPENWEBUI_API_KEY", ""),
            log_level: g("LOG_LEVEL", "info").to_lowercase(),
        };
        if cfg.slot_save_dir.is_empty() {
            return Err("SLOT_SAVE_DIR is required (same directory as llama-server --slot-save-path)".to_string());
        }
        if !Path::new(&cfg.slot_save_dir).is_dir() {
            return Err(format!("SLOT_SAVE_DIR is not a directory: {}", cfg.slot_save_dir));
        }
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn env_file(text: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(text.as_bytes()).unwrap();
        f
    }

    #[test]
    fn env_lines_comments_and_quotes() {
        let f = env_file("# comment\n\nLISTEN_PORT=8180 # public\nSLOT_SAVE_DIR=\"/a b/c\"\nKEY = 'v'\nnot a pair\nURL=http://x/?a=b\n");
        let env = load_env_with(f.path(), |_| None);
        assert_eq!(env["LISTEN_PORT"], "8180");
        assert_eq!(env["SLOT_SAVE_DIR"], "/a b/c");
        assert_eq!(env["KEY"], "v");
        assert_eq!(env["URL"], "http://x/?a=b");
        assert_eq!(env.len(), 4);
    }

    #[test]
    fn real_environment_overrides_only_keys_in_the_file() {
        let f = env_file("LISTEN_PORT=8090\n");
        let env = load_env_with(f.path(), |k| match k {
            "LISTEN_PORT" => Some("9000".into()),
            "UPSTREAM_PORT" => Some("1".into()),
            _ => None,
        });
        assert_eq!(env["LISTEN_PORT"], "9000");
        assert!(!env.contains_key("UPSTREAM_PORT"));
    }

    #[test]
    fn missing_file_is_empty() {
        assert!(load_env_with(Path::new("/nonexistent/.env"), |_| None).is_empty());
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_bytes("50G").unwrap(), 50 * 1024u64.pow(3));
        assert_eq!(parse_bytes("512m").unwrap(), 512 * 1024u64.pow(2));
        assert_eq!(parse_bytes("1T").unwrap(), 1024u64.pow(4));
        assert_eq!(parse_bytes(" 1.5 KB ").unwrap(), 1536);
        assert_eq!(parse_bytes("123").unwrap(), 123);
        assert_eq!(parse_bytes("5B").unwrap(), 5);
        for bad in ["", "G", "1.G", "abc", "1.2.3G", "-1"] {
            assert!(parse_bytes(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn model_slots() {
        let m = parse_model_slots("a:2, b:3 ,a:1,").unwrap();
        assert_eq!(m["a"], BTreeSet::from([1, 2]));
        assert_eq!(m["b"], BTreeSet::from([3]));
        assert_eq!(parse_model_slots("org/name:tag:2").unwrap()["org/name:tag"], BTreeSet::from([2]));
        assert!(parse_model_slots("").unwrap().is_empty());
        assert!(parse_model_slots("nocolon").is_err());
        assert!(parse_model_slots("a:x").is_err());
    }

    #[test]
    fn cfg_defaults_and_required_dir() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = Env::new();
        assert!(Cfg::from_env(&env).unwrap_err().contains("SLOT_SAVE_DIR is required"));
        env.insert("SLOT_SAVE_DIR".into(), "/nonexistent/dir".into());
        assert!(Cfg::from_env(&env).unwrap_err().contains("not a directory"));
        env.insert("SLOT_SAVE_DIR".into(), dir.path().to_str().unwrap().into());
        env.insert("OPENWEBUI_URL".into(), "http://localhost:3000/".into());
        let cfg = Cfg::from_env(&env).unwrap();
        assert_eq!((cfg.listen_port, cfg.upstream_port), (8090, 8080));
        assert_eq!(cfg.chat_id_header, "x-openwebui-chat-id");
        assert!(cfg.persist_fallback && cfg.save_on_evict);
        assert_eq!(cfg.max_bytes, 50 * 1024u64.pow(3));
        assert_eq!(cfg.openwebui_url, "http://localhost:3000");
    }
}
