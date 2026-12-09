//! The test side of the #1648 shape: here `r2e-openfga` IS in scope (a
//! dev-dependency) next to the facade. `model!` called through the direct
//! path must expand against that path, and the lib's facade-path expansion
//! must be usable from here.

r2e_openfga::model!(pub mod authz = inline r#"
model
  schema 1.1

type user

type document
  relations
    define viewer: [user]
"#);

#[test]
fn both_paths_expand() {
    assert_eq!(authz::document::id("a").to_string(), "document:a");
    let (_, object, model) = r2e_crate_path_openfga_tests::viewer_check();
    assert_eq!(object.to_string(), "document:readme");
    assert_eq!(model, authz::MODEL);
}
