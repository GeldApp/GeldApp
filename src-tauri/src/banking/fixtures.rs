//! Deterministic in-memory providers for banking contract tests. No production data.

use super::*;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{sync::Notify, time::sleep};

#[derive(Clone)]
pub(super) struct SyntheticConnector {
    state: Arc<Mutex<State>>,
    started: Arc<Notify>,
    calls_changed: Arc<Notify>,
    in_flight_dropped: Arc<AtomicBool>,
    capabilities: Capabilities,
    bank_id: BankId,
}

struct State {
    calls: [usize; 3],
    failures: VecDeque<ConnectorError>,
    hang_next: bool,
}

struct DropSignal(Option<Arc<AtomicBool>>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        if let Some(flag) = &self.0 {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

impl SyntheticConnector {
    pub(super) fn new() -> Self {
        Self::with_capabilities(Capabilities {
            account_discovery: true,
            booked_balance: true,
            transaction_history: true,
        })
    }

    pub(super) fn with_bank_id(bank_id: BankId) -> Self {
        Self::with_capabilities_and_bank_id(
            Capabilities {
                account_discovery: true,
                booked_balance: true,
                transaction_history: true,
            },
            bank_id,
        )
    }

    pub(super) fn with_capabilities(capabilities: Capabilities) -> Self {
        Self::with_capabilities_and_bank_id(capabilities, BankId("synthetic-bank".into()))
    }

    fn with_capabilities_and_bank_id(capabilities: Capabilities, bank_id: BankId) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                calls: [0; 3],
                failures: VecDeque::new(),
                hang_next: false,
            })),
            started: Arc::new(Notify::new()),
            calls_changed: Arc::new(Notify::new()),
            in_flight_dropped: Arc::new(AtomicBool::new(false)),
            bank_id,
            capabilities,
        }
    }

    pub(super) fn calls(&self) -> [usize; 3] {
        self.state.lock().unwrap().calls
    }

    pub(super) fn fail_next(&self, failure: TransientFailure, count: usize) {
        let mut state = self.state.lock().unwrap();
        state
            .failures
            .extend((0..count).map(|_| ConnectorError::Transient(failure)));
    }

    pub(super) fn fail_with(&self, error: ConnectorError) {
        self.state.lock().unwrap().failures.push_back(error);
    }

    pub(super) fn hang_next(&self) {
        self.state.lock().unwrap().hang_next = true;
    }

    pub(super) async fn wait_until_started(&self) {
        self.started.notified().await;
    }

    pub(super) async fn wait_for_calls(&self, count: usize) {
        loop {
            let notified = self.calls_changed.notified();
            if self.calls()[0] >= count {
                return;
            }
            notified.await;
        }
    }

    pub(super) fn in_flight_was_dropped(&self) -> bool {
        self.in_flight_dropped.load(Ordering::SeqCst)
    }

    async fn begin(&self, index: usize) -> Result<(), ConnectorError> {
        let (failure, hang) = {
            let mut state = self.state.lock().unwrap();
            state.calls[index] += 1;
            (
                state.failures.pop_front(),
                std::mem::take(&mut state.hang_next),
            )
        };
        self.calls_changed.notify_waiters();
        self.started.notify_one();
        let _drop_signal = DropSignal(hang.then(|| self.in_flight_dropped.clone()));
        if hang {
            sleep(Duration::from_secs(60)).await;
        }
        failure.map_or(Ok(()), Err)
    }

    fn accounts() -> Vec<BankAccount> {
        vec![
            BankAccount {
                id: OpaqueId("acct-1".into()),
                name: "Everyday account".into(),
                currency: CurrencyCode("EUR".into()),
            },
            BankAccount {
                id: OpaqueId("acct-2".into()),
                name: "Savings account".into(),
                currency: CurrencyCode("EUR".into()),
            },
        ]
    }

    fn transactions() -> Vec<BankTransaction> {
        vec![
            BankTransaction {
                id: OpaqueId("txn-1".into()),
                booked_on: NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
                amount_minor_units: 1500,
                currency: CurrencyCode("EUR".into()),
                description: "Synthetic credit".into(),
            },
            BankTransaction {
                id: OpaqueId("txn-2".into()),
                booked_on: NaiveDate::from_ymd_opt(2026, 1, 3).unwrap(),
                amount_minor_units: -250,
                currency: CurrencyCode("EUR".into()),
                description: "Synthetic debit".into(),
            },
        ]
    }
}

impl BankConnector for SyntheticConnector {
    fn bank_id(&self) -> &BankId {
        &self.bank_id
    }
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    async fn discover_accounts(&self) -> Result<Vec<BankAccount>, ConnectorError> {
        self.begin(0).await?;
        Ok(Self::accounts())
    }

    async fn booked_balance(
        &self,
        account_id: &AccountId,
    ) -> Result<BookedBalance, ConnectorError> {
        self.begin(1).await?;
        match account_id.0.as_str() {
            "acct-1" => Ok(BookedBalance {
                minor_units: 12345,
                currency: CurrencyCode("EUR".into()),
            }),
            "acct-2" => Ok(BookedBalance {
                minor_units: 90000,
                currency: CurrencyCode("EUR".into()),
            }),
            _ => Err(ConnectorError::UnknownAccount),
        }
    }

    async fn transaction_history(
        &self,
        account_id: &AccountId,
        range: DateRange,
    ) -> Result<Vec<BankTransaction>, ConnectorError> {
        self.begin(2).await?;
        if !["acct-1", "acct-2"].contains(&account_id.0.as_str()) {
            return Err(ConnectorError::UnknownAccount);
        }
        Ok(if account_id.0 == "acct-1" {
            Self::transactions()
                .into_iter()
                .filter(|transaction| {
                    transaction.booked_on >= range.from && transaction.booked_on <= range.through
                })
                .collect()
        } else {
            Vec::new()
        })
    }
}
