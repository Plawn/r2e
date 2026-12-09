//! A size limit provider borrows the route's parameters: each one after
//! `&self` must be a shared reference `&T`, not an owned value (#1505).

use r2e::prelude::*;
use r2e::web::ws::WsStream;

#[controller(path = "/ws")]
pub struct ChatController;

#[routes]
impl ChatController {
    fn room_limit(&self, Path(room): Path<String>) -> usize {
        room.len() * 1024
    }

    #[ws("/rooms/{room}", max_message_size = "room_limit")]
    async fn room(&self, Path(_room): Path<String>, _ws: WsStream) {}
}

fn main() {}
