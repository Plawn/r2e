//! `#[ws("/path", max_message_size = .., max_frame_size = ..)]`: each limit is
//! a `usize` expression or the name of a plain `&self -> usize` method, and
//! both combine with `protocols`. A method may also borrow the route's own
//! parameters, matched by type (#1505).

use r2e::prelude::*;
use r2e::web::ws::WsStream;

const VOICE_FRAME: usize = 64 * 1024;

type Page = std::collections::HashMap<String, String>;

#[controller(path = "/ws")]
pub struct ChatController {
    #[config("collab.max-message-size")]
    max_message_size: usize,
}

#[routes]
impl ChatController {
    fn message_limit(&self) -> usize {
        self.max_message_size
    }

    #[ws("/voice", max_message_size = VOICE_FRAME, max_frame_size = 64 * 1024)]
    async fn voice(&self, _ws: WsStream) {}

    #[ws("/collab", protocols = ["collab.v1"], max_message_size = "message_limit")]
    async fn collab(&self, _ws: WsStream) {}

    #[ws("/frames", max_frame_size = "message_limit")]
    async fn frames(&self, _ws: WsStream) {}

    fn room_limit(&self, Query(_page): &Query<Page>, Path(room): &Path<String>) -> usize {
        self.max_message_size.min(room.len() * 1024)
    }

    #[ws("/rooms/{room}", max_message_size = "room_limit", max_frame_size = "room_limit")]
    async fn room(&self, Path(_room): Path<String>, Query(_page): Query<Page>, _ws: WsStream) {}
}

fn main() {}
