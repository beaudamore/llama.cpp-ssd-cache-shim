//! SSD index: which slot files exist in SLOT_SAVE_DIR, for which conversation, stamped with the model they belong to.
//! Same file name and JSON layout as store.py, so both variants can work on one directory.
use crate::clock::now;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

pub const INDEX_NAME: &str = "ssd-cache-index.json";

/// One index entry, kept as the JSON object it is on disk (created, model, key, chat_id, source, stamp, n_tokens,
/// bytes, last_used), so a field this variant does not know survives a rewrite and an odd value never costs a file.
type Entry = Map<String, Value>;

fn text<'a>(e: &'a Entry, field: &str) -> Option<&'a str> {
    e.get(field).and_then(Value::as_str)
}

fn number(e: &Entry, field: &str) -> f64 {
    e.get(field).and_then(Value::as_f64).unwrap_or(0.0)
}

fn size(e: &Entry) -> u64 {
    number(e, "bytes").max(0.0) as u64
}

/// What a save wrote, for the index.
pub struct Saved<'a> {
    pub model: &'a str,
    pub key: &'a str,
    pub chat_id: Option<&'a str>,
    pub source: &'a str,
    pub n_tokens: u64,
    pub bytes: u64,
}

#[derive(Default, Serialize)]
struct Index {
    stamp: String,
    files: BTreeMap<String, Entry>,
}

/// The index is the truth: a .bin without an entry is garbage and is removed.
pub struct Store {
    dir: PathBuf,
    path: PathBuf,
    index: Mutex<Index>,
}

impl Store {
    pub fn new(dir: &str) -> Store {
        let dir = PathBuf::from(dir);
        Store { path: dir.join(INDEX_NAME), dir, index: Mutex::new(Index::default()) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// llama-server's fs_validate_filename rejects path separators and most punctuation.
    pub fn filename(key: &str) -> String {
        let safe: String = key
            .chars()
            .take(200)
            .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
            .collect();
        safe + ".bin" // key already starts with the model id
    }

    fn lock(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Read the index, drop entries whose file is gone or whose stamp (model/ctx/slots) no longer matches.
    /// An index that exists but cannot be read is an error: nothing is deleted on the strength of a failed read.
    pub fn load(&self, stamp: &str) -> std::io::Result<()> {
        let mut index = self.lock();
        index.stamp = stamp.to_string();
        index.files = self.read_entries()?;
        let mut dropped = 0;
        for name in index.files.keys().cloned().collect::<Vec<_>>() {
            let full = self.dir.join(&name);
            if !full.exists() {
                index.files.remove(&name);
                dropped += 1;
            } else if text(&index.files[&name], "stamp") != Some(stamp) {
                unlink(&full);
                index.files.remove(&name);
                dropped += 1;
            }
        }
        for item in std::fs::read_dir(&self.dir)? {
            let name = item?.file_name().to_string_lossy().into_owned();
            if name.ends_with(".bin") && !index.files.contains_key(&name) {
                unlink(&self.dir.join(&name));
                dropped += 1;
            }
        }
        self.write(&index)?;
        log!(Info, "index: {} files, {:.0} MiB on SSD, {} dropped", index.files.len(), mib(total(&index)), dropped);
        Ok(())
    }

    /// Entries of the index file on disk. No file means an empty index, and so does a file that is not JSON (as in
    /// store.py). A file that cannot be read, or JSON of the wrong shape, is an error.
    fn read_entries(&self) -> std::io::Result<BTreeMap<String, Entry>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(e),
        };
        let Ok(root) = serde_json::from_slice::<Value>(&bytes) else {
            log!(Warn, "index unreadable, starting empty: {}", self.path.display());
            return Ok(BTreeMap::new());
        };
        let wrong_shape = |what: &str| std::io::Error::new(ErrorKind::InvalidData, format!("{}: {what}", self.path.display()));
        let Value::Object(mut root) = root else { return Err(wrong_shape("not a JSON object")) };
        match root.remove("files") {
            None => Ok(BTreeMap::new()),
            Some(Value::Object(files)) => files
                .into_iter()
                .map(|(name, e)| match e {
                    Value::Object(e) => Ok((name, e)),
                    _ => Err(wrong_shape("an entry in \"files\" is not an object")),
                })
                .collect(),
            Some(_) => Err(wrong_shape("\"files\" is not an object")),
        }
    }

    fn write(&self, index: &Index) -> std::io::Result<()> {
        let tmp = self.dir.join(format!("{INDEX_NAME}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec_pretty(index)?)?;
        std::fs::rename(&tmp, &self.path)
    }

    /// Write the index after a change. A failed write is logged; the in-memory index stays the working truth.
    fn persist(&self, index: &Index) {
        if let Err(e) = self.write(index) {
            log!(Warn, "could not write {}: {e}", self.path.display());
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.lock().files.contains_key(name) && self.dir.join(name).exists()
    }

    pub fn put(&self, name: &str, saved: Saved) {
        let mut index = self.lock();
        let t = now();
        let stamp = index.stamp.clone();
        let e = index.files.entry(name.to_string()).or_insert_with(|| Entry::from_iter([("created".to_string(), json!(t))]));
        for (field, value) in [
            ("model", json!(saved.model)),
            ("key", json!(saved.key)),
            ("chat_id", json!(saved.chat_id)),
            ("source", json!(saved.source)),
            ("stamp", json!(stamp)),
            ("n_tokens", json!(saved.n_tokens)),
            ("bytes", json!(saved.bytes)),
            ("last_used", json!(t)),
        ] {
            e.insert(field.to_string(), value);
        }
        self.persist(&index);
    }

    pub fn touch(&self, name: &str) {
        let mut index = self.lock();
        if let Some(e) = index.files.get_mut(name) {
            e.insert("last_used".to_string(), json!(now()));
            self.persist(&index);
        }
    }

    pub fn remove(&self, name: &str) {
        let mut index = self.lock();
        index.files.remove(name);
        self.persist(&index);
        let full = self.dir.join(name);
        if full.exists() {
            unlink(&full);
        }
    }

    /// (filename, chat_id) for every file keyed by an Open WebUI chat id.
    pub fn openwebui_entries(&self) -> Vec<(String, String)> {
        self.lock()
            .files
            .iter()
            .filter(|(_, e)| text(e, "source") == Some("openwebui"))
            .filter_map(|(n, e)| text(e, "chat_id").filter(|c| !c.is_empty()).map(|c| (n.clone(), c.to_string())))
            .collect()
    }

    pub fn count(&self) -> usize {
        self.lock().files.len()
    }

    pub fn total_bytes(&self) -> u64 {
        total(&self.lock())
    }

    /// Drop files unused for max_age_days, then least recently used until total <= max_bytes. Returns names removed.
    pub fn enforce(&self, max_age_days: f64, max_bytes: u64) -> Vec<String> {
        let mut gone = Vec::new();
        {
            let index = self.lock();
            let cutoff = now() - max_age_days * 86400.0;
            let mut kept: Vec<(&String, &Entry)> = Vec::new();
            for (name, e) in &index.files {
                if number(e, "last_used") < cutoff {
                    gone.push(name.clone());
                } else {
                    kept.push((name, e));
                }
            }
            kept.sort_by(|a, b| number(a.1, "last_used").total_cmp(&number(b.1, "last_used")));
            let mut total: u64 = kept.iter().map(|(_, e)| size(e)).sum();
            for (name, e) in kept {
                if total <= max_bytes {
                    break;
                }
                total -= size(e);
                gone.push(name.clone());
            }
        }
        for name in &gone {
            self.remove(name);
        }
        gone
    }
}

fn total(index: &Index) -> u64 {
    index.files.values().map(size).sum()
}

pub fn mib(bytes: u64) -> f64 {
    bytes as f64 / 1048576.0
}

fn unlink(full: &Path) {
    match std::fs::remove_file(full) {
        Ok(()) => log!(Info, "deleted {}", full.file_name().unwrap_or_default().to_string_lossy()),
        Err(e) => log!(Warn, "could not delete {}: {e}", full.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(key: &'static str, bytes: u64) -> Saved<'static> {
        Saved { model: "m", key, chat_id: Some("c1"), source: "openwebui", n_tokens: 10, bytes }
    }

    fn store_with(dir: &Path, names: &[&str]) -> Store {
        let store = Store::new(dir.to_str().unwrap());
        store.load("stamp1").unwrap();
        for n in names {
            std::fs::write(dir.join(n), b"x").unwrap();
            store.put(n, saved("k", 100));
        }
        store
    }

    #[test]
    fn filename_is_safe_and_bounded() {
        assert_eq!(Store::filename("qwen3.8-27b__abc-123"), "qwen3.8-27b__abc-123.bin");
        assert_eq!(Store::filename("org/model:tag__a b"), "org-model-tag__a-b.bin");
        assert_eq!(Store::filename(&"é".repeat(300)), "-".repeat(200) + ".bin");
    }

    #[test]
    fn load_drops_missing_stale_and_orphan_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with(dir.path(), &["keep.bin", "gone.bin", "stale.bin"]);
        drop(store);
        std::fs::remove_file(dir.path().join("gone.bin")).unwrap();
        std::fs::write(dir.path().join("orphan.bin"), b"x").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"x").unwrap();

        let same = Store::new(dir.path().to_str().unwrap());
        same.load("stamp1").unwrap();
        assert_eq!(same.count(), 2);
        assert!(same.has("keep.bin") && same.has("stale.bin") && !same.has("gone.bin"));
        assert!(!dir.path().join("orphan.bin").exists());
        assert!(dir.path().join("notes.txt").exists());

        let other = Store::new(dir.path().to_str().unwrap());
        other.load("stamp2").unwrap();
        assert_eq!(other.count(), 0);
        assert!(!dir.path().join("keep.bin").exists());
    }

    #[test]
    fn reads_an_index_written_by_the_python_variant() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.bin"), b"x").unwrap();
        std::fs::write(
            dir.path().join(INDEX_NAME),
            r#"{"stamp": "s", "files": {"a.bin": {"created": 1.5, "model": "m", "key": "m__c", "chat_id": null,
                "source": "hash", "stamp": "s", "n_tokens": 12, "bytes": 34, "last_used": 99999999999.0}}}"#,
        )
        .unwrap();
        let store = Store::new(dir.path().to_str().unwrap());
        store.load("s").unwrap();
        assert!(store.has("a.bin"));
        assert_eq!(store.total_bytes(), 34);
        assert!(store.openwebui_entries().is_empty());
    }

    #[test]
    fn an_index_that_cannot_be_read_stops_the_load_and_deletes_nothing() {
        for bad in [None, Some(r#"{"files": {"a.bin": 5}}"#), Some(r#"{"files": []}"#), Some("[]")] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("a.bin"), b"x").unwrap();
            match bad {
                None => std::fs::create_dir(dir.path().join(INDEX_NAME)).unwrap(), // a read error that is not "not found"
                Some(text) => std::fs::write(dir.path().join(INDEX_NAME), text).unwrap(),
            }
            assert!(Store::new(dir.path().to_str().unwrap()).load("s").is_err(), "{bad:?}");
            assert!(dir.path().join("a.bin").exists(), "{bad:?}");
        }
    }

    #[test]
    fn odd_values_and_unknown_fields_in_an_entry_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.bin"), b"x").unwrap();
        std::fs::write(
            dir.path().join(INDEX_NAME),
            r#"{"stamp": "s", "files": {"a.bin": {"stamp": "s", "bytes": null, "n_tokens": 1.5, "chat_id": 7, "future": "kept",
                "last_used": 99999999999.0}}}"#,
        )
        .unwrap();
        let store = Store::new(dir.path().to_str().unwrap());
        store.load("s").unwrap();
        assert!(store.has("a.bin"));
        store.touch("a.bin");
        let on_disk: Value = serde_json::from_slice(&std::fs::read(dir.path().join(INDEX_NAME)).unwrap()).unwrap();
        assert_eq!(on_disk["files"]["a.bin"]["future"], "kept");
        assert_eq!(on_disk["files"]["a.bin"]["chat_id"], 7);
    }

    #[test]
    fn index_that_is_not_json_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(INDEX_NAME), b"{not json").unwrap();
        let store = Store::new(dir.path().to_str().unwrap());
        store.load("s").unwrap();
        assert_eq!(store.count(), 0);
    }

    #[test]
    fn put_touch_remove_and_openwebui_entries() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with(dir.path(), &["a.bin"]);
        assert_eq!(store.openwebui_entries(), vec![("a.bin".to_string(), "c1".to_string())]);
        assert_eq!(store.total_bytes(), 100);
        store.touch("a.bin");
        store.remove("a.bin");
        assert!(!store.has("a.bin") && !dir.path().join("a.bin").exists());
        let on_disk: Value = serde_json::from_slice(&std::fs::read(dir.path().join(INDEX_NAME)).unwrap()).unwrap();
        assert_eq!(on_disk["stamp"], "stamp1");
        assert!(on_disk["files"].as_object().unwrap().is_empty());
    }

    #[test]
    fn enforce_drops_old_then_least_recently_used() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with(dir.path(), &["old.bin", "lru.bin", "new.bin"]);
        {
            let mut index = store.lock();
            index.files.get_mut("old.bin").unwrap().insert("last_used".into(), json!(now() - 40.0 * 86400.0));
            index.files.get_mut("lru.bin").unwrap().insert("last_used".into(), json!(now() - 3600.0));
        }
        let gone = store.enforce(30.0, 150);
        assert_eq!(gone, vec!["old.bin".to_string(), "lru.bin".to_string()]);
        assert!(store.has("new.bin") && store.count() == 1);
    }
}
