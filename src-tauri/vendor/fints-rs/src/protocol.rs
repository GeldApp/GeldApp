//! FinTS 3.0 Protocol State Machine (spec-aligned).
//!
//! Implements the dialog lifecycle as defined in FinTS 3.0 Formals (2017-10-06)
//! and PIN/TAN Security (2020-07-10).
//!
//! ## Dialog types (spec Chapter C)
//!
//! - **Synchronization dialog**: HKIDN + HKVVB + HKSYN → get system_id → HKEND.
//!   Marked by presence of HKSYN. Business segments are forbidden (banks return 9110).
//! - **Normal dialog**: HKIDN + HKVVB [+ HKTAN:4] → [TAN confirmation] → business ops → HKEND.
//!
//! ## State machine (spec Chapter C, Section 6)
//!
//! ```text
//!   Dialog<New>
//!       │
//!       ├── sync()           → (Dialog<Synced>, Response)      [sync dialog]
//!       │
//!       └── init()           → InitResult                      [normal dialog]
//!             ├── Opened(Dialog<Open>)                            response 0010/0020
//!             └── TanRequired(Dialog<TanPending>, TanChallenge)   response 0030/3955
//!
//!   Dialog<Synced>
//!       └── end()            → (BankParams, String)             [get params + system_id]
//!
//!   Dialog<Open>
//!       ├── send()           → SendResult                       [business segment]
//!       │     ├── Success(Response)                               response 0020
//!       │     ├── NeedTan(Dialog<TanPending>, TanChallenge)       response 0030/3955
//!       │     └── Touchdown(Response, String)                     response 3040
//!       └── end()            → ()                               [HKEND]
//!
//!   Dialog<TanPending>
//!       ├── poll()           → PollResult                       [HKTAN process S]
//!       │     ├── Confirmed(Dialog<Open>, Response)               response 0020
//!       │     └── Pending(Dialog<TanPending>)                     response 3955/3956
//!       ├── submit_tan()     → (Dialog<Open>, Response)         [HKTAN process 2]
//!       └── cancel()         → ()                               [HKEND]
//! ```

use std::collections::HashMap;
use std::marker::PhantomData;
use tracing::{debug, info};

use chrono::NaiveDate;

use crate::error::{FinTSError, Result};
use crate::message;
use crate::parser::{self, RawSegment, DEG};
use crate::segments::response::*;
use crate::transport::FinTSConnection;
use crate::types::*;

// ═══════════════════════════════════════════════════════════════════════════════
// Typestate markers (per spec dialog states)
// ═══════════════════════════════════════════════════════════════════════════════

/// Dialog not yet started. Can transition to `Synced` or `Open`/`TanPending`.
#[derive(Debug)]
pub struct New;
/// Synchronization dialog: system_id obtained, BPD/UPD cached. No business ops allowed.
#[derive(Debug)]
pub struct Synced;
/// Dialog is open and authenticated. Business segments can be sent.
#[derive(Debug)]
pub struct Open;
/// A TAN challenge is pending (either from init or from a business segment).
#[derive(Debug)]
pub struct TanPending;

// ═══════════════════════════════════════════════════════════════════════════════
// Typed business segments — replaces raw Vec<DEG> at all internal boundaries
// ═══════════════════════════════════════════════════════════════════════════════

/// A typed FinTS business segment. Every field is validated at construction.
/// This is the ONLY way to construct segments within the crate — raw DEG
/// builders are never called directly from protocol or workflow code.
#[derive(Debug, Clone)]
pub(crate) enum Segment {
    /// HKIDN: Identifikation (dialog init)
    Identify { blz: Blz, user_id: UserId, system_id: SystemId },
    /// HKVVB: Verarbeitungsvorbereitung
    ProcessPrep { bpd_version: u16, upd_version: u16, product_id: ProductId },
    /// HKSYN: Synchronisierung (get system_id)
    Sync,
    /// HKSAL: Saldenabfrage (balance request)
    Balance { account: Account },
    /// HKKAZ: Kontoumsätze (transaction request)
    Transactions {
        account: Account,
        start_date: NaiveDate,
        end_date: NaiveDate,
        touchdown: Option<TouchdownPoint>,
    },
    /// HKWPD: Wertpapierdepotaufstellung (securities holdings request)
    Holdings {
        account: Account,
        currency: Option<Currency>,
        touchdown: Option<TouchdownPoint>,
    },
    /// HKTAN process 4: initiate TAN for a referenced segment
    TanProcess4 { reference_seg: SegmentRef, tan_medium: Option<TanMediumName> },
    /// HKTAN process S: poll decoupled TAN status
    TanPollDecoupled { task_reference: TaskReference, tan_medium: Option<TanMediumName> },
    /// HKTAN process 2: submit TAN response
    TanProcess2 { task_reference: TaskReference, tan_medium: Option<TanMediumName> },
    /// HKEND: dialog end
    End { dialog_id: DialogId },
}

impl Segment {
    /// Convert to raw DEGs using bank parameters for version selection.
    pub(crate) fn to_degs(&self, params: &BankParams) -> Vec<DEG> {
        use crate::segments::builder::*;
        match self {
            Segment::Identify { blz, user_id, system_id } => {
                hkidn(0, blz.as_str(), user_id.as_str(), system_id.as_str())
            }
            Segment::ProcessPrep { bpd_version, upd_version, product_id } => {
                hkvvb(0, *bpd_version, *upd_version, product_id.as_str())
            }
            Segment::Sync => {
                hksyn(0)
            }
            Segment::Balance { account } => {
                let version = params.supported_version("HISALS", 7).max(5);
                hksal(0, version, account.iban(), account.bic(), None)
            }
            Segment::Transactions { account, start_date, end_date, touchdown } => {
                let version = params.supported_version("HIKAZS", 7).max(5);
                hkkaz(0, version, account.iban(), account.bic(), *start_date, *end_date, touchdown.as_ref().map(|t| t.as_str()))
            }
            Segment::Holdings { account, currency, touchdown } => {
                let version = params.supported_version("HIWPDS", 7).max(1);
                hkwpd(0, version, account.iban(), account.bic(), currency.as_ref().map(|c| c.as_str()), touchdown.as_ref().map(|t| t.as_str()))
            }
            Segment::TanProcess4 { reference_seg, tan_medium } => {
                let version = params.hktan_version();
                hktan_process4(0, version, reference_seg.as_str(), tan_medium.as_ref().map(|t| t.as_str()))
            }
            Segment::TanPollDecoupled { task_reference, tan_medium } => {
                let version = params.hktan_version();
                hktan_process_s(0, version, task_reference.as_str(), tan_medium.as_ref().map(|t| t.as_str()))
            }
            Segment::TanProcess2 { task_reference, tan_medium } => {
                let version = params.hktan_version();
                hktan_process2(0, version, task_reference.as_str(), tan_medium.as_ref().map(|t| t.as_str()))
            }
            Segment::End { dialog_id } => {
                hkend(0, dialog_id.as_str())
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// Result of dialog init — response-driven transition
// ═══════════════════════════════════════════════════════════════════════════════

/// Result of `Dialog::init()`. Per the spec, the bank either accepts the dialog
/// (0010/0020) or requires SCA (0030/3955).
pub enum InitResult {
    /// Dialog opened, no TAN needed. Ready for business segments.
    Opened(Dialog<Open>, Response),
    /// Bank requires TAN on init (SCA). Must confirm before business ops.
    TanRequired(Dialog<TanPending>, TanChallenge, Response),
}

// ═══════════════════════════════════════════════════════════════════════════════
// Result of sending a business segment — response-driven transition
// ═══════════════════════════════════════════════════════════════════════════════

/// Result of `Dialog<Open>::send()`. Per the spec, three outcomes are possible.
pub enum SendResult {
    /// 0020: Order executed. Response contains the result data (HISAL, HIKAZ, etc.).
    Success(Response),
    /// 0030/3955: TAN required for this operation. Dialog transitions to TanPending.
    NeedTan(Dialog<TanPending>, TanChallenge, Response),
    /// 3040: More data available (pagination). Response contains partial data
    /// plus a touchdown point string for the next request.
    Touchdown(Response, String),
}

// ═══════════════════════════════════════════════════════════════════════════════
// Result of polling TAN — response-driven transition
// ═══════════════════════════════════════════════════════════════════════════════

/// Result of `Dialog<TanPending>::poll()`.
pub enum PollResult {
    /// TAN confirmed. Dialog returns to Open state.
    Confirmed(Dialog<Open>, Response),
    /// TAN still pending (3955/3956). Dialog remains in TanPending.
    Pending(Dialog<TanPending>),
}

// ═══════════════════════════════════════════════════════════════════════════════
// Parsed bank response
// ═══════════════════════════════════════════════════════════════════════════════

/// Parsed response from the bank after sending a message.
#[derive(Debug)]
pub struct Response {
    /// All segments from the response (including inner HNVSD segments).
    pub segments: Vec<RawSegment>,
    /// Global response codes (from HIRMG).
    pub global_codes: Vec<ResponseCode>,
    /// Segment-specific response codes (from HIRMS).
    pub segment_codes: Vec<ResponseCode>,
}

impl Response {
    pub fn find_segments(&self, seg_type: &str) -> Vec<&RawSegment> {
        self.segments.iter().filter(|s| s.segment_type() == seg_type).collect()
    }

    pub fn find_segment(&self, seg_type: &str) -> Option<&RawSegment> {
        self.segments.iter().find(|s| s.segment_type() == seg_type)
    }

    pub fn all_codes(&self) -> impl Iterator<Item = &ResponseCode> {
        self.global_codes.iter().chain(self.segment_codes.iter())
    }

    /// TAN/pending codes always take precedence over an SCA exemption.
    pub fn needs_tan(&self) -> bool {
        self.all_codes()
            .any(|c| c.is_tan_required() || c.is_decoupled() || c.is_decoupled_pending())
    }

    /// 3955 = decoupled TAN (pushTAN initiated).
    pub fn is_decoupled(&self) -> bool {
        self.all_codes().any(|c| c.is_decoupled())
    }

    /// 3955/3956 = decoupled TAN still pending.
    pub fn is_decoupled_pending(&self) -> bool {
        self.all_codes().any(|c| c.is_decoupled_pending())
    }

    /// 3076 = no strong authentication required (SCA exemption).
    pub fn has_sca_exemption(&self) -> bool {
        self.all_codes().any(|c| c.kind == ResponseCodeKind::ScaExemption)
    }

    /// 3040 = more data available (touchdown/pagination).
    /// Returns the touchdown point if found.
    pub fn touchdown(&self) -> Option<TouchdownPoint> {
        find_touchdown(&self.segment_codes)
            .or_else(|| find_touchdown(&self.global_codes))
    }

    /// Extract HITAN challenge from response.
    pub fn get_tan_challenge(&self) -> Option<TanChallenge> {
        if let Some(hitan) = self.find_segment("HITAN") {
            let (task_ref, challenge, hhduc) = parse_hitan(hitan);
            if !task_ref.is_empty() || !challenge.is_empty() {
                return Some(TanChallenge {
                    challenge: ChallengeText::new(challenge),
                    challenge_hhduc: hhduc.map(HhdUcData),
                    task_reference: TaskReference::new(task_ref),
                    decoupled: self.is_decoupled(),
                });
            }
        }
        None
    }

    /// Check for fatal errors. Returns `Ok(())` if no errors.
    pub fn check_errors(&self) -> Result<()> {
        if self.all_codes().any(|code| matches!(code.code(), "3938" | "9075")) {
            return Err(FinTSError::Auth("Bank requires authentication".into()));
        }
        if let Some(code) = self.all_codes().find(|code| {
            matches!(code.kind, ResponseCodeKind::PinWrong | ResponseCodeKind::PinInvalid | ResponseCodeKind::AccountLocked | ResponseCodeKind::AuthenticationMissing)
        }) {
            return Err(match code.kind {
                ResponseCodeKind::AccountLocked => FinTSError::AccountLocked,
                ResponseCodeKind::AuthenticationMissing => FinTSError::Auth(code.text.clone()),
                _ => FinTSError::PinWrong,
            });
        }
        for code in self.all_codes() {
            if code.kind.is_error() {
                return Err(FinTSError::BankError {
                    kind: code.kind.clone(),
                    message: code.text.clone(),
                });
            }
        }
        Ok(())
    }

    /// Extract allowed TAN security functions from code 3920.
    pub fn allowed_security_functions(&self) -> Vec<SecurityFunction> {
        extract_allowed_security_functions(&self.segment_codes)
            .into_iter()
            .chain(extract_allowed_security_functions(&self.global_codes))
            .collect()
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// TAN challenge
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TanChallenge {
    pub challenge: ChallengeText,
    pub challenge_hhduc: Option<HhdUcData>,
    pub task_reference: TaskReference,
    pub decoupled: bool,
}

// ═══════════════════════════════════════════════════════════════════════════════
// Bank parameters
// ═══════════════════════════════════════════════════════════════════════════════

/// Cached bank and user parameters discovered during sync/init.
#[derive(Debug, Clone)]
pub struct BankParams {
    pub bpd_version: u16,
    pub upd_version: u16,
    pub bpd_segments: Vec<RawSegment>,
    pub upd_segments: Vec<RawSegment>,
    pub tan_methods: Vec<TanMethod>,
    pub selected_security_function: SecurityFunction,
    pub selected_tan_medium: Option<TanMediumName>,
    pub accounts_from_upd: Vec<SepaAccount>,
    pub operation_tan_required: HashMap<SegmentType, bool>,
    pub allowed_security_functions: Vec<SecurityFunction>,
    pub preferred_security_function: Option<SecurityFunction>,
}

impl BankParams {
    pub fn new() -> Self {
        Self {
            bpd_version: 0, upd_version: 0,
            bpd_segments: Vec::new(), upd_segments: Vec::new(),
            tan_methods: Vec::new(),
            selected_security_function: SecurityFunction::pin_only(),
            selected_tan_medium: None,
            accounts_from_upd: Vec::new(),
            operation_tan_required: HashMap::new(),
            allowed_security_functions: Vec::new(),
            preferred_security_function: None,
        }
    }

    /// Ingest BPD/UPD/HITANS/HIPINS from a response.
    pub fn ingest_response(&mut self, response: &Response, _system_id: &mut SystemId) -> Result<()> {
        let accounts = response.segments.iter()
            .filter(|seg| seg.segment_type() == "HIUPD")
            .map(|seg| {
                if seg.segment_version() == 6 && seg.deg_count() > 10
                    && seg.deg(1).is_empty()
                    && seg.deg(2).is_empty()
                    && (10..seg.deg_count()).any(|i| !seg.deg(i).get_str(0).is_empty())
                {
                    Ok(None)
                } else {
                    parse_hiupd(seg).map(Some).ok_or_else(|| FinTSError::Parse("Malformed HIUPD account data".into()))
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let mut accounts = accounts.into_iter();
        let refresh_bpd = response
            .segments
            .iter()
            .any(|seg| seg.segment_type() == "HIBPA");
        let refresh_upd = response
            .segments
            .iter()
            .any(|seg| seg.segment_type() == "HIUPA");
        if refresh_bpd {
            self.bpd_segments.clear();
            self.tan_methods.clear();
            self.operation_tan_required.clear();
            self.allowed_security_functions.clear();
            self.selected_tan_medium = None;
        }
        if refresh_upd {
            self.upd_segments.clear();
            self.accounts_from_upd.clear();
        }
        for seg in &response.segments {
            let stype = seg.segment_type();
            match stype {
                "HIBPA" => self.bpd_version = parse_hibpa_version(seg),
                "HITANS" => self.tan_methods.extend(parse_hitans(seg)),
                "HIPINS" => {
                    for (operation, required) in parse_hipins(seg)? {
                        if self.operation_tan_required.insert(operation, required)
                            .is_some_and(|old| old != required) {
                            return Err(FinTSError::Parse("Conflicting HIPINS rules".into()));
                        }
                    }
                }
                "HIUPA" => self.upd_version = parse_hiupa_version(seg),
                "HIUPD" => {
                    self.upd_segments.push(seg.clone());
                    if let Some(account) = accounts.next().expect("HIUPD validated") {
                        self.accounts_from_upd.push(account);
                    }
                }
                "HISYN" => {}
                _ => {
                    if stype.starts_with("HI") && stype.len() >= 5 && stype.ends_with('S') {
                        self.bpd_segments.push(seg.clone());
                    }
                }
            }
        }
        let allowed = response.allowed_security_functions();
        if !allowed.is_empty() {
            self.allowed_security_functions = allowed;
        }
        Ok(())
    }

    /// Does the given operation require TAN (per HIPINS)? Default: true (safe).
    pub fn needs_tan(&self, segment_type: &SegmentType) -> bool {
        self.operation_tan_required.get(segment_type).copied().unwrap_or(true)
    }

    /// HKTAN version for the selected TAN method.
    pub fn hktan_version(&self) -> u16 {
        self.tan_methods.iter()
            .find(|m| m.security_function == self.selected_security_function)
            .map(|m| m.hktan_version)
            .unwrap_or(7)
    }

    /// Highest supported version for a segment type in BPD.
    pub fn supported_version(&self, param_segment_type: &str, max_version: u16) -> u16 {
        let v = find_highest_segment_version(&self.bpd_segments, param_segment_type, max_version);
        let result = if v == 0 { max_version } else { v };
        info!("[FinTS] BPD lookup: {} → found v{} (BPD has v{}, max={})",
            param_segment_type, result, v, max_version);
        result
    }

    /// Return the highest version explicitly advertised in BPD, if present.
    pub fn explicitly_supported_version(
        &self,
        param_segment_type: &str,
        max_version: u16,
    ) -> Option<u16> {
        let version = find_highest_segment_version(&self.bpd_segments, param_segment_type, max_version);
        if version > 0 { Some(version) } else { None }
    }

    /// Select the best security function from 3920 allowed list.
    pub fn select_security_function(&mut self) {
        let allowed = &self.allowed_security_functions;
        if allowed.is_empty() { return; }

        if let Some(ref pref) = self.preferred_security_function {
            if allowed.contains(pref) {
                self.selected_security_function = pref.clone();
                return;
            }
        }

        let pin_only = SecurityFunction::pin_only();
        let methods = &self.tan_methods;
        let chosen = allowed.iter()
            .filter(|sf| *sf != &pin_only)
            .max_by_key(|sf| {
                methods.iter().find(|m| &m.security_function == *sf)
                    .map(|m| if m.is_decoupled { 2i32 } else { 1 })
                    .unwrap_or(0)
            });

        if let Some(sf) = chosen {
            info!("[FinTS] Selected security function: {}", sf);
            self.selected_security_function = sf.clone();
        }
    }

    pub fn is_decoupled(&self) -> bool {
        self.tan_methods.iter()
            .find(|m| m.security_function == self.selected_security_function)
            .map(|m| m.is_decoupled)
            .unwrap_or(false)
    }

    pub fn needs_tan_medium(&self) -> bool {
        self.tan_methods.iter()
            .find(|m| m.security_function == self.selected_security_function)
            .map(|m| m.needs_tan_medium)
            .unwrap_or(false)
    }

    pub fn decoupled_params(&self) -> (u64, u64, u32) {
        self.tan_methods.iter()
            .find(|m| m.security_function == self.selected_security_function)
            .map(|m| {
                let first = if m.wait_before_first_poll > 0 { m.wait_before_first_poll as u64 } else { 5 };
                let next = if m.wait_before_next_poll > 0 { m.wait_before_next_poll as u64 } else { 5 };
                let max = if m.decoupled_max_polls > 0 { m.decoupled_max_polls as u32 } else { 20 };
                (first, next, max)
            })
            .unwrap_or((5, 5, 20))
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// Dialog<S> — the typestate dialog
// ═══════════════════════════════════════════════════════════════════════════════

pub struct Dialog<S: std::fmt::Debug> {
    connection: FinTSConnection,
    blz: Blz,
    user_id: UserId,
    pin: Pin,
    system_id: SystemId,
    product_id: ProductId,
    dialog_id: DialogId,
    message_number: u16,
    bank_message_number: u16,
    deadline: Option<tokio::time::Instant>,
    pub params: BankParams,
    _state: PhantomData<S>,
}

impl<S: std::fmt::Debug> std::fmt::Debug for Dialog<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dialog")
            .field("blz", &self.blz)
            .field("user_id", &self.user_id)
            .field("system_id", &self.system_id)
            .field("dialog_id", &self.dialog_id)
            .field("message_number", &self.message_number)
            .field("state", &std::any::type_name::<S>())
            .finish()
    }
}

// Note: Pin intentionally Debug-redacted (shows "Pin(****)")

// ── Shared internals (all states) ───────────────────────────────────────────

impl<S: std::fmt::Debug> Dialog<S> {
    pub fn system_id(&self) -> &SystemId { &self.system_id }
    pub fn bank_params(&self) -> &BankParams { &self.params }
    pub fn bank_params_mut(&mut self) -> &mut BankParams { &mut self.params }

    /// Build the standard HKIDN segment for this dialog.
    fn identify_segment(&self) -> Segment {
        Segment::Identify {
            blz: self.blz.clone(),
            user_id: self.user_id.clone(),
            system_id: self.system_id.clone(),
        }
    }

    /// Build the standard HKVVB segment for this dialog.
    fn process_prep_segment(&self) -> Segment {
        Segment::ProcessPrep {
            bpd_version: self.params.bpd_version,
            upd_version: self.params.upd_version,
            product_id: self.product_id.clone(),
        }
    }

    /// Send typed segments with PIN but no TAN.
    async fn send_segments(&mut self, segments: &[Segment]) -> Result<Response> {
        let msg_bytes = message::build_message_from_typed(
            &self.dialog_id, self.message_number,
            &self.blz, &self.user_id, &self.system_id, &self.pin,
            &self.params.selected_security_function,
            segments, &self.params,
        )?;


        let request_dialog_id = self.dialog_id.clone();
        self.message_number += 1;
        let response_bytes = self.send_message(&msg_bytes).await?;
        let response = parse_response(&response_bytes, self.message_number - 1, &request_dialog_id)?;
        validate_warning_status(&response, segments.len(), matches!(segments.first(), Some(Segment::Transactions { .. })))?;
        self.accept_bank_message_number(&response)?;
        Ok(response)
    }

    /// Send typed segments with an explicit TAN value in HNSHA.
    async fn send_segments_with_tan(&mut self, segments: &[Segment], tan: &str) -> Result<Response> {
        let msg_bytes = message::build_message_from_typed_with_tan(
            &self.dialog_id, self.message_number,
            &self.blz, &self.user_id, &self.system_id, &self.pin,
            tan, &self.params.selected_security_function,
            segments, &self.params,
        )?;
        let request_dialog_id = self.dialog_id.clone();
        self.message_number += 1;
        let response_bytes = self.send_message(&msg_bytes).await?;
        let response = parse_response(&response_bytes, self.message_number - 1, &request_dialog_id)?;
        validate_warning_status(&response, segments.len(), matches!(segments.first(), Some(Segment::Transactions { .. })))?;
        self.accept_bank_message_number(&response)?;
        Ok(response)
    }

    fn accept_bank_message_number(&mut self, response: &Response) -> Result<()> {
        let header = response.find_segment("HNHBK").expect("validated response header");
        let number = header.deg(4).get_str(0);
        let abort_unknown_number = number == "9999"
            && response.segments.len() == 3
            && response.segments[1].segment_type() == "HIRMG"
            && response.global_codes.iter().any(ResponseCode::is_error);
        if !abort_unknown_number && number != self.bank_message_number.to_string() {
            return Err(FinTSError::Parse("Unexpected bank message number".into()));
        }
        if !abort_unknown_number {
            self.bank_message_number = self.bank_message_number.checked_add(1)
                .ok_or_else(|| FinTSError::Parse("Bank message counter overflow".into()))?;
        }
        Ok(())
    }

    async fn send_message(&self, msg_bytes: &[u8]) -> Result<Vec<u8>> {
        match self.deadline {
            Some(deadline) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(FinTSError::Timeout);
                }
                tokio::time::timeout_at(deadline, self.connection.send(msg_bytes))
                    .await.map_err(|_| FinTSError::Timeout)?
            }
            None => self.connection.send(msg_bytes).await,
        }
    }

    async fn send_end(&mut self) -> Result<()> {
        if !self.dialog_id.is_assigned() { return Ok(()); }
        debug!("Ending dialog {}", self.dialog_id);
        let msg_bytes = message::build_end_message(
            &self.dialog_id, self.message_number,
            &self.blz, &self.user_id, &self.system_id, &self.pin,
            &self.params.selected_security_function,
            &self.params,
        )?;
        self.message_number += 1;
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.connection.send(&msg_bytes),
        )
        .await;
        self.dialog_id = DialogId::unassigned();
        Ok(())
    }

    fn extract_dialog_id(&mut self, response: &Response) {
        if let Some(hnhbk) = response.find_segment("HNHBK") {
            let new_id = hnhbk.deg(3).get_str(0);
            if DialogId::new(&new_id).is_assigned() {
                self.dialog_id = DialogId::new(new_id);
            }
        }
    }

    fn require_dialog_id(&self) -> Result<()> {
        if !self.dialog_id.is_assigned() {
            return Err(FinTSError::Parse("Bank did not assign a dialog ID".into()));
        }
        Ok(())
    }

    fn transition<T: std::fmt::Debug>(self) -> Dialog<T> {
        Dialog {
            connection: self.connection, blz: self.blz, user_id: self.user_id,
            pin: self.pin, system_id: self.system_id, product_id: self.product_id,
            dialog_id: self.dialog_id, message_number: self.message_number,
            deadline: self.deadline, bank_message_number: self.bank_message_number,
            params: self.params, _state: PhantomData,
        }
    }
}

// ── Dialog<New> ─────────────────────────────────────────────────────────────

impl Dialog<New> {
    pub fn new(url: &str, blz: &Blz, user_id: &UserId, pin: &Pin, product_id: &ProductId) -> Result<Self> {
        Ok(Self {
            connection: FinTSConnection::new(url)?,
            blz: blz.clone(), user_id: user_id.clone(),
            pin: pin.clone(), system_id: SystemId::unassigned(),
            product_id: product_id.clone(),
            dialog_id: DialogId::unassigned(), message_number: 1, bank_message_number: 1,
            deadline: None,
            params: BankParams::new(), _state: PhantomData,
        })
    }

    pub fn with_system_id(mut self, system_id: &SystemId) -> Self {
        self.system_id = system_id.clone(); self
    }

    /// Limit network requests without interrupting bounded dialog cleanup.
    pub fn with_deadline(mut self, deadline: tokio::time::Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    pub fn with_params(mut self, params: &BankParams) -> Self {
        self.params = params.clone(); self
    }

    pub fn with_tan_medium(mut self, medium: &TanMediumName) -> Self {
        self.params.selected_tan_medium = Some(medium.clone()); self
    }

    /// Synchronization dialog (spec: Initialisierung mit Synchronisierung).
    ///
    /// Sends HKIDN + HKVVB + HKSYN (mode=0 for new system_id).
    /// The bank responds with BPD, UPD, HITANS, HIPINS, and HISYN(system_id).
    /// This dialog is ONLY for synchronization — no business segments allowed.
    pub async fn sync(mut self) -> Result<(Dialog<Synced>, Response)> {
        info!("[FinTS] Sync dialog: BLZ={} user={} system_id={}", self.blz, self.user_id, self.system_id);

        let segments = [
            self.identify_segment(),
            self.process_prep_segment(),
            Segment::Sync,
        ];

        let response = self.send_segments(&segments).await?;
        self.extract_dialog_id(&response);

        if let Err(error) = response.check_errors() {
            let _ = self.send_end().await;
            return Err(error);
        }
        if response.needs_tan() {
            let _ = self.send_end().await;
            return Err(FinTSError::TanRequired);
        }
        let mut assignments = response.segments.iter().filter(|s| s.segment_type() == "HISYN");
        let assigned = assignments.next().filter(|s| s.segment_reference() == Some(5))
            .filter(|s| matches!(s.deg(1).0.as_slice(), [parser::DataElement::Text(_)]))
            .map(parse_hisyn_system_id)
            .filter(|id| !id.trim().is_empty() && id.trim() != "0" && id == id.trim());
        if assigned.is_none() || assignments.next().is_some() {
            let _ = self.send_end().await;
            return Err(FinTSError::Parse("Synchronization did not assign a unique system ID".into()));
        }
        self.system_id = SystemId::new(assigned.expect("assignment validated"));
        if let Err(error) = self.params.ingest_response(&response, &mut self.system_id) {
            let _ = self.send_end().await;
            return Err(error);
        }
        self.require_dialog_id()?;

        // Log all BPD parameter segments for diagnostics
        let bpd_summary: Vec<String> = self.params.bpd_segments.iter()
            .map(|s| format!("{}:v{}", s.segment_type(), s.segment_version()))
            .collect();
        info!("[FinTS] Sync complete: BPD v{}, {} TAN methods, system_id={}",
            self.params.bpd_version, self.params.tan_methods.len(), self.system_id);
        info!("[FinTS] BPD segments ({}): {}", bpd_summary.len(), bpd_summary.join(", "));

        Ok((self.transition(), response))
    }

    /// Normal dialog initialization (spec: Dialoginitialisierung).
    ///
    /// Sends HKIDN + HKVVB + HKTAN(process=4, ref=HKIDN).
    /// Response-driven: returns `InitResult::Opened` or `InitResult::TanRequired`
    /// based on the bank's response codes.
    pub async fn init(mut self) -> Result<InitResult> {
        let medium = self.params.selected_tan_medium.clone();
        info!("[FinTS] Init dialog: BLZ={} security_fn={}", self.blz, self.params.selected_security_function);

        let segments = [
            self.identify_segment(),
            self.process_prep_segment(),
            Segment::TanProcess4 { reference_seg: SegmentRef::new("HKIDN"), tan_medium: medium },
        ];

        let response = self.send_segments(&segments).await?;
        self.extract_dialog_id(&response);
        if let Err(error) = response.check_errors() {
            let _ = self.send_end().await;
            return Err(error);
        }
        if response.needs_tan() && response.get_tan_challenge().is_none() {
            let _ = self.send_end().await;
            return Err(FinTSError::TanRequired);
        }
        if let Err(error) = self.params.ingest_response(&response, &mut self.system_id) {
            let _ = self.send_end().await;
            return Err(error);
        }

        if response.all_codes().any(|code| matches!(code.kind, ResponseCodeKind::AllowedSecurityFunctions(_)))
            && !response.allowed_security_functions().contains(&self.params.selected_security_function)
        {
            let _ = self.send_end().await;
            return Err(FinTSError::Parse(
                "Bank no longer allows the active security function".into(),
            ));
        }

        for c in response.all_codes() {
            info!("[FinTS] Init: {} - {}", c.code(), c.text);
        }

        // Response-driven transition per spec:
        if response.needs_tan() {
            if let Some(challenge) = response.get_tan_challenge() {
                self.require_dialog_id()?;
                let challenge = TanChallenge {
                    decoupled: challenge.decoupled || self.params.is_decoupled(),
                    ..challenge
                };
                info!(
                    "[FinTS] Init requires TAN: decoupled={}",
                    challenge.decoupled
                );
                return Ok(InitResult::TanRequired(
                    self.transition(),
                    challenge,
                    response,
                ));
            }
            let _ = self.send_end().await;
            return Err(FinTSError::TanRequired);
        }

        if let Err(error) = response.check_errors() {
            let _ = self.send_end().await;
            return Err(error);
        }
        self.require_dialog_id()?;
        info!("[FinTS] Init opened without TAN");
        Ok(InitResult::Opened(self.transition(), response))
    }


    /// Initialize WITHOUT HKTAN — PIN-only. Used when bank doesn't require SCA.
    pub async fn init_no_tan(mut self) -> Result<(Dialog<Open>, Response)> {
        info!("[FinTS] Init (no HKTAN)");
        let segments = [
            self.identify_segment(),
            self.process_prep_segment(),
        ];

        let response = self.send_segments(&segments).await?;
        self.extract_dialog_id(&response);
        if let Err(error) = response.check_errors() {
            let _ = self.send_end().await;
            return Err(error);
        }
        if response.needs_tan() {
            let _ = self.send_end().await;
            return Err(FinTSError::TanRequired);
        }
        if let Err(error) = self.params.ingest_response(&response, &mut self.system_id) {
            let _ = self.send_end().await;
            return Err(error);
        }
        if response.all_codes().any(|code| matches!(code.kind, ResponseCodeKind::AllowedSecurityFunctions(_)))
            && !response.allowed_security_functions().contains(&self.params.selected_security_function)
        {
            let _ = self.send_end().await;
            return Err(FinTSError::Parse(
                "Bank no longer allows the active security function".into(),
            ));
        }
        if let Err(error) = response.check_errors() {
            let _ = self.send_end().await;
            return Err(error);
        }
        self.require_dialog_id()?;
        Ok((self.transition(), response))
    }
}

// ── Dialog<Synced> ──────────────────────────────────────────────────────────

impl Dialog<Synced> {
    /// End the sync dialog. Returns bank params and system_id for use in normal dialogs.
    pub async fn end(mut self) -> Result<(BankParams, SystemId)> {
        self.send_end().await.ok();
        self.params.select_security_function();
        Ok((self.params, self.system_id))
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// Account — validated account identifier (IBAN + BIC, both required)
// ═══════════════════════════════════════════════════════════════════════════════

/// A validated bank account identifier (Kontoverbindung International).
///
/// Both IBAN and BIC are required and non-empty. This is enforced at
/// construction time — you cannot create an `Account` with a missing BIC.
/// All typed business operations on `Dialog<Open>` take `&Account`,
/// making it a compile error to pass raw strings that might be empty.
///
/// ```
/// use fints::protocol::Account;
///
/// // This works:
/// let acc = Account::new("DE89370400440532013000", "COBADEFFXXX").unwrap();
///
/// // This fails at construction time:
/// let bad = Account::new("DE89370400440532013000", "");
/// assert!(bad.is_err());
/// ```
#[derive(Debug, Clone)]
pub struct Account {
    iban: Iban,
    bic: Bic,
}

impl Account {
    /// Create a validated account. Returns `Err` if IBAN or BIC is empty.
    pub fn new(iban: &str, bic: &str) -> Result<Self> {
        if iban.is_empty() {
            return Err(FinTSError::Dialog("IBAN must not be empty".into()));
        }
        if bic.is_empty() {
            return Err(FinTSError::Dialog("BIC must not be empty. Please set the BIC in the account settings.".into()));
        }
        Ok(Self { iban: Iban::new(iban), bic: Bic::new(bic) })
    }

    pub fn iban(&self) -> &str { self.iban.as_str() }
    pub fn bic(&self) -> &str { self.bic.as_str() }
}

// A domestic KTO can identify a German IBAN only when its account number and
// bank code match the IBAN's BBAN. A sub-account cannot be inferred from it.
fn kto_matches_account(number: &str, sub_account: &str, country: &str, blz: &str, account: &Account) -> bool {
    let iban = account.iban().as_bytes();
    if iban.len() != 22 || &iban[..2] != b"DE" || !iban[2..].iter().all(u8::is_ascii_digit)
        || country != "280" || blz.len() != 8 || blz.as_bytes() != &iban[4..12]
        || number.is_empty() || number.len() > 10 || !number.bytes().all(|b| b.is_ascii_digit())
        || !sub_account.is_empty()
    {
        return false;
    }
    let bban_number = &iban[12..];
    bban_number[..10 - number.len()].iter().all(|b| *b == b'0')
        && &bban_number[10 - number.len()..] == number.as_bytes()
}

fn bic_matches(left: &str, right: &str) -> bool {
    left == right || (left.len() == 8 && right.len() == 11 && right.ends_with("XXX") && left == &right[..8])
        || (right.len() == 8 && left.len() == 11 && left.ends_with("XXX") && right == &left[..8])
}

fn hisal_matches_account(seg: &RawSegment, account: &Account) -> bool {
    let group = seg.deg(1);
    if group.0.iter().any(|element| matches!(element, parser::DataElement::Binary(_))) {
        return false;
    }
    let first = group.get_str(0);
    let second = group.get_str(1);
    if seg.segment_version() < 7 {
        return group.len() <= 4 && kto_matches_account(
            &first, &second, &group.get_str(2), &group.get_str(3), account,
        );
    }
    if seg.segment_version() != 7 || group.len() > 6 {
        return false;
    }
    if first.is_empty() {
        return (second.is_empty() || bic_matches(&second, account.bic()))
            && kto_matches_account(&group.get_str(2), &group.get_str(3),
                &group.get_str(4), &group.get_str(5), account);
    }
    if first == account.iban() {
        if !second.is_empty() && !bic_matches(&second, account.bic()) {
            return false;
        }
        let number = group.get_str(2);
        let sub_account = group.get_str(3);
        let country = group.get_str(4);
        let blz = group.get_str(5);
        if !sub_account.is_empty() {
            return false;
        }
        if number.is_empty() && country.is_empty() && blz.is_empty() {
            return true;
        }
        let iban = account.iban().as_bytes();
        if iban.len() != 22 || &iban[..2] != b"DE" || !iban[2..].iter().all(u8::is_ascii_digit) {
            return false;
        }
        (country.is_empty() || country == "280")
            && (blz.is_empty() || blz.as_bytes() == &iban[4..12])
            && (number.is_empty() || kto_matches_account(&number, "", "280", &account.iban()[4..12], account))
    } else {
        false
    }
}

fn matching_hisal<'a>(response: &'a Response, account: &Account) -> Result<Option<&'a RawSegment>> {
    let mut balances = response.segments.iter().filter(|seg| seg.segment_type() == "HISAL");
    let Some(hisal) = balances.next() else { return Ok(None); };
    if balances.next().is_some() || hisal.segment_reference() != Some(3) || !hisal_matches_account(hisal, account) {
        return Err(FinTSError::Parse("HISAL account or operation does not match request".into()));
    }
    Ok(Some(hisal))
}

// ═══════════════════════════════════════════════════════════════════════════════
// Typed business operation results
// ═══════════════════════════════════════════════════════════════════════════════

/// Result of a balance request.
pub enum BalanceResult {
    /// Balance retrieved successfully.
    Success(AccountBalance),
    /// Bank requires TAN for this operation.
    NeedTan(TanChallenge),
    /// No balance data in response (unexpected but not fatal).
    Empty,
}

/// Result of a transaction request (single page).
pub struct TransactionPage {
    /// MT940 booked transaction data.
    pub booked: Mt940Data,
    /// MT940 pending transaction data.
    pub pending: Mt940Data,
    /// If Some, more data is available — call `transactions()` again with this value.
    pub touchdown: Option<TouchdownPoint>,
}

/// Result of a transaction request.
pub enum TransactionResult {
    /// Transaction data retrieved (may need more pages via touchdown).
    Success(TransactionPage),
    /// Bank requires TAN for this operation.
    NeedTan(TanChallenge),
}

/// Result of a single securities holdings request page.
pub struct HoldingsPage {
    /// Parsed securities positions.
    pub holdings: Vec<SecurityHolding>,
    /// If Some, more data is available — call `holdings()` again with this value.
    pub touchdown: Option<TouchdownPoint>,
}

/// Result of a holdings request.
pub enum HoldingsResult {
    /// Holdings data retrieved (may need more pages via touchdown).
    Success(HoldingsPage),
    /// Bank requires TAN for this operation.
    NeedTan(TanChallenge),
    /// No holdings data in response (depot may be empty or segment not supported).
    Empty,
}

fn tan_challenge_or_error(response: &Response) -> Result<Option<TanChallenge>> {
    response.check_errors()?;
    if response.needs_tan() {
        return response
            .get_tan_challenge()
            .map(Some)
            .ok_or(FinTSError::TanRequired);
    }
    Ok(None)
}

fn validated_touchdown(response: &Response) -> Result<Option<TouchdownPoint>> {
    let touchdown = response.touchdown();
    if response.all_codes().any(ResponseCode::is_touchdown)
        && !touchdown
            .as_ref()
            .is_some_and(|point| !point.as_str().trim().is_empty())
    {
        return Err(FinTSError::Parse(
            "FinTS continuation response is missing a touchdown point".into(),
        ));
    }
    Ok(touchdown)
}

fn transaction_data(response: &Response, touchdown: Option<&TouchdownPoint>, is_first: bool) -> Result<Mt940ExtractedData> {
    let no_entries = response.segments.iter()
        .filter(|s| s.segment_type() == "HIRMS" && s.segment_reference() == Some(3))
        .any(|s| ResponseCode::parse_from_segment(s).is_ok_and(|codes| codes.iter().any(|c| c.code() == "3010")));
    if no_entries && !is_first {
        return Err(FinTSError::Parse("No-entry status on a continuation response".into()));
    }
    let has_hikaz = response.segments.iter().any(|s| s.segment_type() == "HIKAZ");
    if response.segments.iter().any(|s| s.segment_type() == "HIKAZ" && s.segment_reference() != Some(3)) {
        return Err(FinTSError::Parse("HIKAZ does not reference the requested operation".into()));
    }
    let data = if has_hikaz {
        extract_mt940_data(&response.segments)?
    } else {
        Mt940ExtractedData { booked: Vec::new(), pending: Vec::new() }
    };
    if no_entries && data.booked.split(|b| matches!(b, b'\r' | b'\n')).any(|line| line.starts_with(b":61:")) {
        return Err(FinTSError::Parse("No-entry status contradicts booked data".into()));
    }
    if data.booked.is_empty() && (!is_first || !no_entries || touchdown.is_some()) {
        return Err(FinTSError::Parse("Empty HIKAZ without final no-entry status".into()));
    }
    Ok(data)
}

// HKKAZ does not provide a complete-history indicator. Unknown warnings may
// report a retention cutoff (the Subsembly dummy documents this as 3xxx), so
// only statuses with known non-coverage semantics are safe to accept.
fn validate_transaction_warnings(response: &Response) -> Result<()> {
    for seg in response.segments.iter().filter(|s| matches!(s.segment_type(), "HIRMG" | "HIRMS")) {
        for i in 1..seg.deg_count() {
            let group = seg.deg(i);
            let code = group.get_str(0);
            if !code.starts_with('3') {
                continue;
            }
            if !matches!(code.as_str(), "3000" | "3010" | "3040" | "3060" | "3076" | "3920") {
                return Err(FinTSError::Parse("Unrecognized HKKAZ warning may indicate incomplete history".into()));
            }
            // Some banks put the coverage warning in a generic status or parameter.
            for j in 2..group.len() {
                let value = group.get_str(j).to_lowercase();
                if value.contains("umsatzdaten ab")
                    || value.contains("umsätze ab")
                    || value.contains("umsaetze ab")
                    || value.contains("speicherzeitraum")
                    || value.contains("retention period")
                    || value.contains("transactions available from")
                {
                    return Err(FinTSError::Parse("HKKAZ reports incomplete history".into()));
                }
            }
        }
    }
    Ok(())
}

fn transaction_touchdown(response: &Response) -> Result<Option<TouchdownPoint>> {
    let mut result = None;
    let mut partial = false;
    for seg in response.segments.iter().filter(|s| s.segment_type() == "HIRMS") {
        for code in ResponseCode::parse_from_segment(seg)? {
            if code.code() == "3000" {
                if seg.segment_reference() != Some(3) {
                    return Err(FinTSError::Parse("Unscoped partial operation status".into()));
                }
                partial = true;
            }
            if code.is_touchdown() {
                if seg.segment_reference() != Some(3) || result.is_some() {
                    return Err(FinTSError::Parse("Ambiguous continuation status".into()));
                }
                if let ResponseCodeKind::Touchdown(point) = code.kind {
                    if point.as_str().trim().is_empty() {
                        return Err(FinTSError::Parse("Missing continuation point".into()));
                    }
                    result = Some(point);
                } else {
                    return Err(FinTSError::Parse("Missing continuation point".into()));
                }
            }
        }
    }
    if response.global_codes.iter().any(|code| code.is_touchdown() || code.code() == "3000") {
        return Err(FinTSError::Parse("Unscoped partial or continuation status".into()));
    }
    if partial && result.is_none() {
        return Err(FinTSError::Parse("Partial operation has no continuation point".into()));
    }
    Ok(result)
}

// ── Dialog<Open> ─────────────────────────────────────────────────────────────

impl Dialog<Open> {
    /// Request account balance (HKSAL).
    ///
    /// Takes a validated `Account` — IBAN and BIC are guaranteed non-empty.
    /// Automatically selects the correct HKSAL version from BPD and bundles
    /// HKTAN:4 when HIPINS says TAN is required for this operation.
    pub async fn balance(&mut self, account: &Account) -> Result<BalanceResult> {
        let hksal = SegmentType::new("HKSAL");
        let needs_tan = self.params.needs_tan(&hksal);
        let mut segments = vec![
            Segment::Balance { account: account.clone() },
        ];
        if needs_tan {
            info!("[FinTS] balance: HKSAL + HKTAN:4 (HIPINS: TAN required)");
            segments.push(Segment::TanProcess4 {
                reference_seg: SegmentRef::new("HKSAL"),
                tan_medium: self.params.selected_tan_medium.clone(),
            });
        } else {
            info!("[FinTS] balance: HKSAL (HIPINS: PIN-only)");
        }

        let response = self.send_segments(&segments).await?;

        for c in response.all_codes() {
            if c.is_error() || c.is_warning() {
                info!("[FinTS] HKSAL: {} - {}", c.code(), c.text);
            }
        }

        if let Some(challenge) = tan_challenge_or_error(&response)? {
            return Ok(BalanceResult::NeedTan(challenge));
        }
        // Check errors
        response.check_errors()?;
        if response.all_codes().any(ResponseCode::is_touchdown) {
            return Err(FinTSError::Parse("Incomplete balance response".into()));
        }

        // A balance must be unambiguously tied to the account that was requested.
        if let Some(hisal) = matching_hisal(&response, account)? {
            return parse_hisal(hisal)
                .map(BalanceResult::Success)
                .ok_or_else(|| FinTSError::Parse("Malformed HISAL balance data".into()));
        }

        Ok(BalanceResult::Empty)
    }

    /// Request account transactions (HKKAZ) — single page.
    ///
    /// Takes a validated `Account`. For pagination, pass the `touchdown` value
    /// from a previous `TransactionPage` — pass `None` for the first request.
    /// HKTAN:4 is only bundled on the first request (not on touchdown pages).
    pub async fn transactions(
        &mut self,
        account: &Account,
        start_date: NaiveDate,
        end_date: NaiveDate,
        touchdown: Option<&TouchdownPoint>,
    ) -> Result<TransactionResult> {
        let is_first = touchdown.is_none();
        let hkkaz = SegmentType::new("HKKAZ");
        let needs_tan = self.params.needs_tan(&hkkaz);

        let mut segments = vec![
            Segment::Transactions {
                account: account.clone(),
                start_date,
                end_date,
                touchdown: touchdown.cloned(),
            },
        ];

        if is_first && needs_tan {
            info!("[FinTS] transactions: HKKAZ + HKTAN:4 (HIPINS: TAN required)");
            segments.push(Segment::TanProcess4 {
                reference_seg: SegmentRef::new("HKKAZ"),
                tan_medium: self.params.selected_tan_medium.clone(),
            });
        } else if is_first {
            info!("[FinTS] transactions: HKKAZ (HIPINS: PIN-only)");
        }

        let response = self.send_segments(&segments).await?;

        for c in response.all_codes() {
            if c.is_error() || c.is_warning() {
                info!("[FinTS] HKKAZ: {} - {}", c.code(), c.text);
            }
        }

        if let Some(challenge) = tan_challenge_or_error(&response)? {
            return Ok(TransactionResult::NeedTan(challenge));
        }
        // Check errors
        response.check_errors()?;
        validate_transaction_warnings(&response)?;

        let td = transaction_touchdown(&response)?;
        let mt940 = transaction_data(&response, td.as_ref(), is_first)?;

        Ok(TransactionResult::Success(TransactionPage {
            booked: Mt940Data(mt940.booked),
            pending: Mt940Data(mt940.pending),
            touchdown: td,
        }))
    }


    /// Request securities holdings (HKWPD).
    ///
    /// Takes a validated `Account` — IBAN and BIC are guaranteed non-empty.
    /// Automatically selects the correct HKWPD version from BPD.
    /// Pass `touchdown` from a previous `HoldingsPage` for pagination,
    /// or `None` for the first request.
    pub async fn holdings(
        &mut self,
        account: &Account,
        currency: Option<&Currency>,
        touchdown: Option<&TouchdownPoint>,
    ) -> Result<HoldingsResult> {
        let is_first = touchdown.is_none();
        let hkwpd = SegmentType::new("HKWPD");
        let needs_tan = self.params.needs_tan(&hkwpd);

        let mut segments = vec![
            Segment::Holdings {
                account: account.clone(),
                currency: currency.cloned(),
                touchdown: touchdown.cloned(),
            },
        ];

        if is_first && needs_tan {
            info!("[FinTS] holdings: HKWPD + HKTAN:4 (HIPINS: TAN required)");
            segments.push(Segment::TanProcess4 {
                reference_seg: SegmentRef::new("HKWPD"),
                tan_medium: self.params.selected_tan_medium.clone(),
            });
        } else if is_first {
            info!("[FinTS] holdings: HKWPD (HIPINS: PIN-only)");
        }

        let response = self.send_segments(&segments).await?;

        for c in response.all_codes() {
            if c.is_error() || c.is_warning() {
                info!("[FinTS] HKWPD: {} - {}", c.code(), c.text);
            }
        }

        if let Some(challenge) = tan_challenge_or_error(&response)? {
            return Ok(HoldingsResult::NeedTan(challenge));
        }

        // Check errors
        response.check_errors()?;

        // Parse HIWPD segments
        let holdings = parse_hiwpd(&response.segments);
        let td = validated_touchdown(&response)?;

        if holdings.is_empty() && td.is_none() {
            return Ok(HoldingsResult::Empty);
        }

        Ok(HoldingsResult::Success(HoldingsPage {
            holdings,
            touchdown: td,
        }))
    }

    /// End the dialog.
    pub async fn end(mut self) -> Result<()> {
        self.send_end().await
    }
}

// ── Dialog<TanPending> ──────────────────────────────────────────────────────

impl Dialog<TanPending> {
    /// Poll decoupled TAN status (HKTAN process S).
    /// Per spec: sends HKTAN alone, no business segments.
    /// Returns `Confirmed` (→ Open) or `Pending` (→ still TanPending).
    pub async fn poll(mut self, task_reference: &TaskReference) -> Result<PollResult> {
        let segments = [
            Segment::TanPollDecoupled {
                task_reference: task_reference.clone(),
                tan_medium: self.params.selected_tan_medium.clone(),
            },
        ];

        let response = self.send_segments(&segments).await?;

        for c in response.all_codes() {
            info!("[FinTS] Poll: {} - {}", c.code(), c.text);
        }

        // 3955/3956: still pending
        if response.is_decoupled_pending() {
            return Ok(PollResult::Pending(self));
        }

        // Check for errors (9xxx)
        response.check_errors()?;

        // 0020: confirmed → Open
        self.params.ingest_response(&response, &mut self.system_id)?;
        Ok(PollResult::Confirmed(self.transition(), response))
    }

    /// Submit TAN for process 2 (non-decoupled: chipTAN, SMS-TAN).
    /// TAN value is included in HNSHA.
    pub async fn submit_tan(mut self, task_reference: &TaskReference, tan: &str) -> Result<(Dialog<Open>, Response)> {
        let segments = [
            Segment::TanProcess2 {
                task_reference: task_reference.clone(),
                tan_medium: self.params.selected_tan_medium.clone(),
            },
        ];

        let response = self.send_segments_with_tan(&segments, tan).await?;
        response.check_errors()?;
        self.params.ingest_response(&response, &mut self.system_id)?;
        Ok((self.transition(), response))
    }

    /// Cancel: end dialog without completing TAN.
    pub async fn cancel(mut self) -> Result<()> {
        self.send_end().await
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// Response parsing
// ═══════════════════════════════════════════════════════════════════════════════

fn parse_response(
    data: &[u8],
    expected_msg_num: u16,
    request_dialog_id: &DialogId,
) -> Result<Response> {
    if data.iter().rev().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'\'') {
        return Err(FinTSError::Parse("Unterminated FinTS response envelope".into()));
    }
    let outer_segments = parser::parse_message(data)?;
    let count = |segment_type| {
        outer_segments.iter().filter(|segment| segment.segment_type() == segment_type).count()
    };
    if outer_segments.first().map(|s| s.segment_type()) != Some("HNHBK")
        || outer_segments.last().map(|s| s.segment_type()) != Some("HNHBS")
        || count("HNHBK") != 1 || count("HNHBS") != 1
        || count("HNVSK") > 1 || count("HNVSD") > 1
        || (count("HNVSD") == 1 && count("HNVSK") != 1)
    {
        return Err(FinTSError::Parse(
            "Incomplete FinTS response envelope".into(),
        ));
    }
    let hnhbk = outer_segments
        .iter()
        .find(|segment| segment.segment_type() == "HNHBK")
        .expect("presence checked");
    let resp_num = hnhbk.deg(4).get_str(0);
    let dialog_group = hnhbk.deg(3);
    let response_dialog_id = match dialog_group.0.as_slice() {
        [parser::DataElement::Text(id)] if !id.is_empty() => id,
        _ => return Err(FinTSError::Parse("Invalid FinTS response dialog ID".into())),
    };
    let hnhbs = outer_segments
        .iter()
        .find(|segment| segment.segment_type() == "HNHBS")
        .expect("presence checked");
    let trailer_num = hnhbs.deg(1).get_str(0);
    let expected = expected_msg_num.to_string();
    if resp_num.is_empty() || resp_num.len() > 4 || !resp_num.bytes().all(|b| b.is_ascii_digit())
        || trailer_num != resp_num {
        return Err(FinTSError::Parse("Invalid FinTS response message number".into()));
    }
    let abort = outer_segments.len() == 3
        && outer_segments[1].segment_type() == "HIRMG"
        && ResponseCode::parse_from_segment(&outer_segments[1])
            .is_ok_and(|codes| codes.iter().any(|code| code.is_error()));
    let abort_unknown = abort && (response_dialog_id == "unbekannt" || resp_num == "9999");
    let reference = hnhbk.deg(5);
    if abort_unknown {
        if !matches!(reference.0.as_slice(),
            [parser::DataElement::Text(dialog), parser::DataElement::Text(number)]
                if dialog == response_dialog_id && number == &resp_num)
            || (response_dialog_id != "unbekannt" && request_dialog_id.is_assigned()
                && response_dialog_id != request_dialog_id.as_str()) {
            return Err(FinTSError::Parse("Invalid FinTS abort reference".into()));
        }
    } else {
        let expected_dialog = if request_dialog_id.is_assigned() {
            request_dialog_id.as_str()
        } else {
            response_dialog_id
        };
        match reference.0.as_slice() {
            [parser::DataElement::Text(dialog), parser::DataElement::Text(number)]
                if dialog == expected_dialog && number == &expected => {}
            _ => return Err(FinTSError::Parse("FinTS reference message does not match request".into())),
        }
        if request_dialog_id.is_assigned() && response_dialog_id != request_dialog_id.as_str() {
            return Err(FinTSError::Parse("FinTS response dialog does not match request".into()));
        }
    }
    let wrapped = count("HNVSD") == 1;
    if wrapped && (outer_segments.len() != 4
        || outer_segments[1].segment_type() != "HNVSK"
        || outer_segments[2].segment_type() != "HNVSD")
    {
        return Err(FinTSError::Parse("Invalid wrapped FinTS response envelope".into()));
    }
    if !wrapped && count("HNVSK") != 0 {
        return Err(FinTSError::Parse("Incomplete FinTS response envelope".into()));
    }
    if !wrapped && count("HIRMG") == 0 {
        return Err(FinTSError::Parse(
            "Incomplete FinTS response envelope".into(),
        ));
    }
    let mut all_segments = Vec::new();
    for seg in &outer_segments {
        if seg.segment_type() == "HNVSD" {
            let binary = seg
                .deg(1)
                .get(0)
                .as_bytes()
                .filter(|binary| !binary.is_empty())
                .ok_or_else(|| FinTSError::Parse("Empty FinTS response payload".into()))?;
            let inner = parser::parse_inner_segments(binary)?;
            if inner.is_empty() {
                return Err(FinTSError::Parse("Empty FinTS response payload".into()));
            }
            if inner.iter().any(|segment| matches!(
                segment.segment_type(), "HNHBK" | "HNHBS" | "HNVSK" | "HNVSD"
            )) {
                return Err(FinTSError::Parse("Nested FinTS response envelope".into()));
            }
            all_segments.extend(inner);
        } else {
            all_segments.push(seg.clone());
        }
    }
    let mut global_codes = Vec::new();
    let mut segment_codes = Vec::new();
    for seg in &all_segments {
        match seg.segment_type() {
            "HIRMG" => global_codes.extend(ResponseCode::parse_from_segment(seg)?),
            "HIRMS" => segment_codes.extend(ResponseCode::parse_from_segment(seg)?),
            _ => {}
        }
    }
    if global_codes.is_empty() {
        return Err(FinTSError::Parse(
            "FinTS response is missing global status codes".into(),
        ));
    }
    if global_codes.iter().chain(&segment_codes).any(|code| matches!(code.kind, ResponseCodeKind::Unknown(_))) {
        return Err(FinTSError::Parse("Unrecognized FinTS response status class".into()));
    }
    if !global_codes.iter().any(|code| code.kind.is_success() || code.kind.is_error())
        && !all_segments.iter().any(|seg| seg.segment_type() == "HIRMS"
            && seg.segment_reference().is_some()
            && ResponseCode::parse_from_segment(seg)
                .is_ok_and(|codes| codes.iter().any(|code| code.kind.is_success() || matches!(code.code(), "3010" | "3040" | "3955" | "3956"))))
    {
        return Err(FinTSError::Parse("FinTS response has no conclusive status".into()));
    }
    if !wrapped && !global_codes.iter().any(|code| code.kind.is_error()) {
        return Err(FinTSError::Parse(
            "Unwrapped FinTS response is not a negative bank reply".into(),
        ));
    }
    Ok(Response {
        segments: all_segments,
        global_codes,
        segment_codes,
    })
}

// A warning-only HIRMG is conclusive only when the requested operation itself
// has a successful segment response. Business segments start at number 3.
fn validate_warning_status(response: &Response, segment_count: usize, transactions: bool) -> Result<()> {
    if response.global_codes.iter().any(|code| code.kind.is_success() || code.kind.is_error()) {
        return Ok(());
    }
    let expected = u16::try_from(segment_count).ok().and_then(|n| n.checked_add(2));
    if response.segments.iter().any(|seg| seg.segment_type() == "HIRMS"
        && (seg.segment_reference() == expected || (transactions && seg.segment_reference() == Some(3)))
        && ResponseCode::parse_from_segment(seg)
            .is_ok_and(|codes| codes.iter().any(|code| {
                (seg.segment_reference() == expected && code.kind.is_success())
                    || (seg.segment_reference().is_some_and(|reference| reference >= 3 && Some(reference) <= expected)
                        && matches!(code.code(), "3955" | "3956"))
                    || (transactions && response.global_codes.iter().any(|c| c.code() == "3060")
                        && seg.segment_reference() == Some(3) && matches!(code.code(), "3010" | "3040"))
            })))
    {
        Ok(())
    } else {
        Err(FinTSError::Parse("FinTS warning response lacks success for requested operation".into()))
    }
}

#[cfg(test)]
mod tan_requirement_tests {
    use super::*;

    #[test]
    fn tan_required_without_challenge_is_an_error() {
        let response = Response {
            segments: Vec::new(),
            global_codes: vec![ResponseCode::new("0030", "TAN required")],
            segment_codes: Vec::new(),
        };
        assert!(matches!(
            tan_challenge_or_error(&response),
            Err(FinTSError::TanRequired)
        ));
    }

    #[test]
    fn authentication_failures_override_success_and_tan() {
        for code in ["3938", "9075"] {
            let response = Response {
                segments: Vec::new(),
                global_codes: vec![ResponseCode::new("0020", "OK"), ResponseCode::new(code, "Authentication")],
                segment_codes: vec![ResponseCode::new("0030", "TAN")],
            };
            assert!(matches!(tan_challenge_or_error(&response), Err(FinTSError::Auth(_))));
        }
    }

    #[test]
    fn no_entries_requires_the_requested_operation_and_no_continuation() {
        for (wire, allowed) in [
            ("HIRMS:4:2:3+3010::No entries'", true),
            ("HIRMS:4:2:4+3010::No entries'", false),
            ("HIRMS:4:2:3+0020::OK'", false),
        ] {
            let response = Response {
                segments: parser::parse_message(wire.as_bytes()).unwrap(),
                global_codes: Vec::new(),
                segment_codes: Vec::new(),
            };
            assert_eq!(transaction_data(&response, None, true).is_ok(), allowed);
            assert!(transaction_data(&response, None, false).is_err());
            assert!(transaction_data(&response, Some(&TouchdownPoint::new("next")), true).is_err());
        }
    }

    #[test]
    fn transaction_data_and_continuation_are_operation_scoped() {
        for (wire, allowed) in [
            ("HIKAZ:5:7:3+@3@abc'", true),
            ("HIKAZ:5:7:4+@3@abc'", false),
            ("HIKAZ:5:7+@3@abc'", false),
            ("HIKAZ:5:7:3+'", false),
            ("HIKAZ:5:7:3+@0@'", false),
            ("HIRMS:4:2:3+3010::No entries'HIKAZ:5:7:3+'", true),
            ("HIRMS:4:2:4+3010::No entries'HIKAZ:5:7:3+'", false),
        ] {
            let response = Response { segments: parser::parse_message(wire.as_bytes()).unwrap(),
                global_codes: Vec::new(), segment_codes: Vec::new() };
            assert_eq!(transaction_data(&response, None, true).is_ok(), allowed, "{wire}");
            assert_eq!(transaction_data(&response, None, false).is_ok(), allowed && wire.contains("@3@abc"), "{wire}");
        }
        for (wire, allowed) in [
            ("HIRMS:4:2:3+3040::More:next'", true),
            ("HIRMS:4:2:4+3040::More:next'", false),
            ("HIRMS:4:2:3+3040::More'", false),
            ("HIRMS:4:2:3+3040::More::later'", false),
            ("HIRMS:4:2:3+3040::More:next:later'", true),
            ("HIRMS:4:2:3+3040::More: :later'", false),
            ("HIRMS:4:2:3+3000::Partial'", false),
            ("HIRMS:4:2:3+3000::Partial+3040::More:next'", true),
            ("HIRMS:4:2:3+3000::Partial'HIRMS:5:2:4+3040::More:next'", false),
            ("HIRMS:4:2+3000::Partial'HIRMS:5:2:3+3040::More:next'", false),
            ("HIRMS:4:2:4+3000::Partial'HIRMS:5:2:3+3040::More:next'", false),
            ("HIRMS:4:2:3+3040::More:next'HIRMS:5:2:3+3040::More:other'", false),
        ] {
            let response = Response { segments: parser::parse_message(wire.as_bytes()).unwrap(),
                global_codes: Vec::new(), segment_codes: Vec::new() };
            assert_eq!(transaction_touchdown(&response).is_ok(), allowed, "{wire}");
        }
        for wire in [
            "HIRMG:4:2+0020::OK+3000::Partial'HIKAZ:5:7:3+@3@abc'",
            "HIRMG:4:2+0020::OK+3000::Partial'HIRMS:5:2:3+3040::More:next'HIKAZ:6:7:3+@3@abc'",
        ] {
            let segments = parser::parse_message(wire.as_bytes()).unwrap();
            let global_codes = ResponseCode::parse_from_segment(&segments[0]).unwrap();
            let response = Response { segments, global_codes, segment_codes: Vec::new() };
            assert!(transaction_touchdown(&response).is_err());
        }
    }
}

#[cfg(test)]
mod parameter_refresh_tests {
    use super::*;

    fn response_from_segments(data: &[u8]) -> Response {
        Response {
            segments: parser::parse_message(data).unwrap(),
            global_codes: Vec::new(),
            segment_codes: Vec::new(),
        }
    }
    #[test]
    fn service_only_upd_does_not_hide_malformed_accounts() {
        let valid = response_from_segments(b"HIUPD:1:6+++user+++++++HKABC:1'HIUPD:2:6+1::280:12345678+DE17123456780000000001+user++EUR+Owner'");
        let mut params = BankParams::new();
        params.ingest_response(&valid, &mut SystemId::unassigned()).unwrap();
        assert_eq!(params.accounts_from_upd.len(), 1);
        assert_eq!(params.upd_segments.len(), 2);
        for wire in [
            &b"HIUPD:1:6+++user'"[..],
            &b"HIUPD:1:6+1::280:12345678++user+++++++HKABC:1'"[..],
            &b"HIUPD:1:6+++user+++++++@5@HKABC:1'"[..],
        ] {
            assert!(BankParams::new().ingest_response(&response_from_segments(wire), &mut SystemId::unassigned()).is_err());
        }
    }


    #[test]
    fn refreshed_bpd_replaces_old_capabilities_and_tan_rules() {
        let mut params = BankParams::new();
        params.bpd_segments = parser::parse_message(b"HISALS:1:7'").unwrap();
        params
            .operation_tan_required
            .insert(SegmentType::new("HKSAL"), false);
        params.tan_methods.push(TanMethod {
            security_function: SecurityFunction::new("940"),
            tan_process: TanProcess::TwoStep,
            name: "old method".into(),
            needs_tan_medium: true,
            decoupled_max_polls: 20,
            wait_before_first_poll: 5,
            wait_before_next_poll: 5,
            is_decoupled: true,
            hktan_version: 7,
        });
        let response = response_from_segments(b"HIBPA:1:3+9'HISALS:1:6'");

        params.ingest_response(&response, &mut SystemId::unassigned()).unwrap();

        assert_eq!(params.explicitly_supported_version("HISALS", 7), Some(6));
        assert!(params.tan_methods.is_empty());
        assert!(params.needs_tan(&SegmentType::new("HKSAL")));
        assert_eq!(
            params.selected_security_function,
            SecurityFunction::pin_only()
        );
        assert!(params.selected_tan_medium.is_none());
    }

    #[test]
    fn refreshed_allowed_functions_do_not_change_active_signing_function() {
        let mut params = BankParams::new();
        params.selected_security_function = SecurityFunction::new("999");
        let response = Response {
            segments: parser::parse_message(b"HIBPA:1:3+10'").unwrap(),
            global_codes: Vec::new(),
            segment_codes: vec![ResponseCode::with_params(
                "3920",
                "Allowed",
                vec!["942".into()],
            )],
        };

        params.ingest_response(&response, &mut SystemId::unassigned()).unwrap();

        assert_eq!(
            params.selected_security_function,
            SecurityFunction::new("999")
        );
        assert_eq!(
            params.allowed_security_functions,
            vec![SecurityFunction::new("942")]
        );
        assert!(!params
            .allowed_security_functions
            .contains(&params.selected_security_function));
    }

    #[test]
    fn refreshed_upd_replaces_account_snapshot_and_version() {
        let mut params = BankParams::new();
        params.accounts_from_upd = vec![parse_hiupd(
            &parser::parse_message(
                b"HIUPD:1:6+1::280:12345678+DE17123456780000000001+user++EUR+Owner++Old account'",
            )
            .unwrap()[0],
        )
        .unwrap()];
        params.upd_segments = parser::parse_message(b"HIUPD:1:6+old'").unwrap();
        let response = response_from_segments(
            b"HIUPA:1:4:4+user+7+0'HIUPD:2:6+2::280:12345678+DE87123456780000000002+user++EUR+Owner++New account'",
        );

        params.ingest_response(&response, &mut SystemId::unassigned()).unwrap();

        assert_eq!(params.upd_version, 7);
        assert_eq!(params.accounts_from_upd.len(), 1);
        assert_eq!(
            params.accounts_from_upd[0].iban.as_str(),
            "DE87123456780000000002"
        );
        assert_eq!(params.upd_segments.len(), 1);
    }
}

#[cfg(test)]
mod envelope_tests {
    use super::*;

    fn response_with_payload(payload: &[u8]) -> Vec<u8> {
        let header = b"HNHBK:1:3+0+300+0+1+0:1'HNVSK:2:3+...'";
        let trailer = b"'HNHBS:3:1+1'";
        let mut result = header.to_vec();
        result.extend_from_slice(format!("HNVSD:3:1+@{}@", payload.len()).as_bytes());
        result.extend_from_slice(payload);
        result.extend_from_slice(trailer);
        result
    }

    fn parse(data: &[u8]) -> Result<Response> {
        parse_response(data, 1, &DialogId::unassigned())
    }

    #[test]
    fn rejects_empty_incomplete_and_malformed_response_envelopes() {
        assert!(parse(b"").is_err());
        assert!(parse(b"HNHBK:1:3+0+300+0+1'").is_err());
        assert!(parse(&response_with_payload(b"")).is_err());
        assert!(parse(&response_with_payload(b"HIRMG:2:2+0020::OK?")).is_err());
        assert!(parse(&response_with_payload(b"HISAL:2:5+data'")).is_err());
    }

    #[test]
    fn rejects_mismatched_message_numbers_and_dialogs() {
        let mismatch = String::from_utf8(response_with_payload(b"HIRMG:4:2+0020::OK'"))
            .unwrap()
            .replace("+300+0+1+0:1'HNVSK", "+300+0+2+0:1'HNVSK")
            .into_bytes();
        assert!(parse(&mismatch).is_err());
        let other_dialog = response_with_payload(b"HIRMG:4:2+0020::OK'");
        let other_dialog = String::from_utf8(other_dialog)
            .unwrap()
            .replace("+300+0+1", "+300+different+1")
            .into_bytes();
        assert!(parse_response(&other_dialog, 1, &DialogId::new("expected")).is_err());
    }

    #[test]
    fn correlates_reference_independently_of_bank_counter() {
        let response = String::from_utf8(response_with_payload(b"HIRMG:4:2+0020::OK'")).unwrap()
            .replace("+300+0+1+0:1'HNVSK", "+300+DIALOG+7+DIALOG:2'HNVSK")
            .replace("HNHBS:3:1+1'", "HNHBS:3:1+7'");
        assert!(parse_response(response.as_bytes(), 2, &DialogId::new("DIALOG")).is_ok());
        for invalid in [
            response.replace("DIALOG:2'HNVSK", "DIALOG:1'HNVSK"),
            response.replace("DIALOG:2'HNVSK", "OTHER:2'HNVSK"),
            response.replace("DIALOG:2'HNVSK", "DIALOG:2:3'HNVSK"),
            response.replace("+DIALOG:2'HNVSK", "'HNVSK"),
            response.replace("+DIALOG:2'HNVSK", "+'HNVSK"),
            response.replace("+DIALOG:2'HNVSK", "+DIALOG'HNVSK"),
            response.replace("+DIALOG:2'HNVSK", "+DIALOG:'HNVSK"),
            response.replace("HNHBS:3:1+7'", "HNHBS:3:1+2'"),
        ] {
            assert!(parse_response(invalid.as_bytes(), 2, &DialogId::new("DIALOG")).is_err());
        }
        let same_counter = String::from_utf8(response_with_payload(b"HIRMG:4:2+0020::OK'")).unwrap();
        assert!(parse(same_counter.replace("+0:1'HNVSK", "'HNVSK").as_bytes()).is_err());
        assert!(parse(same_counter.replace("+0:1'HNVSK", "+0:'HNVSK").as_bytes()).is_err());
    }

    #[test]
    fn bank_counter_starts_at_one_and_advances_independently() {
        let mut dialog = Dialog::<New>::new("http://localhost/", &Blz::new("12345678"),
            &UserId::new("user"), &Pin::new("1234"), &ProductId::new("product")).unwrap();
        let make = |bank, request| {
            let wire = String::from_utf8(response_with_payload(b"HIRMG:4:2+0020::OK'")).unwrap()
                .replace("+300+0+1+0:1'HNVSK", &format!("+300+DIALOG+{bank}+DIALOG:{request}'HNVSK"))
                .replace("HNHBS:3:1+1'", &format!("HNHBS:3:1+{bank}'"));
            parse_response(wire.as_bytes(), request, &DialogId::new("DIALOG")).unwrap()
        };
        assert!(dialog.accept_bank_message_number(&make(2, 1)).is_err());
        assert!(dialog.accept_bank_message_number(&make(1, 1)).is_ok());
        assert!(dialog.accept_bank_message_number(&make(1, 7)).is_err());
        assert!(dialog.accept_bank_message_number(&make(3, 7)).is_err());
        assert!(dialog.accept_bank_message_number(&make(2, 7)).is_ok());
        let abort = b"HNHBK:1:3+0+300+unbekannt+9999+unbekannt:9999'HIRMG:2:2+9010::Error'HNHBS:3:1+9999'";
        let response = parse_response(abort, 8, &DialogId::new("DIALOG")).unwrap();
        assert!(dialog.accept_bank_message_number(&response).is_ok());
    }

    #[test]
    fn unknown_dialog_sentinel_is_not_assigned() {
        let mut dialog = Dialog::<New>::new("http://localhost/", &Blz::new("12345678"),
            &UserId::new("user"), &Pin::new("1234"), &ProductId::new("product")).unwrap();
        let abort = b"HNHBK:1:3+0+300+unbekannt+9999+unbekannt:9999'HIRMG:2:2+9010::Error'HNHBS:3:1+9999'";
        let response = parse(abort).unwrap();
        dialog.extract_dialog_id(&response);
        assert!(!dialog.dialog_id.is_assigned());
        assert!(!DialogId::new("unbekannt").is_assigned());
        assert!(dialog.require_dialog_id().is_err());
    }

    #[test]
    fn accepts_specified_abort_and_initialization_reference() {
        let init = String::from_utf8(response_with_payload(b"HIRMG:4:2+0020::OK'")).unwrap()
            .replace("+300+0+1+0:1'HNVSK", "+300+NEW+1+NEW:1'HNVSK");
        assert!(parse(init.as_bytes()).is_ok());
        assert!(parse(init.replace("NEW:1'HNVSK", "0:1'HNVSK").as_bytes()).is_err());
        let abort = "HNHBK:1:3+0+300+unbekannt+9999+unbekannt:9999'HIRMG:2:2+9010::Error'HNHBS:3:1+9999'";
        assert!(parse_response(abort.as_bytes(), 2, &DialogId::new("DIALOG")).is_ok());
        assert!(parse_response(abort.replace("unbekannt:9999", "unbekannt:2").as_bytes(), 2, &DialogId::new("DIALOG")).is_err());
        assert!(parse_response(abort.replace("9010", "0020").as_bytes(), 2, &DialogId::new("DIALOG")).is_err());
    }

    #[test]
    fn requires_one_textual_dialog_id() {
        for id in ["DIALOG", "0"] {
            let message = format!("HNHBK:1:3+0+300+{id}+1+{id}:1'HIRMG:2:2+9010::Error'HNHBS:3:1+1'");
            assert!(parse(message.as_bytes()).is_ok());
        }
        for id in ["DIALOG:OTHER", "DIALOG:", "DIALOG:@1@X", "@6@DIALOG", ""] {
            let message = format!("HNHBK:1:3+0+300+{id}+1+{id}:1'HIRMG:2:2+9010::Error'HNHBS:3:1+1'");
            assert!(parse(message.as_bytes()).is_err(), "{id:?}");
            assert!(parse_response(message.as_bytes(), 1, &DialogId::new("DIALOG")).is_err());
        }
    }

    #[test]
    fn parses_well_formed_response_envelope() {
        let response = parse(&response_with_payload(b"HIRMG:4:2+0020::OK'")).unwrap();
        assert!(response.global_codes[0].kind.is_success());
    }

    #[test]
    fn rejects_malformed_status_groups_even_with_success() {
        for payload in [
            &b"HIRMG:4:2+0020::OK+9040'"[..],
            &b"HIRMG:4:2+0020::OK+9040:'"[..],
            &b"HIRMG:4:2+0020::OK+::missing code'"[..],
            &b"HIRMG:4:2+0020::OK'HIRMS:5:2+9040:'"[..],
            &b"HIRMG:4:2+0020::OK'HIRMS:5:2'"[..],
            &b"HIRMG:4:2+0020::OK'HIRMS:5:2+003::TAN required'"[..],
            &b"HIRMG:4:2+003::TAN required'"[..],
            &b"HIRMG:4:2+0020::OK'HIRMS:5:2+00030::TAN required'"[..],
            &b"HIRMG:4:2+0020::OK'HIRMS:5:2+00a0::TAN required'"[..],
            &b"HIRMG:4:2+@4@0030::TAN required'"[..],
            &b"HIRMG:4:2+0020::OK'HIRMS:5:2+0030::TAN required:@1@x'"[..],
        ] {
            assert!(
                matches!(parse(&response_with_payload(payload)), Err(FinTSError::Parse(_))),
                "{payload:?}"
            );
        }
        let response = parse(&response_with_payload(
            b"HIRMG:4:2+0020::OK'HIRMS:5:2+9040::Authentication missing'",
        ))
        .unwrap();
        assert!(matches!(response.check_errors(), Err(FinTSError::Auth(_))));
        let response = parse(&response_with_payload(
            b"HIRMG:4:2+0020::OK'HIRMS:5:2+0030::TAN required'",
        )).unwrap();
        assert!(response.needs_tan());
        assert!(matches!(tan_challenge_or_error(&response), Err(FinTSError::TanRequired)));
        let unwrapped = b"HNHBK:1:3+0+300+0+1+0:1'HIRMG:3:2+9800::Rejected+9040'HNHBS:4:1+1'";
        assert!(matches!(parse(unwrapped), Err(FinTSError::Parse(_))));
    }

    #[test]
    fn rejects_unterminated_inner_financial_and_account_segments() {
        for segment in [
            &b"HISAL:5:7+1::280:12345678+name+EUR+C:1:EUR:20260315"[..],
            &b"HIUPD:5:6+1::280:12345678+DE17123456780000000001+test1++EUR+Fullname++Girokonto"[..],
            &b"HIUPD:5:6+name?'"[..],
            &b"HISAL:5:7+@1@'"[..],
        ] {
            let mut payload = b"HIRMG:4:2+0020::OK'".to_vec();
            payload.extend_from_slice(segment);
            assert!(
                matches!(parse(&response_with_payload(&payload)), Err(FinTSError::Parse(_))),
                "{segment:?}"
            );
        }
        let valid = b"HIRMG:4:2+0020::OK'HIUPD:5:6+1::280:12345678+DE17123456780000000001+test1++EUR+Fullname++Girokonto'HISAL:6:7+1::280:12345678+name+EUR+C:1:EUR:20260315'";
        assert!(parse(&response_with_payload(valid)).is_ok());
    }

    #[test]
    fn allows_only_well_framed_unwrapped_negative_replies() {
        for code in ["9800", "9942", "9910"] {
            let wire = format!(
                "HNHBK:1:3+0+300+0+1+0:1'HIRMG:3:2+{code}::Rejected'HNHBS:4:1+1'"
            );
            let response = parse(wire.as_bytes()).unwrap();
            assert_eq!(response.global_codes[0].code(), code);
            if code == "9910" {
                assert!(matches!(response.check_errors(), Err(FinTSError::PinWrong)));
            }
        }
        let success = b"HNHBK:1:3+0+300+0+1+0:1'HIRMG:3:2+0020::OK'HNHBS:4:1+1'";
        assert!(parse(success).is_err());
    }

    #[test]
    fn rejects_unknown_status_classes_and_inconclusive_global_status() {
        for payload in [
            &b"HIRMG:4:2+1234::Unknown'"[..],
            &b"HIRMG:4:2+0020::OK+1234::Unknown'"[..],
            &b"HIRMG:4:2+0020::OK'HIRMS:5:2+1234::Unknown'"[..],
            &b"HIRMG:4:2+3076::Warning only'"[..],
        ] {
            assert!(matches!(parse(&response_with_payload(payload)), Err(FinTSError::Parse(_))));
        }
        assert!(parse(&response_with_payload(b"HIRMG:4:2+0020::OK'HIRMS:5:2+3076::Warning'")).is_ok());
    }

    #[test]
    fn warning_only_global_status_requires_matching_operation_success() {
        let valid = b"HIRMG:4:2+3060::Warning'HIRMS:5:2:5+0020::Executed'HISYN:6:4:5+system'";
        let response = parse(&response_with_payload(valid)).unwrap();
        assert!(validate_warning_status(&response, 3, false).is_ok());
        assert!(validate_warning_status(&response, 1, false).is_err());
        assert!(parse(&response_with_payload(b"HIRMG:4:2+3060::Warning'HIRMS:5:2+0020::Unscoped'")).is_err());
        for (reference, code, accepted) in [
            (3, "3010::No entries", true),
            (3, "3040::More:next", true),
            (4, "3010::No entries", false),
            (3, "3076::Warning", false),
        ] {
            let payload = format!("HIRMG:4:2+3060::Warning'HIRMS:5:2:{reference}+{code}'");
            let parsed = parse(&response_with_payload(payload.as_bytes()));
            let allowed = parsed.as_ref().is_ok_and(|r| validate_warning_status(r, 1, true).is_ok());
            assert_eq!(allowed, accepted, "{payload}");
            if let Ok(response) = parsed {
                assert!(validate_warning_status(&response, 1, false).is_err());
            }
        }
        for code in ["3955", "3956"] {
            let payload = format!("HIRMG:4:2+3060::Warning'HIRMS:5:2:4+{code}::Pending'");
            let response = parse(&response_with_payload(payload.as_bytes())).unwrap();
            assert!(validate_warning_status(&response, 2, false).is_ok());
            assert!(response.needs_tan());
            assert!(validate_warning_status(&response, 1, false).is_err());
        }
        let warning = parse(&response_with_payload(b"HIRMG:4:2+3076::Warning'HIRMS:5:2:3+3010::No entries'")).unwrap();
        assert!(validate_warning_status(&warning, 1, true).is_err());
        let fatal = parse(&response_with_payload(b"HIRMG:4:2+3060::Warning+9910::PIN'HIRMS:5:2:5+0020::OK'")).unwrap();
        assert!(matches!(fatal.check_errors(), Err(FinTSError::PinWrong)));
        let tan = parse(&response_with_payload(b"HIRMG:4:2+3060::Warning'HIRMS:5:2:5+0020::OK+0030::TAN'")).unwrap();
        assert!(tan.needs_tan());
    }

    #[test]
    fn rejects_unprotected_segments_in_wrapped_envelopes() {
        for extra in ["HISAL:4:7+data'", "HIRMG:4:2+0020::OK'", "HIRMS:4:2+0010::OK'"] {
            let wire = String::from_utf8(response_with_payload(b"HIRMG:4:2+0020::OK'")).unwrap();
            let wire = wire.replace("HNHBS:3:1", &format!("{extra}HNHBS:3:1"));
            assert!(matches!(parse(wire.as_bytes()), Err(FinTSError::Parse(_))));
        }
        let valid = parse(&response_with_payload(b"HIRMG:4:2+9910::Invalid PIN'")).unwrap();
        assert!(matches!(valid.check_errors(), Err(FinTSError::PinWrong)));
    }

    #[test]
    fn rejects_multiple_and_nested_envelopes() {
        let one = response_with_payload(b"HIRMG:4:2+0020::OK'");
        let mut concatenated = one.clone();
        concatenated.extend_from_slice(&one);
        assert!(parse(&concatenated).is_err());
        let duplicate = b"HNHBK:1:3+0+300+0+1'HNVSK:2:3+...\
'HNVSD:3:1+@1@x'HNVSD:4:1+@1@x'HNHBS:5:1+1'";
        assert!(parse(duplicate).is_err());
        assert!(parse(&response_with_payload(b"HNHBK:1:3+0+300+0+1'HIRMG:4:2+0020::OK'")).is_err());
    }

    #[test]
    fn authentication_code_takes_precedence_over_generic_abort() {
        let response = Response {
            segments: Vec::new(),
            global_codes: vec![ResponseCode::new("9800", "Aborted")],
            segment_codes: vec![ResponseCode::new("9942", "Locked")],
        };
        assert!(matches!(
            response.check_errors(),
            Err(FinTSError::AccountLocked)
        ));
    }

    #[test]
    fn missing_authentication_takes_precedence_over_generic_abort() {
        let response = Response {
            segments: Vec::new(),
            global_codes: vec![ResponseCode::new("9800", "Aborted")],
            segment_codes: vec![ResponseCode::new("9040", "Authentication missing")],
        };
        assert!(matches!(response.check_errors(), Err(FinTSError::Auth(message)) if message == "Authentication missing"));
    }

    #[test]
    fn bic_primary_office_equivalence_preserves_branch_identity() {
        let account = Account::new("DE11123456780000000001", "GENODE23XXX").unwrap();
        for (bic, expected) in [("GENODE23", true), ("GENODE23XXX", true), ("GENODE23ABC", false), ("OTHERBIC", false)] {
            let wire = format!("HISAL:1:7+DE11123456780000000001:{bic}+name+EUR+C:1:EUR:20260315'");
            let seg = parser::parse_message(wire.as_bytes()).unwrap().remove(0);
            assert_eq!(hisal_matches_account(&seg, &account), expected);
        }
        assert!(bic_matches("GENODE23XXX", "GENODE23"));
        assert!(!bic_matches("GENODE23ABC", "GENODE23"));
    }

    #[test]
    fn hisal_account_binding_accepts_only_matching_kto_or_kti() {
        let account = Account::new("DE11123456780000000001", "GENODE23X42").unwrap();
        for (version, group, matches) in [
            (5, "1::280:12345678", true),
            (6, "0000000001::280:12345678", true),
            (5, "2::280:12345678", false),
            (5, "1::280:87654321", false),
            (5, "1:1:280:12345678", false),
            (5, "1::999:12345678", false),
            (7, "1::280:12345678", false),
            (7, "::1::280:12345678", true),
            (7, ":GENODE23X42:1::280:12345678", true),
            (7, ":OTHERBIC:1::280:12345678", false),
            (7, "::2::280:12345678", false),
            (7, "::1:1:280:12345678", false),
            (7, "::1::280:87654321", false),
            (7, "DE11123456780000000001:GENODE23X42", true),
            (7, "DE11123456780000000001", true),
            (7, "DE11123456780000000001::1::280:12345678", true),
            (7, "DE11123456780000000001::2::280:12345678", false),
            (7, "DE11123456780000000001:GENODE23X42:1::280:12345678", true),
            (7, "DE11123456780000000001:GENODE23X42:2::280:12345678", false),
            (7, "DE11123456780000000001:OTHERBIC", false),
            (7, "DE11123456780000000002:GENODE23X42", false),
        ] {
            let wire = format!("HISAL:1:{version}+{group}+name+EUR+C:1:EUR:20260315'");
            let seg = parser::parse_message(wire.as_bytes()).unwrap().remove(0);
            assert_eq!(hisal_matches_account(&seg, &account), matches, "{version}: {group}");
        }
    }

    #[test]
    fn hisal_requires_reference_to_the_balance_request() {
        let account = Account::new("DE11123456780000000001", "GENODE23X42").unwrap();
        for (reference, allowed) in [(":3", true), (":4", false), ("", false)] {
            let wire = format!("HISAL:5:7{reference}+::1::280:12345678+name+EUR+C:1:EUR:20260315'");
            let response = Response { segments: parser::parse_message(wire.as_bytes()).unwrap(),
                global_codes: Vec::new(), segment_codes: Vec::new() };
            assert_eq!(matching_hisal(&response, &account).is_ok(), allowed);
        }
    }
}
#[cfg(test)]
mod pending_tan_tests {
    use super::*;

    #[test]
    fn pending_tan_is_not_hidden_by_an_unrelated_sca_exemption() {
        for code in ["0030", "3955", "3956"] {
            let response = Response {
                segments: Vec::new(),
                global_codes: vec![ResponseCode::new("3076", "Exemption")],
                segment_codes: vec![ResponseCode::new(code, "TAN status")],
            };
            assert!(response.needs_tan(), "{code} must not be hidden by 3076");
            assert!(matches!(
                tan_challenge_or_error(&response),
                Err(FinTSError::TanRequired)
            ));
        }
    }
}

#[cfg(test)]
mod touchdown_tests {
    use super::*;

    #[test]
    fn rejects_missing_or_empty_pagination_tokens() {
        for code in [
            ResponseCode::new("3040", "More data"),
            ResponseCode::with_params("3040", "More data", vec![String::new()]),
        ] {
            let response = Response {
                segments: Vec::new(),
                global_codes: vec![code],
                segment_codes: Vec::new(),
            };
            assert!(validated_touchdown(&response).is_err());
        }

        let response = Response {
            segments: Vec::new(),
            global_codes: vec![ResponseCode::with_params(
                "3040",
                "More data",
                vec!["next-page".to_owned()],
            )],
            segment_codes: Vec::new(),
        };
        assert_eq!(
            validated_touchdown(&response).unwrap().unwrap().as_str(),
            "next-page"
        );
    }
}

#[cfg(test)]
mod explicit_version_tests {
    use super::*;

    #[test]
    fn distinguishes_missing_legacy_and_supported_versions() {
        let mut params = BankParams::new();
        assert_eq!(params.supported_version("HISALS", 7), 7);
        assert_eq!(params.explicitly_supported_version("HISALS", 7), None);

        params.bpd_segments = parser::parse_message(b"HISALS:1:6'").unwrap();
        assert_eq!(params.explicitly_supported_version("HISALS", 7), Some(6));
        assert_eq!(params.supported_version("HISALS", 7), 6);

        params.bpd_segments = parser::parse_message(b"HISALS:1:7'").unwrap();
        assert_eq!(params.explicitly_supported_version("HISALS", 7), Some(7));
    }
}

#[cfg(test)]
mod dialog_wire_tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn bank(
        first_payload: &'static [u8],
        cleanup_delay: std::time::Duration,
    ) -> (String, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for number in 1..=2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let (body_start, length) = loop {
                    let mut buf = [0; 4096];
                    let n = socket.read(&mut buf).await.unwrap();
                    assert_ne!(n, 0);
                    request.extend_from_slice(&buf[..n]);
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&request[..pos]);
                        let length = header.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        }).unwrap();
                        break (pos + 4, length);
                    }
                };
                while request.len() < body_start + length {
                    let mut buf = [0; 4096];
                    let n = socket.read(&mut buf).await.unwrap();
                    assert_ne!(n, 0);
                    request.extend_from_slice(&buf[..n]);
                }
                requests.push(STANDARD.decode(&request[body_start..body_start + length]).unwrap());
                if number == 2 {
                    tokio::time::sleep(cleanup_delay).await;
                }
                let payload = if number == 1 { first_payload } else { b"HIRMG:4:2+0010::OK'" };
                let mut wire = format!(
                    "HNHBK:1:3+0+300+dialog+{number}+dialog:{number}'HNVSK:998:3+placeholder'HNVSD:999:1+@{}@",
                    payload.len()
                ).into_bytes();
                wire.extend_from_slice(payload);
                wire.extend_from_slice(format!("'HNHBS:5:1+{number}'").as_bytes());
                let body = STANDARD.encode(wire);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
            }
            requests
        });
        (url, task)
    }

    fn dialog(url: &str) -> Dialog<New> {
        Dialog::new(url, &Blz::new("12345678"), &UserId::new("user"),
            &Pin::new("1234"), &ProductId::new("product")).unwrap()
    }

    fn signing_function(wire: &[u8]) -> String {
        let outer = parser::parse_message(wire).unwrap();
        let payload = outer.iter().find(|s| s.segment_type() == "HNVSD").unwrap();
        let inner = parser::parse_inner_segments(payload.deg(1).get(0).as_bytes().unwrap()).unwrap();
        inner.iter().find(|s| s.segment_type() == "HNSHK").unwrap().deg(2).get_str(0)
    }

    #[tokio::test]
    async fn synchronization_ends_with_original_signing_function() {
        let (url, server) = bank(
            b"HIRMG:4:2+0010::OK'HIRMS:5:2+3920::Allowed:942'HISYN:6:4+system'",
            std::time::Duration::ZERO,
        ).await;
        let (synced, _) = dialog(&url).sync().await.unwrap();
        let (params, _) = synced.end().await.unwrap();
        let requests = server.await.unwrap();
        assert_eq!(signing_function(&requests[0]), "999");
        assert_eq!(signing_function(&requests[1]), "999");
        assert_eq!(params.selected_security_function.as_str(), "942");
    }

    #[tokio::test]
    async fn pin_only_initialization_rejects_disallowed_active_function() {
        let (url, server) = bank(
            b"HIRMG:4:2+0010::OK'HIRMS:5:2+3920::Allowed:942'",
            std::time::Duration::ZERO,
        ).await;
        let result = dialog(&url).init_no_tan().await;
        assert!(matches!(result, Err(FinTSError::Parse(_))));
        let requests = server.await.unwrap();
        assert_eq!(signing_function(&requests[0]), "999");
        assert_eq!(signing_function(&requests[1]), "999");
    }

    #[tokio::test]
    async fn cleanup_does_not_replace_known_pin_error_at_deadline() {
        let (url, server) = bank(
            b"HIRMG:4:2+9910::Invalid PIN'",
            std::time::Duration::from_millis(1200),
        ).await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        let result = dialog(&url).with_deadline(deadline).sync().await;
        assert!(matches!(result, Err(FinTSError::PinWrong)));
        assert!(tokio::time::Instant::now() >= deadline);
        assert_eq!(server.await.unwrap().len(), 2);
    }
}
