//! `Audience` — the `aud` claim in either of its JWT shapes.

use r2e_core::Audience;

#[test]
fn iter_yields_the_single_value() {
    let aud = Audience::Single("api".into());
    assert_eq!(aud.iter().collect::<Vec<_>>(), ["api"]);
}

#[test]
fn iter_yields_every_value_of_an_array_in_order() {
    let aud = Audience::Multiple(vec!["api".into(), "admin".into()]);
    assert_eq!(aud.iter().collect::<Vec<_>>(), ["api", "admin"]);
}

#[test]
fn contains_matches_members_only() {
    let single = Audience::Single("api".into());
    assert!(single.contains("api"));
    assert!(!single.contains("other"));

    let many = Audience::Multiple(vec!["api".into(), "admin".into()]);
    assert!(many.contains("admin"));
    assert!(!many.contains("other"));
    assert!(!Audience::Multiple(vec![]).contains("api"));
}
