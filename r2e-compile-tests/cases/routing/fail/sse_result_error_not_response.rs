//! An `#[sse]` method returning `Result<S, E>` answers `Err(e)` as `e`'s own
//! response: `E` must implement `IntoResponse` (#1508).

use futures_core::Stream;
use r2e::prelude::*;
use r2e::web::sse::SseBroadcaster;
use std::convert::Infallible;

#[derive(Debug)]
pub struct NotARun;

#[controller(path = "/runs")]
pub struct RunsController {
    #[inject]
    bus: SseBroadcaster,
}

#[routes]
impl RunsController {
    #[sse("/{id}/events")]
    async fn events(
        &self,
        Path(id): Path<u64>,
    ) -> Result<impl Stream<Item = Result<SseEvent, Infallible>>, NotARun> {
        if id == 0 {
            return Err(NotARun);
        }
        Ok(self.bus.subscribe())
    }
}

fn main() {}
