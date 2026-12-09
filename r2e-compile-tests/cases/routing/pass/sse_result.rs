//! `#[sse]` may return `Result<S, E>` to refuse before the stream opens
//! (#1508): `E` is `HttpError`, or an envelope whose projection the route's
//! own rejections then go through; `Result` may be fully qualified and the
//! method sync.

use futures_core::Stream;
use r2e::prelude::*;
use r2e::web::sse::{SseBroadcaster, SseSubscription};
use std::convert::Infallible;

#[derive(Debug, ApiError)]
pub enum ApiEnvelope {
    #[error(status = NOT_FOUND, message = "no such run: {0}")]
    Missing(u64),
    #[error(rejection)]
    Rejected(Rejection),
}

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
    ) -> Result<impl Stream<Item = Result<SseEvent, Infallible>>, HttpError> {
        if id == 0 {
            return Err(HttpError::not_found("no such run"));
        }
        Ok(self.bus.subscribe())
    }

    #[sse("/{id}/enveloped", keep_alive = false)]
    async fn enveloped(
        &self,
        Path(id): Path<u64>,
    ) -> Result<impl Stream<Item = Result<SseEvent, Infallible>>, ApiEnvelope> {
        if id == 0 {
            return Err(ApiEnvelope::Missing(id));
        }
        Ok(self.bus.subscribe())
    }

    #[sse("/sync")]
    fn sync(&self) -> ::core::result::Result<SseSubscription, HttpError> {
        Ok(self.bus.subscribe())
    }
}

fn main() {}
