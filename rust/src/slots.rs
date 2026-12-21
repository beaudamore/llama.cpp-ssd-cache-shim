//! What the shim believes each llama-server slot currently holds.
use crate::keys::Source;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};
use tokio::sync::Notify;

/// busy > 0 while a request, save or restore is using the slot; dirty = changed since last written to SSD.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Slot {
    pub key: Option<String>,
    pub name: Option<String>,
    pub model: Option<String>,
    pub chat_id: Option<String>,
    pub source: Option<Source>,
    pub persist: bool,
    pub dirty: bool,
    pub last_used: f64,
    pub busy: u32,
}

pub struct Slots {
    table: Mutex<Vec<Slot>>,
    /// Signalled whenever a slot's busy count drops.
    pub freed: Notify,
}

impl Slots {
    pub fn new(n: usize) -> Slots {
        Slots { table: Mutex::new(vec![Slot::default(); n]), freed: Notify::new() }
    }

    /// Never hold the guard across an await.
    pub fn lock(&self) -> MutexGuard<'_, Vec<Slot>> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub fn find(table: &[Slot], key: &str) -> Option<usize> {
    table.iter().position(|s| s.key.as_deref() == Some(key))
}

/// Idle slot among `allowed` to take over: empty first, then non-persistent (tasks), then clean, then LRU.
pub fn victim(table: &[Slot], allowed: &BTreeSet<usize>) -> Option<usize> {
    table
        .iter()
        .enumerate()
        .filter(|(i, s)| s.busy == 0 && allowed.contains(i))
        .min_by(|(_, a), (_, b)| {
            (a.key.is_some(), a.persist, a.dirty)
                .cmp(&(b.key.is_some(), b.persist, b.dirty))
                .then(a.last_used.total_cmp(&b.last_used))
        })
        .map(|(i, _)| i)
}

/// {"0": {...}, "1": {...}} for /shim/status.
pub fn snapshot(table: &[Slot]) -> Value {
    let map: Map<String, Value> =
        table.iter().enumerate().map(|(i, s)| (i.to_string(), serde_json::to_value(s).unwrap_or(Value::Null))).collect();
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(key: Option<&str>, persist: bool, dirty: bool, last_used: f64, busy: u32) -> Slot {
        Slot { key: key.map(str::to_string), persist, dirty, last_used, busy, ..Slot::default() }
    }

    fn all(n: usize) -> BTreeSet<usize> {
        (0..n).collect()
    }

    #[test]
    fn find_by_key() {
        let t = vec![slot(Some("a"), true, false, 1.0, 0), slot(None, false, false, 0.0, 0)];
        assert_eq!(find(&t, "a"), Some(0));
        assert_eq!(find(&t, "b"), None);
    }

    #[test]
    fn victim_prefers_empty_then_task_then_clean_then_lru() {
        let t = vec![
            slot(Some("dirty-old"), true, true, 1.0, 0),
            slot(Some("clean-new"), true, false, 9.0, 0),
            slot(Some("task"), false, true, 9.5, 0),
            slot(None, false, false, 0.0, 0),
        ];
        assert_eq!(victim(&t, &all(4)), Some(3));
        assert_eq!(victim(&t[..3], &all(3)), Some(2));
        assert_eq!(victim(&t[..2], &all(2)), Some(1));
        let lru = vec![slot(Some("a"), true, true, 5.0, 0), slot(Some("b"), true, true, 2.0, 0)];
        assert_eq!(victim(&lru, &all(2)), Some(1));
    }

    #[test]
    fn victim_skips_busy_and_disallowed_slots() {
        let t = vec![slot(None, false, false, 0.0, 1), slot(Some("a"), true, true, 1.0, 0), slot(None, false, false, 0.0, 0)];
        assert_eq!(victim(&t, &BTreeSet::from([0, 1])), Some(1));
        assert_eq!(victim(&t, &BTreeSet::from([0])), None);
        let ties = vec![slot(None, false, false, 0.0, 0), slot(None, false, false, 0.0, 0)];
        assert_eq!(victim(&ties, &all(2)), Some(0));
    }

    #[test]
    fn snapshot_uses_slot_numbers_as_keys() {
        let snap = snapshot(&[slot(Some("a"), true, false, 1.0, 2)]);
        assert_eq!(snap["0"]["key"], "a");
        assert_eq!(snap["0"]["busy"], 2);
        assert!(snap["0"]["source"].is_null());
    }
}
