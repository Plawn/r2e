//! Provider parameters are matched to the route's by type: two route
//! parameters of the same type leave the borrow ambiguous (#1505).

use r2e::prelude::*;
use r2e::web::ws::WsStream;

type Page = std::collections::HashMap<String, String>;

#[controller(path = "/ws")]
pub struct ChatController;

#[routes]
impl ChatController {
    fn room_limit(&self, Query(page): &Query<Page>) -> usize {
        page.len() * 1024
    }

    #[ws("/rooms", max_message_size = "room_limit")]
    async fn room(&self, Query(_a): Query<Page>, Query(_b): Query<Page>, _ws: WsStream) {}
}

fn main() {}
