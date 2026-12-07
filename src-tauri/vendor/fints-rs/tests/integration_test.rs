//! Integration tests for the fints crate against a python-fints mock server.
//!
//! These tests use the new protocol state machine (`Dialog<New>` → `Dialog<Synced>` →
//! `Dialog<Open>` etc.) and verify the full wire protocol (parser, serializer,
//! message envelope, transport) works end-to-end.
//!
//! Requirements:
//! - Python 3 must be available as `python3`
//! - No external Python packages needed (mock server uses stdlib only)

use std::io::BufRead;
use std::process::{Child, Command, Stdio};

use fints::protocol::*;
use fints::{Blz, UserId, Pin, ProductId, SegmentType};

/// Helper: spawn the Python mock server and return (child process, port).
fn spawn_mock_server() -> Option<(Child, u16)> {
    spawn_mock_server_scenario("")
}

fn spawn_mock_server_scenario(scenario: &str) -> Option<(Child, u16)> {
    let mock_script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("mock_server.py");

    if !mock_script.exists() {
        eprintln!("Mock server script not found at {:?}", mock_script);
        return None;
    }

    let mut child = Command::new("python3")
        .arg(&mock_script)
        .arg("0")
        .arg(scenario)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let stdout = child.stdout.take()?;
    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;

    if !line.starts_with("READY:") {
        eprintln!("Unexpected mock server output: {}", line);
        child.kill().ok();
        return None;
    }

    let port: u16 = line.trim().strip_prefix("READY:")?.parse().ok()?;
    std::thread::sleep(std::time::Duration::from_millis(100));
    Some((child, port))
}

struct MockServerGuard(Child);
impl Drop for MockServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn mock_url(port: u16) -> String {
    format!("http://127.0.0.1:{}/", port)
}

fn mock_dialog(port: u16) -> Dialog<New> {
    Dialog::new(
        &mock_url(port),
        &Blz::new("12345678"),
        &UserId::new("test1"),
        &Pin::new("1234"),
        &ProductId::new("TEST-123"),
    ).unwrap()
}

// ═══════════════════════════════════════════════════════════════════════════════
// Tests using the new protocol state machine
// ═══════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_sync_dialog() {
    // Spec: sync dialog → get system_id + BPD + UPD → end
    let (child, port) = match spawn_mock_server() {
        Some(v) => v,
        None => { eprintln!("Skipping: python3 not available"); return; }
    };
    let _guard = MockServerGuard(child);

    let dialog = mock_dialog(port);

    // Dialog<New> → sync() → Dialog<Synced>
    let (synced, response) = dialog.sync().await.expect("sync() failed");

    // System ID should be assigned (mock returns one via HISYN)
    assert!(synced.system_id().is_assigned(), "system_id should be assigned, got: {}", synced.system_id());

    // BPD should be populated
    assert!(synced.bank_params().bpd_version > 0, "BPD version should be > 0");
    assert!(!synced.bank_params().tan_methods.is_empty(), "Should have TAN methods");

    // UPD: should have accounts
    assert!(!synced.bank_params().accounts_from_upd.is_empty(), "Should have accounts from UPD");
    let has_test = synced.bank_params().accounts_from_upd.iter().any(|a| a.iban.as_str() == "DE17123456780000000001");
    assert!(has_test, "Should have test account DE17123456780000000001");

    // HIPINS: should know which ops need TAN
    assert!(!synced.bank_params().operation_tan_required.is_empty(), "HIPINS should be parsed");
    // Mock says HKSAL:N, HKKAZ:N — no TAN required
    assert_eq!(synced.bank_params().needs_tan(&SegmentType::new("HKSAL")), false, "HKSAL should not need TAN");
    assert_eq!(synced.bank_params().needs_tan(&SegmentType::new("HKKAZ")), false, "HKKAZ should not need TAN");

    // Response should have success code
    assert!(response.all_codes().any(|c| c.is_success()), "Should have success code");

    // Dialog<Synced> → end()
    let (params, sys_id) = synced.end().await.expect("end() failed");
    assert!(sys_id.is_assigned());
    assert!(params.bpd_version > 0);
}

#[tokio::test]
async fn test_init_no_tan_then_business_ops() {
    // Spec: init without HKTAN → Dialog<Open> → send business segments
    let (child, port) = match spawn_mock_server() {
        Some(v) => v,
        None => { eprintln!("Skipping: python3 not available"); return; }
    };
    let _guard = MockServerGuard(child);

    // First sync to get params
    let sync_dialog = mock_dialog(port);
    let (synced, _) = sync_dialog.sync().await.expect("sync failed");
    let (params, sys_id) = synced.end().await.expect("end failed");

    // Open a new dialog with the params we got
    let dialog = mock_dialog(port)
        .with_system_id(&sys_id)
        .with_params(&params);

    // Dialog<New> → init_no_tan() → Dialog<Open>
    let (mut open, _resp) = dialog.init_no_tan().await.expect("init_no_tan failed");

    // Create a validated Account (BIC required!)
    let account = Account::new("DE11123456780000000001", "GENODE23X42").unwrap();

    // Dialog<Open> → balance(&account) → typed BalanceResult
    let result = open.balance(&account).await.expect("balance() failed");
    match result {
        BalanceResult::Success(balance) => {
            assert_eq!(balance.amount.to_string(), "1523.42");
            assert_eq!(balance.currency.as_str(), "EUR");
        }
        BalanceResult::NeedTan(_) => panic!("Unexpected TAN requirement"),
        BalanceResult::Empty => panic!("No balance data"),
    }

    // Dialog<Open> → end()
    open.end().await.expect("end failed");
}

#[tokio::test]
async fn test_transactions_with_pagination() {
    // Spec: HKKAZ → response with data + 3040 (touchdown) → HKKAZ(touchdown) → more data
    let (child, port) = match spawn_mock_server() {
        Some(v) => v,
        None => { eprintln!("Skipping: python3 not available"); return; }
    };
    let _guard = MockServerGuard(child);

    // Sync + init
    let sync_dialog = mock_dialog(port);
    let (synced, _) = sync_dialog.sync().await.expect("sync failed");
    let (params, sys_id) = synced.end().await.expect("end failed");

    let dialog = mock_dialog(port).with_system_id(&sys_id).with_params(&params);
    let (mut open, _) = dialog.init_no_tan().await.expect("init failed");

    // Create a validated Account
    let account = Account::new("DE17123456780000000001", "GENODE23X42").unwrap();

    let start = chrono::NaiveDate::from_ymd_opt(2015, 1, 1).unwrap();
    let end_date = chrono::NaiveDate::from_ymd_opt(2015, 12, 31).unwrap();

    // Fetch transactions with pagination using typed API
    let mut all_mt940_booked: Vec<u8> = Vec::new();
    let mut touchdown: Option<fints::TouchdownPoint> = None;

    loop {
        let result = open.transactions(
            &account, start, end_date, touchdown.as_ref(),
        ).await.expect("transactions() failed");

        match result {
            TransactionResult::NeedTan(_) => panic!("Unexpected TAN requirement"),
            TransactionResult::Success(page) => {
                    if !page.booked.is_empty() {
                    if !all_mt940_booked.is_empty() { all_mt940_booked.extend_from_slice(b"\r\n"); }
                    all_mt940_booked.extend_from_slice(page.booked.as_bytes());
                }
                touchdown = page.touchdown;
                if touchdown.is_none() { break; }
            }
        }
    }

    // Parse MT940
    assert!(!all_mt940_booked.is_empty(), "Should have MT940 data");

    let (cow, _, _) = encoding_rs::WINDOWS_1252.decode(&all_mt940_booked);
    let cleaned: String = cow.lines()
        .filter(|l| { let t = l.trim(); !t.is_empty() && t != "-" && t != "--" })
        .collect::<Vec<_>>().join("\r\n") + "\r\n";
    let sanitized = mt940::sanitizers::to_swift_charset(&cleaned);
    let messages = mt940::parse_mt940(&sanitized).expect("MT940 parse failed");

    let tx_count: usize = messages.iter().map(|m| m.statement_lines.len()).sum();
    assert_eq!(tx_count, 3, "Expected 3 transactions across pagination, got {}", tx_count);

    let first = &messages[0].statement_lines[0];
    assert_eq!(first.amount.to_string(), "182.34");

    open.end().await.ok();
}

#[tokio::test]
async fn test_wrong_pin() {
    // Spec: wrong PIN → 9340/9910 error
    let (child, port) = match spawn_mock_server() {
        Some(v) => v,
        None => { eprintln!("Skipping: python3 not available"); return; }
    };
    let _guard = MockServerGuard(child);

    let dialog = Dialog::new(
        &mock_url(port),
        &Blz::new("12345678"),
        &UserId::new("test1"),
        &Pin::new("wrong_pin"),
        &ProductId::new("TEST-123"),
    ).unwrap();

    let result = dialog.sync().await;
    assert!(matches!(result, Err(fints::FinTSError::PinWrong)));
}

#[tokio::test]
async fn test_sepa_accounts_from_upd() {
    // Spec: HIUPD in sync response → SEPA accounts
    let (child, port) = match spawn_mock_server() {
        Some(v) => v,
        None => { eprintln!("Skipping: python3 not available"); return; }
    };
    let _guard = MockServerGuard(child);

    let dialog = mock_dialog(port);

    let (synced, _) = dialog.sync().await.expect("sync failed");
    let accounts = &synced.bank_params().accounts_from_upd;

    assert!(!accounts.is_empty(), "Should have at least one account from UPD");
    assert!(
        accounts.iter().any(|a| a.iban.as_str() == "DE17123456780000000001"),
        "Should have test account, got: {:?}",
        accounts.iter().map(|a| &a.iban).collect::<Vec<_>>()
    );

    synced.end().await.ok();
}

#[tokio::test]
async fn malformed_upd_fails_account_discovery() {
    let (child, port) = spawn_mock_server_scenario("malformed_upd").expect("mock server");
    let _guard = MockServerGuard(child);
    assert!(matches!(mock_dialog(port).sync().await, Err(fints::error::FinTSError::Parse(_))));
}

#[tokio::test]
async fn authentication_failure_precedes_malformed_parameters() {
    let (child, port) = spawn_mock_server_scenario("auth_malformed_upd").expect("mock server");
    let _guard = MockServerGuard(child);
    assert!(matches!(mock_dialog(port).sync().await, Err(fints::FinTSError::PinWrong)));
    assert!(matches!(mock_dialog(port).init().await, Err(fints::FinTSError::PinWrong)));
    assert!(matches!(mock_dialog(port).init_no_tan().await, Err(fints::FinTSError::PinWrong)));
}

#[tokio::test]
async fn pending_authentication_precedes_malformed_parameters() {
    let (child, port) = spawn_mock_server_scenario("pending_malformed_upd").expect("mock server");
    let _guard = MockServerGuard(child);
    assert!(matches!(mock_dialog(port).sync().await, Err(fints::FinTSError::TanRequired)));
    assert!(matches!(mock_dialog(port).init().await, Err(fints::FinTSError::TanRequired)));
    assert!(matches!(mock_dialog(port).init_no_tan().await, Err(fints::FinTSError::TanRequired)));
}

#[tokio::test]
async fn synchronization_requires_new_system_id_in_response() {
    for scenario in ["missing_hisyn", "zero_hisyn", "empty_hisyn", "duplicate_hisyn", "wrong_hisyn_reference"] {
        let (child, port) = spawn_mock_server_scenario(scenario).expect("mock server");
        let _guard = MockServerGuard(child);
        assert!(matches!(mock_dialog(port).with_system_id(&fints::SystemId::new("old"))
            .sync().await, Err(fints::FinTSError::Parse(_))), "{scenario}");
    }
}

#[tokio::test]
async fn initialization_errors_close_the_assigned_dialog() {
    for (scenario, pending) in [("cleanup_malformed", false), ("pending_3955", true), ("pending_3956", true)] {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("closed");
        let scenario = format!("{scenario}:{}", marker.display());
        let (child, port) = spawn_mock_server_scenario(&scenario).expect("mock server");
        let _guard = MockServerGuard(child);
        let result = mock_dialog(port).init_no_tan().await;
        if pending {
            assert!(matches!(result, Err(fints::FinTSError::TanRequired)));
        } else {
            assert!(matches!(result, Err(fints::FinTSError::Parse(_))));
        }
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "HKEND");
    }
}

#[tokio::test]
async fn initial_no_entries_with_booked_data_is_rejected() {
    let (child, port) = spawn_mock_server_scenario("no_entry_first_with_data").expect("mock server");
    let _guard = MockServerGuard(child);
    let (synced, _) = mock_dialog(port).sync().await.unwrap();
    let (params, id) = synced.end().await.unwrap();
    let (mut open, _) = mock_dialog(port).with_system_id(&id).with_params(&params).init_no_tan().await.unwrap();
    let account = Account::new("DE17123456780000000001", "GENODE23X42").unwrap();
    let date = chrono::NaiveDate::from_ymd_opt(2015, 1, 1).unwrap();
    assert!(matches!(open.transactions(&account, date, date, None).await, Err(fints::FinTSError::Parse(_))));
    open.end().await.unwrap();
}

#[tokio::test]
async fn partial_balance_is_not_final() {
    let (child, port) = spawn_mock_server_scenario("partial_balance").expect("mock server");
    let _guard = MockServerGuard(child);
    let (synced, _) = mock_dialog(port).sync().await.expect("sync");
    let (params, sys_id) = synced.end().await.expect("end");
    let (mut open, _) = mock_dialog(port).with_system_id(&sys_id)
        .with_params(&params).init_no_tan().await.expect("init");
    let account = Account::new("DE17123456780000000001", "GENODE23X42").unwrap();
    assert!(matches!(open.balance(&account).await, Err(fints::FinTSError::Parse(_))));
}

#[tokio::test]
async fn no_entries_is_valid_only_for_the_initial_request() {
    for scenario in ["no_entry_first", "no_entry_continuation", "no_entry_continuation_with_data"] {
        let (child, port) = spawn_mock_server_scenario(scenario).expect("mock server");
        let _guard = MockServerGuard(child);
        let (synced, _) = mock_dialog(port).sync().await.expect("sync");
        let (params, sys_id) = synced.end().await.expect("end");
        let (mut open, _) = mock_dialog(port).with_system_id(&sys_id)
            .with_params(&params).init_no_tan().await.expect("init");
        let account = Account::new("DE17123456780000000001", "GENODE23X42").unwrap();
        let start = chrono::NaiveDate::from_ymd_opt(2015, 1, 1).unwrap();
        let end = chrono::NaiveDate::from_ymd_opt(2015, 12, 31).unwrap();
        let first = open.transactions(&account, start, end, None).await.expect("first page");
        let TransactionResult::Success(page) = first else { panic!("unexpected TAN") };
        if scenario == "no_entry_first" {
            assert!(page.booked.is_empty());
            assert!(page.touchdown.is_none());
        } else {
            let point = page.touchdown.expect("continuation");
            assert!(matches!(open.transactions(&account, start, end, Some(&point)).await,
                Err(fints::FinTSError::Parse(_))));
        }
        open.end().await.expect("end");
    }
}

#[tokio::test]
async fn missing_hikaz_fails_first_and_continuation_pages() {
    for scenario in ["missing_first", "missing_continuation"] {
        let (child, port) = spawn_mock_server_scenario(scenario).expect("mock server");
        let _guard = MockServerGuard(child);
        let (synced, _) = mock_dialog(port).sync().await.expect("sync");
        let (params, sys_id) = synced.end().await.expect("end");
        let (mut open, _) = mock_dialog(port).with_system_id(&sys_id)
            .with_params(&params).init_no_tan().await.expect("init");
        let account = Account::new("DE17123456780000000001", "GENODE23X42").unwrap();
        let start = chrono::NaiveDate::from_ymd_opt(2015, 1, 1).unwrap();
        let end = chrono::NaiveDate::from_ymd_opt(2015, 12, 31).unwrap();
        let first = open.transactions(&account, start, end, None).await;
        if scenario == "missing_first" {
            assert!(matches!(first, Err(fints::error::FinTSError::Parse(_))));
        } else {
            let point = match first.expect("first page") {
                TransactionResult::Success(page) => page.touchdown.expect("continuation"),
                TransactionResult::NeedTan(_) => panic!("unexpected TAN"),
            };
            assert!(matches!(open.transactions(&account, start, end, Some(&point)).await,
                Err(fints::error::FinTSError::Parse(_))));
        }
    }
}

#[tokio::test]
async fn signed_hisal_amounts_fail_balance_request() {
    for scenario in ["negative_booked", "negative_pending"] {
        let (child, port) = spawn_mock_server_scenario(scenario).expect("mock server");
        let _guard = MockServerGuard(child);
        let (synced, _) = mock_dialog(port).sync().await.expect("sync");
        let (params, sys_id) = synced.end().await.expect("end");
        let (mut open, _) = mock_dialog(port).with_system_id(&sys_id)
            .with_params(&params).init_no_tan().await.expect("init");
        let account = Account::new("DE11123456780000000001", "GENODE23X42").unwrap();
        assert!(matches!(open.balance(&account).await, Err(fints::error::FinTSError::Parse(_))));
    }
}

#[tokio::test]
async fn successful_initialization_requires_an_assigned_dialog() {
    let (child, port) = spawn_mock_server_scenario("unassigned_dialog").expect("mock server");
    let _guard = MockServerGuard(child);
    assert!(matches!(mock_dialog(port).sync().await, Err(fints::FinTSError::Parse(_))));
    assert!(matches!(mock_dialog(port).init().await, Err(fints::FinTSError::Parse(_))));
    assert!(matches!(mock_dialog(port).init_no_tan().await, Err(fints::FinTSError::Parse(_))));

    let wrong_pin = Dialog::new(
        &mock_url(port), &Blz::new("12345678"), &UserId::new("test1"),
        &Pin::new("wrong"), &ProductId::new("TEST-123"),
    ).unwrap();
    assert!(matches!(wrong_pin.sync().await, Err(fints::FinTSError::PinWrong)));
    let wrong_pin_init = Dialog::new(
        &mock_url(port), &Blz::new("12345678"), &UserId::new("test1"),
        &Pin::new("wrong"), &ProductId::new("TEST-123"),
    ).unwrap();
    assert!(matches!(wrong_pin_init.init().await, Err(fints::FinTSError::PinWrong)));
    let wrong_pin_no_tan = Dialog::new(
        &mock_url(port), &Blz::new("12345678"), &UserId::new("test1"),
        &Pin::new("wrong"), &ProductId::new("TEST-123"),
    ).unwrap();
    assert!(matches!(wrong_pin_no_tan.init_no_tan().await, Err(fints::FinTSError::PinWrong)));
}

#[tokio::test]
async fn successful_initialization_accepts_an_assigned_dialog() {
    let (child, port) = spawn_mock_server_scenario("initialization_control").expect("mock server");
    let _guard = MockServerGuard(child);
    assert!(mock_dialog(port).sync().await.is_ok());
    assert!(matches!(mock_dialog(port).init().await, Ok(InitResult::Opened(_, _))));
    assert!(mock_dialog(port).init_no_tan().await.is_ok());
}

#[tokio::test]
async fn contradictory_or_missing_booked_currency_fails_balance_request() {
    for scenario in ["currency_mismatch", "missing_booked_currency"] {
        let (child, port) = spawn_mock_server_scenario(scenario).expect("mock server");
        let _guard = MockServerGuard(child);
        let (synced, _) = mock_dialog(port).sync().await.expect("sync");
        let (params, sys_id) = synced.end().await.expect("end");
        let (mut open, _) = mock_dialog(port).with_system_id(&sys_id)
            .with_params(&params).init_no_tan().await.expect("init");
        let account = Account::new("DE11123456780000000001", "GENODE23X42").unwrap();
        assert!(matches!(open.balance(&account).await, Err(fints::FinTSError::Parse(_))), "{scenario}");
    }
}

#[tokio::test]
async fn balance_rejects_a_different_or_unverifiable_account() {
    let (child, port) = spawn_mock_server_scenario("").expect("mock server");
    let _guard = MockServerGuard(child);
    let (synced, _) = mock_dialog(port).sync().await.expect("sync");
    let (params, sys_id) = synced.end().await.expect("end");
    let (mut open, _) = mock_dialog(port).with_system_id(&sys_id)
        .with_params(&params).init_no_tan().await.expect("init");
    for iban in ["DE87123456780000000002", "DE171234567800000001", "GB29NWBK60161331926819"] {
        let account = Account::new(iban, "GENODE23X42").unwrap();
        assert!(matches!(open.balance(&account).await, Err(fints::error::FinTSError::Parse(_))), "{iban}");
    }
}

#[tokio::test]
async fn test_hipins_parsed() {
    // Spec: HIPINS → operation TAN requirements
    let (child, port) = match spawn_mock_server() {
        Some(v) => v,
        None => { eprintln!("Skipping: python3 not available"); return; }
    };
    let _guard = MockServerGuard(child);

    let dialog = mock_dialog(port);

    let (synced, _) = dialog.sync().await.expect("sync failed");
    let params = synced.bank_params();

    // Mock HIPINS has HKSPA:N, HKKAZ:N, HKSAL:N, HKTAN:N
    assert!(!params.operation_tan_required.is_empty(), "HIPINS should be parsed");
    assert_eq!(params.needs_tan(&SegmentType::new("HKSAL")), false);
    assert_eq!(params.needs_tan(&SegmentType::new("HKKAZ")), false);
    assert_eq!(params.needs_tan(&SegmentType::new("HKSPA")), false);
    assert_eq!(params.needs_tan(&SegmentType::new("HKCCS")), true);

    synced.end().await.ok();
}

// ═══════════════════════════════════════════════════════════════════════════════
// Tests using the Rust mock server (fints-server binary)
// ═══════════════════════════════════════════════════════════════════════════════

/// Helper: spawn the Rust mock server binary and return (child process, port).
fn spawn_rust_mock_server() -> Option<(std::process::Child, u16)> {
    let bin = assert_cmd::cargo::cargo_bin("fints-server");
    if !bin.exists() {
        return None;
    }

    let mut child = std::process::Command::new(&bin)
        .args(["--port", "0", "--print-ready", "--tan-mode", "none"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;

    use std::io::BufRead;
    let stdout = child.stdout.take()?;
    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let port: u16 = line.trim().strip_prefix("READY:")?.parse().ok()?;
    std::thread::sleep(std::time::Duration::from_millis(100));
    Some((child, port))
}

#[tokio::test]
async fn test_rust_server_sync_dialog() {
    let (child, port) = match spawn_rust_mock_server() {
        Some(v) => v,
        None => {
            eprintln!("Skipping: fints-server not built");
            return;
        }
    };
    let _guard = MockServerGuard(child);

    let dialog = mock_dialog(port);
    let (synced, _) = dialog.sync().await.expect("sync failed against Rust server");
    assert!(synced.system_id().is_assigned());
    assert!(synced.bank_params().bpd_version > 0);
    synced.end().await.ok();
}

#[tokio::test]
async fn test_rust_server_balance() {
    let (child, port) = match spawn_rust_mock_server() {
        Some(v) => v,
        None => {
            eprintln!("Skipping: fints-server not built");
            return;
        }
    };
    let _guard = MockServerGuard(child);

    let sync_dialog = mock_dialog(port);
    let (synced, _) = sync_dialog.sync().await.expect("sync failed");
    let (params, sys_id) = synced.end().await.expect("end failed");

    let dialog = mock_dialog(port).with_system_id(&sys_id).with_params(&params);
    let (mut open, _) = dialog.init_no_tan().await.expect("init failed");

    let account = Account::new("DE11123456780000000001", "GENODE23X42").unwrap();
    let result = open.balance(&account).await.expect("balance failed");

    match result {
        BalanceResult::Success(balance) => {
            assert_eq!(balance.amount.to_string(), "1523.42");
        }
        _ => panic!("Expected balance success"),
    }
    open.end().await.ok();
}
