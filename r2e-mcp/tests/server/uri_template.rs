//! The RFC 6570 reverse matcher behind resource templates, driven directly:
//! parse errors, the duplicate-detection shape, the operator prefixes that
//! end the previous expansion, and the capture rules of every operator.

use r2e_mcp::UriTemplate;

fn template(raw: &str) -> UriTemplate {
    UriTemplate::parse(raw).unwrap_or_else(|e| panic!("`{raw}`: {e}"))
}

/// The captures of `uri` against `raw`, as sorted `(name, value)` pairs.
fn captures(raw: &str, uri: &str) -> Option<Vec<(String, String)>> {
    template(raw).captures(uri).map(|map| map.into_iter().collect())
}

fn pairs(expected: &[(&str, &str)]) -> Option<Vec<(String, String)>> {
    Some(
        expected
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
    )
}

// ── Parsing ────────────────────────────────────────────────────────────────

#[test]
fn empty_and_nested_expressions_are_rejected_as_such() {
    for raw in ["r2e://{}", "r2e://{a{b}"] {
        assert_eq!(
            UriTemplate::parse(raw).unwrap_err(),
            "empty or nested expression",
            "`{raw}`"
        );
    }
}

#[test]
fn variable_names_must_be_non_empty_and_well_formed() {
    for raw in ["r2e://{:3}", "r2e://{a-b}", "r2e://{?a b}"] {
        let err = UriTemplate::parse(raw).unwrap_err();
        assert!(err.starts_with("invalid variable"), "`{raw}`: {err}");
    }
    // Modifiers are stripped before the name is checked.
    assert!(UriTemplate::parse("r2e://{a.b_1:3}{/list*}").is_ok());
}

// ── Shape ──────────────────────────────────────────────────────────────────

#[test]
fn named_forms_are_shaped_by_their_names_positional_ones_by_arity() {
    // Positional: the names are erased.
    assert_eq!(template("r2e://{a}").shape(), template("r2e://{b}").shape());
    assert_eq!(template("r2e://{/a,b}").shape(), "r2e://{/2}");
    // Named: the names are on the wire, so they are part of the shape.
    for operator in [';', '?', '&'] {
        let a = template(&format!("r2e://x{{{operator}b,a}}"));
        let b = template(&format!("r2e://x{{{operator}c}}"));
        assert_eq!(a.shape(), format!("r2e://x{{{operator}a,b}}"));
        assert_ne!(a.shape(), b.shape(), "`{operator}`");
    }
}

// ── The next expression's prefix ends the expansion ────────────────────────

#[test]
fn an_operator_prefix_ends_the_previous_reserved_expansion() {
    assert_eq!(
        captures("r2e://{+p}{#f}", "r2e://a/b#frag"),
        pairs(&[("f", "frag"), ("p", "a/b")])
    );
    assert_eq!(
        captures("r2e://{+p}{?q}", "r2e://a/b?q=1"),
        pairs(&[("p", "a/b"), ("q", "1")])
    );
    assert_eq!(
        captures("r2e://{+p}{&q}", "r2e://a/b&q=1"),
        pairs(&[("p", "a/b"), ("q", "1")])
    );
    assert_eq!(
        captures("r2e://{+p}{;q}", "r2e://a/b;q=1"),
        pairs(&[("p", "a/b"), ("q", "1")])
    );
}

#[test]
fn a_dot_prefix_ends_the_previous_simple_expansion() {
    // `.` is unreserved: only the prefix of `{.e}` splits `file.txt`.
    assert_eq!(
        captures("r2e://{name}{.e}", "r2e://file.txt"),
        pairs(&[("e", "txt"), ("name", "file")])
    );
}

#[test]
fn a_prefix_past_the_window_is_no_match() {
    // `{id}` cannot span `/`, so the `?` of `{?q}` is out of its reach.
    assert_eq!(captures("r2e://{id}{?q}", "r2e://a/b?q=1"), None);
}

// ── Capture per operator ───────────────────────────────────────────────────

#[test]
fn a_single_simple_variable_keeps_its_commas() {
    assert_eq!(captures("r2e://{a}", "r2e://1,2"), pairs(&[("a", "1,2")]));
}

#[test]
fn a_simple_list_needs_exactly_one_value_per_variable() {
    assert_eq!(
        captures("r2e://{a,b}", "r2e://1,2"),
        pairs(&[("a", "1"), ("b", "2")])
    );
    assert_eq!(captures("r2e://{a,b}", "r2e://1"), None);
    assert_eq!(captures("r2e://{a,b}", "r2e://1,2,3"), None);
}

#[test]
fn fragment_expansion_captures_after_the_hash() {
    assert_eq!(
        captures("r2e://x{#f}", "r2e://x#a/b"),
        pairs(&[("f", "a/b")])
    );
}

#[test]
fn path_segment_expansion_captures_each_segment() {
    assert_eq!(
        captures("r2e://x{/a,b}", "r2e://x/1/2"),
        pairs(&[("a", "1"), ("b", "2")])
    );
    // Trailing undefined variables expand to nothing.
    assert_eq!(
        captures("r2e://x{/a,b}", "r2e://x/1"),
        pairs(&[("a", "1"), ("b", "")])
    );
    // More segments than variables: no match.
    assert_eq!(captures("r2e://x{/a}", "r2e://x/1/2"), None);
}

#[test]
fn label_expansion_is_optional_but_needs_its_dot() {
    assert_eq!(captures("r2e://f{.e}", "r2e://f.txt"), pairs(&[("e", "txt")]));
    // Undefined: expands to nothing.
    assert_eq!(captures("r2e://f{.e}", "r2e://f"), pairs(&[("e", "")]));
    // Something that does not start with the separator is not an expansion.
    assert_eq!(captures("r2e://f{.e}", "r2e://ftxt"), None);
}

#[test]
fn path_parameter_and_continuation_expansions_capture_named_pairs() {
    assert_eq!(captures("r2e://x{;a}", "r2e://x;a=1"), pairs(&[("a", "1")]));
    assert_eq!(captures("r2e://x{&a}", "r2e://x&a=1"), pairs(&[("a", "1")]));
}
