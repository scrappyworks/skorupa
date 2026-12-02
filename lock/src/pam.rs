//! Policy for qualifying a Linux-PAM adapter. Does not call PAM itself.

mod conversation;
pub use conversation::{Conversation, Message, Response};

mod transaction;
pub use transaction::{Backend, OperationError, Rejection, Transaction, check};

mod worker;
pub use worker::{WorkerOutcome, check_request};
