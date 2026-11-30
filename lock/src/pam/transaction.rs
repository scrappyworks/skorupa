use skorupa_protocol::password::Password;
use std::ffi::{OsStr, OsString};

use super::Conversation;

/// Secret-free categories the native adapter maps from PAM status codes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationError {
    Denied,
    Unavailable,
}

/// A non-accepting result. Infrastructure failure is not a policy denial.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rejection {
    Start,
    Authentication(OperationError),
    AuthenticationUser,
    AuthenticationUserRead(OperationError),
    Conversation,
    Account(OperationError),
    AccountUser,
    AccountUserRead(OperationError),
    End,
}

/// Starts a PAM transaction with trusted service and user configuration.
pub trait Backend {
    type Started<'a>: Transaction
    where
        Self: 'a;

    /// Register the conversation, then start the native transaction. Consult
    /// it before handing out the password; report successful handoff and
    /// latch all conversion and delivery errors. A failed start has no
    /// transaction for the caller to end.
    ///
    /// # Errors
    /// Returns a secret-free category from the PAM start status.
    fn start<'a>(
        &'a mut self,
        service: &OsStr,
        user: &OsStr,
        conversation: &'a Conversation,
        password: Password<'a>,
    ) -> Result<Self::Started<'a>, OperationError>;
}

/// One PAM handle. A native implementation must also clean up on drop if not ended.
pub trait Transaction {
    /// Run only `pam_authenticate`, once. Do not finalize the transaction on
    /// this path, including on error: teardown must run after this call returns
    /// and the password response phase has closed.
    ///
    /// # Errors
    /// Returns the mapped authentication status.
    fn authenticate(&mut self) -> Result<(), OperationError>;

    /// Read `PAM_USER` without prompting or lossy conversion.
    ///
    /// # Errors
    /// Returns the mapped item access status, not a policy denial.
    fn user(&self) -> Result<Option<OsString>, OperationError>;

    /// Run `pam_acct_mgmt` once. Do not change expired passwords.
    ///
    /// # Errors
    /// Returns the mapped account status. Password expiry is not success.
    fn account(&mut self) -> Result<(), OperationError>;

    /// Call `pam_end` once with the last PAM operation status. Keep the
    /// conversation alive until it returns.
    ///
    /// # Errors
    /// Returns the mapped finalization status.
    fn end(self) -> Result<(), OperationError>;
}

/// Runs the transaction policy, not transport admission. Invoke only after a
/// valid request and EOF, with service and user from trusted configuration.
///
/// # Errors
/// Returns a secret-free rejection if any required operation, identity check
/// or conversation fails. A finalization error masks any earlier rejection.
pub fn check(
    backend: &mut impl Backend,
    service: &OsStr,
    user: &OsStr,
    password: Password<'_>,
) -> Result<(), Rejection> {
    let conversation = Conversation::default();
    let mut transaction = backend
        .start(service, user, &conversation, password)
        .map_err(|_| Rejection::Start)?;
    let decision = check_started(&mut transaction, user, &conversation);
    transaction.end().map_err(|_| Rejection::End)?;
    if conversation.failed() {
        return Err(Rejection::Conversation);
    }
    decision?;
    if !conversation.permits_acceptance() {
        return Err(Rejection::Conversation);
    }
    Ok(())
}

fn check_started(
    transaction: &mut impl Transaction,
    user: &OsStr,
    conversation: &Conversation,
) -> Result<(), Rejection> {
    let Some(authentication) = conversation.begin_authentication() else {
        return Err(Rejection::Conversation);
    };
    transaction
        .authenticate()
        .map_err(Rejection::Authentication)?;
    let valid_conversation = authentication.complete();
    if transaction
        .user()
        .map_err(Rejection::AuthenticationUserRead)?
        .as_deref()
        != Some(user)
    {
        return Err(Rejection::AuthenticationUser);
    }
    if !valid_conversation || !conversation.permits_acceptance() {
        return Err(Rejection::Conversation);
    }
    transaction.account().map_err(Rejection::Account)?;
    if transaction
        .user()
        .map_err(Rejection::AccountUserRead)?
        .as_deref()
        != Some(user)
    {
        return Err(Rejection::AccountUser);
    }
    Ok(())
}

#[cfg(test)]
#[path = "transaction_tests.rs"]
mod tests;
