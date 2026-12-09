//! A size limit provider runs before the upgrade: it cannot borrow the
//! socket, which does not exist yet (#1505).

use r2e::prelude::*;
use r2e::web::ws::WsStream;

#[controller(path = "/ws")]
pub struct ChatController;

#[routes]
impl ChatController {
    fn socket_limit(&self, _ws: &WsStream) -> usize {
        1024
    }

    #[ws("/chat", max_message_size = "socket_limit")]
    async fn chat(&self, _ws: WsStream) {}
}

fn main() {}
