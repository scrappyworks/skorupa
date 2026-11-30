//! Policy for qualifying a Linux-PAM adapter. Does not call PAM itself.

mod conversation;
pub use conversation::{Conversation, Message, Response};
