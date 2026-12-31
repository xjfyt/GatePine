use super::{Accounts, Authorize, Decision, Finish, io};

// Replace the two stubs with a shared, bounded async client. Do not log tokens.
pub(super) struct Company;

impl Accounts for Company {
    async fn authenticate_and_reserve(&self, _request: &Authorize) -> io::Result<Decision> {
        // Authenticate the bearer. Persist the account and hold by request_id
        // before allowing. Give abandoned holds a reconciliation deadline.
        Err(io::ErrorKind::NotConnected.into())
    }

    async fn settle(&self, _report: Finish) -> io::Result<()> {
        // Match the original request_id and scope. Commit once, including on
        // retries. Return Ok only after durability. Missing usage is unknown.
        Err(io::ErrorKind::NotConnected.into())
    }
}
