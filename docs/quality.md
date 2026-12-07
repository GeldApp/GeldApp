# Quality gates

The `Check` workflow runs on pushes and pull requests on both macOS and Windows. It installs the locked npm dependencies, builds and tests the frontend, checks Rust formatting, runs Rust tests and compilation, and compiles a debug Tauri application without creating platform bundles. The workflow has read-only repository permissions and does not publish or sign artifacts.

The desktop build depends on each runner's native toolchain and WebView runtime. A green job confirms compilation on that runner; it does not validate Touch ID, Keychain behavior, or a physical Windows installation.

## CSV export safety

CSV fields use standard double-quote escaping. Date, merchant, category, and note text receives an apostrophe prefix if it begins with spreadsheet-trimmed whitespace/control characters followed by `=`, `+`, `-`, or `@`. Signed amount values remain unquoted numeric decimals. Focused tests inspect emitted CSV bytes; we have not tested opening or save/reopen behavior in a spreadsheet application.

This is a mitigation for common formula markers, not a guarantee that CSV is safe for spreadsheet use or transport of untrusted text. Spreadsheet applications may handle it differently, and [OWASP warns that Excel may remove escaping when a CSV is saved and reopened](https://owasp.org/www-community/attacks/CSV_Injection). The apostrophe remains on import. CSV export is readable interchange, not an exact backup; use encrypted GeldApp backups for restoration.

CSV import enforces its 15 MB and 10,000-row limits in the parser, rejects ambiguous/unsupported headers and inconsistent row widths, and bounds transaction text. Ledger validation bounds collection counts and UTF-8 text lengths. The 30 MB ledger limit is enforced at storage/backup and native vault boundaries; encrypted backup envelope parsing is capped at 42 MB. Native migration checks file size before bounded reading and preserves all legacy source copies when validation rejects an import. These limits do not imply spreadsheet automation or live release verification.
