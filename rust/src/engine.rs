//! The policy: slot pinning with save-before-evict and restore-on-return, idle saves, cleanup.
use crate::clock::now;
use crate::config::Cfg;
use crate::digest::sha1_hex;
use crate::keys::Conversation;
use crate::openwebui::OpenWebui;
use crate::pycompat::py_str;
use crate::slots::{find, snapshot, victim, Slots};
use crate::store::{mib, Saved, Store};
use crate::upstream::Upstream;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

pub struct Engine {
    pub cfg: Cfg,
    pub model_alias: String,
    up: Upstream,
    openwebui: OpenWebui,
    store: Store,
    slots: Slots,
    /// Slots named in MODEL_SLOTS; models not listed there never use them.
    reserved: BTreeSet<usize>,
}

/// Holds one unit of a slot's busy count and gives it back when dropped, however the holder ends (reply finished,
/// client gone, task cancelled).
pub struct SlotGuard {
    engine: Arc<Engine>,
    pub slot: usize,
    /// A request stamps last_used and, when it succeeded, marks the slot dirty. A background save does neither.
    request: bool,
    ok: bool,
}

impl SlotGuard {
    /// The request got a complete 200 reply, so the slot now holds state that is not on SSD yet.
    pub fn succeeded(&mut self) {
        self.ok = true;
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut table = self.engine.slots.lock();
        let s = &mut table[self.slot];
        s.busy = s.busy.saturating_sub(1);
        if self.request {
            s.last_used = now();
            if self.ok {
                s.dirty = true;
            }
        }
        drop(table);
        self.engine.slots.freed.notify_waiters();
    }
}

/// Identifies what a saved file is valid for: model, context size per slot, slot count.
pub fn stamp(props: &Value) -> String {
    let n_ctx = props.get("default_generation_settings").and_then(|g| g.get("n_ctx"));
    let text = format!("{}|{}|{}", py_str(props.get("model_path")), py_str(n_ctx), py_str(props.get("total_slots")));
    sha1_hex(&text, 16)
}

fn model_alias(props: &Value) -> String {
    let text = |key: &str| props.get(key).and_then(Value::as_str).filter(|s| !s.is_empty());
    match text("model_alias") {
        Some(alias) => alias.to_string(),
        None => text("model_path").unwrap_or("model").rsplit(['/', '\\']).next().unwrap_or("model").to_string(),
    }
}

impl Engine {
    /// Wait for llama-server, read its slot count and model, and load the SSD index against that stamp.
    pub async fn connect(cfg: Cfg, client: reqwest::Client) -> Result<Arc<Engine>, String> {
        let up = Upstream::new(&cfg, client.clone());
        let props = loop {
            match up.props().await {
                Ok((200, props)) if props.get("total_slots").is_some() => break props,
                Ok((st, _)) => log!(Warn, "llama-server /props returned {st}; retrying"),
                Err(e) => log!(Warn, "llama-server not reachable on {}:{} ({e}); retrying", cfg.upstream_host, cfg.upstream_port),
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        };
        let n = props["total_slots"].as_u64().ok_or("llama-server /props: total_slots is not a number")? as usize;
        let reserved: BTreeSet<usize> = cfg.model_slots.values().flatten().copied().collect();
        let bad: Vec<usize> = reserved.iter().copied().filter(|i| *i >= n).collect();
        if !bad.is_empty() {
            return Err(format!("MODEL_SLOTS names slot(s) {bad:?} but llama-server has {n} slots (0..{})", n.saturating_sub(1)));
        }
        if reserved.len() >= n {
            return Err("MODEL_SLOTS reserves every slot; models not listed there would never get one".to_string());
        }
        let stamp = stamp(&props);
        let store = Store::new(&cfg.slot_save_dir);
        store.load(&stamp).map_err(|e| format!("could not load the SSD index in {}: {e}", cfg.slot_save_dir))?;
        let model_alias = model_alias(&props);
        let n_ctx = py_str(props.get("default_generation_settings").and_then(|g| g.get("n_ctx")));
        let lanes = if reserved.is_empty() { String::new() } else { format!("; reserved {:?}", cfg.model_slots) };
        log!(Info, "llama-server: model {model_alias}, {n} slots, n_ctx/slot {n_ctx}, stamp {stamp}{lanes}");
        Ok(Arc::new(Engine {
            openwebui: OpenWebui::new(&cfg, client),
            cfg,
            model_alias,
            up,
            store,
            slots: Slots::new(n),
            reserved,
        }))
    }

    /// Slots a request for this model may use: the ones reserved for it, or every slot nobody reserved.
    fn allowed(&self, model: &str) -> BTreeSet<usize> {
        match self.cfg.model_slots.get(model) {
            Some(own) if !own.is_empty() => own.clone(),
            _ => (0..self.slots.lock().len()).filter(|i| !self.reserved.contains(i)).collect(),
        }
    }

    fn guard(self: &Arc<Self>, slot: usize, request: bool) -> SlotGuard {
        SlotGuard { engine: self.clone(), slot, request, ok: false }
    }

    // -- slot operations ----------------------------------------------------------------------------------------------

    /// Write slot i to SSD. The caller holds the slot busy.
    async fn save(&self, i: usize) -> bool {
        let s = self.slots.lock()[i].clone();
        let (Some(key), Some(source)) = (s.key, s.source) else { return false };
        let name = Store::filename(&key);
        let r = match self.up.slot(i, "save", &name).await {
            Err(e) => {
                log!(Warn, "slot {i} save failed: {e}");
                return false;
            }
            Ok((200, r)) => r,
            Ok((st, r)) => {
                log!(Warn, "slot {i} save rejected ({st}): {r}");
                return false;
            }
        };
        let count = |field: &str| r.get(field).and_then(Value::as_u64).unwrap_or(0);
        let (n_tokens, bytes) = (count("n_saved"), count("n_written"));
        let model = s.model.unwrap_or_default();
        self.store.put(&name, Saved { model: &model, key: &key, chat_id: s.chat_id.as_deref(), source: source.as_str(), n_tokens, bytes });
        log!(Info, "slot {i} -> SSD {name} ({n_tokens} tokens, {:.0} MiB, {:.0} ms)", mib(bytes), timing(&r, "save_ms"));
        true
    }

    async fn restore(&self, i: usize, name: &str) -> bool {
        let r = match self.up.slot(i, "restore", name).await {
            Err(e) => {
                log!(Warn, "slot {i} restore failed: {e}");
                return false;
            }
            Ok((200, r)) => r,
            Ok((st, r)) => {
                log!(Warn, "slot {i} restore of {name} rejected ({st}): {r}; dropping file");
                self.store.remove(name);
                return false;
            }
        };
        self.store.touch(name);
        log!(Info, "SSD {name} -> slot {i} ({} tokens, {:.0} ms)", py_str(r.get("n_restored")), timing(&r, "restore_ms"));
        true
    }

    /// Pin the conversation to a slot, evicting (and saving) another conversation if needed. The slot stays busy
    /// until the returned guard is dropped.
    pub async fn acquire(self: &Arc<Self>, conv: &Conversation, model: &str) -> SlotGuard {
        let allowed = self.allowed(model);
        let (guard, evict) = loop {
            let freed = self.slots.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable(); // registered before the table is read, so a release in between is not missed
            {
                let mut table = self.slots.lock();
                if let Some(i) = find(&table, &conv.key) {
                    table[i].busy += 1;
                    table[i].last_used = now();
                    return self.guard(i, true);
                }
                if let Some(i) = victim(&table, &allowed) {
                    table[i].busy += 1;
                    break (self.guard(i, true), table[i].clone());
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(1), freed).await;
        };
        let i = guard.slot;
        if let Some(old) = evict.key.as_deref().filter(|_| evict.dirty && evict.persist && self.cfg.save_on_evict) {
            log!(Info, "slot {i}: evicting {old} for {}", conv.key);
            self.save(i).await;
        }
        let name = Store::filename(&conv.key);
        {
            let mut table = self.slots.lock();
            let s = &mut table[i];
            s.key = Some(conv.key.clone());
            s.name = Some(name.clone());
            s.model = Some(model.to_string());
            s.chat_id = conv.chat_id.clone();
            s.source = Some(conv.source);
            s.persist = conv.persist;
            s.dirty = false;
            s.last_used = now();
        }
        if conv.persist && self.store.has(&name) {
            self.restore(i, &name).await;
        }
        guard
    }

    // -- background ---------------------------------------------------------------------------------------------------

    pub async fn idle_saver(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            self.flush(self.cfg.idle_save_seconds).await;
        }
    }

    /// Save every dirty persistent idle slot that has been idle at least idle_for seconds. Returns the count.
    pub async fn flush(self: &Arc<Self>, idle_for: f64) -> usize {
        let n = self.slots.lock().len();
        let mut saved = 0;
        for i in 0..n {
            let _held = {
                let mut table = self.slots.lock();
                let s = &mut table[i];
                if !(s.dirty && s.persist && s.busy == 0 && now() - s.last_used >= idle_for) {
                    continue;
                }
                s.busy += 1;
                self.guard(i, false)
            };
            if self.save(i).await {
                self.slots.lock()[i].dirty = false;
                saved += 1;
            }
        }
        saved
    }

    pub async fn reconciler(self: Arc<Self>) {
        if self.cfg.reconcile_minutes <= 0.0 {
            return;
        }
        loop {
            tokio::time::sleep(Duration::from_secs_f64(self.cfg.reconcile_minutes * 60.0)).await;
            if let Err(e) = self.reconcile().await {
                log!(Warn, "reconcile failed: {e}");
            }
        }
    }

    /// Delete files for chats Open WebUI no longer has, then enforce age and size limits. Returns names removed.
    pub async fn reconcile(&self) -> Result<Vec<String>, String> {
        let mut removed = Vec::new();
        if self.openwebui.configured() {
            if !self.openwebui.key_valid().await? {
                return Err("Open WebUI rejected the API key (chat list did not return 200); not deleting".to_string());
            }
            for (name, chat_id) in self.store.openwebui_entries() {
                if !self.openwebui.chat_exists(&chat_id).await? {
                    self.store.remove(&name);
                    for s in self.slots.lock().iter_mut().filter(|s| s.name.as_deref() == Some(name.as_str())) {
                        s.persist = false; // still on the GPU, but never write it back
                    }
                    removed.push(name);
                }
            }
        }
        removed.extend(self.store.enforce(self.cfg.max_age_days, self.cfg.max_bytes));
        log!(Info, "reconcile: {} files removed, {} kept, {:.0} MiB", removed.len(), self.store.count(), mib(self.store.total_bytes()));
        Ok(removed)
    }

    pub fn status(&self) -> Value {
        json!({
            "model": self.model_alias,
            "slots": snapshot(&self.slots.lock()),
            "reserved": self.cfg.model_slots,
            "ssd": {"files": self.store.count(), "bytes": self.store.total_bytes(), "dir": self.store.dir().to_string_lossy()},
        })
    }
}

fn timing(reply: &Value, field: &str) -> f64 {
    reply.get("timings").and_then(|t| t.get(field)).and_then(Value::as_f64).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reference digests are sha1 of "<model_path>|<n_ctx>|<total_slots>", as engine.py computes them.
    #[test]
    fn stamp_matches_the_python_variant() {
        let props = json!({"model_path": "/m/model.gguf", "total_slots": 3, "default_generation_settings": {"n_ctx": 262144}});
        assert_eq!(stamp(&props), "764464b137feeb1e");
        assert_eq!(stamp(&json!({"total_slots": 2})), "05946006d501bcb1");
    }

    #[test]
    fn alias_falls_back_to_the_model_file_name() {
        assert_eq!(model_alias(&json!({"model_alias": "qwen", "model_path": "/m/x.gguf"})), "qwen");
        assert_eq!(model_alias(&json!({"model_path": "/m/x.gguf"})), "x.gguf");
        assert_eq!(model_alias(&json!({"model_path": "C:\\m\\x.gguf"})), "x.gguf");
        assert_eq!(model_alias(&json!({})), "model");
    }
}
