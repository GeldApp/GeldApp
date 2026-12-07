# FinTS support matrix

This is an operation-level boundary, not a claim that any particular bank works end to end. BANK-02 is partial: there is no GeldApp FinTS product registration, live credential, or institution validation.

## Adapter behavior

| FinTS operation or data | Adapter behavior | Qualification |
| --- | --- | --- |
| Endpoint configuration | Resolves BLZ only through the bundled `fints-rs` bank registry | Caller-supplied endpoints are rejected; registry URLs must be HTTPS with a host and no embedded credentials, query, or fragment. HTTP redirects are disabled. This does not establish endpoint liveness or correctness. |
| PIN handling | The connector stores a `Zeroizing<String>` and sends the PIN only to the registry-resolved HTTPS endpoint | `fints-rs` 0.2.0 `Pin` owns and clones an ordinary `String`; transient upstream PIN copies are not explicitly zeroized. No credential persistence or frontend exposure is implemented. |
| Dialog synchronization and initialization | Uses `fints-rs` 0.2.0 `Dialog<New>::sync` and `Dialog<Synced>::init_no_tan` | A TAN-required synchronization or initialization fails closed. No challenge is surfaced or completed. |
| Account discovery | Reads HIUPD account records exposed by `BankParams::accounts_from_upd` | Sync-response discovery only, not standalone/exhaustive HISPA discovery. HIUPD v6 records require a valid German IBAN in the designated field, matching the domestic bank code and account number; sub-accounts and other unverifiable representations are rejected. The BIC comes from the BLZ registry. EUR currency and a registry BIC are required. No HISPA request is synthesized. |
| Booked balance (HKSAL) | Uses `Dialog<Open>::balance` | BPD must explicitly advertise the supported segment version, and HIPINS must explicitly say HKSAL does not require TAN. Missing TAN rules default to required. Only EUR amounts exactly representable in cents are accepted. An empty balance response is an error because BANK-01 has no empty-balance value. |
| Booked transaction history (HKKAZ) | Uses `Dialog<Open>::transactions`, including touchdown pages, then parses booked MT940 rows | HIPINS must explicitly say HKKAZ does not require TAN and BPD must explicitly advertise the supported segment version. At most 100 pages and 5 MiB of aggregate booked MT940; page bytes are concatenated verbatim, with no invented boundary bytes. Statements must identify the requested account by IBAN or German BLZ and account number; BIC and domestic account number alone are ambiguous and rejected. Intermediate balances must form a continuous statement sequence ending in a final balance. Each statement's signed entries must reconcile exactly with its EUR opening and closing balances before date filtering. Unscoped partial-execution statuses, repeated page tokens, incomplete/invalid MT940, unsupported characters, and missing/duplicate bank references fail closed. Only EUR entries are returned. Provider references are hashed without lossy character conversion or trimming. The crate/API provides no documented guarantee that a reference is unique across syncs; BANK-01 idempotent reconciliation is therefore not established. The booking-date year must be uniquely determined by the statement period. Pending entries are deliberately unsupported and not returned as booked. |
| Operation timeout, transport bounds, and tracing | Each connector operation has a 60-second timeout and polls under a no-op tracing dispatch | The vendored transport disables redirects, caps streamed success/error response bodies at 1 MiB, and does not log raw requests or decoded responses. |
| Other business segments, holdings, and payment operations | Unsupported | No holdings, transfer/payment, or ledger-write path exists. |
| TAN/SCA challenge or approval | Unsupported in BANK-02 | Any TAN-required operation returns a secret-free authentication failure. BANK-03 owns challenge/consent/cancellation UI. |

The adapter uses only the typed protocol API and direct `Dialog` operations. It does not use `BankOps`, `Flow`, or the DKB API: those high-level fetch/challenge paths are not used because they can discard MT940 parse failures or partial TAN results. `BankParams` exposes the HIUPD records following initialization; the library has no public typed standalone HISPA request/parser in this version. Cargo patches the pinned MIT-licensed `fints-rs` 0.2.0 release to `src-tauri/vendor/fints-rs` for the transport/TAN protections and explicit BPD-version lookup.

History fails closed on unknown HKKAZ warnings, as they may signal a shortened retention period, and on recognized coverage warnings in status text or parameters. Consecutive statements must carry the same signed balance, including across final statement boundaries. These checks cannot prove coverage when a bank silently omits transactions without a warning. The [Subsembly FinTS dummy documentation](https://subsembly.com/download/FinTS.Server.Dummy.pdf) describes a shortened HKKAZ range reported by an unspecified `3xxx` warning.

Production FinTS requires a GeldApp consumer-product registration. The registered product ID must be sent in `Produktbezeichnung`; a library/kernel ID is not valid for production. Registration normally takes 10–15 working days. No registered GeldApp ID or live credentials are available here, so no production connection was attempted. See [official product registration](https://www.fints.org/de/hersteller/produktregistrierung) and the [registration FAQ](https://www.fints.org/de/hersteller/faq-produktregistrierung).

## Institution matrix

No institution has been validated against a live bank endpoint or credentials. Offline adapter tests cover parsing and mapping only; they do not establish bank compatibility.

| Institution / BLZ | Endpoint | Discovery | Balance | History | Status |
| --- | --- | --- | --- | --- | --- |
| None validated | — | — | — | — | Unverified; no blanket compatibility claim |

To add an institution here, record a real tested endpoint and the observed result for each operation, including TAN requirements, account fields, currency, and history pagination. Do not infer support from a FinTS endpoint being listed or from protocol-level fixtures.

## Offline coverage

`src-tauri/src/banking/fints.rs` has offline fixtures for account-ID hashing, tracing suppression, registry-only endpoint/BIC configuration, FinTS error classification, EUR minor-unit conversion, lossless paginated MT940 concatenation, 5 MiB aggregate bounds, year-boundary dates, reversal signs, and rejecting missing or duplicate provider references. These fixtures neither exercise a live endpoint nor establish that a bank reference stays unique across syncs. No test uses credentials or contacts a bank. The app uses a locally patched copy of `fints-rs` 0.2.0 (MIT); its redirect, response-body, unresolved-TAN, and explicit BPD-version hardening is tested in the vendored crate. Cargo.lock resolves `mt940` to 1.1.1. Upgrade either dependency only with source/API review and these focused tests.

### Sources

- [`fints-rs` 0.2.0 API](https://docs.rs/fints-rs/0.2.0/fints/) and [bank registry lookup](https://docs.rs/fints-rs/0.2.0/fints/fn.bank_by_blz.html)
- [`fints-rs` 0.2.0 transport source](https://docs.rs/fints-rs/0.2.0/src/fints/transport.rs.html) documents the upstream 300-second reqwest timeout and raw TRACE payload logs; GeldApp's vendored patch disables redirects and bounds response bodies. See also upstream [error types](https://docs.rs/fints-rs/0.2.0/src/fints/error.rs.html).
- [`fints-rs` PIN type](https://docs.rs/fints-rs/0.2.0/src/fints/types.rs.html) owns an ordinary cloned `String`; its `Debug`/`Display` redaction does not guarantee zeroization.
- [`mt940` 1.1.1 parser API](https://docs.rs/mt940/1.1.1/mt940/) and [`parse_mt940`](https://docs.rs/mt940/1.1.1/mt940/fn.parse_mt940.html)
- [Official FinTS product registration](https://www.fints.org/de/hersteller/produktregistrierung) and [registration FAQ](https://www.fints.org/de/hersteller/faq-produktregistrierung)
