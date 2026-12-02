//! The PAM transaction policy and the native Linux-PAM backend.

mod conversation;
pub use conversation::{Conversation, Message, Response};

mod native;
pub use native::{LinuxPam, PAM_DIR, Started};

mod transaction;
pub use transaction::{Backend, OperationError, Rejection, Transaction, check};

mod worker;
pub use worker::{WorkerOutcome, check_request};
