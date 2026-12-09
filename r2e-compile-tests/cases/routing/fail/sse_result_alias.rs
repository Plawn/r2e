//! `#[sse]` recognises `Result<S, E>` from the tokens of the signature: an
//! alias of `Result` is not resolved, so the route takes it for a stream type
//! (#1508). Spell `Result<S, E>` out.

use r2e::prelude::*;
use r2e::web::sse::{SseBroadcaster, SseSubscription};

type MyResult<S> = Result<S, HttpError>;

#[controller(path = "/runs")]
pub struct RunsController {
    #[inject]
    bus: SseBroadcaster,
}

#[routes]
impl RunsController {
    #[sse("/events")]
    async fn events(&self) -> MyResult<SseSubscription> {
        Ok(self.bus.subscribe())
    }
}

fn main() {}
