use bytes::Bytes;
use r2e_cache::{CacheStore, InMemoryStore, TtlCache};
use std::thread::sleep;
use std::time::Duration;

#[test]
fn test_cache_hit() {
    let cache = TtlCache::new(Duration::from_secs(60));
    cache.insert("key", "value");
    assert_eq!(cache.get(&"key"), Some("value"));
}

#[test]
fn test_cache_miss() {
    let cache: TtlCache<&str, &str> = TtlCache::new(Duration::from_secs(60));
    assert_eq!(cache.get(&"missing"), None);
}

#[test]
fn test_cache_expiry() {
    let cache = TtlCache::new(Duration::from_millis(50));
    cache.insert("key", "value");
    assert_eq!(cache.get(&"key"), Some("value"));
    sleep(Duration::from_millis(60));
    assert_eq!(cache.get(&"key"), None);
}

#[test]
fn test_cache_remove() {
    let cache = TtlCache::new(Duration::from_secs(60));
    cache.insert("key", "value");
    assert_eq!(cache.get(&"key"), Some("value"));
    cache.remove(&"key");
    assert_eq!(cache.get(&"key"), None);
}

#[test]
fn test_cache_clear() {
    let cache = TtlCache::new(Duration::from_secs(60));
    cache.insert("a", "1");
    cache.insert("b", "2");
    cache.clear();
    assert_eq!(cache.get(&"a"), None);
    assert_eq!(cache.get(&"b"), None);
}

#[r2e_core::test]
async fn test_in_memory_store() {
    let store = InMemoryStore::new();
    store
        .set("k1", Bytes::from("v1"), Duration::from_secs(60))
        .await;
    assert_eq!(store.get("k1").await, Some(Bytes::from("v1")));

    store.remove("k1").await;
    assert_eq!(store.get("k1").await, None);
}

#[r2e_core::test]
async fn test_in_memory_store_prefix_removal() {
    let store = InMemoryStore::new();
    store
        .set("users:1", Bytes::from("a"), Duration::from_secs(60))
        .await;
    store
        .set("users:2", Bytes::from("b"), Duration::from_secs(60))
        .await;
    store
        .set("posts:1", Bytes::from("c"), Duration::from_secs(60))
        .await;

    store.remove_by_prefix("users:").await;
    assert_eq!(store.get("users:1").await, None);
    assert_eq!(store.get("users:2").await, None);
    assert_eq!(store.get("posts:1").await, Some(Bytes::from("c")));
}

#[test]
fn evict_expired_drops_expired_entries_without_a_read() {
    // A zero TTL makes every entry expired as soon as it is inserted.
    let cache = TtlCache::new(Duration::ZERO);
    cache.insert("a", 1);
    cache.insert("b", 2);
    assert_eq!(cache.entry_count(), 2);

    cache.evict_expired();
    assert_eq!(cache.entry_count(), 0);
}

#[test]
fn evict_expired_keeps_live_entries() {
    let cache = TtlCache::new(Duration::from_secs(3600));
    cache.insert("a", 1);
    cache.insert("b", 2);

    cache.evict_expired();
    assert_eq!(cache.entry_count(), 2);
    assert_eq!(cache.get(&"a"), Some(1));
}

#[test]
fn in_memory_store_sync_fast_paths_round_trip() {
    let store = InMemoryStore::new();
    assert_eq!(store.try_get_sync("missing"), Some(None));

    assert!(store
        .try_set_sync("users:1", Bytes::from_static(b"alice"), Duration::from_secs(60))
        .is_ok());
    assert!(store
        .try_set_sync("posts:1", Bytes::from_static(b"hello"), Duration::from_secs(60))
        .is_ok());
    assert_eq!(
        store.try_get_sync("users:1"),
        Some(Some(Bytes::from_static(b"alice")))
    );

    // Updating an existing key works in place.
    assert!(store
        .try_set_sync("users:1", Bytes::from_static(b"alice-v2"), Duration::from_secs(60))
        .is_ok());
    assert_eq!(
        store.try_get_sync("users:1"),
        Some(Some(Bytes::from_static(b"alice-v2")))
    );

    assert!(store.try_remove_by_prefix_sync("users:"));
    assert_eq!(store.try_get_sync("users:1"), Some(None));
    assert_eq!(
        store.try_get_sync("posts:1"),
        Some(Some(Bytes::from_static(b"hello")))
    );

    assert!(store.try_remove_sync("posts:1"));
    assert_eq!(store.try_get_sync("posts:1"), Some(None));
}

#[test]
fn in_memory_store_enforces_max_entries_bound() {
    let store = InMemoryStore::with_max_entries(4);
    for i in 0..20 {
        let key = format!("k-{i}");
        assert!(store
            .try_set_sync(&key, Bytes::from(key.clone()), Duration::from_secs(60))
            .is_ok());
        assert!(
            store.entry_count() <= 4,
            "store size {} exceeded max_entries 4",
            store.entry_count()
        );
    }
}

#[test]
fn in_memory_store_evicts_expired_before_live_on_capacity() {
    let store = InMemoryStore::with_max_entries(2);
    // Insert two already-expired entries (TTL = 0).
    assert!(store
        .try_set_sync("exp1", Bytes::from_static(b"1"), Duration::ZERO)
        .is_ok());
    assert!(store
        .try_set_sync("exp2", Bytes::from_static(b"2"), Duration::ZERO)
        .is_ok());
    // Next insert should sweep the expired entries instead of evicting live ones.
    assert!(store
        .try_set_sync("live1", Bytes::from_static(b"a"), Duration::from_secs(60))
        .is_ok());
    assert!(store
        .try_set_sync("live2", Bytes::from_static(b"b"), Duration::from_secs(60))
        .is_ok());
    assert_eq!(store.entry_count(), 2);
    assert_eq!(
        store.try_get_sync("live1"),
        Some(Some(Bytes::from_static(b"a")))
    );
    assert_eq!(
        store.try_get_sync("live2"),
        Some(Some(Bytes::from_static(b"b")))
    );
}

#[test]
fn in_memory_store_zero_capacity_stores_nothing() {
    let store = InMemoryStore::with_max_entries(0);
    assert!(store
        .try_set_sync("k", Bytes::from_static(b"v"), Duration::from_secs(60))
        .is_ok());
    assert_eq!(store.entry_count(), 0);
    assert_eq!(store.try_get_sync("k"), Some(None));
}
