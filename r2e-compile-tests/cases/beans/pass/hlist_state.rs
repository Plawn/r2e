//! The application state is inferred from the provision list: build_state()
//! takes no type arguments, beans are read back by type, and a controller's
//! #[inject] deps are checked against the state at register_controller.

use r2e::prelude::*;
use r2e::BeanAccess;

#[derive(Clone)]
pub struct MyService;

#[controller(path = "/api")]
pub struct ApiController {
    #[inject]
    service: MyService,
    #[inject]
    count: u32,
}

#[routes]
impl ApiController {
    #[get("/")]
    async fn index(&self) -> &'static str {
        let _ = (&self.service, self.count);
        "ok"
    }
}

async fn _assemble() {
    // The full block contains the counter. MyService is in the short tail.
    let app = AppBuilder::new()
        .provide(MyService)
        .provide(0u8)
        .provide(0u16)
        .provide(0u32)
        .provide(0u64)
        .provide(0i8)
        .provide(0i16)
        .provide(0i32)
        .provide(0i64)
        .build_state()
        .await;
    let _service: MyService = app.state().get::<MyService>();
    let _app = app.register_controller::<ApiController>();
}

fn main() {}
