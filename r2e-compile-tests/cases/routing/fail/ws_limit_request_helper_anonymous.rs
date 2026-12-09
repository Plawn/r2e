//! A `#[request_helper]` lives on the request façade, which an `#[anonymous]`
//! route does not build: it cannot provide that route's size limit (#1505).

use r2e::prelude::*;
use r2e::r2e_security::AuthenticatedUser;
use r2e::web::ws::WsStream;
use r2e::Identity;

#[controller(path = "/ws")]
pub struct ChatController {
    #[inject(identity)]
    user: AuthenticatedUser,
}

#[routes]
impl ChatController {
    #[request_helper]
    fn user_limit(&self) -> usize {
        self.user.sub().len() * 1024
    }

    #[ws("/lobby", max_message_size = "user_limit")]
    #[anonymous]
    async fn lobby(&self, _ws: WsStream) {}
}

fn main() {}
