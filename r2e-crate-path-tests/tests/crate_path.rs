//! The test side of the #1491 shape: here the facade IS in scope (it is a
//! dev-dependency), next to the `r2e-core` normal dependency. The macros still
//! resolve to `::r2e_core` (a normal dependency wins) and that must compile
//! alongside code written against `r2e::prelude`.

use r2e::prelude::*;

#[controller(path = "/probe")]
struct ProbeController;

#[routes]
impl ProbeController {
    #[get("/{id}")]
    async fn get(&self, Path(id): Path<u64>) -> String {
        id.to_string()
    }
}

#[r2e::test]
async fn controllers_register() {
    let router = AppBuilder::new()
        .build_state()
        .await
        .register_controller::<ProbeController>()
        .build();
    let _ = router;
    // The lib's controller type is reachable from a facade-using target.
    let _ = std::any::type_name::<r2e_crate_path_tests::ItemController>();
}
