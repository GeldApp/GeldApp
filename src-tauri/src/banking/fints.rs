//! FinTS adapter isolated from the stable BANK-01 connector contract.
//!
//! Only the typed `fints-rs` dialog protocol is used. This module deliberately
//! has no TAN submission, polling, payment, or ledger-writing path.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    future::{poll_fn, Future},
    pin::pin,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use chrono::{Datelike, NaiveDate};
use fints::{Account, BalanceResult, BankParams, Dialog, FinTSError, New, TransactionResult};
use rust_decimal::{prelude::ToPrimitive, Decimal};
use sha2::{Digest, Sha256};
use tracing::Dispatch;
use zeroize::Zeroizing;

use super::{
    AccountId, BankAccount, BankConnector, BankId, BankTransaction, BookedBalance, Capabilities,
    ConnectorError, CurrencyCode, DateRange, OpaqueId, TransactionId, TransientFailure,
};

const MAX_HISTORY_PAGES: usize = 100;
const MAX_HISTORY_BYTES: usize = 5 * 1024 * 1024;
const FINTS_OPERATION_TIMEOUT: Duration = Duration::from_secs(60);
static NOOP_DISPATCH: LazyLock<Dispatch> =
    LazyLock::new(|| Dispatch::new(tracing::subscriber::NoSubscriber::default()));

fn no_op_dispatch() -> &'static Dispatch {
    &NOOP_DISPATCH
}

async fn without_financial_tracing<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    poll_fn(|context| {
        tracing::dispatcher::with_default(no_op_dispatch(), || future.as_mut().poll(context))
    })
    .await
}

async fn run_fints_operation<T, F: Future<Output = Result<T, ConnectorError>>>(
    operation: impl FnOnce(tokio::time::Instant) -> F,
) -> Result<T, ConnectorError> {
    let deadline = tokio::time::Instant::now() + FINTS_OPERATION_TIMEOUT;
    without_financial_tracing(operation(deadline)).await
}

struct CachedAccount {
    account: Account,
}

/// Native FinTS connector configuration. The input PIN is held in Rust and sent only via TLS to the
/// registry-resolved endpoint. It is never returned or included in a connector error. The
/// upstream FinTS library retains transient PIN copies in ordinary `String` values.
pub struct FinTsConnector {
    bank_id: BankId,
    endpoint: String,
    blz: fints::Blz,
    user_id: fints::UserId,
    pin: Zeroizing<String>,
    product_id: fints::ProductId,
    accounts: Mutex<HashMap<AccountId, CachedAccount>>,
}

impl FinTsConnector {
    /// Resolve the endpoint from the crate's bundled bank registry.
    ///
    /// Production requires a registered GeldApp FinTS product ID.
    pub fn new(
        blz: impl Into<String>,
        user_id: impl Into<String>,
        pin: impl Into<String>,
        product_id: impl Into<String>,
    ) -> Result<Self, ConnectorError> {
        let blz = blz.into();
        let bank = fints::bank_by_blz(&blz).ok_or(ConnectorError::RequestFailure)?;
        let endpoint =
            url::Url::parse(bank.url.as_str()).map_err(|_| ConnectorError::RequestFailure)?;
        if endpoint.scheme() != "https"
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(ConnectorError::RequestFailure);
        }
        let product_id = product_id.into();
        if product_id.trim().is_empty() {
            return Err(ConnectorError::RequestFailure);
        }
        let canonical_blz = bank.blz.as_str().to_owned();
        Ok(Self {
            bank_id: BankId(format!("fints:{canonical_blz}")),
            endpoint: bank.url.as_str().to_owned(),
            blz: bank.blz,
            user_id: fints::UserId::new(user_id),
            pin: Zeroizing::new(pin.into()),
            product_id: fints::ProductId::new(product_id),
            accounts: Mutex::new(HashMap::new()),
        })
    }

    async fn open_dialog(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<(Dialog<fints::Open>, fints::Response), ConnectorError> {
        let pin = fints::Pin::new(self.pin.to_string());
        let new = Dialog::<New>::new(
            &self.endpoint,
            &self.blz,
            &self.user_id,
            &pin,
            &self.product_id,
        )
        .map_err(map_fints_error)?
        .with_deadline(deadline);
        let (synced, sync_response) = new.sync().await.map_err(map_fints_error)?;
        if sync_response.needs_tan() {
            let _ = synced.end().await;
            return Err(ConnectorError::AuthenticationFailure);
        }
        let (params, system_id) = synced.end().await.map_err(map_fints_error)?;

        let pin = fints::Pin::new(self.pin.to_string());
        let new = Dialog::<New>::new(
            &self.endpoint,
            &self.blz,
            &self.user_id,
            &pin,
            &self.product_id,
        )
        .map_err(map_fints_error)?
        .with_deadline(deadline)
        .with_params(&params)
        .with_system_id(&system_id);
        let (open, init_response) = new.init_no_tan().await.map_err(map_fints_error)?;
        if init_response.needs_tan() {
            let _ = open.end().await;
            return Err(ConnectorError::AuthenticationFailure);
        }
        Ok((open, init_response))
    }

    fn account(&self, id: &AccountId) -> Result<Account, ConnectorError> {
        self.accounts
            .lock()
            .map_err(|_| ConnectorError::OtherFailure)?
            .get(id)
            .map(|cached| cached.account.clone())
            .ok_or(ConnectorError::UnknownAccount)
    }
}

impl BankConnector for FinTsConnector {
    fn bank_id(&self) -> &BankId {
        &self.bank_id
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            account_discovery: true,
            booked_balance: true,
            transaction_history: true,
        }
    }

    async fn discover_accounts(&self) -> Result<Vec<BankAccount>, ConnectorError> {
        run_fints_operation(|deadline| async move {
            let (open, _) = self.open_dialog(deadline).await?;
            // HIUPD contains each account's bank code. Prefer that validated BLZ,
            // with the German IBAN BLZ as fallback, over the login bank's BIC.
            let discovered = open.bank_params().accounts_from_upd.clone();
            let operation = (|| -> Result<_, ConnectorError> {
                let mut result = Vec::with_capacity(discovered.len());
                let mut cached = HashMap::with_capacity(discovered.len());

                for source in discovered {
                    let iban = source.iban.as_str();
                    let bic = account_bic(source.blz.as_str(), iban)
                        .ok_or(ConnectorError::OtherFailure)?;
                    let currency = source.currency.as_ref().map(|value| value.as_str());
                    if iban.is_empty() || currency != Some("EUR") {
                        return Err(ConnectorError::OtherFailure);
                    }
                    let account = Account::new(iban, bic).map_err(map_fints_error)?;
                    let id = account_id(&self.bank_id, iban);
                    let display_name = source
                        .product_name
                        .filter(|name| !name.trim().is_empty())
                        .or(source.owner.filter(|name| !name.trim().is_empty()))
                        .unwrap_or_else(|| "FinTS account".to_owned());
                    if cached
                        .insert(id.clone(), CachedAccount { account })
                        .is_some()
                    {
                        return Err(ConnectorError::OtherFailure);
                    }
                    result.push(BankAccount {
                        id,
                        name: display_name,
                        currency: CurrencyCode("EUR".to_owned()),
                    });
                }
                Ok((result, cached))
            })();
            let (result, cached) = finish_dialog(operation, open).await?;
            *self
                .accounts
                .lock()
                .map_err(|_| ConnectorError::OtherFailure)? = cached;
            Ok(result)
        })
        .await
    }

    async fn booked_balance(
        &self,
        account_id: &AccountId,
    ) -> Result<BookedBalance, ConnectorError> {
        run_fints_operation(|deadline| async move {
            let account = self.account(account_id)?;
            let (mut dialog, _) = self.open_dialog(deadline).await?;
            let result = if !operation_supports_segment_version(dialog.bank_params(), "HKSAL") {
                Err(ConnectorError::RequestFailure)
            } else if !operation_is_pin_only(dialog.bank_params(), "HKSAL") {
                Err(ConnectorError::AuthenticationFailure)
            } else {
                match dialog.balance(&account).await {
                    Ok(BalanceResult::Success(balance)) if balance.currency.as_str() == "EUR" => {
                        decimal_minor_units(balance.amount).map(|minor_units| BookedBalance {
                            minor_units,
                            currency: CurrencyCode("EUR".to_owned()),
                        })
                    }
                    Ok(BalanceResult::Success(_)) | Ok(BalanceResult::Empty) => {
                        Err(ConnectorError::OtherFailure)
                    }
                    Ok(BalanceResult::NeedTan(_)) => Err(ConnectorError::AuthenticationFailure),
                    Err(error) => Err(map_fints_error(error)),
                }
            };
            finish_dialog(result, dialog).await
        })
        .await
    }

    async fn transaction_history(
        &self,
        account_id: &AccountId,
        range: DateRange,
    ) -> Result<Vec<BankTransaction>, ConnectorError> {
        run_fints_operation(|deadline| async move {
            let account = self.account(account_id)?;
            let (mut dialog, _) = self.open_dialog(deadline).await?;
            let result = async {
                if !operation_supports_segment_version(dialog.bank_params(), "HKKAZ") {
                    return Err(ConnectorError::RequestFailure);
                }
                if !operation_is_pin_only(dialog.bank_params(), "HKKAZ") {
                    return Err(ConnectorError::AuthenticationFailure);
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| ConnectorError::RequestFailure)?;
                let today = german_date(now.as_secs())?;
                validate_history_retention(dialog.bank_params(), range.from, today)?;
                let mut touchdown = None;
                let mut seen_touchdowns = HashSet::new();
                let mut booked = Vec::new();
                let mut finished = false;
                for _ in 0..MAX_HISTORY_PAGES {
                    match dialog
                        .transactions(&account, range.from, range.through, touchdown.as_ref())
                        .await
                        .map_err(map_fints_error)?
                    {
                        TransactionResult::NeedTan(_) => {
                            return Err(ConnectorError::AuthenticationFailure);
                        }
                        TransactionResult::Success(page) => {
                            append_booked_page(&mut booked, &page.booked.0)?;
                            touchdown = page.touchdown;
                            let Some(next) = touchdown.as_ref() else {
                                finished = true;
                                break;
                            };
                            if !seen_touchdowns.insert(next.as_str().to_owned()) {
                                return Err(ConnectorError::OtherFailure);
                            }
                        }
                    }
                }
                if !finished {
                    return Err(ConnectorError::OtherFailure);
                }
                validate_mt940_account(&booked, &account)?;
                booked_transactions_in_range(account_id, &booked, range)
            }
            .await;
            finish_dialog(result, dialog).await
        })
        .await
    }
}

fn account_id(bank_id: &BankId, iban: &str) -> AccountId {
    let mut hash = Sha256::new();
    hash.update(bank_id.0.as_bytes());
    hash.update([0]);
    hash.update(iban.as_bytes());
    OpaqueId(hex_digest(hash.finalize()))
}

fn transaction_id(account_id: &AccountId, provider_reference: &str) -> TransactionId {
    let mut hash = Sha256::new();
    hash.update(account_id.0.as_bytes());
    hash.update([0]);
    hash.update(provider_reference.as_bytes());
    OpaqueId(hex_digest(hash.finalize()))
}

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    let mut encoded = String::with_capacity(digest.as_ref().len() * 2);
    for byte in digest.as_ref() {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn decimal_minor_units(amount: Decimal) -> Result<i64, ConnectorError> {
    amount
        .checked_mul(Decimal::from(100))
        .and_then(|minor| {
            let whole = minor.to_i64()?;
            (Decimal::from(whole) == minor).then_some(whole)
        })
        .ok_or(ConnectorError::OtherFailure)
}

fn append_booked_page(aggregate: &mut Vec<u8>, page: &[u8]) -> Result<(), ConnectorError> {
    let new_len = aggregate
        .len()
        .checked_add(page.len())
        .filter(|length| *length <= MAX_HISTORY_BYTES)
        .ok_or(ConnectorError::OtherFailure)?;
    aggregate.reserve(new_len - aggregate.len());
    aggregate.extend_from_slice(page);
    Ok(())
}
// Tag 25 may identify a German account by IBAN, bank code or BIC plus account number.
fn validate_mt940_account(data: &[u8], account: &Account) -> Result<(), ConnectorError> {
    if data.is_empty() {
        return Ok(());
    }
    if data
        .iter()
        .enumerate()
        .any(|(i, byte)| *byte == b'\r' && data.get(i + 1) != Some(&b'\n'))
    {
        return Err(ConnectorError::OtherFailure);
    }
    let (text, _, errors) = encoding_rs::WINDOWS_1252.decode(data);
    if errors {
        return Err(ConnectorError::OtherFailure);
    }
    let iban = account.iban();
    let mut references = 0;
    let mut statements = 0;
    for line in text.lines() {
        if line.starts_with(":20:") {
            statements += 1;
        }
        if let Some(value) = line.strip_prefix(":25:") {
            references += 1;
            let matches_iban = value == iban;
            let matches_bban = iban.len() == 22
                && iban.starts_with("DE")
                && iban.as_bytes()[2..].iter().all(u8::is_ascii_digit)
                && value.split_once('/').is_some_and(|(bank, number)| {
                    bank == &iban[4..12]
                        && !number.is_empty()
                        && number.len() <= 10
                        && number.bytes().all(|byte| byte.is_ascii_digit())
                        && number.trim_start_matches('0') == iban[12..].trim_start_matches('0')
                });
            if !matches_iban && !matches_bban {
                return Err(ConnectorError::OtherFailure);
            }
        }
    }
    if references == 0 || references != statements {
        return Err(ConnectorError::OtherFailure);
    }
    Ok(())
}

fn booked_transactions_in_range(
    account_id: &AccountId,
    data: &[u8],
    range: DateRange,
) -> Result<Vec<BankTransaction>, ConnectorError> {
    let mut transactions = parse_booked_transactions(account_id, data)?;
    transactions.retain(|transaction| {
        transaction.booked_on >= range.from && transaction.booked_on <= range.through
    });
    Ok(transactions)
}

fn parse_booked_transactions(
    account_id: &AccountId,
    data: &[u8],
) -> Result<Vec<BankTransaction>, ConnectorError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    if data
        .iter()
        .enumerate()
        .any(|(i, byte)| *byte == b'\r' && data.get(i + 1) != Some(&b'\n'))
    {
        return Err(ConnectorError::OtherFailure);
    }
    let (text, _, had_errors) = encoding_rs::WINDOWS_1252.decode(data);
    if had_errors {
        return Err(ConnectorError::OtherFailure);
    }
    let mut cleaned = String::with_capacity(text.len());
    let mut in_statement = false;
    for line in text.lines() {
        if !in_statement && (line.trim().is_empty() || line.trim() == "-" || line.trim() == "--") {
            continue;
        }
        if line.starts_with(":20:") {
            in_statement = true;
        } else if line.starts_with(":62F:") || line.starts_with(":62M:") {
            in_statement = false;
        }
        cleaned.push_str(line);
        cleaned.push_str("\r\n");
    }
    validate_mt940_sequence(&cleaned)?;
    let mut numeric_details = Vec::new();
    let mut in_entry = false;
    let mut detail_lines = cleaned.lines().peekable();
    while let Some(line) = detail_lines.next() {
        if line.starts_with(":61:") {
            numeric_details.push(None);
            in_entry = true;
        } else if in_entry {
            if let Some(field) = line.strip_prefix(":86:") {
                if field.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                    if let Some(last) = numeric_details.last_mut() {
                        *last = field.chars().next();
                    }
                } else if field.is_empty()
                    && detail_lines
                        .peek()
                        .is_some_and(|next| next.as_bytes().first().is_some_and(u8::is_ascii_digit))
                {
                    if let Some(last) = numeric_details.last_mut() {
                        *last = Some('\0');
                    }
                }
            } else if line.starts_with(':') {
                in_entry = false;
            }
        }
    }
    let mut numeric_details = numeric_details.into_iter();
    let entry_dates = mt940_entry_dates(&cleaned)?;
    let parser_input = mt940_parser_input(&cleaned)?;
    let statements = mt940::parse_mt940(&parser_input).map_err(|_| ConnectorError::OtherFailure)?;
    for pair in statements.windows(2) {
        if pair[0].closing_balance.is_intermediate
            && pair[0].closing_balance != pair[1].opening_balance
        {
            return Err(ConnectorError::OtherFailure);
        }
    }
    let mut entry_dates = entry_dates.into_iter();
    let mut transactions = Vec::new();
    let mut ids = HashSet::new();
    let balance_minor_units = |balance: &mt940::Balance| -> Result<i128, ConnectorError> {
        let amount = i128::from(decimal_minor_units(balance.amount)?);
        Ok(match balance.debit_credit_indicator {
            mt940::DebitOrCredit::Debit => -amount,
            mt940::DebitOrCredit::Credit => amount,
        })
    };
    let mut previous_closing = None;

    for statement in statements {
        if statement.opening_balance.iso_currency_code != "EUR"
            || statement.closing_balance.iso_currency_code != "EUR"
        {
            return Err(ConnectorError::OtherFailure);
        }
        let mut running_balance = balance_minor_units(&statement.opening_balance)?;
        let closing_balance = balance_minor_units(&statement.closing_balance)?;
        if previous_closing.is_some_and(|previous| previous != running_balance) {
            return Err(ConnectorError::OtherFailure);
        }
        for mut entry in statement.statement_lines {
            let numeric_detail = numeric_details.next().ok_or(ConnectorError::OtherFailure)?;
            if entry.funds_code.as_deref().is_some_and(|code| code != "R") {
                return Err(ConnectorError::OtherFailure);
            }
            entry.entry_date = entry_dates.next().ok_or(ConnectorError::OtherFailure)?;
            let bank_ref = entry.bank_ref.as_deref().unwrap_or_default();
            if bank_ref.trim().is_empty() {
                return Err(ConnectorError::OtherFailure);
            }
            let id = transaction_id(account_id, bank_ref);
            if !ids.insert(id.clone()) {
                return Err(ConnectorError::OtherFailure);
            }
            let signed_amount = match entry.ext_debit_credit_indicator {
                mt940::ExtDebitOrCredit::Debit | mt940::ExtDebitOrCredit::ReverseDebit => {
                    -entry.amount
                }
                mt940::ExtDebitOrCredit::Credit | mt940::ExtDebitOrCredit::ReverseCredit => {
                    entry.amount
                }
            };
            let amount_minor_units =
                decimal_minor_units(signed_amount).map_err(|_| ConnectorError::OtherFailure)?;
            running_balance = running_balance
                .checked_add(i128::from(amount_minor_units))
                .ok_or(ConnectorError::OtherFailure)?;
            let mut description_parts = Vec::new();
            match entry.information_to_account_owner {
                Some(mt940::InformationToAccountOwner::Structured {
                    purpose,
                    posting_text,
                    applicant_name,
                    additional_purpose,
                    ..
                }) => {
                    description_parts.extend([
                        purpose,
                        additional_purpose,
                        posting_text,
                        applicant_name,
                    ]);
                }
                Some(mt940::InformationToAccountOwner::Plain(mut text)) => {
                    if text.starts_with('X') {
                        if let Some(first) = numeric_detail {
                            if first == '\0' {
                                text.remove(0);
                            } else {
                                text.replace_range(..1, &first.to_string());
                            }
                        }
                    }
                    description_parts.push(Some(text));
                }
                None => {}
            }
            let description = description_parts
                .into_iter()
                .flatten()
                .map(|part| part.trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");

            transactions.push(BankTransaction {
                id,
                booked_on: entry.entry_date.ok_or(ConnectorError::OtherFailure)?,
                amount_minor_units,
                currency: CurrencyCode("EUR".to_owned()),
                description,
            });
        }
        if running_balance != closing_balance {
            return Err(ConnectorError::OtherFailure);
        }
        previous_closing = Some(closing_balance);
    }
    if entry_dates.next().is_some() {
        return Err(ConnectorError::OtherFailure);
    }
    Ok(transactions)
}

// Each intermediate closing balance must be followed by the next page of the
// same statement, beginning with an intermediate opening balance.
fn validate_mt940_sequence(text: &str) -> Result<(), ConnectorError> {
    let mut in_message = false;
    let mut opened = false;
    let mut continuation: Option<(u32, u32)> = None;
    let mut page: Option<(u32, u32)> = None;
    for line in text.lines() {
        if line.starts_with(":20:") {
            if in_message {
                return Err(ConnectorError::OtherFailure);
            }
            in_message = true;
            page = None;
        } else if let Some(value) = line
            .strip_prefix(":28C:")
            .or_else(|| line.strip_prefix(":28:"))
        {
            if !in_message || opened || page.is_some() {
                return Err(ConnectorError::OtherFailure);
            }
            let (statement, number) = value.split_once('/').unwrap_or((value, "1"));
            if statement.is_empty()
                || !statement.bytes().all(|b| b.is_ascii_digit())
                || number.is_empty()
                || !number.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(ConnectorError::OtherFailure);
            }
            let statement = statement
                .parse::<u32>()
                .map_err(|_| ConnectorError::OtherFailure)?;
            let number = number
                .parse::<u32>()
                .map_err(|_| ConnectorError::OtherFailure)?;
            if number == 0 {
                return Err(ConnectorError::OtherFailure);
            }
            page = Some((statement, number));
        } else if line.starts_with(":60F:") || line.starts_with(":60M:") {
            if !in_message
                || opened
                || page.is_none()
                || (continuation.is_some() != line.starts_with(":60M:"))
            {
                return Err(ConnectorError::OtherFailure);
            }
            if let Some((statement, previous)) = continuation.take() {
                let (current, number) = page.as_ref().ok_or(ConnectorError::OtherFailure)?;
                if current != &statement || previous.checked_add(1) != Some(*number) {
                    return Err(ConnectorError::OtherFailure);
                }
            } else if page.is_some_and(|(_, number)| number != 1) {
                return Err(ConnectorError::OtherFailure);
            }
            opened = true;
        } else if line.starts_with(":62F:") || line.starts_with(":62M:") {
            if !in_message || !opened {
                return Err(ConnectorError::OtherFailure);
            }
            if line.starts_with(":62M:") {
                continuation = page.take();
            }
            in_message = false;
            opened = false;
        }
    }
    if in_message || continuation.is_some() {
        return Err(ConnectorError::OtherFailure);
    }
    Ok(())
}

fn mt940_entry_dates(text: &str) -> Result<Vec<Option<NaiveDate>>, ConnectorError> {
    let mut entry_dates = Vec::new();
    let mut pending = Vec::new();
    let mut opening = None;
    let mut statement_count = 0;
    for line in text.lines() {
        if line.starts_with(":20:") {
            statement_count += 1;
        } else if let Some(field) = line
            .strip_prefix(":60F:")
            .or_else(|| line.strip_prefix(":60M:"))
        {
            let date = field
                .as_bytes()
                .get(1..7)
                .ok_or(ConnectorError::OtherFailure)?;
            opening = if date == b"000000" && statement_count == 1 {
                None
            } else {
                Some(parse_mt940_short_date(date)?)
            };
        } else if let Some(field) = line
            .strip_prefix(":62F:")
            .or_else(|| line.strip_prefix(":62M:"))
        {
            let date = field
                .as_bytes()
                .get(1..7)
                .ok_or(ConnectorError::OtherFailure)?;
            let closing = if date == b"000000" && statement_count == 1 && line.starts_with(":62M:")
            {
                None
            } else {
                Some(parse_mt940_short_date(date)?)
            };
            if opening.zip(closing).is_some_and(|(start, end)| end < start) {
                return Err(ConnectorError::OtherFailure);
            }
            if !pending.is_empty() {
                let (start, end) = opening.zip(closing).ok_or(ConnectorError::OtherFailure)?;

                for (month, day) in pending.drain(..) {
                    let mut candidate = None;
                    for year in start.year()..=end.year() {
                        if let Some(date) = NaiveDate::from_ymd_opt(year, month, day) {
                            if date >= start && date <= end && candidate.replace(date).is_some() {
                                return Err(ConnectorError::OtherFailure);
                            }
                        }
                    }
                    entry_dates.push(Some(candidate.ok_or(ConnectorError::OtherFailure)?));
                }
            }
            opening = None;
        } else if let Some(field) = line.strip_prefix(":61:") {
            let bytes = field.as_bytes();
            if bytes.len() < 10 {
                return Err(ConnectorError::OtherFailure);
            }
            parse_mt940_short_date(&bytes[..6])?;
            let rest = &bytes[6..10];
            if !rest.iter().all(u8::is_ascii_digit) {
                return Err(ConnectorError::OtherFailure);
            }
            let month = u32::from(rest[0] - b'0') * 10 + u32::from(rest[1] - b'0');
            let day = u32::from(rest[2] - b'0') * 10 + u32::from(rest[3] - b'0');
            if let Some((_, reference)) = field.split_once("//") {
                let provider_reference = reference
                    .as_bytes()
                    .get(..16)
                    .unwrap_or(reference.as_bytes());
                if provider_reference.trim_ascii() != provider_reference {
                    return Err(ConnectorError::OtherFailure);
                }
            }
            pending.push((month, day));
        }
    }
    if !pending.is_empty() {
        return Err(ConnectorError::OtherFailure);
    }
    Ok(entry_dates)
}
fn mt940_parser_input(text: &str) -> Result<String, ConnectorError> {
    let mut parser_input = String::with_capacity(text.len());
    let mut statement_count = 0;
    let mut structured_details = false;
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.starts_with(":20:") {
            statement_count += 1;
        }
        if line.starts_with(':') {
            let mut field = line.strip_prefix(":86:").unwrap_or_default().to_owned();
            if line.starts_with(":86:") {
                for continuation in lines.clone().take_while(|next| !next.starts_with(':')) {
                    field.push_str(continuation);
                }
            }
            let bytes = field.as_bytes();
            structured_details = line.starts_with(":86:")
                && bytes
                    .get(..3)
                    .is_some_and(|code| code != b"999" && code.iter().all(u8::is_ascii_digit))
                && bytes.get(3) == Some(&b'?')
                && bytes
                    .get(4..6)
                    .is_some_and(|tag| tag.iter().all(u8::is_ascii_digit));
            if structured_details {
                let empty_subfield = bytes.windows(3).enumerate().any(|(i, tag)| {
                    tag[0] == b'?'
                        && tag[1..].iter().all(u8::is_ascii_digit)
                        && (i + 3 == bytes.len()
                            || bytes.get(i + 3..i + 6).is_some_and(|next| {
                                next[0] == b'?' && next[1..].iter().all(u8::is_ascii_digit)
                            }))
                });
                let incomplete_marker = bytes.iter().enumerate().any(|(i, byte)| {
                    *byte == b'?'
                        && !bytes
                            .get(i + 1..i + 3)
                            .is_some_and(|tag| tag.iter().all(u8::is_ascii_digit))
                });
                if empty_subfield || incomplete_marker {
                    parser_input.push_str(":86:X");
                    parser_input.push_str(line.get(5..).unwrap_or_default());
                    parser_input.push_str("\r\n");
                    structured_details = false;
                    continue;
                }
            }
        }
        if let Some(field) = line.strip_prefix(":61:") {
            let bytes = field.as_bytes();
            if bytes.len() < 6 || !bytes[..6].iter().all(u8::is_ascii_digit) {
                return Err(ConnectorError::OtherFailure);
            }
            parser_input.push_str(":61:");
            parser_input.push_str(&field[..6]);
            if bytes
                .get(6..10)
                .is_some_and(|date| date.iter().all(u8::is_ascii_digit))
            {
                parser_input.push_str(&field[2..6]);
                parser_input.push_str(&field[10..]);
            } else {
                parser_input.push_str(&field[6..]);
            }
        } else if let Some((tag, field)) = line
            .strip_prefix(":60F:")
            .map(|field| (":60F:", field))
            .or_else(|| line.strip_prefix(":60M:").map(|field| (":60M:", field)))
            .or_else(|| line.strip_prefix(":62M:").map(|field| (":62M:", field)))
        {
            if field.as_bytes().get(1..7) == Some(b"000000") && statement_count == 1 {
                parser_input.push_str(tag);
                parser_input.push_str(&field[..1]);
                parser_input.push_str("000101");
                parser_input.push_str(&field[7..]);
            } else {
                parser_input.push_str(line);
            }
        } else if let Some(field) = line.strip_prefix(":86:999") {
            // Prevent the upstream parser from treating GVC 999 as structured.
            parser_input.push_str(":86:X99");
            parser_input.push_str(field);
        } else if structured_details {
            let mut continuation = line;
            if !line.starts_with(':') {
                parser_input.truncate(parser_input.len() - 2);
                if parser_input.ends_with("?6") && line.starts_with('3') {
                    parser_input.pop();
                    parser_input.push_str("62");
                    continuation = &line[1..];
                } else if parser_input.ends_with('?') && line.starts_with("63") {
                    parser_input.push_str("62");
                    continuation = &line[2..];
                }
            }
            parser_input.push_str(&continuation.replace("?63", "?62"));
        } else {
            parser_input.push_str(line);
        }
        parser_input.push_str("\r\n");
    }
    Ok(parser_input)
}

fn account_bic(account_blz: &str, iban: &str) -> Option<&'static str> {
    if account_blz.len() == 8 && account_blz.bytes().all(|byte| byte.is_ascii_digit()) {
        if let Some(bic) = fints::banks::bic_by_blz(account_blz) {
            return Some(bic);
        }
    }
    if iban.starts_with("DE")
        && iban.len() >= 12
        && iban.as_bytes()[4..12].iter().all(u8::is_ascii_digit)
    {
        return fints::banks::bic_by_blz(&iban[4..12]);
    }
    None
}

fn parse_mt940_short_date(bytes: &[u8]) -> Result<NaiveDate, ConnectorError> {
    if bytes.len() != 6 || !bytes.iter().all(|byte| byte.is_ascii_digit()) {
        return Err(ConnectorError::OtherFailure);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ConnectorError::OtherFailure)?;
    NaiveDate::parse_from_str(text, "%y%m%d").map_err(|_| ConnectorError::OtherFailure)
}

fn german_date(unix_seconds: u64) -> Result<NaiveDate, ConnectorError> {
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).expect("valid epoch");
    let utc = epoch
        .checked_add_days(chrono::Days::new(unix_seconds / 86_400))
        .ok_or(ConnectorError::RequestFailure)?;
    let transition = |month| {
        let last =
            NaiveDate::from_ymd_opt(utc.year(), month, 31).expect("March and October have 31 days");
        31 - last.weekday().num_days_from_sunday()
    };
    let hour = unix_seconds % 86_400 / 3600;
    let summer = match utc.month() {
        4..=9 => true,
        3 => utc.day() > transition(3) || (utc.day() == transition(3) && hour >= 1),
        10 => utc.day() < transition(10) || (utc.day() == transition(10) && hour < 1),
        _ => false,
    };
    let local_seconds = unix_seconds
        .checked_add(if summer { 7200 } else { 3600 })
        .ok_or(ConnectorError::RequestFailure)?;
    epoch
        .checked_add_days(chrono::Days::new(local_seconds / 86_400))
        .ok_or(ConnectorError::RequestFailure)
}

fn validate_history_retention(
    params: &BankParams,
    from: NaiveDate,
    today: NaiveDate,
) -> Result<(), ConnectorError> {
    let version = params.supported_version("HIKAZS", 7).max(5);
    let mut matching = params
        .bpd_segments
        .iter()
        .filter(|s| s.segment_type() == "HIKAZS" && s.segment_version() == version);
    let segment = matching.next().ok_or(ConnectorError::RequestFailure)?;
    if matching.next().is_some() {
        return Err(ConnectorError::RequestFailure);
    }
    let group = segment.deg(4);
    let value = group
        .get(0)
        .as_str()
        .ok_or(ConnectorError::RequestFailure)?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ConnectorError::RequestFailure);
    }
    let days = value
        .parse::<u64>()
        .map_err(|_| ConnectorError::RequestFailure)?;
    let earliest = today
        .checked_sub_days(chrono::Days::new(days))
        .ok_or(ConnectorError::RequestFailure)?;
    if from < earliest {
        return Err(ConnectorError::RequestFailure);
    }
    Ok(())
}

fn operation_supports_segment_version(params: &BankParams, segment: &str) -> bool {
    let parameter_segment = match segment {
        "HKSAL" => "HISALS",
        "HKKAZ" => "HIKAZS",
        _ => return false,
    };
    params
        .explicitly_supported_version(parameter_segment, 7)
        .is_some_and(|version| version >= 7)
}

fn operation_is_pin_only(params: &BankParams, segment: &str) -> bool {
    !params.needs_tan(&fints::SegmentType::new(segment))
}

async fn finish_dialog<T>(
    operation: Result<T, ConnectorError>,
    dialog: Dialog<fints::Open>,
) -> Result<T, ConnectorError> {
    let end_result = dialog.end().await.map_err(map_fints_error);
    match operation {
        Err(error) => {
            let _ = end_result;
            Err(error)
        }
        Ok(value) => {
            end_result?;
            Ok(value)
        }
    }
}

fn map_fints_error(error: FinTSError) -> ConnectorError {
    match error {
        FinTSError::Auth(_) | FinTSError::PinWrong | FinTSError::AccountLocked => {
            ConnectorError::AuthenticationFailure
        }
        FinTSError::Timeout => ConnectorError::Transient(TransientFailure::Timeout),
        FinTSError::Http { status: 429, .. } => ConnectorError::RateLimited,
        FinTSError::Http {
            status: 401 | 403, ..
        } => ConnectorError::AuthenticationFailure,
        FinTSError::Http {
            status: 502..=504, ..
        } => ConnectorError::Transient(TransientFailure::TransportUnavailable),
        FinTSError::TanRequired | FinTSError::TanRejected(_) | FinTSError::TanTimeout => {
            ConnectorError::AuthenticationFailure
        }
        // Upstream Transport also wraps response decoding failures and erases
        // the HTTP transport details, so it is not safely retryable.
        _ => ConnectorError::RequestFailure,
    }
}

#[cfg(test)]
mod fints_rs_adapter_tests {
    use super::*;
    #[test]
    fn german_date_respects_winter_and_summer_midnights() {
        let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
        for (year, month, day, hour, next_day) in [
            (2024, 1, 1, 22, false),
            (2024, 1, 1, 23, true),
            (2024, 7, 1, 21, false),
            (2024, 7, 1, 22, true),
        ] {
            let date = NaiveDate::from_ymd_opt(year, month, day).unwrap();
            let seconds = (date - epoch).num_days() as u64 * 86_400 + hour * 3600;
            assert_eq!(
                german_date(seconds).unwrap(),
                if next_day {
                    date.succ_opt().unwrap()
                } else {
                    date
                }
            );
        }
    }

    #[tokio::test]
    async fn retention_is_enforced_at_the_inclusive_boundary() {
        let today = NaiveDate::from_ymd_opt(2024, 3, 1).unwrap();
        let boundary = NaiveDate::from_ymd_opt(2023, 3, 2).unwrap();
        for scenario in ["short_retention", "missing_retention", "invalid_retention"] {
            let (connector, _server) = connector_with_scenario("1234", scenario);
            let (dialog, _) = connector
                .open_dialog(tokio::time::Instant::now() + Duration::from_secs(10))
                .await
                .unwrap();
            let params = dialog.bank_params();
            if scenario == "short_retention" {
                assert!(validate_history_retention(params, boundary, today).is_ok());
                assert!(
                    validate_history_retention(params, boundary.pred_opt().unwrap(), today)
                        .is_err()
                );
            } else {
                assert!(validate_history_retention(params, today, today).is_err());
            }
            dialog.end().await.unwrap();
            let id = test_account_id();
            connector.accounts.lock().unwrap().insert(
                id.clone(),
                CachedAccount {
                    account: Account::new("DE11123456780000000001", "GENODE23X42").unwrap(),
                },
            );
            let old = NaiveDate::from_ymd_opt(2015, 3, 1).unwrap();
            assert_eq!(
                connector
                    .transaction_history(&id, DateRange::new(old, old))
                    .await,
                Err(ConnectorError::RequestFailure)
            );
        }
    }

    #[test]
    fn structured_first_marker_can_cross_physical_lines() {
        let base = ":20:REF\r\n:25:12345678/1\r\n:28C:1\r\n\
:60F:C240101EUR100,00\r\n:61:2401010101D1,00NMSCREF//BANK\r\n\
:86:FIELD\r\n:62F:C240101EUR99,00\r\n";
        for field in [
            "051\r\n?20payment",
            "051?\r\n20payment",
            "051?2\r\n0payment",
            "0\r\n51?20payment",
            "\r\n051?20payment",
        ] {
            let text = base.replace("FIELD", field);
            let rows = parse_booked_transactions(&test_account_id(), text.as_bytes()).unwrap();
            assert!(rows[0].description.contains("payment"), "{field}");
        }
        for field in [
            "051?\r\n20payment?31?32Bank",
            "0\r\n51?20payment?31?32Bank",
            "\r\n051?20payment?31?32Bank",
        ] {
            let rows = parse_booked_transactions(
                &test_account_id(),
                base.replace("FIELD", field).as_bytes(),
            )
            .unwrap();
            assert_eq!(rows[0].description, field.replace("\r\n", "\n").trim());
        }
    }

    struct CountingSubscriber(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl tracing::Subscriber for CountingSubscriber {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, _: &tracing::Event<'_>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn tracing_suppression_is_applied_per_future_poll() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::task::{Context, Poll, Waker};

        let count = std::sync::Arc::new(AtomicUsize::new(0));
        let dispatch = Dispatch::new(CountingSubscriber(count.clone()));
        let mut polls = 0;
        let mut context = Context::from_waker(Waker::noop());
        let inner = poll_fn(|cx| {
            polls += 1;
            tracing::info!("sensitive connector event");
            if polls == 1 {
                cx.waker().wake_by_ref();
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        });
        let mut protected = pin!(without_financial_tracing(inner));

        tracing::dispatcher::with_default(&dispatch, || {
            tracing::info!("visible before connector scope");
            assert!(matches!(
                protected.as_mut().poll(&mut context),
                Poll::Pending
            ));
            tracing::info!("visible between connector polls");
            assert!(matches!(
                protected.as_mut().poll(&mut context),
                Poll::Ready(())
            ));
            tracing::info!("visible after connector scope");
        });
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn transport_failure_classification_is_conservative() {
        assert_eq!(
            map_fints_error(FinTSError::Transport("response decode failed".to_owned())),
            ConnectorError::RequestFailure
        );
    }

    struct MockServer(std::process::Child);

    impl Drop for MockServer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn connector_with_mock(pin: &str) -> (FinTsConnector, MockServer) {
        connector_with_scenario(pin, "")
    }

    fn connector_with_scenario(pin: &str, scenario: &str) -> (FinTsConnector, MockServer) {
        use std::io::BufRead;
        use std::process::{Command, Stdio};

        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("vendor/fints-rs/tests/mock_server.py");
        let mut child = Command::new("python3")
            .arg(script)
            .arg("0")
            .arg(scenario)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        let port: u16 = ready
            .trim()
            .strip_prefix("READY:")
            .unwrap()
            .parse()
            .unwrap();
        let mut connector = FinTsConnector::new("10010010", "test1", pin, "test-product").unwrap();
        connector.endpoint = format!("http://127.0.0.1:{port}/");
        (connector, MockServer(child))
    }

    #[tokio::test]
    async fn mock_invalid_pin_is_an_authentication_failure() {
        let (connector, _server) = connector_with_mock("wrong-pin");
        assert_eq!(
            connector.discover_accounts().await,
            Err(ConnectorError::AuthenticationFailure)
        );
    }

    #[tokio::test]
    async fn bank_authentication_missing_is_an_authentication_failure() {
        let (connector, _server) = connector_with_scenario("1234", "authentication_missing");
        assert_eq!(
            connector.discover_accounts().await,
            Err(ConnectorError::AuthenticationFailure)
        );
    }

    #[tokio::test]
    async fn connector_rejects_unverifiable_balance_and_excess_precision() {
        for scenario in ["", "wrong_balance_account", "excess_precision"] {
            let (connector, _server) = connector_with_scenario("1234", scenario);
            let id = test_account_id();
            connector.accounts.lock().unwrap().insert(
                id.clone(),
                CachedAccount {
                    account: Account::new("DE11123456780000000001", "GENODE23X42").unwrap(),
                },
            );
            let result = connector.booked_balance(&id).await;
            if scenario.is_empty() {
                assert_eq!(result.unwrap().minor_units, 152342);
            } else {
                assert!(result.is_err(), "{scenario}");
            }
        }
    }

    #[tokio::test]
    async fn connector_rejects_untrusted_status_and_outer_segments() {
        for scenario in [
            "",
            "unknown_global_status",
            "unknown_segment_status",
            "outer_business",
            "outer_status",
        ] {
            let (connector, _server) = connector_with_scenario("1234", scenario);
            let id = test_account_id();
            connector.accounts.lock().unwrap().insert(
                id.clone(),
                CachedAccount {
                    account: Account::new("DE11123456780000000001", "GENODE23X42").unwrap(),
                },
            );
            let result = connector.booked_balance(&id).await;
            if scenario.is_empty() {
                assert_eq!(result.unwrap().minor_units, 152342);
            } else {
                assert_eq!(result, Err(ConnectorError::RequestFailure), "{scenario}");
            }
        }
    }

    #[tokio::test]
    async fn connector_rejects_non_eur_closing_balance_in_later_statement() {
        let (connector, _server) = connector_with_scenario("1234", "non_eur_closing");
        let id = test_account_id();
        connector.accounts.lock().unwrap().insert(
            id.clone(),
            CachedAccount {
                account: Account::new("DE11123456780000000001", "GENODE23X42").unwrap(),
            },
        );
        let date = NaiveDate::from_ymd_opt(2015, 3, 1).unwrap();
        assert_eq!(
            connector
                .transaction_history(&id, DateRange::new(date, date))
                .await,
            Err(ConnectorError::OtherFailure)
        );
    }

    #[tokio::test]
    async fn connector_checks_paginated_coverage_and_balance_chain() {
        for (scenario, expected) in [
            ("", Ok(2)),
            ("known_warning", Ok(2)),
            ("signed_balance_chain", Ok(2)),
            ("empty_statement", Ok(0)),
            ("broken_balance_chain", Err(ConnectorError::OtherFailure)),
            ("signed_balance_mismatch", Err(ConnectorError::OtherFailure)),
            (
                "reversed_empty_statement",
                Err(ConnectorError::OtherFailure),
            ),
            (
                "coverage_warning_first",
                Err(ConnectorError::RequestFailure),
            ),
            (
                "coverage_warning_later",
                Err(ConnectorError::RequestFailure),
            ),
            (
                "coverage_warning_parameter",
                Err(ConnectorError::RequestFailure),
            ),
            ("empty_first_touchdown", Err(ConnectorError::RequestFailure)),
        ] {
            let (connector, _server) = connector_with_scenario("1234", scenario);
            let id = test_account_id();
            connector.accounts.lock().unwrap().insert(
                id.clone(),
                CachedAccount {
                    account: Account::new("DE11123456780000000001", "GENODE23X42").unwrap(),
                },
            );
            let date = NaiveDate::from_ymd_opt(2015, 3, 1).unwrap();
            let result = connector
                .transaction_history(&id, DateRange::new(date, date))
                .await;
            assert_eq!(result.map(|rows| rows.len()), expected, "{scenario}");
        }
    }

    #[tokio::test]
    async fn connector_rejects_malformed_discovery() {
        for scenario in ["malformed_upd", "missing_account_number"] {
            let (connector, _server) = connector_with_scenario("1234", scenario);
            assert!(connector.discover_accounts().await.is_err(), "{scenario}");
        }
    }

    #[tokio::test]
    async fn connector_filters_bank_history_by_inclusive_booking_date() {
        let (connector, _server) = connector_with_mock("1234");
        let id = test_account_id();
        connector.accounts.lock().unwrap().insert(
            id.clone(),
            CachedAccount {
                account: Account::new("DE11123456780000000001", "GENODE23X42").unwrap(),
            },
        );
        let date = NaiveDate::from_ymd_opt(2015, 3, 1).unwrap();
        let rows = connector
            .transaction_history(&id, DateRange::new(date, date))
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.booked_on == date));
    }

    #[tokio::test]
    async fn connector_rejects_history_for_another_account() {
        let (connector, _server) = connector_with_mock("1234");
        let id = test_account_id();
        connector.accounts.lock().unwrap().insert(
            id.clone(),
            CachedAccount {
                account: Account::new("DE11123456780000000002", "GENODE23X42").unwrap(),
            },
        );
        let date = NaiveDate::from_ymd_opt(2015, 3, 1).unwrap();
        assert_eq!(
            connector
                .transaction_history(&id, DateRange::new(date, date))
                .await,
            Err(ConnectorError::OtherFailure)
        );
    }

    #[test]
    fn statement_account_identity_must_match_every_statement() {
        let account = Account::new("DE11123456780000000001", "GENODE23X42").unwrap();
        for value in [
            "DE11123456780000000001",
            "12345678/1",
            "12345678/0000000001",
            "12345678/01",
        ] {
            let data = format!(":20:REF\r\n:25:{value}\r\n");
            assert_eq!(validate_mt940_account(data.as_bytes(), &account), Ok(()));
        }
        for value in [
            "12345678/2",
            "87654321/1",
            "GENODE23X42/2",
            "GENODE23X42/1",
            "OTHERBIC/1",
            "1",
            "DE11123456780000000002",
            "",
        ] {
            let data = format!(":20:REF\r\n:25:{value}\r\n");
            assert_eq!(
                validate_mt940_account(data.as_bytes(), &account),
                Err(ConnectorError::OtherFailure)
            );
        }
        assert_eq!(
            validate_mt940_account(
                b":20:ONE\r\n:25:12345678/1\r\n:20:TWO\r\n:25:12345678/2\r\n",
                &account
            ),
            Err(ConnectorError::OtherFailure)
        );
        assert_eq!(
            validate_mt940_account(b":20:REF\r\n", &account),
            Err(ConnectorError::OtherFailure)
        );
        let berlin = Account::new("DE00100100100000000001", "PBNKDEFFXXX").unwrap();
        let hamburg = Account::new("DE00200100200000000001", "PBNKDEFFXXX").unwrap();
        for account in [&berlin, &hamburg] {
            assert!(validate_mt940_account(b":20:REF\r\n:25:PBNKDEFFXXX/1\r\n", account).is_err());
        }
        assert!(validate_mt940_account(b":20:REF\r\n:25:10010010/1\r\n", &berlin).is_ok());
        assert!(validate_mt940_account(b":20:REF\r\n:25:10010010/1\r\n", &hamburg).is_err());
    }

    fn test_account_id() -> AccountId {
        OpaqueId("test-account".to_owned())
    }

    #[test]
    fn account_identity_is_stable_and_does_not_expose_iban() {
        let bank = BankId("fints:12345678".to_owned());
        let first = account_id(&bank, "DE111234567800000001");
        assert_eq!(first, account_id(&bank, "DE111234567800000001"));
        assert_ne!(first, account_id(&bank, "DE111234567800000002"));
        assert!(!first.0.contains("DE111234567800000001"));
    }

    #[test]
    fn parses_booked_mt940_debits_and_credits_as_eur_minor_units() {
        let mt940 = b":20:3996-11-11111111\r\n\
:25:DABADKKK/111111-11111111\r\n\
:28C:00001/001\r\n\
:60F:C090924EUR54484,04\r\n\
:61:0909251001DR583,92NMSC1110030403010139//1234\r\n\
:86:Groceries\r\n\
:61:0910011001C5,00NMSC12346//BANK-2\r\n\
:86:Refund\r\n\
:62F:C091001EUR53905,12\r\n";

        let result = parse_booked_transactions(&test_account_id(), mt940).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(
            result[0].booked_on,
            NaiveDate::from_ymd_opt(2009, 10, 1).unwrap()
        );
        assert_eq!(result[0].amount_minor_units, -58392);
        assert_eq!(result[0].description, "Groceries");
        assert_eq!(result[1].amount_minor_units, 500);
        assert_eq!(
            result[1].booked_on,
            NaiveDate::from_ymd_opt(2009, 10, 1).unwrap()
        );
        assert_ne!(result[0].id, result[1].id);
    }

    #[test]
    fn first_statement_sheet_and_unstructured_continuation_are_preserved() {
        let statement = ":20:REF\r\n:25:12345678/1\r\n:28C:1/1\r\n:60F:C240101EUR1,00\r\n:61:2401010101C1,00NMSCREF//BANK\r\n:86:Payment\r\n -\r\ncontinued\r\n:62F:C240101EUR2,00\r\n-\r\n";
        let parsed = parse_booked_transactions(&test_account_id(), statement.as_bytes()).unwrap();
        assert!(parsed[0].description.contains(" -"));
        assert!(parsed[0].description.contains("continued"));
        assert!(validate_mt940_sequence(&statement.replace(":28C:1/1", ":28C:1/2")).is_err());
        assert!(validate_mt940_sequence(&statement.replace(":28C:1/1", ":28C:1")).is_ok());
    }
    #[test]
    fn reconciles_every_statement_before_filtering_dates() {
        let statement = ":20:REF\r\n:25:12345678/1\r\n:28C:1/1\r\n\
:60F:D240101EUR10,00\r\n\
:61:2401010101C15,00NMSCREF//ONE\r\n\
:61:2401020102RC2,00NMSCREF//TWO\r\n\
:62F:C240102EUR3,00\r\n";
        let date = NaiveDate::from_ymd_opt(2024, 1, 2).unwrap();
        let rows = booked_transactions_in_range(
            &test_account_id(),
            statement.as_bytes(),
            DateRange::new(date, date),
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].amount_minor_units, -200);
        for invalid in [
            statement.replace("C15,00", "C14,00"),
            statement.replace(":62F:C240102EUR3,00", ":62F:D240102EUR3,00"),
            statement.replace(":62F:C240102EUR3,00", ":62F:C240102USD3,00"),
            statement.replace(":60F:D240101EUR10,00", ":60F:D240101EUR10,001"),
            statement.replace(":61:2401010101C15,00NMSCREF//ONE\r\n", ""),
        ] {
            assert!(booked_transactions_in_range(
                &test_account_id(),
                invalid.as_bytes(),
                DateRange::new(date, date),
            )
            .is_err());
        }
        let second = ":20:REF2\r\n:25:12345678/1\r\n:28C:2/1\r\n\
:60F:C240103EUR3,00\r\n:62F:C240103EUR3,01\r\n";
        assert!(parse_booked_transactions(
            &test_account_id(),
            format!("{statement}{second}").as_bytes(),
        )
        .is_err());
    }

    #[test]
    fn history_enforces_inclusive_booking_dates() {
        let mt940 = b":20:REF\r\n\
:25:12345678/12345678\r\n\
:28C:1\r\n\
:60F:C240101EUR100,00\r\n\
:61:2401010101D1,00NMSCREF//BEFORE\r\n\
:61:2401010102D1,00NMSCREF//FIRST\r\n\
:61:2401030103D1,00NMSCREF//LAST\r\n\
:61:2401040104D1,00NMSCREF//AFTER\r\n\
:62F:C240104EUR96,00\r\n";
        let date = |day| NaiveDate::from_ymd_opt(2024, 1, day).unwrap();
        let selected = booked_transactions_in_range(
            &test_account_id(),
            mt940,
            DateRange::new(date(2), date(3)),
        )
        .unwrap();
        assert_eq!(
            selected.iter().map(|row| row.booked_on).collect::<Vec<_>>(),
            vec![date(2), date(3)]
        );
        let single = booked_transactions_in_range(
            &test_account_id(),
            mt940,
            DateRange::new(date(2), date(2)),
        )
        .unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].booked_on, date(2));
    }

    #[test]
    fn rejects_missing_or_duplicate_provider_references_and_invalid_amounts() {
        assert_eq!(decimal_minor_units(Decimal::new(1234, 2)), Ok(1234));
        assert_eq!(
            decimal_minor_units(Decimal::new(1, 3)),
            Err(ConnectorError::OtherFailure)
        );

        let without_reference = b":20:3996-11-11111111\r\n\
:25:DABADKKK/111111-11111111\r\n\
:28C:00001/001\r\n\
:60F:C090924EUR54484,04\r\n\
:61:0909250925D12,34NMSCNONREF\r\n\
:62F:C090925EUR54471,70\r\n";
        assert_eq!(
            parse_booked_transactions(&test_account_id(), without_reference),
            Err(ConnectorError::OtherFailure)
        );

        let duplicate_reference = b":20:3996-11-11111111\r\n\
:25:DABADKKK/111111-11111111\r\n\
:28C:00001/001\r\n\
:60F:C090924EUR54484,04\r\n\
            :61:0909250925D12,34NMSCREF1//SAME\r\n\
            :61:0909260926D12,34NMSCREF2//SAME\r\n\
:62F:C090926EUR54459,36\r\n";
        assert_eq!(
            parse_booked_transactions(&test_account_id(), duplicate_reference),
            Err(ConnectorError::OtherFailure)
        );
    }

    #[test]
    fn concatenates_history_pages_without_inserting_bytes() {
        let first_page = b":20:3996-11-11111111\r\n\
:25:DABADKKK/111111-11111111\r\n\
:28C:00001/001\r\n\
:60F:C240929EUR100,00\r\n\
:61:2409300930D1,00NMSCREFERENCE//BANK-";
        let second_page = b"REF-001\r\n:62F:C240930EUR99,00\r\n";
        let complete = b":20:3996-11-11111111\r\n\
:25:DABADKKK/111111-11111111\r\n\
:28C:00001/001\r\n\
:60F:C240929EUR100,00\r\n\
:61:2409300930D1,00NMSCREFERENCE//BANK-REF-001\r\n\
:62F:C240930EUR99,00\r\n";

        let mut paginated = Vec::new();
        append_booked_page(&mut paginated, first_page).unwrap();
        append_booked_page(&mut paginated, second_page).unwrap();
        let parsed_pages = parse_booked_transactions(&test_account_id(), &paginated).unwrap();
        let parsed_whole = parse_booked_transactions(&test_account_id(), complete).unwrap();
        assert_eq!(parsed_pages.len(), 1);
        assert_eq!(parsed_pages[0].id, parsed_whole[0].id);
    }

    #[test]
    fn rejects_history_aggregate_over_limit() {
        let mut aggregate = vec![0; MAX_HISTORY_BYTES];
        assert_eq!(
            append_booked_page(&mut aggregate, b"x"),
            Err(ConnectorError::OtherFailure)
        );
    }

    #[test]
    fn fixes_year_boundary_and_reversal_amounts_and_rejects_invalid_dates() {
        let mt940 = b":20:3996-11-11111111\r\n\
:25:DABADKKK/111111-11111111\r\n\
:28C:00001/001\r\n\
:60F:C241230EUR100,00\r\n\
:61:2412310101D1,00NMSCREF//YEAR-END\r\n\
:61:2412311231RC2,00NMSCREF//REV-DEBIT\r\n\
:61:2412311231RD3,00NMSCREF//REV-CREDIT\r\n\
:62F:C250101EUR100,00\r\n";
        let result = parse_booked_transactions(&test_account_id(), mt940).unwrap();
        assert_eq!(
            result[0].booked_on,
            NaiveDate::from_ymd_opt(2025, 1, 1).unwrap()
        );
        assert_eq!(result[0].amount_minor_units, -100);
        assert_eq!(result[1].amount_minor_units, -200);
        assert_eq!(result[2].amount_minor_units, 300);

        let invalid_date = std::str::from_utf8(mt940)
            .unwrap()
            .replace(":61:2412310101", ":61:2402300101");
        assert_eq!(
            parse_booked_transactions(&test_account_id(), invalid_date.as_bytes()),
            Err(ConnectorError::OtherFailure)
        );
    }

    #[test]
    fn february_29_entry_date_is_parsed_without_upstream_panic() {
        let mt940 = b":20:3996-11-11111111\r\n\
:25:DABADKKK/111111-11111111\r\n\
:28C:00001/001\r\n\
:60F:C240101EUR100,00\r\n\
:61:2412310229D1,00NMSCREF//LEAP\r\n\
:62F:C241231EUR99,00\r\n";
        let result = parse_booked_transactions(&test_account_id(), mt940).unwrap();
        assert_eq!(
            result[0].booked_on,
            NaiveDate::from_ymd_opt(2024, 2, 29).unwrap()
        );
    }

    #[test]
    fn validates_newlines_funds_codes_and_opening_date_sentinel() {
        let statement = ":20:REF\r\n:25:12345678/12345678\r\n:28C:1\r\n\
:60F:C240101EUR100,00\r\n:61:2412310229DR1,00NMSCREF//BANK\r\n\
:62F:C241231EUR99,00\r\n";
        let rows = parse_booked_transactions(&test_account_id(), statement.as_bytes()).unwrap();
        assert_eq!(
            rows[0].booked_on,
            NaiveDate::from_ymd_opt(2024, 2, 29).unwrap()
        );
        for invalid in [
            statement.replace("\r\n:61:", "\r:61:"),
            statement.replace("0229DR1", "0229DD1"),
            statement.replace("0229DR1", "0229Dr1"),
            statement.replace(":60F:C240101", ":60F:C000001"),
            statement.replace(":61:241231", ":61:000000"),
            statement.replace(":62F:C241231", ":62F:C000000"),
        ] {
            assert_eq!(
                parse_booked_transactions(&test_account_id(), invalid.as_bytes()),
                Err(ConnectorError::OtherFailure),
                "{invalid:?}"
            );
        }
        let no_funds_code = statement.replace("0229DR1", "0229D1");
        assert!(parse_booked_transactions(&test_account_id(), no_funds_code.as_bytes()).is_ok());
        assert!(parse_booked_transactions(
            &test_account_id(),
            statement.replace("\r\n", "\n").as_bytes()
        )
        .is_ok());
        assert!(parse_booked_transactions(
            &test_account_id(),
            statement.replace(":60F:", ":60M:").as_bytes()
        )
        .is_err());
        assert_eq!(
            parse_booked_transactions(
                &test_account_id(),
                statement.replace("2412310229", "241231").as_bytes()
            ),
            Err(ConnectorError::OtherFailure)
        );
    }

    #[test]
    fn retains_structured_remittance_continuations() {
        let statement = b":20:REF\r\n:25:12345678/1\r\n:28C:1\r\n\
:60F:C240101EUR100,00\r\n:61:2401010101D1,00NMSCREF//BANK\r\n\
:86:051?20first?60second?61third?62fourth?63fifth\r\n\
:62F:C240101EUR99,00\r\n";
        let rows = parse_booked_transactions(&test_account_id(), statement).unwrap();
        assert!(rows[0].description.contains("first"));
        assert!(rows[0].description.contains("secondthirdfourthfifth"));
        let invalid = String::from_utf8_lossy(statement).replace("D1,00", "D1,001");
        assert!(parse_booked_transactions(&test_account_id(), invalid.as_bytes()).is_err());
    }

    #[test]
    fn preserves_structured_details_with_empty_subfields() {
        let statement = ":20:REF\r\n:25:12345678/1\r\n:28C:1\r\n\
:60F:C240101EUR100,00\r\n:61:2401010101D1,00NMSCREF//BANK\r\n\
:86:051?20payment?31?32Bank\r\n:62F:C240101EUR99,00\r\n";
        for field in [
            "051?20payment?31?32Bank",
            "051?31?32Bank",
            "051?20payment?31",
            "051?20payment?31?32Bank?63original",
            "051?20payment?63original?31",
            "051?20payment?3",
            "051?20payment?x",
        ] {
            let input = statement.replace("051?20payment?31?32Bank", field);
            let rows = parse_booked_transactions(&test_account_id(), input.as_bytes()).unwrap();
            assert_eq!(rows[0].description, field);
        }
        let multiline = statement.replace(
            "051?20payment?31?32Bank",
            "051?20payment?6\r\n3original?31?32Bank",
        );
        let rows = parse_booked_transactions(&test_account_id(), multiline.as_bytes()).unwrap();
        assert_eq!(rows[0].description, "051?20payment?6\n3original?31?32Bank");
    }

    #[test]
    fn booking_year_is_unique_within_statement_period() {
        let statement = ":20:REF\r\n:25:12345678/1\r\n:28C:1\r\n\
:60F:C240101EUR100,00\r\n:61:2501010102D1,00NMSCREF//BANK\r\n\
:62F:C241231EUR99,00\r\n";
        let rows = parse_booked_transactions(&test_account_id(), statement.as_bytes()).unwrap();
        assert_eq!(
            rows[0].booked_on,
            NaiveDate::from_ymd_opt(2024, 1, 2).unwrap()
        );
        assert!(parse_booked_transactions(
            &test_account_id(),
            statement.replace(":62F:C241231", ":62F:C250202").as_bytes()
        )
        .is_err());
        assert!(parse_booked_transactions(
            &test_account_id(),
            statement.replace(":60F:C240101", ":60F:C000000").as_bytes()
        )
        .is_err());
    }

    #[test]
    fn intermediate_pages_require_a_matching_final_continuation() {
        let first = ":20:REF\r\n:25:12345678/1\r\n:28C:1/1\r\n\
:60F:C240101EUR100,00\r\n:62M:C240101EUR100,00\r\n";
        let last = ":20:REF\r\n:25:12345678/1\r\n:28C:1/2\r\n\
:60M:C240101EUR100,00\r\n:62F:C240101EUR100,00\r\n";
        assert!(parse_booked_transactions(&test_account_id(), first.as_bytes()).is_err());
        assert!(
            parse_booked_transactions(&test_account_id(), format!("{first}{last}").as_bytes())
                .is_ok()
        );
        for invalid in [
            last.replace(":60M:", ":60F:"),
            last.replace(":28C:1/2", ":28C:2/2"),
            last.replace(":28C:1/2", ":28C:1/3"),
            last.replace(":60M:C240101EUR100,00", ":60M:C240101EUR99,00"),
            last.replace(":62F:", ":62M:"),
        ] {
            assert!(parse_booked_transactions(
                &test_account_id(),
                format!("{first}{invalid}").as_bytes()
            )
            .is_err());
        }
        assert!(parse_booked_transactions(&test_account_id(), last.as_bytes()).is_err());
    }

    #[test]
    fn structured_details_join_physical_lines_but_plain_text_is_unchanged() {
        let text = ":20:REF\r\n:25:12345678/1\r\n:28C:1\r\n\
:60F:C240101EUR100,00\r\n:61:2401010101D1,00NMSCREF//BANK\r\n\
:86:051?20first?60sec\r\nond?61third?62fourth?6\r\n3fifth\r\n\
:62F:C240101EUR99,00\r\n";
        let rows = parse_booked_transactions(&test_account_id(), text.as_bytes()).unwrap();
        assert!(rows[0].description.contains("secondthirdfourthfifth"));
        let plain = text.replace(
            ":86:051?20first?60sec\r\nond?61third?62fourth?6\r\n3fifth",
            ":86:plain ?63 text\r\ncontinued",
        );
        let input = mt940_parser_input(&plain).unwrap();
        assert!(input.contains(":86:plain ?63 text\r\ncontinued\r\n"));
        for value in [
            "123plain ?63 text\r\ncontinued",
            "123 Payment\r\nsecond ?63 text",
        ] {
            let plain = text.replace(
                ":86:051?20first?60sec\r\nond?61third?62fourth?6\r\n3fifth",
                &format!(":86:{value}"),
            );
            let input = mt940_parser_input(&plain).unwrap();
            assert!(input.contains(&format!(":86:{value}\r\n")));
            let rows = parse_booked_transactions(&test_account_id(), plain.as_bytes()).unwrap();
            assert_eq!(rows[0].description, value.replace("\r\n", "\n"));
        }
        let unstructured = text.replace(
            ":86:051?20first?60sec\r\nond?61third?62fourth?6\r\n3fifth",
            ":86:999?63 first\r\nsecond ?63 text",
        );
        let input = mt940_parser_input(&unstructured).unwrap();
        assert!(input.contains(":86:X99?63 first\r\nsecond ?63 text\r\n"));
        let rows = parse_booked_transactions(&test_account_id(), unstructured.as_bytes()).unwrap();
        assert_eq!(rows[0].description, "999?63 first\nsecond ?63 text");
    }

    #[test]
    fn rejects_provider_references_that_would_be_trimmed() {
        let mt940 = b":20:3996-11-11111111\r\n\
:25:DABADKKK/111111-11111111\r\n\
:28C:00001/001\r\n\
:60F:C240929EUR100,00\r\n\
:61:240930D1,00NMSCREFERENCE//BANKREF \r\n\
:62F:C240930EUR99,00\r\n";
        assert_eq!(
            parse_booked_transactions(&test_account_id(), mt940),
            Err(ConnectorError::OtherFailure)
        );
    }

    #[test]
    fn account_bic_uses_validated_account_bank_code() {
        let login_bank = fints::bank_by_blz("10010010").unwrap();
        let account_bank = fints::bank_by_blz("12030000").unwrap();
        assert_ne!(login_bank.bic.as_str(), account_bank.bic.as_str());
        let iban_with_login_bank = "DE00100100100000000000";
        assert_eq!(
            account_bic("12030000", iban_with_login_bank),
            Some(account_bank.bic.as_str())
        );
        assert_eq!(
            account_bic("", iban_with_login_bank),
            Some(login_bank.bic.as_str())
        );
        assert_eq!(
            account_bic("99999999", iban_with_login_bank),
            Some(login_bank.bic.as_str())
        );
        assert_eq!(account_bic("", "GB29NWBK60161331926819"), None);
    }

    #[test]
    fn rejects_lossy_reference_characters() {
        let mt940 = b":20:3996-11-11111111\r\n\
:25:DABADKKK/111111-11111111\r\n\
:28C:00001/001\r\n\
:60F:C240929EUR100,00\r\n\
:61:240930D1,00NMSCREFERENCE//A!B\r\n\
:62F:C240930EUR99,00\r\n";
        assert_eq!(
            parse_booked_transactions(&test_account_id(), mt940),
            Err(ConnectorError::OtherFailure)
        );
    }

    #[test]
    fn bank_identity_is_namespaced_and_registry_endpoint_is_required() {
        let first = FinTsConnector::new("10010010", "user", "pin", "registered-id").unwrap();
        let second = FinTsConnector::new("12030000", "user", "pin", "registered-id").unwrap();
        assert_ne!(first.bank_id(), second.bank_id());
        assert!(matches!(
            FinTsConnector::new("unknown", "user", "pin", "id"),
            Err(ConnectorError::RequestFailure)
        ));
        assert!(matches!(
            FinTsConnector::new("10010010", "user", "pin", " "),
            Err(ConnectorError::RequestFailure)
        ));
        assert!(first.capabilities().account_discovery);
        assert!(first.capabilities().booked_balance);
        assert!(first.capabilities().transaction_history);
    }

    #[test]
    fn upstream_transport_decoding_errors_are_not_marked_retryable() {
        assert_eq!(
            map_fints_error(FinTSError::Transport("decode failed".to_owned())),
            ConnectorError::RequestFailure
        );
        assert_eq!(
            map_fints_error(FinTSError::Http {
                status: 503,
                message: "ignored".to_owned()
            }),
            ConnectorError::Transient(TransientFailure::TransportUnavailable)
        );
        assert_eq!(
            map_fints_error(FinTSError::Http {
                status: 500,
                message: "ignored".to_owned()
            }),
            ConnectorError::RequestFailure
        );
        assert_eq!(
            map_fints_error(FinTSError::Http {
                status: 429,
                message: "ignored".to_owned()
            }),
            ConnectorError::RateLimited
        );
    }

    #[test]
    fn operation_requires_an_explicit_pin_only_rule() {
        let mut params = BankParams::new();
        assert!(!operation_is_pin_only(&params, "HKSAL"));
        assert!(!operation_is_pin_only(&params, "HKKAZ"));
        params
            .operation_tan_required
            .insert(fints::SegmentType::new("HKSAL"), false);
        assert!(operation_is_pin_only(&params, "HKSAL"));
    }

    #[test]
    fn operation_rejects_missing_segment_capabilities() {
        let params = BankParams::new();
        assert!(!operation_supports_segment_version(&params, "HKSAL"));
        assert!(!operation_supports_segment_version(&params, "HKKAZ"));
    }
}
