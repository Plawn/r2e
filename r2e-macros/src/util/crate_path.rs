//! Crate-path resolution: which path (`::r2e`, `::r2e_core`,
//! `::r2e::r2e_mcp`, `::r2e_mcp`, …) the generated code names R2E through.
//!
//! # Resolution rule
//!
//! Every path has two candidates: the facade re-export (`r2e`, plus a module
//! suffix for a subcrate) and the crate itself (`r2e-core`, `r2e-mcp`, …).
//! `proc_macro_crate::crate_name` finds a candidate in `[dependencies]` **and**
//! `[dev-dependencies]` alike, and a proc macro cannot tell whether it is
//! expanding the lib (dev-dependencies absent) or a test target (present). So:
//!
//! 1. **A candidate declared under `[dependencies]`** (or a target-specific
//!    `[target.'…'.dependencies]`) **wins.** A normal dependency is visible to
//!    every target of the crate, the lib included, so this path is correct
//!    whichever target is expanding. Between two normal candidates:
//!    - for `r2e_core` the facade wins (`::r2e`, as always);
//!    - for a subcrate the crate itself wins (`::r2e_mcp` over
//!      `::r2e::r2e_mcp`): the facade's re-export only exists when the facade
//!      enables that feature, a direct dependency always exists.
//! 2. **Otherwise** — the candidates are dev-dependencies only, the crate
//!    being compiled is a candidate itself, or the manifest cannot be read —
//!    the first candidate found in the historical order (facade first) wins.
//!    A crate whose macros only expand in its tests resolves exactly as
//!    before.
//!
//! Hence `r2e-core` in `[dependencies]` with the facade in
//! `[dev-dependencies]` resolves to `::r2e_core` in the lib and in the tests
//! (#1491), instead of a `::r2e` the lib cannot see.
//!
//! What still fails: the facade *without* a subcrate's feature as the only
//! normal candidate, and that subcrate a dev-dependency (or absent): the
//! path is `::r2e::r2e_mcp`, which the disabled feature compiles out. The
//! macro cannot see which features the facade was built with (feature
//! unification may enable it from elsewhere), so it does not guess: enable
//! the feature on the facade, or declare the subcrate under `[dependencies]`.
//!
//! # Caching
//!
//! `proc_macro_crate::crate_name` re-parses `Cargo.toml` on every call, so
//! each path is resolved once per process. We cache the rendered `String`
//! (not a `TokenStream`, which is `!Send + !Sync` in the real proc-macro
//! backend) and re-parse it on each hit. The parse is a few tokens; the
//! avoided Cargo.toml walk is the win.

use std::collections::HashSet;
use std::sync::OnceLock;

use proc_macro2::TokenStream;
use proc_macro_crate::{crate_name, FoundCrate};

/// `(candidate_crate_name, suffix_within_that_crate)`, in the historical
/// order (facade first). `suffix` is appended after `crate` / `::<name>` when
/// non-empty, so the facade crate (`r2e`) can re-export subcrates under a
/// module path.
type Candidate = (&'static str, &'static str);

fn render_found(found: &FoundCrate, suffix: &str) -> String {
    match found {
        FoundCrate::Itself => {
            if suffix.is_empty() {
                "crate".to_string()
            } else {
                format!("crate::{}", suffix)
            }
        }
        FoundCrate::Name(name) => {
            if suffix.is_empty() {
                format!("::{}", name)
            } else {
                format!("::{}::{}", name, suffix)
            }
        }
    }
}

/// The keys of the consuming crate's normal dependency tables, `-` replaced
/// by `_` — the same form `FoundCrate::Name` carries, so a renamed
/// dependency (`foo = { package = "r2e" }`) matches by its local name.
/// `None` when the manifest cannot be read: every candidate is then unranked
/// and rule 2 (historical order) applies.
fn normal_dependencies() -> Option<&'static HashSet<String>> {
    static DEPS: OnceLock<Option<HashSet<String>>> = OnceLock::new();
    DEPS.get_or_init(|| {
        let dir = std::env::var_os("CARGO_MANIFEST_DIR")?;
        let text = std::fs::read_to_string(std::path::Path::new(&dir).join("Cargo.toml")).ok()?;
        let doc = text.parse::<toml_edit::DocumentMut>().ok()?;
        let mut keys = HashSet::new();
        let mut collect = |table: Option<&toml_edit::Item>| {
            if let Some(table) = table.and_then(toml_edit::Item::as_table_like) {
                keys.extend(table.iter().map(|(key, _)| key.replace('-', "_")));
            }
        };
        collect(doc.get("dependencies"));
        if let Some(targets) = doc.get("target").and_then(toml_edit::Item::as_table_like) {
            for (_, target) in targets.iter() {
                collect(target.get("dependencies"));
            }
        }
        Some(keys)
    })
    .as_ref()
}

/// Whether `found` is a normal (non-dev) dependency of the consuming crate.
/// `Itself` is never ranked: the crate's own name means `crate` in its lib
/// and doctests but `::<name>` in its integration tests, so it keeps the
/// historical order.
fn is_normal(found: &FoundCrate) -> bool {
    match found {
        FoundCrate::Itself => false,
        FoundCrate::Name(name) => normal_dependencies().is_some_and(|deps| deps.contains(name)),
    }
}

/// Apply the module-level resolution rule. `direct_first` ranks the last
/// candidate (the subcrate itself) before the facade among normal
/// dependencies.
fn resolve(candidates: &[Candidate], direct_first: bool, fallback: &str) -> String {
    let found: Vec<(FoundCrate, &str)> = candidates
        .iter()
        .filter_map(|(name, suffix)| crate_name(name).ok().map(|f| (f, *suffix)))
        .collect();
    let mut normal = found.iter().filter(|(f, _)| is_normal(f));
    let preferred = if direct_first {
        normal.next_back()
    } else {
        normal.next()
    };
    preferred
        .or_else(|| found.first())
        .map(|(f, suffix)| render_found(f, suffix))
        .unwrap_or_else(|| fallback.to_string())
}

fn resolve_cached(
    cache: &'static OnceLock<String>,
    candidates: &[Candidate],
    direct_first: bool,
    fallback: &str,
) -> TokenStream {
    cache
        .get_or_init(|| resolve(candidates, direct_first, fallback))
        .parse()
        .expect("r2e-macros: cached crate path must be valid Rust")
}

/// A subcrate re-exported by the facade under `facade_module`.
fn subcrate(
    cache: &'static OnceLock<String>,
    facade_module: &'static str,
    crate_name: &'static str,
) -> TokenStream {
    resolve_cached(
        cache,
        &[("r2e", facade_module), (crate_name, "")],
        true,
        &format!("::{facade_module}"),
    )
}

/// Returns the token stream for accessing `r2e_core` types.
///
/// `::r2e` when the facade is the dependency, `::r2e_core` otherwise (see the
/// module docs for the dependency-section rule).
pub fn r2e_core_path() -> TokenStream {
    static CACHE: OnceLock<String> = OnceLock::new();
    resolve_cached(&CACHE, &[("r2e", ""), ("r2e-core", "")], false, "::r2e_core")
}

/// Returns the token stream for accessing `r2e_security` types.
pub fn r2e_security_path() -> TokenStream {
    static CACHE: OnceLock<String> = OnceLock::new();
    subcrate(&CACHE, "r2e_security", "r2e-security")
}

/// Returns the token stream for accessing `r2e_events` types.
pub fn r2e_events_path() -> TokenStream {
    static CACHE: OnceLock<String> = OnceLock::new();
    subcrate(&CACHE, "r2e_events", "r2e-events")
}

/// Returns the token stream for accessing `r2e_scheduler` types.
pub fn r2e_scheduler_path() -> TokenStream {
    static CACHE: OnceLock<String> = OnceLock::new();
    subcrate(&CACHE, "r2e_scheduler", "r2e-scheduler")
}

/// Returns the token stream for accessing `r2e_grpc` types.
pub fn r2e_grpc_path() -> TokenStream {
    static CACHE: OnceLock<String> = OnceLock::new();
    subcrate(&CACHE, "r2e_grpc", "r2e-grpc")
}

/// Returns the token stream for accessing `r2e_mcp` types.
pub fn r2e_mcp_path() -> TokenStream {
    static CACHE: OnceLock<String> = OnceLock::new();
    subcrate(&CACHE, "r2e_mcp", "r2e-mcp")
}

/// Returns the token stream for accessing `r2e_test` types.
///
/// `r2e-test` is a dev-dependency of the user's crate (it is not re-exported
/// by the `r2e` facade).
pub fn r2e_test_path() -> TokenStream {
    static CACHE: OnceLock<String> = OnceLock::new();
    resolve_cached(&CACHE, &[("r2e-test", "")], false, "::r2e_test")
}

/// Returns the token stream for accessing `r2e_executor` types.
pub fn r2e_executor_path() -> TokenStream {
    static CACHE: OnceLock<String> = OnceLock::new();
    subcrate(&CACHE, "r2e_executor", "r2e-executor")
}
