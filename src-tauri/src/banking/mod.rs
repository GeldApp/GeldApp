//! Read-only native bank connector boundary. This module contains no transport,
//! credential handling, payments, or ledger integration.

mod fints;
pub use fints::FinTsConnector;
use std::{future::Future, time::Duration};

use chrono::NaiveDate;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

const RETRY_BACKOFF: [Duration; 2] = [Duration::from_millis(50), Duration::from_millis(100)];

/// Stable opaque identity assigned by a bank/provider; never derive identity from amount or merchant.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct OpaqueId(pub String);
/// Stable, opaque identity for a bank. A connector is bound to one bank and must
/// return its stable, unique ID across connector sessions. Join account data using
/// `(bank_id, account_id)` and transaction data using
/// `(bank_id, account_id, transaction_id)`.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct BankId(pub String);

pub type AccountId = OpaqueId;
pub type TransactionId = OpaqueId;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CurrencyCode(pub String);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BankAccount {
    pub id: AccountId,
    pub name: String,
    pub currency: CurrencyCode,
}

/// Signed integer minor units (for example, -1250 means -12.50 in a two-decimal currency).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BookedBalance {
    pub minor_units: i64,
    pub currency: CurrencyCode,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BankTransaction {
    pub id: TransactionId,
    pub booked_on: NaiveDate,
    /// Signed integer minor units; negative values are debits. Currency is explicit per row.
    pub amount_minor_units: i64,
    pub currency: CurrencyCode,
    pub description: String,
}

/// Inclusive `[from, through]` calendar-date range. Equal endpoints select one date.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DateRange {
    pub from: NaiveDate,
    pub through: NaiveDate,
}

impl DateRange {
    pub const fn new(from: NaiveDate, through: NaiveDate) -> Self {
        Self { from, through }
    }

    fn is_valid(self) -> bool {
        self.from <= self.through
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    AccountDiscovery,
    BookedBalance,
    TransactionHistory,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Capabilities {
    pub account_discovery: bool,
    pub booked_balance: bool,
    pub transaction_history: bool,
}

impl Capabilities {
    fn supports(self, operation: Operation) -> bool {
        match operation {
            Operation::AccountDiscovery => self.account_discovery,
            Operation::BookedBalance => self.booked_balance,
            Operation::TransactionHistory => self.transaction_history,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransientFailure {
    TransportUnavailable,
    Timeout,
}

/// Secret-free connector failures. Provider text, credentials, and response bodies are not exposed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectorError {
    UnsupportedOperation(Operation),
    InvalidDateRange,
    UnknownAccount,
    RequestFailure,
    AuthenticationFailure,
    RateLimited,
    Transient(TransientFailure),
    OtherFailure,
    Cancelled,
}

/// Static-dispatch provider contract. A connector is bound to exactly one bank;
/// `bank_id` must return its stable, unique identity across connector sessions.
/// Methods must be nonblocking and cancel-safe: dropping a read future must
/// promptly stop local work and must not leave a partially applied mutation.
/// Providers are responsible for enforcing their own finite request timeouts.
pub trait BankConnector: Send + Sync {
    fn bank_id(&self) -> &BankId;

    fn capabilities(&self) -> Capabilities;

    fn discover_accounts(
        &self,
    ) -> impl Future<Output = Result<Vec<BankAccount>, ConnectorError>> + Send + '_;

    fn booked_balance<'a>(
        &'a self,
        account_id: &'a AccountId,
    ) -> impl Future<Output = Result<BookedBalance, ConnectorError>> + Send + 'a;

    fn transaction_history<'a>(
        &'a self,
        account_id: &'a AccountId,
        range: DateRange,
    ) -> impl Future<Output = Result<Vec<BankTransaction>, ConnectorError>> + Send + 'a;
}

/// Capability-gated, bounded read client for one statically dispatched connector.
pub struct ConnectorClient<C> {
    connector: C,
    cancellation: CancellationToken,
}

impl<C: BankConnector> ConnectorClient<C> {
    pub fn new(connector: C, cancellation: CancellationToken) -> Self {
        Self {
            connector,
            cancellation,
        }
    }

    pub fn bank_id(&self) -> &BankId {
        self.connector.bank_id()
    }

    pub fn capabilities(&self) -> Capabilities {
        self.connector.capabilities()
    }

    pub async fn discover_accounts(&self) -> Result<Vec<BankAccount>, ConnectorError> {
        self.preflight(Operation::AccountDiscovery, None)?;
        run_read(&self.cancellation, || async {
            self.connector.discover_accounts().await
        })
        .await
    }

    pub async fn booked_balance(
        &self,
        account_id: &AccountId,
    ) -> Result<BookedBalance, ConnectorError> {
        self.preflight(Operation::BookedBalance, None)?;
        run_read(&self.cancellation, || async {
            self.connector.booked_balance(account_id).await
        })
        .await
    }

    pub async fn transaction_history(
        &self,
        account_id: &AccountId,
        range: DateRange,
    ) -> Result<Vec<BankTransaction>, ConnectorError> {
        self.preflight(Operation::TransactionHistory, Some(range))?;
        run_read(&self.cancellation, || async {
            self.connector.transaction_history(account_id, range).await
        })
        .await
    }

    fn preflight(
        &self,
        operation: Operation,
        range: Option<DateRange>,
    ) -> Result<(), ConnectorError> {
        // A pre-cancelled request wins before even capability/date validation.
        if self.cancellation.is_cancelled() {
            return Err(ConnectorError::Cancelled);
        }
        if !self.connector.capabilities().supports(operation) {
            return Err(ConnectorError::UnsupportedOperation(operation));
        }
        if range.is_some_and(|range| !range.is_valid()) {
            return Err(ConnectorError::InvalidDateRange);
        }
        Ok(())
    }
}

async fn run_read<T, F, Fut>(
    cancellation: &CancellationToken,
    mut operation: F,
) -> Result<T, ConnectorError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, ConnectorError>>,
{
    for delay in RETRY_BACKOFF.iter().copied() {
        let result = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(ConnectorError::Cancelled),
            result = async { operation().await } => result,
        };
        match result {
            Err(ConnectorError::Transient(_)) => {
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return Err(ConnectorError::Cancelled),
                    _ = sleep(delay) => {}
                }
            }
            result => return result,
        }
    }
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(ConnectorError::Cancelled),
        result = async { operation().await } => result,
    }
}

#[cfg(test)]
mod fixtures;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::banking::fixtures::SyntheticConnector;
    use chrono::NaiveDate;
    use std::time::Duration;
    use tokio::time::advance;
    use tokio_util::sync::CancellationToken;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 1, day).unwrap()
    }

    fn client() -> (
        ConnectorClient<SyntheticConnector>,
        SyntheticConnector,
        CancellationToken,
    ) {
        let connector = SyntheticConnector::new();
        let cancellation = CancellationToken::new();
        (
            ConnectorClient::new(connector.clone(), cancellation.clone()),
            connector,
            cancellation,
        )
    }

    #[tokio::test]
    async fn bank_identity_scopes_repeated_discovery_of_same_account_id() {
        let first = ConnectorClient::new(
            SyntheticConnector::with_bank_id(BankId("bank-a".into())),
            CancellationToken::new(),
        );
        let second = ConnectorClient::new(
            SyntheticConnector::with_bank_id(BankId("bank-b".into())),
            CancellationToken::new(),
        );

        let first_accounts = first.discover_accounts().await.unwrap();
        let second_accounts = second.discover_accounts().await.unwrap();
        assert_eq!(first_accounts[0].id, second_accounts[0].id);
        assert_eq!(first.bank_id(), &BankId("bank-a".into()));
        assert_eq!(second.bank_id(), &BankId("bank-b".into()));
        assert_eq!(first.bank_id(), &BankId("bank-a".into()));
        assert_eq!(second.bank_id(), &BankId("bank-b".into()));
    }

    #[tokio::test]
    async fn independent_reads_keep_debits_and_inclusive_date_boundaries() {
        let (client, connector, _) = client();
        let accounts = client.discover_accounts().await.unwrap();
        assert_eq!(accounts.len(), 2);
        assert_eq!(
            client
                .booked_balance(&accounts[0].id)
                .await
                .unwrap()
                .minor_units,
            12345
        );

        let history = client
            .transaction_history(&accounts[0].id, DateRange::new(date(2), date(3)))
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].booked_on, date(2));
        assert_eq!(history[1].booked_on, date(3));
        assert_eq!(history[1].amount_minor_units, -250);
        assert_eq!(connector.calls(), [1, 1, 1]);
    }

    #[tokio::test]
    async fn equal_date_range_is_valid_and_empty_history_is_success() {
        let (client, _, _) = client();
        let history = client
            .transaction_history(&OpaqueId("acct-1".into()), DateRange::new(date(5), date(5)))
            .await
            .unwrap();
        assert!(history.is_empty());
    }

    #[tokio::test]
    async fn unknown_account_and_inverted_range_are_typed_failures() {
        let (client, connector, _) = client();
        assert_eq!(
            client.booked_balance(&OpaqueId("missing".into())).await,
            Err(ConnectorError::UnknownAccount)
        );
        assert_eq!(
            client
                .transaction_history(&OpaqueId("acct-1".into()), DateRange::new(date(4), date(3)))
                .await,
            Err(ConnectorError::InvalidDateRange),
        );
        assert_eq!(connector.calls(), [0, 1, 0]);
    }

    #[tokio::test]
    async fn capability_and_cancel_preflight_never_invoke_provider() {
        let connector = SyntheticConnector::with_capabilities(Capabilities::default());
        let client = ConnectorClient::new(connector.clone(), CancellationToken::new());
        assert_eq!(
            client.discover_accounts().await,
            Err(ConnectorError::UnsupportedOperation(
                Operation::AccountDiscovery
            ))
        );
        assert_eq!(connector.calls(), [0, 0, 0]);

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let client = ConnectorClient::new(connector.clone(), cancelled);
        assert_eq!(
            client
                .transaction_history(&OpaqueId("x".into()), DateRange::new(date(3), date(2)))
                .await,
            Err(ConnectorError::Cancelled)
        );
        assert_eq!(connector.calls(), [0, 0, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn transient_failures_recover_then_exhaust_after_three_attempts() {
        let (client, connector, _) = client();
        connector.fail_next(TransientFailure::Timeout, 2);
        assert_eq!(client.discover_accounts().await.unwrap().len(), 2);
        assert_eq!(connector.calls()[0], 3);

        connector.fail_next(TransientFailure::TransportUnavailable, 3);
        assert_eq!(
            client.discover_accounts().await,
            Err(ConnectorError::Transient(
                TransientFailure::TransportUnavailable
            ))
        );
        assert_eq!(connector.calls()[0], 6);
    }

    #[tokio::test(start_paused = true)]
    async fn nonretryable_errors_return_after_one_attempt() {
        let (client, connector, _) = client();
        connector.fail_with(ConnectorError::AuthenticationFailure);
        assert_eq!(
            client.discover_accounts().await,
            Err(ConnectorError::AuthenticationFailure)
        );
        assert_eq!(connector.calls()[0], 1);
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_drops_in_flight_provider_read() {
        let (client, connector, cancellation) = client();
        connector.hang_next();
        let task = tokio::spawn(async move { client.discover_accounts().await });
        connector.wait_until_started().await;
        cancellation.cancel();
        assert_eq!(task.await.unwrap(), Err(ConnectorError::Cancelled));
        assert!(connector.in_flight_was_dropped());
        assert_eq!(connector.calls()[0], 1);
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_during_backoff_prevents_next_attempt() {
        let (client, connector, cancellation) = client();
        connector.fail_next(TransientFailure::Timeout, 1);
        let task = tokio::spawn(async move { client.discover_accounts().await });
        connector.wait_for_calls(1).await;
        tokio::task::yield_now().await;
        cancellation.cancel();
        assert_eq!(task.await.unwrap(), Err(ConnectorError::Cancelled));
        advance(Duration::from_secs(1)).await;
        assert_eq!(connector.calls()[0], 1);
    }
}
