//! An alias of a stream type on `#[sse]` is a stream type: only an alias of
//! `Result` is misread (#1657). Bare, and inside a spelled-out `Result<S, E>`.

use r2e::prelude::*;
use r2e::web::sse::{SseBroadcaster, SseSubscription};

type Events = SseSubscription;

#[controller(path = "/runs")]
pub struct RunsController {
    #[inject]
    bus: SseBroadcaster,
}

#[routes]
impl RunsController {
    #[sse("/events")]
    async fn events(&self) -> Events {
        self.bus.subscribe()
    }

    #[sse("/fallible")]
    async fn fallible(&self) -> Result<Events, HttpError> {
        Ok(self.bus.subscribe())
    }
}

fn main() {}
