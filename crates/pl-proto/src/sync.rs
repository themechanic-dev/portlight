//! What the owner's apps share through the tailnet (Phase 3, his choice 21/11/2026: «μόνο συντομεύσεις»): each
//! thing is an item with an id and the time it last changed. Merging keeps, for each id, the newest; a removed
//! item stays as a mark (`deleted`), so an older copy elsewhere does not bring it back. No server: the apps
//! and the agents hold the same merge of everything they have seen.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Shortcuts (`value`: name, keys, pinned, on_off).
pub const KIND_SHORTCUT: &str = "shortcut";

/// The most a bundle may hold (one line on the sync port).
pub const MAX_BUNDLE: usize = 1 << 20;

/// Marks of removed items are dropped after this long (a device away longer may bring an item back).
pub const KEEP_MARKS_MS: i64 = 180 * 24 * 3600 * 1000;

/// One shared thing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncItem {
    pub kind: String,
    pub id: String,
    /// When it was made (ms since 1970): the order of the list.
    #[serde(default)]
    pub created: i64,
    /// When it last changed (ms since 1970): the newest wins.
    pub updated: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub value: Value,
}

/// What a device has, and the answer to it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SyncBundle {
    pub items: Vec<SyncItem>,
}

/// Which of two copies of the same item stays: the newer; at the same time a removal, then the larger whole
/// item (value and order: so every device picks the same one, whichever it saw first).
fn newer<'a>(a: &'a SyncItem, b: &'a SyncItem) -> &'a SyncItem {
    match a.updated.cmp(&b.updated) {
        std::cmp::Ordering::Greater => a,
        std::cmp::Ordering::Less => b,
        std::cmp::Ordering::Equal => {
            if a.deleted != b.deleted {
                return if a.deleted { a } else { b };
            }
            let whole = |i: &SyncItem| serde_json::to_string(i).unwrap_or_default();
            if whole(a) >= whole(b) { a } else { b }
        }
    }
}

/// Both bundles as one: per (kind, id) the newer copy; marks older than `KEEP_MARKS_MS` before `now` go.
/// In the order they were made.
pub fn merge(a: &SyncBundle, b: &SyncBundle, now: i64) -> SyncBundle {
    let mut by_id: BTreeMap<(String, String), SyncItem> = BTreeMap::new();
    for item in a.items.iter().chain(&b.items) {
        if item.id.is_empty() || item.kind.is_empty() {
            continue;
        }
        let key = (item.kind.clone(), item.id.clone());
        let keep = match by_id.get(&key) {
            Some(have) => newer(have, item).clone(),
            None => item.clone(),
        };
        by_id.insert(key, keep);
    }
    let mut items: Vec<SyncItem> =
        by_id.into_values().filter(|i| !(i.deleted && now - i.updated > KEEP_MARKS_MS)).collect();
    items.sort_by(|x, y| (x.created, &x.id).cmp(&(y.created, &y.id)));
    SyncBundle { items }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(id: &str, created: i64, updated: i64, name: &str) -> SyncItem {
        SyncItem {
            kind: KIND_SHORTCUT.into(),
            id: id.into(),
            created,
            updated,
            deleted: false,
            value: json!({ "name": name }),
        }
    }

    fn gone(id: &str, updated: i64) -> SyncItem {
        SyncItem { kind: KIND_SHORTCUT.into(), id: id.into(), created: 0, updated, deleted: true, value: Value::Null }
    }

    fn bundle(items: Vec<SyncItem>) -> SyncBundle {
        SyncBundle { items }
    }

    #[test]
    fn the_newer_change_wins_both_ways() {
        let phone = bundle(vec![item("a", 1, 20, "Claude")]);
        let pc = bundle(vec![item("a", 1, 10, "Dictate")]);
        assert_eq!(merge(&phone, &pc, 30).items[0].value["name"], "Claude");
        assert_eq!(merge(&pc, &phone, 30).items[0].value["name"], "Claude");
    }

    #[test]
    fn a_removal_stays_removed_against_an_older_copy() {
        let phone = bundle(vec![gone("a", 20)]);
        let pc = bundle(vec![item("a", 1, 10, "Claude")]);
        let m = merge(&phone, &pc, 30);
        assert_eq!(m.items.len(), 1);
        assert!(m.items[0].deleted);
    }

    #[test]
    fn a_later_change_brings_it_back() {
        let phone = bundle(vec![gone("a", 20)]);
        let pc = bundle(vec![item("a", 1, 25, "Claude")]);
        assert!(!merge(&phone, &pc, 30).items[0].deleted);
    }

    #[test]
    fn same_time_picks_the_same_copy_everywhere() {
        let x = bundle(vec![item("a", 1, 10, "A")]);
        let y = bundle(vec![item("a", 1, 10, "B")]);
        assert_eq!(merge(&x, &y, 30), merge(&y, &x, 30));
        let z = bundle(vec![gone("a", 10)]);
        assert!(merge(&x, &z, 30).items[0].deleted);
        // The same shortcut made on two devices before they shared, in another place of each list.
        let phone = bundle(vec![item("k", 1, 1, "Claude")]);
        let pc = bundle(vec![item("k", 2, 1, "Claude")]);
        assert_eq!(merge(&phone, &pc, 30), merge(&pc, &phone, 30));
    }

    #[test]
    fn new_items_from_both_join_in_the_order_made() {
        let phone = bundle(vec![item("b", 5, 5, "Run")]);
        let pc = bundle(vec![item("a", 2, 2, "Claude"), item("c", 9, 9, "Copy")]);
        let ids: Vec<_> = merge(&phone, &pc, 30).items.into_iter().map(|i| i.id).collect();
        assert_eq!(ids, ["a", "b", "c"]);
    }

    #[test]
    fn old_marks_are_forgotten_and_empty_ids_skipped() {
        let now = KEEP_MARKS_MS + 100;
        let x = bundle(vec![gone("old", 10), gone("new", now - 5), item("", 1, 1, "x")]);
        let ids: Vec<_> = merge(&x, &SyncBundle::default(), now).items.into_iter().map(|i| i.id).collect();
        assert_eq!(ids, ["new"]);
    }

    #[test]
    fn a_bundle_reads_and_writes_as_one_json_line() {
        let b = bundle(vec![item("a", 1, 2, "Claude"), gone("b", 3)]);
        let line = serde_json::to_string(&b).unwrap();
        assert!(!line.contains('\n'));
        assert!(line.contains(r#""deleted":true"#) && !line.contains(r#""deleted":false"#), "{line}");
        assert_eq!(serde_json::from_str::<SyncBundle>(&line).unwrap(), b);
    }
}
