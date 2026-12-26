//! A full block of state cannot satisfy a controller's missing dependency.
use r2e::prelude::*;

#[derive(Clone)]
struct Missing;

#[controller]
struct Consumer {
    #[inject]
    missing: Missing,
}

#[routes]
impl Consumer {
    #[get("/")]
    async fn get(&self) {}
}

async fn assemble() {
    AppBuilder::new()
        .provide(0u8)
        .provide(0u16)
        .provide(0u32)
        .provide(0u64)
        .provide(0u128)
        .provide(0usize)
        .provide(0i8)
        .provide(0i16)
        .provide(0i32)
        .provide(0i64)
        .provide(0i128)
        .provide(0isize)
        .provide(0.0f32)
        .provide(0.0f64)
        .provide(false)
        .provide('a')
        .build_state()
        .await
        .register_controller::<Consumer>();
}

fn main() {}
