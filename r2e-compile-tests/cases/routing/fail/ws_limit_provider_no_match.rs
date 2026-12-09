//! A size limit provider parameter `&T` borrows the route's parameter of type
//! `T`: the route must have one (#1505).

use r2e::prelude::*;
use r2e::web::ws::WsStream;

#[controller(path = "/ws")]
pub struct ChatController;

#[routes]
impl ChatController {
    fn room_limit(&self, Path(room): &Path<u64>) -> usize {
        *room as usize
    }

    #[ws("/rooms/{room}", max_message_size = "room_limit")]
    async fn room(&self, Path(_room): Path<String>, _ws: WsStream) {}
}

fn main() {}
