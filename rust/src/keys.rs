//! Conversation keys: which conversation a request belongs to and whether it may be written to SSD.
use crate::config::Cfg;
use crate::digest::sha1_hex;
use crate::pycompat::{first_chars, py_str, truthy_str};
use axum::http::HeaderMap;
use serde::Serialize;
use serde_json::{Map, Value};

/// Open WebUI chat ids that are never stored in its DB.
const NON_SAVED_PREFIXES: [&str; 3] = ["temporary:", "local:", "channel:"];
const HASHED_CHARS: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Openwebui,
    Hash,
    Task,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Openwebui => "openwebui",
            Source::Hash => "hash",
            Source::Task => "task",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    pub key: String,
    pub chat_id: Option<String>,
    pub source: Source,
    pub persist: bool,
}

/// The model id a request names, or the server's alias when it names none.
pub fn model_of(data: &Map<String, Value>, model_alias: &str) -> String {
    let named = truthy_str(data.get("model"));
    if named.is_empty() { model_alias.to_string() } else { named }
}

/// A request header as http.server reads it: the last one of that name, bytes decoded as latin-1.
fn header(headers: &HeaderMap, name: &str) -> String {
    let Some(value) = headers.get_all(name).iter().last() else { return String::new() };
    value.as_bytes().iter().map(|b| *b as char).collect::<String>().trim().to_string()
}

pub fn classify(cfg: &Cfg, headers: &HeaderMap, data: &Map<String, Value>, model: &str) -> Conversation {
    let mut chat_id = header(headers, &cfg.chat_id_header);
    let mut task = header(headers, &cfg.task_header);
    if chat_id.is_empty() {
        let md = data.get("metadata").and_then(Value::as_object);
        chat_id = truthy_str(md.and_then(|m| m.get("chat_id"))).trim().to_string();
        if task.is_empty() {
            task = truthy_str(md.and_then(|m| m.get("task"))).trim().to_string();
        }
    }
    if !task.is_empty() {
        let id = if chat_id.is_empty() { hash(data) } else { chat_id.clone() };
        let chat_id = (!chat_id.is_empty()).then_some(chat_id);
        return Conversation { key: format!("task:{task}:{id}"), chat_id, source: Source::Task, persist: false };
    }
    if !chat_id.is_empty() {
        let saved = !NON_SAVED_PREFIXES.iter().any(|p| chat_id.starts_with(p));
        return Conversation { key: format!("{model}__{chat_id}"), chat_id: Some(chat_id), source: Source::Openwebui, persist: saved };
    }
    Conversation { key: format!("{model}__h-{}", hash(data)), chat_id: None, source: Source::Hash, persist: cfg.persist_fallback }
}

/// Stable id for clients without chat ids: system prompt + first user turn.
pub fn hash(data: &Map<String, Value>) -> String {
    let no_msgs = Vec::new();
    let msgs = data.get("messages").and_then(Value::as_array).unwrap_or(&no_msgs);
    let role = |m: &Value, wanted: &str| m.get("role").and_then(Value::as_str) == Some(wanted);
    let part = |prefix: &str, v: Option<&Value>| format!("{prefix}{}", first_chars(&py_str(v), HASHED_CHARS));
    let mut parts: Vec<String> = msgs.iter().filter(|m| role(m, "system")).map(|m| part("s:", m.get("content"))).collect();
    if let Some(first_user) = msgs.iter().find(|m| role(m, "user")) {
        parts.push(part("u:", first_user.get("content")));
    }
    if parts.is_empty() {
        parts.push(part("p:", data.get("prompt")));
    }
    sha1_hex(&parts.join("\n"), 20)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Env;
    use serde_json::json;

    fn cfg() -> (tempfile::TempDir, Cfg) {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::from([("SLOT_SAVE_DIR".to_string(), dir.path().to_str().unwrap().to_string())]);
        let cfg = Cfg::from_env(&env).unwrap();
        (dir, cfg)
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap())).collect()
    }

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    // Reference digests are sha1 of the joined parts, as engine.py computes them.
    #[test]
    fn hash_matches_the_python_variant() {
        let chat = obj(json!({"messages": [{"role": "system", "content": "sys"}, {"role": "user", "content": "hello"},
                                            {"role": "user", "content": "later"}]}));
        assert_eq!(hash(&chat), "f4dd05c18f4103a68f12");
        assert_eq!(hash(&obj(json!({"prompt": "Once"}))), "09f54e7e1e8003f74f23");
    }

    #[test]
    fn openwebui_chat_is_keyed_by_model_and_chat_id() {
        let (_d, cfg) = cfg();
        let c = classify(&cfg, &headers(&[("X-OpenWebUI-Chat-Id", " abc ")]), &obj(json!({})), "m");
        assert_eq!(c, Conversation { key: "m__abc".into(), chat_id: Some("abc".into()), source: Source::Openwebui, persist: true });
    }

    #[test]
    fn the_last_header_of_a_name_wins_and_non_ascii_bytes_are_kept() {
        let (_d, cfg) = cfg();
        let mut h = headers(&[("x-openwebui-chat-id", "first")]);
        h.append("x-openwebui-chat-id", axum::http::HeaderValue::from_bytes(b"caf\xe9").unwrap());
        assert_eq!(classify(&cfg, &h, &obj(json!({})), "m").key, "m__caf\u{e9}");
    }

    #[test]
    fn temporary_chats_are_not_persisted() {
        let (_d, cfg) = cfg();
        for id in ["temporary:1", "local:x", "channel:y"] {
            let c = classify(&cfg, &headers(&[("x-openwebui-chat-id", id)]), &obj(json!({})), "m");
            assert!(!c.persist && c.source == Source::Openwebui);
        }
    }

    #[test]
    fn task_requests_are_never_persisted() {
        let (_d, cfg) = cfg();
        let h = headers(&[("x-openwebui-chat-id", "abc"), ("x-openwebui-task", "title_generation")]);
        let c = classify(&cfg, &h, &obj(json!({})), "m");
        assert_eq!(c, Conversation { key: "task:title_generation:abc".into(), chat_id: Some("abc".into()), source: Source::Task, persist: false });
        let c = classify(&cfg, &headers(&[("x-openwebui-task", "tags")]), &obj(json!({"prompt": "Once"})), "m");
        assert_eq!(c.key, "task:tags:09f54e7e1e8003f74f23");
        assert_eq!(c.chat_id, None);
    }

    #[test]
    fn metadata_is_used_when_the_header_is_absent() {
        let (_d, cfg) = cfg();
        let c = classify(&cfg, &HeaderMap::new(), &obj(json!({"metadata": {"chat_id": "xyz"}})), "m");
        assert_eq!(c.key, "m__xyz");
        let c = classify(&cfg, &HeaderMap::new(), &obj(json!({"metadata": {"chat_id": "xyz", "task": "t"}})), "m");
        assert_eq!(c.key, "task:t:xyz");
    }

    #[test]
    fn clients_without_ids_fall_back_to_the_hash() {
        let (_d, mut cfg) = cfg();
        let data = obj(json!({"prompt": "Once"}));
        let c = classify(&cfg, &HeaderMap::new(), &data, "m");
        assert_eq!(c, Conversation { key: "m__h-09f54e7e1e8003f74f23".into(), chat_id: None, source: Source::Hash, persist: true });
        cfg.persist_fallback = false;
        assert!(!classify(&cfg, &HeaderMap::new(), &data, "m").persist);
    }

    #[test]
    fn model_falls_back_to_the_alias() {
        assert_eq!(model_of(&obj(json!({"model": "a"})), "alias"), "a");
        assert_eq!(model_of(&obj(json!({"model": ""})), "alias"), "alias");
        assert_eq!(model_of(&obj(json!({})), "alias"), "alias");
    }
}
