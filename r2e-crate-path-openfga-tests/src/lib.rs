//! `model!` expanded in a lib that reaches OpenFGA through the facade only,
//! while `r2e-openfga` is a dev-dependency (#1648). The generated code must
//! name the runtime through the facade (`$crate`), never `::r2e_openfga`,
//! which this target cannot see. See `Cargo.toml` for the shape.

use r2e::r2e_openfga::{DirectlyAssignable, FgaCheck, FgaObject, FgaObjectBuilder};

r2e::r2e_openfga::model!(pub mod authz = inline r#"
model
  schema 1.1

type user

type document
  relations
    define viewer: [user]
"#);

fn assignable<S, R: DirectlyAssignable<S>>() {}

/// Touches the generated relation const, object constructor, `FgaType` and
/// `DirectlyAssignable` impls and model JSON, so every path the macro emits
/// is resolved in this target.
pub fn viewer_check() -> (
    FgaObjectBuilder,
    FgaObject<authz::document::Ty>,
    &'static str,
) {
    assignable::<authz::user::Ty, authz::document::Viewer>();
    (
        FgaCheck::has(authz::document::viewer),
        authz::document::id("readme"),
        authz::MODEL,
    )
}
