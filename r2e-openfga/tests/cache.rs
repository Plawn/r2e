use r2e_openfga::cache::{CacheKey, DecisionCache};
use std::thread::sleep;
use std::time::Duration;

#[test]
fn test_cache_get_set() {
    let cache = DecisionCache::new(60);
    let key = CacheKey::new("user:alice", "viewer", "document:1");

    assert!(cache.get(&key).is_none());

    cache.set(key.clone(), true);
    assert_eq!(cache.get(&key), Some(true));
    assert_eq!(cache.len(), 1);
}

#[test]
fn test_cache_expiration() {
    let cache = DecisionCache::new(1); // 1 second TTL
    let key = CacheKey::new("user:alice", "viewer", "document:1");

    cache.set(key.clone(), true);
    assert_eq!(cache.get(&key), Some(true));

    sleep(Duration::from_secs(2));
    assert!(cache.get(&key).is_none());
}

#[test]
fn test_invalidate_object() {
    let cache = DecisionCache::new(60);
    let key1 = CacheKey::new("user:alice", "viewer", "document:1");
    let key2 = CacheKey::new("user:bob", "editor", "document:1");
    let key3 = CacheKey::new("user:alice", "viewer", "document:2");

    cache.set(key1.clone(), true);
    cache.set(key2.clone(), true);
    cache.set(key3.clone(), true);

    cache.invalidate_object("document:1");

    assert!(cache.get(&key1).is_none());
    assert!(cache.get(&key2).is_none());
    assert_eq!(cache.get(&key3), Some(true));
    assert_eq!(cache.len(), 1);
}

#[test]
fn test_cache_max_capacity() {
    let cache = DecisionCache::with_capacity(60, 3);

    cache.set(CacheKey::new("user:a", "viewer", "doc:1"), true);
    cache.set(CacheKey::new("user:b", "viewer", "doc:2"), true);
    cache.set(CacheKey::new("user:c", "viewer", "doc:3"), true);
    assert_eq!(cache.len(), 3);

    // This should be silently dropped (cache full, no expired entries).
    cache.set(CacheKey::new("user:d", "viewer", "doc:4"), true);
    assert_eq!(cache.len(), 3);
    assert!(cache
        .get(&CacheKey::new("user:d", "viewer", "doc:4"))
        .is_none());
}

#[test]
fn test_cache_evicts_expired_before_rejecting() {
    let cache = DecisionCache::with_capacity(1, 2); // 1s TTL, max 2

    cache.set(CacheKey::new("user:a", "viewer", "doc:1"), true);
    cache.set(CacheKey::new("user:b", "viewer", "doc:2"), true);
    assert_eq!(cache.len(), 2);

    sleep(Duration::from_secs(2)); // both entries expire

    // Should succeed: expired entries are evicted first.
    cache.set(CacheKey::new("user:c", "viewer", "doc:3"), true);
    assert_eq!(
        cache.get(&CacheKey::new("user:c", "viewer", "doc:3")),
        Some(true)
    );
}

#[test]
fn test_cache_clear() {
    let cache = DecisionCache::new(60);
    cache.set(CacheKey::new("user:a", "viewer", "doc:1"), true);
    cache.set(CacheKey::new("user:b", "viewer", "doc:2"), true);
    assert_eq!(cache.len(), 2);

    cache.clear();
    assert_eq!(cache.len(), 0);
    assert!(cache.is_empty());
}

#[test]
fn test_invalidate_removes_only_that_key() {
    let cache = DecisionCache::new(60);
    let a = CacheKey::new("user:a", "viewer", "doc:1");
    let b = CacheKey::new("user:b", "viewer", "doc:1");
    cache.set(a.clone(), true);
    cache.set(b.clone(), false);

    cache.invalidate(&a);
    assert!(cache.get(&a).is_none());
    assert_eq!(cache.get(&b), Some(false));
    assert_eq!(cache.len(), 1);

    // Invalidating an absent key leaves the counter alone.
    cache.invalidate(&a);
    assert_eq!(cache.len(), 1);
}

#[test]
fn test_invalidate_user_keeps_other_users() {
    let cache = DecisionCache::new(60);
    let alice1 = CacheKey::new("user:alice", "viewer", "doc:1");
    let alice2 = CacheKey::new("user:alice", "editor", "doc:2");
    let bob = CacheKey::new("user:bob", "viewer", "doc:1");
    cache.set(alice1.clone(), true);
    cache.set(alice2.clone(), true);
    cache.set(bob.clone(), true);

    cache.invalidate_user("user:alice");
    assert!(cache.get(&alice1).is_none());
    assert!(cache.get(&alice2).is_none());
    assert_eq!(cache.get(&bob), Some(true));
    assert_eq!(cache.len(), 1);
}

#[test]
fn test_is_empty_tracks_entries() {
    let cache = DecisionCache::new(60);
    assert!(cache.is_empty());
    cache.set(CacheKey::new("user:a", "viewer", "doc:1"), true);
    assert!(!cache.is_empty());
}

#[test]
fn test_set_does_not_sweep_before_the_eviction_interval() {
    // TTL 0: every entry is expired as soon as it is written, but the
    // periodic sweep only runs once a minute — a fresh cache must not sweep
    // on each `set`.
    let cache = DecisionCache::with_capacity(0, 100);
    cache.set(CacheKey::new("user:a", "viewer", "doc:1"), true);
    cache.set(CacheKey::new("user:b", "viewer", "doc:2"), true);
    assert_eq!(cache.len(), 2);
    assert!(cache
        .get(&CacheKey::new("user:a", "viewer", "doc:1"))
        .is_none());
}
