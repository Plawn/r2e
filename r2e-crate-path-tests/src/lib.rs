//! Macros expanded in a lib that depends on `r2e-core` / `r2e-security`
//! while the facade `r2e` is only a dev-dependency (#1491).
//!
//! Every path the macros emit here must name `::r2e_core` (core types) and
//! `::r2e_security` (the `#[roles]` guard), never `::r2e`, which this target
//! cannot see. See `Cargo.toml` for the shape and
//! `r2e-macros/src/util/crate_path.rs` for the rule.

use r2e_core::prelude::*;
use r2e_security::AuthenticatedUser;

/// A controller with a path extractor (core paths) and a `#[roles]` guard
/// (the `r2e_security` path).
#[controller(path = "/items")]
pub struct ItemController {
    #[inject(identity)]
    user: AuthenticatedUser,
}

#[routes]
impl ItemController {
    #[get("/{id}")]
    #[roles("reader")]
    async fn get(&self, Path(id): Path<u64>) -> String {
        format!("{}:{id}", self.user.sub())
    }
}
