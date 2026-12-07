use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

const MAX_LEDGER: usize = 30_000_000;
const MAX_ACCOUNTS: usize = 100;
const MAX_TRANSACTIONS: usize = 10_000;
const MAX_BUDGETS: usize = 1_000;
const MAX_DRAFTS: usize = 1_000;
const MAX_TEXT: usize = 4_096;
const MAX_ID: usize = 128;
const KDF_MEMORY_KIB: u32 = 65_536;
const KDF_ITERATIONS: u32 = 3;
const VAULT_FORMAT: &str = "geldapp-vault";
const KEY_AAD: &[u8] = b"geldapp-vault-key-v1";
const DATA_AAD: &[u8] = b"geldapp-ledger-v1";
const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Serialize, Deserialize)]
pub struct VaultFile {
    format: String,
    version: u32,
    kdf: String,
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
    salt: String,
    key_nonce: String,
    wrapped_key: String,
    data_nonce: String,
    ciphertext: String,
    #[serde(default)]
    pub biometric_enabled: bool,
}

#[derive(Serialize)]
pub struct BiometricSigningEntitlements {
    pub application_identifier: bool,
    pub keychain_access_groups: bool,
    pub application_groups: bool,
}

#[derive(Serialize)]
pub struct Status {
    pub vault_exists: bool,
    pub unlocked: bool,
    pub legacy_files: Vec<String>,
    pub legacy_directory: String,
    pub biometric_enabled: bool,
    pub biometric_available: bool,
    pub biometric_supported: bool,
    pub biometric_signing_entitlements: Option<BiometricSigningEntitlements>,
    pub previous_vault_exists: bool,
    pub generation: u32,
    pub session_active: bool,
    pub lock_reason: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct SessionSnapshot {
    pub generation: u32,
    pub session_active: bool,
    pub unlocked: bool,
    pub lock_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LockEvent {
    pub generation: u32,
    pub reason: String,
}

pub struct VaultSession {
    operation: Mutex<()>,
    state: Mutex<SessionState>,
    _process_lock: Option<File>,
}

struct SessionState {
    generation: u32,
    session_active: bool,
    sleep_blocked: bool,
    screen_sleep_blocked: bool,
    session_blocked: bool,
    lock_reason: Option<String>,
    last_activity: Instant,
    key: Option<Zeroizing<[u8; 32]>>,
    pending_lock_event: Option<LockEvent>,
    recovery_sequence: u32,
    pending_recovery: Option<(u32, bool)>,
}

impl SessionState {
    fn new() -> Self {
        Self {
            generation: 0,
            session_active: true,
            sleep_blocked: false,
            screen_sleep_blocked: false,
            session_blocked: false,
            lock_reason: None,
            last_activity: Instant::now(),
            key: None,
            pending_lock_event: None,
            recovery_sequence: 0,
            pending_recovery: None,
        }
    }
}

impl VaultSession {
    #[cfg(test)]
    pub fn new() -> Self {
        Self {
            operation: Mutex::new(()),
            state: Mutex::new(SessionState::new()),
            _process_lock: None,
        }
    }

    pub fn open(directory: &Path) -> Result<Self, String> {
        fs::create_dir_all(directory)
            .map_err(|_| "Could not prepare GeldApp storage".to_string())?;
        let lock_path = directory.join(".vault.lock");
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(lock_path)
            .map_err(|_| "Could not open the vault session lock".to_string())?;
        file.try_lock_exclusive().map_err(|_| "Another GeldApp process already owns this vault. Close it before opening this workspace.".to_string())?;
        Ok(Self {
            operation: Mutex::new(()),
            state: Mutex::new(SessionState::new()),
            _process_lock: Some(file),
        })
    }

    #[cfg(test)]
    pub fn generation(&self) -> u32 {
        self.state
            .lock()
            .map(|state| state.generation)
            .unwrap_or(u32::MAX)
    }

    pub fn begin_recovery(&self, generation: u32) -> Result<u32, String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        check_state(&state, generation)?;
        if state.key.is_some() {
            return Err("Lock the vault before extracting a recovery copy.".into());
        }
        if state.pending_recovery.is_some() {
            return Err("A recovery attempt is already in progress.".into());
        }
        state.recovery_sequence = state
            .recovery_sequence
            .checked_add(1)
            .ok_or_else(|| "Recovery attempts are exhausted for this session.".to_string())?;
        let id = state.recovery_sequence;
        state.pending_recovery = Some((id, false));
        Ok(id)
    }

    pub fn start_recovery(&self, generation: u32, id: u32) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        check_state(&state, generation)?;
        if state.key.is_some() || state.pending_recovery != Some((id, false)) {
            return Err("Recovery attempt is no longer available.".into());
        }
        state.pending_recovery = Some((id, true));
        Ok(())
    }

    pub fn check_recovery(&self, generation: u32, id: u32) -> Result<(), String> {
        let state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        check_state(&state, generation)?;
        if state.key.is_some() || state.pending_recovery != Some((id, true)) {
            return Err("Recovery attempt was cancelled or the vault session changed.".into());
        }
        Ok(())
    }

    pub fn cancel_recovery(&self, id: u32) {
        if let Ok(mut state) = self.state.lock() {
            if state
                .pending_recovery
                .is_some_and(|(pending, _)| pending == id)
            {
                state.pending_recovery = None;
            }
        }
    }

    pub fn issue_recovery(&self, generation: u32, id: u32) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        check_state(&state, generation)?;
        if state.key.is_some() || state.pending_recovery != Some((id, true)) {
            return Err("Recovery attempt was cancelled or the vault session changed.".into());
        }
        state.pending_recovery = None;
        Ok(())
    }

    pub fn record_activity(&self, generation: u32) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        check_state(&state, generation)?;
        if state.key.is_none() {
            return Err("Vault is locked.".into());
        }
        if state.last_activity.elapsed() >= IDLE_TIMEOUT {
            let event = lock_state(&mut state, "idle");
            state.pending_lock_event = Some(event);
            return Err("Vault locked after inactivity.".into());
        }
        state.last_activity = Instant::now();
        Ok(())
    }

    pub fn enforce_idle_timeout(&self) -> Option<LockEvent> {
        let mut state = self.state.lock().ok()?;
        if state.pending_lock_event.is_some() {
            return state.pending_lock_event.take();
        }
        if !state.session_active
            || state.key.is_none()
            || state.last_activity.elapsed() < IDLE_TIMEOUT
        {
            return None;
        }
        Some(lock_state(&mut state, "idle"))
    }

    pub fn set_os_active(&self, active: bool, reason: &str) -> Option<LockEvent> {
        let mut state = self.state.lock().ok()?;
        let block = match reason {
            "sleep" => &mut state.sleep_blocked,
            "screen-sleep" => &mut state.screen_sleep_blocked,
            _ => &mut state.session_blocked,
        };
        if active {
            *block = false;
            state.session_active =
                !state.sleep_blocked && !state.screen_sleep_blocked && !state.session_blocked;
            if state.session_active {
                state.last_activity = Instant::now();
            }
            None
        } else {
            *block = true;
            state.session_active = false;
            Some(lock_state(&mut state, reason))
        }
    }

    pub fn session_activity(&self) -> (u32, bool) {
        self.state
            .lock()
            .map(|state| (state.generation, state.session_active))
            .unwrap_or((u32::MAX, false))
    }

    pub fn session_snapshot(&self) -> Result<SessionSnapshot, String> {
        let state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        Ok(SessionSnapshot {
            generation: state.generation,
            session_active: state.session_active,
            unlocked: state.key.is_some(),
            lock_reason: state.lock_reason.clone(),
        })
    }

    #[cfg(any(test, feature = "e2e"))]
    pub fn lock_for_reason(&self, reason: &str, session_active: bool) -> LockEvent {
        let mut state = self.state.lock().expect("Vault session is unavailable");
        if session_active
            && !state.sleep_blocked
            && !state.screen_sleep_blocked
            && !state.session_blocked
        {
            state.session_active = true;
        }
        lock_state(&mut state, reason)
    }

    pub fn lock_manual_at(&self, expected: u32) -> Result<LockEvent, String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        check_state(&state, expected)?;
        Ok(lock_state(&mut state, "manual"))
    }

    fn check_generation(&self, expected: u32) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        check_state(&state, expected)?;
        if state.key.is_some() && state.last_activity.elapsed() >= IDLE_TIMEOUT {
            let event = lock_state(&mut state, "idle");
            state.pending_lock_event = Some(event);
            return Err("Vault locked after inactivity.".into());
        }
        Ok(())
    }

    fn key_for_generation(&self, expected: u32) -> Result<Zeroizing<[u8; 32]>, String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        check_state(&state, expected)?;
        if state.key.is_some() && state.last_activity.elapsed() >= IDLE_TIMEOUT {
            let event = lock_state(&mut state, "idle");
            state.pending_lock_event = Some(event);
            return Err("Vault locked after inactivity.".into());
        }
        let Some(key) = state.key.as_ref() else {
            return Err("Vault is locked.".into());
        };
        Ok(Zeroizing::new(**key))
    }

    fn publish_key(&self, expected: u32, key: Zeroizing<[u8; 32]>) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        check_state(&state, expected)?;
        state.pending_recovery = None;
        state.key = Some(key);
        state.lock_reason = None;
        state.last_activity = Instant::now();
        Ok(())
    }

    pub fn status(&self, directory: &Path) -> Result<Status, String> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "Vault is busy".to_string())?;
        let envelope = read_vault(directory).ok();
        let biometric_available = platform_biometry_available();
        let biometric_signing_entitlements = platform_biometric_signing_entitlements();
        let biometric_supported = cfg!(target_os = "macos");
        let state = self
            .state
            .lock()
            .map_err(|_| "Vault session is unavailable".to_string())?;
        Ok(Status {
            vault_exists: vault_exists(directory),
            unlocked: state.key.is_some(),
            legacy_files: legacy_files(directory),
            legacy_directory: directory.to_string_lossy().into_owned(),
            biometric_enabled: envelope.as_ref().is_some_and(|v| v.biometric_enabled),
            biometric_available,
            biometric_supported,
            biometric_signing_entitlements,
            previous_vault_exists: previous_path(directory).is_file(),
            generation: state.generation,
            session_active: state.session_active,
            lock_reason: state.lock_reason.clone(),
        })
    }

    #[cfg(test)]
    pub fn setup(&self, directory: &Path, passphrase: &str, data: &str) -> Result<(), String> {
        self.setup_at(self.generation(), directory, passphrase, data)
    }

    pub fn setup_at(
        &self,
        generation: u32,
        directory: &Path,
        passphrase: &str,
        data: &str,
    ) -> Result<(), String> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "Vault is busy".to_string())?;
        self.check_generation(generation)?;
        if vault_exists(directory) {
            return Err("An encrypted vault already exists. It was left unchanged.".into());
        }
        validate_data(data)?;
        let key = random_key()?;
        let envelope = create_envelope(passphrase, &key, data.as_bytes(), false)?;
        self.check_generation(generation)?;
        write_vault(directory, &envelope)?;
        self.check_generation(generation)?;
        self.publish_key(generation, key)?;
        Ok(())
    }

    #[cfg(test)]
    pub fn migrate(&self, directory: &Path, passphrase: &str, source: &str) -> Result<(), String> {
        self.migrate_at(self.generation(), directory, passphrase, source)
    }

    pub fn migrate_at(
        &self,
        generation: u32,
        directory: &Path,
        passphrase: &str,
        source: &str,
    ) -> Result<(), String> {
        self.check_generation(generation)?;
        if vault_exists(directory) {
            return Err("An encrypted vault already exists. It was left unchanged.".into());
        }
        let allowed = ["ledger.json", "ledger.previous.json", "ledger.next.json"];
        if !allowed.contains(&source) {
            return Err("Choose a listed legacy ledger file.".into());
        }
        let path = directory.join(source);
        let file = File::open(path).map_err(|_| {
            "Could not read the selected legacy ledger. It was left unchanged.".to_string()
        })?;
        if file
            .metadata()
            .map_err(|_| "Could not inspect the selected legacy ledger".to_string())?
            .len()
            > MAX_LEDGER as u64
        {
            return Err("Ledger exceeds 30 MB; the legacy file was left unchanged.".into());
        }
        let mut data = Zeroizing::new(String::new());
        file.take((MAX_LEDGER + 1) as u64)
            .read_to_string(&mut data)
            .map_err(|_| {
                "Could not read the selected legacy ledger. It was left unchanged.".to_string()
            })?;
        validate_data(&data)?;
        self.setup_at(generation, directory, passphrase, &data)
    }

    #[cfg(test)]
    pub fn unlock(&self, directory: &Path, passphrase: &str) -> Result<(), String> {
        self.unlock_at(self.generation(), directory, passphrase)
    }

    pub fn unlock_at(
        &self,
        generation: u32,
        directory: &Path,
        passphrase: &str,
    ) -> Result<(), String> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "Vault is busy".to_string())?;
        self.check_generation(generation)?;
        let envelope = read_vault(directory)?;
        let key = unwrap_key(passphrase, &envelope)
            .map_err(|_| "Could not unlock vault. Check your passphrase.".to_string())?;
        let data = decrypt_data(&key, &envelope).map_err(|_| {
            "Vault authentication failed. The encrypted data was not changed.".to_string()
        })?;
        validate_ledger(
            std::str::from_utf8(&data).map_err(|_| "Vault data is invalid".to_string())?,
            false,
        )?;
        self.check_generation(generation)?;
        self.publish_key(generation, key)?;
        Ok(())
    }

    pub fn unlock_biometric_at(&self, generation: u32, directory: &Path) -> Result<(), String> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "Vault is busy".to_string())?;
        self.check_generation(generation)?;
        let envelope = read_vault(directory)?;
        if !envelope.biometric_enabled {
            return Err("Biometric unlocking is not enabled for this vault.".into());
        }
        let key = platform_load_biometric_key()?;
        let data = decrypt_data(&key, &envelope).map_err(|_| {
            "Biometric key does not match this vault. Use your passphrase.".to_string()
        })?;
        validate_ledger(
            std::str::from_utf8(&data).map_err(|_| "Vault data is invalid".to_string())?,
            false,
        )?;
        self.check_generation(generation)?;
        self.publish_key(generation, key)?;
        Ok(())
    }

    #[cfg(test)]
    pub fn recover_previous(&self, directory: &Path, passphrase: &str) -> Result<(), String> {
        self.recover_previous_with_cleanup(directory, passphrase, platform_delete_biometric_key)
    }

    pub fn recover_previous_at(
        &self,
        generation: u32,
        directory: &Path,
        passphrase: &str,
    ) -> Result<(), String> {
        self.recover_previous_with_cleanup_and_entropy_at(
            generation,
            directory,
            passphrase,
            platform_delete_biometric_key,
            |bytes| {
                getrandom::fill(bytes)
                    .map_err(|_| "Could not generate secure random vault material".to_string())
            },
        )
    }

    #[cfg(test)]
    fn recover_previous_with_cleanup(
        &self,
        directory: &Path,
        passphrase: &str,
        delete_biometric_key: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        self.recover_previous_with_cleanup_and_entropy(
            directory,
            passphrase,
            delete_biometric_key,
            |bytes| {
                getrandom::fill(bytes)
                    .map_err(|_| "Could not generate secure random vault material".to_string())
            },
        )
    }

    #[cfg(test)]
    fn recover_previous_with_cleanup_and_entropy(
        &self,
        directory: &Path,
        passphrase: &str,
        delete_biometric_key: impl FnOnce() -> Result<(), String>,
        fill_rejected_id: impl FnOnce(&mut [u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        self.recover_previous_with_cleanup_and_entropy_at(
            self.generation(),
            directory,
            passphrase,
            delete_biometric_key,
            fill_rejected_id,
        )
    }

    fn recover_previous_with_cleanup_and_entropy_at(
        &self,
        generation: u32,
        directory: &Path,
        passphrase: &str,
        delete_biometric_key: impl FnOnce() -> Result<(), String>,
        fill_rejected_id: impl FnOnce(&mut [u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "Vault is busy".to_string())?;
        self.check_generation(generation)?;
        let previous = previous_path(directory);
        let raw = fs::read_to_string(&previous)
            .map_err(|_| "No readable previous encrypted vault exists.".to_string())?;
        let mut envelope: VaultFile = serde_json::from_str(&raw).map_err(|_| {
            "Previous encrypted vault is invalid and was left unchanged.".to_string()
        })?;
        let key = unwrap_key(passphrase, &envelope)
            .map_err(|_| "Could not unlock previous vault. Check your passphrase.".to_string())?;
        let data = decrypt_data(&key, &envelope).map_err(|_| {
            "Previous vault authentication failed. Existing files were left unchanged.".to_string()
        })?;
        validate_ledger(
            std::str::from_utf8(&data).map_err(|_| "Previous vault data is invalid".to_string())?,
            false,
        )?;
        // Obtain every fallible local prerequisite before deleting the biometric key.
        let mut rejected_id_bytes = [0; 8];
        fill_rejected_id(&mut rejected_id_bytes)?;
        self.check_generation(generation)?;
        let rejected_id = u64::from_le_bytes(rejected_id_bytes);
        // This authorizes the Keychain and file transition as one operation.
        // If an OS lock arrives while Keychain is responding, finish restoring
        // a consistent envelope but never publish the recovered key afterward.
        let biometric_cleanup_needed = delete_biometric_key().is_err();
        // If Keychain refused removal, keep the recovery screen's opt-out visible
        // so the user can retry cleanup from Settings after unlocking by passphrase.
        envelope.biometric_enabled = biometric_cleanup_needed;
        let current = vault_path(directory);
        let rejected = directory.join(format!("vault.rejected-{rejected_id}.enc"));
        let recovery_next = directory.join("vault.recovery.next.enc");
        write_exact_atomic_stage(
            &recovery_next,
            &serde_json::to_vec(&envelope)
                .map_err(|_| "Could not encode previous vault".to_string())?,
        )?;
        if current.exists() {
            fs::rename(&current, &rejected)
                .map_err(|_| "Could not preserve the current vault before recovery.".to_string())?;
        }
        fs::rename(&recovery_next, &current).map_err(|_| {
            "Could not restore previous vault. The previous encrypted file remains available."
                .to_string()
        })?;
        if let Ok(dir) = File::open(directory) {
            let _ = dir.sync_all();
        }
        self.publish_key(generation, key)?;
        Ok(())
    }

    #[cfg(test)]
    pub fn load(&self, directory: &Path) -> Result<Option<String>, String> {
        self.load_at(self.generation(), directory)
    }

    pub fn load_at(&self, generation: u32, directory: &Path) -> Result<Option<String>, String> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "Vault is busy".to_string())?;
        let key = self.key_for_generation(generation)?;
        if !vault_exists(directory) {
            return Ok(None);
        }
        let envelope = read_vault(directory)?;
        let data = decrypt_data(&key, &envelope).map_err(|_| {
            "Vault authentication failed. The encrypted data was not changed.".to_string()
        })?;
        self.check_generation(generation)?;
        String::from_utf8(data.to_vec())
            .map(Some)
            .map_err(|_| "Vault data is invalid".into())
    }

    #[cfg(test)]
    pub fn save(&self, directory: &Path, data: &str) -> Result<(), String> {
        self.save_at(self.generation(), directory, data)
    }

    pub fn save_at(&self, generation: u32, directory: &Path, data: &str) -> Result<(), String> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "Vault is busy".to_string())?;
        self.check_generation(generation)?;
        validate_data(data)?;
        let key = self.key_for_generation(generation)?;
        let mut envelope = read_vault(directory)?;
        encrypt_data(&key, data.as_bytes(), &mut envelope)?;
        // This generation check is the save commit authorization point. A lock
        // after it may complete the atomic ciphertext replacement already begun.
        self.check_generation(generation)?;
        write_vault(directory, &envelope)
    }

    pub fn restore_corrected_at(
        &self,
        generation: u32,
        directory: &Path,
        data: &str,
        expected: &str,
    ) -> Result<(), String> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "Vault is busy".to_string())?;
        self.check_generation(generation)?;
        validate_data(data)?;
        let key = self.key_for_generation(generation)?;
        let mut envelope = read_vault(directory)?;
        let current = decrypt_data(&key, &envelope).map_err(|_| {
            "Vault authentication failed. The encrypted data was not changed.".to_string()
        })?;
        if current.as_slice() != expected.as_bytes() {
            return Err("Vault data changed. Reload and review it before restoring.".into());
        }
        encrypt_data(&key, data.as_bytes(), &mut envelope)?;
        self.check_generation(generation)?;
        write_vault(directory, &envelope)
    }

    pub fn set_biometric_at(
        &self,
        generation: u32,
        directory: &Path,
        enabled: bool,
    ) -> Result<(), String> {
        self.set_biometric_at_with(
            generation,
            directory,
            enabled,
            platform_store_biometric_key,
            platform_delete_biometric_key,
            write_vault,
        )
    }

    #[cfg(test)]
    fn set_biometric_with(
        &self,
        directory: &Path,
        enabled: bool,
        store_key: impl FnOnce(&[u8; 32]) -> Result<(), String>,
        delete_key: impl FnOnce() -> Result<(), String>,
        persist: impl FnOnce(&Path, &VaultFile) -> Result<(), String>,
    ) -> Result<(), String> {
        self.set_biometric_at_with(
            self.generation(),
            directory,
            enabled,
            store_key,
            delete_key,
            persist,
        )
    }

    fn set_biometric_at_with(
        &self,
        generation: u32,
        directory: &Path,
        enabled: bool,
        store_key: impl FnOnce(&[u8; 32]) -> Result<(), String>,
        delete_key: impl FnOnce() -> Result<(), String>,
        persist: impl FnOnce(&Path, &VaultFile) -> Result<(), String>,
    ) -> Result<(), String> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "Vault is busy".to_string())?;
        let key = self.key_for_generation(generation)?;
        let mut envelope = read_vault(directory)?;
        // This check authorizes the provider/envelope transition. If locking
        // starts after this point, finish the authorized transition consistently.
        self.check_generation(generation)?;
        if enabled {
            store_key(&key)?;
            envelope.biometric_enabled = true;
            if let Err(persist_error) = persist(directory, &envelope) {
                return match delete_key() {
                    Ok(()) => Err(format!(
                        "Could not save the Touch ID setting; the saved Keychain key was removed. {persist_error}"
                    )),
                    Err(cleanup_error) => Err(format!(
                        "Could not save the Touch ID setting ({persist_error}) or remove its saved Keychain key ({cleanup_error}). Use “Remove saved Touch ID key” in Settings before retrying."
                    )),
                };
            }
        } else {
            delete_key()?;
            envelope.biometric_enabled = false;
            persist(directory, &envelope)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn lock(&self) -> Result<(), String> {
        self.lock_for_reason("manual", true);
        Ok(())
    }
}

fn check_state(state: &SessionState, expected: u32) -> Result<(), String> {
    if state.generation != expected {
        return Err("Vault session changed. Unlock again to continue.".into());
    }
    if !state.session_active {
        return Err("Vault is unavailable while the operating system session is inactive.".into());
    }
    Ok(())
}

fn lock_state(state: &mut SessionState, reason: &str) -> LockEvent {
    state.generation = state.generation.wrapping_add(1);
    state.key = None;
    state.pending_recovery = None;
    state.lock_reason = Some(reason.to_owned());
    state.pending_lock_event = None;
    LockEvent {
        generation: state.generation,
        reason: reason.to_owned(),
    }
}

fn validate_data(data: &str) -> Result<(), String> {
    validate_ledger(data, true)
}

// Previously persisted, authenticated ledgers retain the original schema and
// size checks, but may predate the text and collection limits on new writes.
fn validate_ledger(data: &str, enforce_new_limits: bool) -> Result<(), String> {
    if data.len() > MAX_LEDGER {
        return Err("Ledger exceeds 30 MB".into());
    }
    if enforce_new_limits {
        serde_json::from_str::<StrictObject<StrictLedgerData>>(data)
            .map_err(|_| "Ledger is not a valid GeldApp ledger".to_string())?;
    }
    let ledger = Zeroizing::new(
        serde_json::from_str::<LedgerData>(data)
            .map_err(|_| "Ledger is not a valid GeldApp ledger".to_string())?,
    );
    if ledger.version != 1 {
        return Err("Unsupported ledger version".into());
    }
    if enforce_new_limits
        && (ledger.accounts.len() > MAX_ACCOUNTS
            || ledger.transactions.len() > MAX_TRANSACTIONS
            || ledger.budgets.len() > MAX_BUDGETS
            || ledger.drafts.len() > MAX_DRAFTS)
    {
        return Err("Ledger exceeds supported collection limits".into());
    }
    let mut account_ids = HashSet::new();
    for account in &ledger.accounts {
        if !account_ids.insert(&account.id)
            || (enforce_new_limits
                && (account.id.len() > MAX_ID
                    || account.name.len() > MAX_TEXT
                    || account.bank.len() > MAX_TEXT
                    || account.iban.len() > 64
                    || account.color.len() > 64))
            || !["Current account", "Savings", "Cash"].contains(&account.kind.as_str())
            || !safe_integer(account.balance)
        {
            return Err("Invalid account data".into());
        }
    }
    let mut transaction_ids = HashSet::new();
    for transaction in &ledger.transactions {
        if !transaction_ids.insert(&transaction.id)
            || (enforce_new_limits
                && (transaction.id.len() > MAX_ID
                    || transaction.account_id.len() > MAX_ID
                    || transaction.merchant.len() > MAX_TEXT
                    || transaction.note.len() > MAX_TEXT))
            || !account_ids.contains(&transaction.account_id)
            || !valid_category(&transaction.category)
            || !valid_date(&transaction.date)
            || !safe_integer(transaction.amount)
        {
            return Err("Invalid transaction data".into());
        }
    }
    for budget in &ledger.budgets {
        if (enforce_new_limits && budget.id.len() > MAX_ID)
            || !valid_category(&budget.category)
            || !safe_integer(budget.limit)
            || budget.limit <= 0
        {
            return Err("Invalid budget data".into());
        }
    }
    for draft in &ledger.drafts {
        if (enforce_new_limits
            && (draft.id.len() > MAX_ID
                || draft.account_id.len() > MAX_ID
                || draft.recipient.len() > MAX_TEXT
                || draft.iban.len() > 64
                || draft.reference.len() > MAX_TEXT))
            || !account_ids.contains(&draft.account_id)
            || !safe_integer(draft.amount)
            || draft.amount <= 0
        {
            return Err("Invalid payment draft".into());
        }
    }
    Ok(())
}

// Validate field names without allocating another copy of sensitive values.
// Authenticated legacy ledgers continue to use the original permissive schema.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StrictLedgerData {
    version: serde::de::IgnoredAny,
    accounts: StrictSequence<StrictObject<StrictAccountData>>,
    transactions: StrictSequence<StrictObject<StrictTransactionData>>,
    budgets: StrictSequence<StrictObject<StrictBudgetData>>,
    drafts: StrictSequence<StrictObject<StrictDraftData>>,
}

struct StrictObject<T>(std::marker::PhantomData<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for StrictObject<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for ObjectVisitor<T> {
            type Value = StrictObject<T>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a ledger object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(StrictObject(std::marker::PhantomData))
            }
        }
        deserializer.deserialize_map(ObjectVisitor(std::marker::PhantomData))
    }
}

struct StrictSequence<T>(std::marker::PhantomData<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for StrictSequence<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SequenceVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for SequenceVisitor<T> {
            type Value = StrictSequence<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an array of ledger records")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<T>()?.is_some() {}
                Ok(StrictSequence(std::marker::PhantomData))
            }
        }

        deserializer.deserialize_seq(SequenceVisitor(std::marker::PhantomData))
    }
}

macro_rules! strict_record {
    ($name:ident { $($field:ident),* $(,)? }) => {
        #[allow(dead_code)]
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct $name {
            $($field: serde::de::IgnoredAny),*
        }
    };
}

strict_record!(StrictAccountData {
    id,
    name,
    bank,
    iban,
    balance,
    color,
    kind
});
strict_record!(StrictTransactionData {
    id,
    account_id,
    merchant,
    note,
    date,
    amount,
    category
});
strict_record!(StrictBudgetData {
    id,
    category,
    limit
});
strict_record!(StrictDraftData {
    id,
    account_id,
    recipient,
    iban,
    amount,
    reference
});

#[allow(dead_code)]
#[derive(Deserialize, Zeroize)]
#[serde(rename_all = "camelCase")]
struct LedgerData {
    version: u8,
    accounts: Vec<AccountData>,
    transactions: Vec<TransactionData>,
    budgets: Vec<BudgetData>,
    drafts: Vec<DraftData>,
}
#[allow(dead_code)]
#[derive(Deserialize, Zeroize)]
#[serde(rename_all = "camelCase")]
struct AccountData {
    id: String,
    name: String,
    bank: String,
    iban: String,
    balance: i64,
    color: String,
    kind: String,
}
#[allow(dead_code)]
#[derive(Deserialize, Zeroize)]
#[serde(rename_all = "camelCase")]
struct TransactionData {
    id: String,
    account_id: String,
    merchant: String,
    note: String,
    date: String,
    amount: i64,
    category: String,
}
#[allow(dead_code)]
#[derive(Deserialize, Zeroize)]
#[serde(rename_all = "camelCase")]
struct BudgetData {
    id: String,
    category: String,
    limit: i64,
}
#[allow(dead_code)]
#[derive(Deserialize, Zeroize)]
#[serde(rename_all = "camelCase")]
struct DraftData {
    id: String,
    account_id: String,
    recipient: String,
    iban: String,
    amount: i64,
    reference: String,
}

fn safe_integer(value: i64) -> bool {
    value.unsigned_abs() <= 9_007_199_254_740_991
}

fn valid_category(value: &str) -> bool {
    [
        "Groceries",
        "Food & drink",
        "Shopping",
        "Transport",
        "Home",
        "Subscriptions",
        "Health",
        "Income",
        "Transfers",
        "Other",
    ]
    .contains(&value)
}

fn valid_date(value: &str) -> bool {
    let Some((year, rest)) = value.split_once('-') else {
        return false;
    };
    let Some((month, day)) = rest.split_once('-') else {
        return false;
    };
    if year.len() != 4 || month.len() != 2 || day.len() != 2 || value.len() != 10 {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        year.parse::<u32>(),
        month.parse::<u32>(),
        day.parse::<u32>(),
    ) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    day >= 1 && day <= days
}

fn random_key() -> Result<Zeroizing<[u8; 32]>, String> {
    let mut key = Zeroizing::new([0; 32]);
    getrandom::fill(key.as_mut())
        .map_err(|_| "Could not generate secure random vault material".to_string())?;
    Ok(key)
}

fn derive_key(passphrase: &str, salt: &[u8]) -> Result<Zeroizing<[u8; 32]>, String> {
    if passphrase.chars().count() < 12 {
        return Err("Use a passphrase with at least 12 characters.".into());
    }
    let params = Params::new(KDF_MEMORY_KIB, KDF_ITERATIONS, 1, Some(32))
        .map_err(|_| "Could not initialize vault encryption".to_string())?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0_u8; 32]);
    argon
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .map_err(|_| "Could not derive vault key".to_string())?;
    Ok(key)
}

fn encrypt(key: &[u8; 32], nonce: &[u8; 12], data: &[u8], aad: &[u8]) -> Result<Vec<u8>, String> {
    let nonce = Nonce::from(*nonce);
    Aes256Gcm::new_from_slice(key)
        .map_err(|_| "Invalid encryption key".to_string())?
        .encrypt(&nonce, Payload { msg: data, aad })
        .map_err(|_| "Could not encrypt vault data".to_string())
}

fn decrypt(
    key: &[u8; 32],
    nonce: &[u8; 12],
    data: &[u8],
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, String> {
    let nonce = Nonce::from(*nonce);
    let plaintext = Aes256Gcm::new_from_slice(key)
        .map_err(|_| "Invalid encryption key".to_string())?
        .decrypt(&nonce, Payload { msg: data, aad })
        .map_err(|_| "Encrypted data authentication failed".to_string())?;
    Ok(Zeroizing::new(plaintext))
}

fn create_envelope(
    passphrase: &str,
    key: &[u8; 32],
    data: &[u8],
    biometric_enabled: bool,
) -> Result<VaultFile, String> {
    let mut salt = [0; 16];
    getrandom::fill(&mut salt)
        .map_err(|_| "Could not generate secure random vault material".to_string())?;
    let mut key_nonce = [0; 12];
    getrandom::fill(&mut key_nonce)
        .map_err(|_| "Could not generate secure random vault material".to_string())?;
    let wrapping_key = derive_key(passphrase, &salt)?;
    let wrapped_key = encrypt(&wrapping_key, &key_nonce, key, KEY_AAD)?;
    let mut envelope = VaultFile {
        format: VAULT_FORMAT.into(),
        version: 1,
        kdf: "argon2id".into(),
        memory_kib: KDF_MEMORY_KIB,
        iterations: KDF_ITERATIONS,
        parallelism: 1,
        salt: B64.encode(salt),
        key_nonce: B64.encode(key_nonce),
        wrapped_key: B64.encode(wrapped_key),
        data_nonce: String::new(),
        ciphertext: String::new(),
        biometric_enabled,
    };
    encrypt_data(key, data, &mut envelope)?;
    Ok(envelope)
}

fn unwrap_key(passphrase: &str, envelope: &VaultFile) -> Result<Zeroizing<[u8; 32]>, String> {
    check_envelope(envelope)?;
    let salt = decode_exact::<16>(&envelope.salt)?;
    let nonce = decode_exact::<12>(&envelope.key_nonce)?;
    let ciphertext = B64
        .decode(&envelope.wrapped_key)
        .map_err(|_| "Vault header is invalid".to_string())?;
    let wrapping_key = derive_key(passphrase, &salt)?;
    let decoded = decrypt(&wrapping_key, &nonce, &ciphertext, KEY_AAD)?;
    let mut key = Zeroizing::new([0_u8; 32]);
    if decoded.len() != 32 {
        return Err("Vault key is invalid".into());
    }
    key.copy_from_slice(&decoded);
    Ok(key)
}

fn encrypt_data(key: &[u8; 32], data: &[u8], envelope: &mut VaultFile) -> Result<(), String> {
    let mut nonce = [0; 12];
    getrandom::fill(&mut nonce)
        .map_err(|_| "Could not generate secure random vault material".to_string())?;
    let ciphertext = encrypt(key, &nonce, data, DATA_AAD)?;
    envelope.data_nonce = B64.encode(nonce);
    envelope.ciphertext = B64.encode(ciphertext);
    Ok(())
}

fn decrypt_data(key: &[u8; 32], envelope: &VaultFile) -> Result<Zeroizing<Vec<u8>>, String> {
    check_envelope(envelope)?;
    let nonce = decode_exact::<12>(&envelope.data_nonce)?;
    let ciphertext = B64
        .decode(&envelope.ciphertext)
        .map_err(|_| "Vault data is invalid".to_string())?;
    decrypt(key, &nonce, &ciphertext, DATA_AAD)
}

fn check_envelope(envelope: &VaultFile) -> Result<(), String> {
    if envelope.format != VAULT_FORMAT
        || envelope.version != 1
        || envelope.kdf != "argon2id"
        || envelope.memory_kib != KDF_MEMORY_KIB
        || envelope.iterations != KDF_ITERATIONS
        || envelope.parallelism != 1
    {
        return Err("Unsupported or invalid vault format. The file was left unchanged.".into());
    }
    Ok(())
}

fn decode_exact<const N: usize>(text: &str) -> Result<[u8; N], String> {
    let decoded = B64
        .decode(text)
        .map_err(|_| "Vault header is invalid".to_string())?;
    decoded
        .try_into()
        .map_err(|_| "Vault header is invalid".to_string())
}

fn vault_path(directory: &Path) -> PathBuf {
    directory.join("vault.enc")
}
fn previous_path(directory: &Path) -> PathBuf {
    directory.join("vault.previous.enc")
}
fn vault_exists(directory: &Path) -> bool {
    vault_path(directory).exists() || previous_path(directory).exists()
}

fn read_vault(directory: &Path) -> Result<VaultFile, String> {
    let raw = fs::read_to_string(vault_path(directory)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound && previous_path(directory).is_file() {
            "The current vault is missing. Choose explicit recovery from the previous encrypted snapshot.".to_string()
        } else {
            "Could not read the current vault. Existing files were left unchanged.".to_string()
        }
    })?;
    serde_json::from_str(&raw)
        .map_err(|_| "Current vault file is invalid. Existing files were left unchanged.".into())
}

fn write_exact_atomic_stage(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|_| "Could not stage previous vault recovery".to_string())?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "Could not stage previous vault recovery".to_string())
}

fn write_vault(directory: &Path, envelope: &VaultFile) -> Result<(), String> {
    write_vault_with(directory, envelope, |from, to| fs::rename(from, to))
}

fn write_vault_with(
    directory: &Path,
    envelope: &VaultFile,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), String> {
    fs::create_dir_all(directory).map_err(|_| "Could not prepare vault storage".to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Could not secure vault directory".to_string())?;
    }
    let bytes = serde_json::to_vec(envelope).map_err(|_| "Could not encode vault".to_string())?;
    let next = directory.join("vault.next.enc");
    let current = vault_path(directory);
    let previous = previous_path(directory);
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&next)
        .map_err(|_| "Could not write encrypted vault".to_string())?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "Could not save encrypted vault".to_string())?;
    drop(file);
    if current.exists() {
        // Stage and sync a copy before rotating the previous snapshot. Keep the
        // current file in place until the new snapshot atomically replaces it.
        let previous_stage = directory.join("vault.previous.next.enc");
        let previous_bytes = fs::read(&current)
            .map_err(|_| "Could not preserve previous encrypted vault".to_string())?;
        write_encrypted_stage(&previous_stage, &previous_bytes)?;
        rename(&previous_stage, &previous)
            .map_err(|_| "Could not preserve previous encrypted vault".to_string())?;
    }
    rename(&next, &current).map_err(|_| {
        "Could not finalize encrypted vault. The prior encrypted copy was preserved.".to_string()
    })?;
    if let Ok(dir) = fs::File::open(directory) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn write_encrypted_stage(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|_| "Could not stage previous encrypted vault".to_string())?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "Could not stage previous encrypted vault".to_string())
}

fn legacy_files(directory: &Path) -> Vec<String> {
    ["ledger.json", "ledger.previous.json", "ledger.next.json"]
        .into_iter()
        .filter(|name| directory.join(name).is_file())
        .map(str::to_string)
        .collect()
}

#[cfg(all(target_os = "macos", not(test), not(feature = "e2e")))]
mod keychain {
    use super::Zeroizing;
    unsafe extern "C" {
        fn geld_biometry_available() -> i32;
        fn geld_keychain_signing_entitlements() -> i32;
        fn geld_store_biometric_key(bytes: *const u8, count: i32) -> i32;
        fn geld_load_biometric_key(bytes: *mut u8, capacity: i32, length: *mut i32) -> i32;
        fn geld_delete_biometric_key() -> i32;
    }
    pub fn available() -> bool {
        unsafe { geld_biometry_available() == 1 }
    }
    pub fn signing_entitlements() -> Option<super::BiometricSigningEntitlements> {
        let status = unsafe { geld_keychain_signing_entitlements() };
        if !(0..=7).contains(&status) {
            return None;
        }
        Some(super::BiometricSigningEntitlements {
            application_identifier: status & 1 != 0,
            keychain_access_groups: status & 2 != 0,
            application_groups: status & 4 != 0,
        })
    }
    pub fn store(key: &[u8; 32]) -> Result<(), String> {
        let status = unsafe { geld_store_biometric_key(key.as_ptr(), 32) };
        status_result(status)
    }
    pub fn load() -> Result<Zeroizing<[u8; 32]>, String> {
        let mut key = Zeroizing::new([0_u8; 32]);
        let mut length = 0;
        let status = unsafe { geld_load_biometric_key(key.as_mut_ptr(), 32, &mut length) };
        status_result(status)?;
        if length != 32 {
            return Err("Keychain returned an invalid vault key. Use your passphrase.".into());
        }
        Ok(key)
    }
    pub fn delete() -> Result<(), String> {
        let status = unsafe { geld_delete_biometric_key() };
        status_result(status)
    }
    fn status_result(status: i32) -> Result<(), String> {
        if status == 0 {
            Ok(())
        } else {
            Err(format!(
                "Keychain biometric operation failed (status {status}). Use your passphrase."
            ))
        }
    }
}

#[cfg(all(target_os = "macos", not(test), not(feature = "e2e")))]
fn platform_biometry_available() -> bool {
    keychain::available()
}
#[cfg(all(target_os = "macos", not(test), not(feature = "e2e")))]
fn platform_biometric_signing_entitlements() -> Option<BiometricSigningEntitlements> {
    keychain::signing_entitlements()
}
#[cfg(any(not(target_os = "macos"), test, feature = "e2e"))]
fn platform_biometric_signing_entitlements() -> Option<BiometricSigningEntitlements> {
    None
}
#[cfg(any(not(target_os = "macos"), test, feature = "e2e"))]
fn platform_biometry_available() -> bool {
    false
}
#[cfg(all(target_os = "macos", not(test), not(feature = "e2e")))]
fn platform_store_biometric_key(key: &[u8; 32]) -> Result<(), String> {
    keychain::store(key)
}
#[cfg(any(not(target_os = "macos"), test, feature = "e2e"))]
fn platform_store_biometric_key(_: &[u8; 32]) -> Result<(), String> {
    Err("Biometric unlocking is supported only in the macOS app.".into())
}
#[cfg(all(target_os = "macos", not(test), not(feature = "e2e")))]
fn platform_load_biometric_key() -> Result<Zeroizing<[u8; 32]>, String> {
    keychain::load()
}
#[cfg(any(not(target_os = "macos"), test, feature = "e2e"))]
fn platform_load_biometric_key() -> Result<Zeroizing<[u8; 32]>, String> {
    Err("Biometric unlocking is supported only in the macOS app.".into())
}
#[cfg(all(target_os = "macos", not(test), not(feature = "e2e")))]
fn platform_delete_biometric_key() -> Result<(), String> {
    keychain::delete()
}
#[cfg(any(not(target_os = "macos"), test, feature = "e2e"))]
fn platform_delete_biometric_key() -> Result<(), String> {
    Err("Biometric unlocking is supported only in the macOS app.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str = "correct horse battery staple";
    const LEDGER: &str =
        r#"{"version":1,"accounts":[],"transactions":[],"budgets":[],"drafts":[]}"#;

    #[test]
    fn corrected_restore_compares_the_authenticated_current_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup(directory.path(), PASS, LEDGER).unwrap();
        let newer = format!("{LEDGER} ");
        session.save(directory.path(), &newer).unwrap();
        let before = fs::read(directory.path().join("vault.enc")).unwrap();
        assert!(session
            .restore_corrected_at(session.generation(), directory.path(), LEDGER, LEDGER)
            .is_err());
        assert_eq!(
            fs::read(directory.path().join("vault.enc")).unwrap(),
            before
        );
        assert_eq!(session.load(directory.path()).unwrap().unwrap(), newer);
        session
            .restore_corrected_at(session.generation(), directory.path(), LEDGER, &newer)
            .unwrap();
        assert_eq!(session.load(directory.path()).unwrap().unwrap(), LEDGER);
    }

    #[test]
    fn idle_and_os_lock_clear_the_key_while_an_operation_is_blocked() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;

        for idle in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let session = Arc::new(VaultSession::new());
            session.setup_at(0, directory.path(), PASS, LEDGER).unwrap();
            if idle {
                session.state.lock().unwrap().last_activity = Instant::now() - IDLE_TIMEOUT;
            }
            let operation = session.operation.lock().unwrap();
            let (send, receive) = mpsc::channel();
            let other = Arc::clone(&session);
            let worker = std::thread::spawn(move || {
                let event = if idle {
                    other.enforce_idle_timeout().unwrap()
                } else {
                    other.set_os_active(false, "sleep").unwrap()
                };
                send.send((event, other.session_snapshot().unwrap()))
                    .unwrap();
            });
            let result = receive.recv_timeout(Duration::from_secs(2));
            drop(operation);
            worker.join().unwrap();
            let (event, snapshot) = result.expect("lock waited for an ongoing operation");
            assert_eq!(event.generation, 1);
            assert!(!snapshot.unlocked);
            assert!(session.state.lock().unwrap().key.is_none());
        }
    }

    #[test]
    fn idle_lock_fences_stale_writes_and_preserves_the_last_commit() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup_at(0, directory.path(), PASS, LEDGER).unwrap();
        let committed = r#"{"version":1,"accounts":[],"transactions":[],"budgets":[{"id":"saved","category":"Groceries","limit":100}],"drafts":[]}"#;
        let stale = r#"{"version":1,"accounts":[],"transactions":[],"budgets":[{"id":"stale","category":"Groceries","limit":200}],"drafts":[]}"#;
        session.save_at(0, directory.path(), committed).unwrap();
        session.state.lock().unwrap().last_activity = Instant::now() - IDLE_TIMEOUT;

        assert!(session.record_activity(0).is_err());
        let event = session.enforce_idle_timeout().unwrap();
        assert_eq!(event.reason, "idle");
        assert_eq!(event.generation, 1);
        assert!(session.save_at(0, directory.path(), stale).is_err());
        assert!(!session.status(directory.path()).unwrap().unlocked);

        session.unlock_at(1, directory.path(), PASS).unwrap();
        assert_eq!(
            session.load_at(1, directory.path()).unwrap().as_deref(),
            Some(committed)
        );
    }

    #[test]
    fn sleep_and_session_lock_blocks_are_independent_and_never_auto_unlock() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup_at(0, directory.path(), PASS, LEDGER).unwrap();

        let sleep = session.set_os_active(false, "sleep").unwrap();
        assert_eq!(sleep.generation, 1);
        let snapshot = session.session_snapshot().unwrap();
        assert_eq!(snapshot.generation, 1);
        assert!(!snapshot.session_active);
        assert!(!snapshot.unlocked);
        assert_eq!(snapshot.lock_reason.as_deref(), Some("sleep"));
        let session_lock = session.set_os_active(false, "session-lock").unwrap();
        assert_eq!(session_lock.generation, 2);
        assert!(session.set_os_active(true, "sleep").is_none());
        assert!(!session.status(directory.path()).unwrap().session_active);
        assert!(session.unlock_at(2, directory.path(), PASS).is_err());

        assert!(session.set_os_active(true, "session-lock").is_none());
        let status = session.status(directory.path()).unwrap();
        assert!(status.session_active);
        assert!(!status.unlocked);
        assert_eq!(status.lock_reason.as_deref(), Some("session-lock"));
        session.unlock_at(2, directory.path(), PASS).unwrap();
        assert!(session
            .status(directory.path())
            .unwrap()
            .lock_reason
            .is_none());
    }

    const COMPLETE_LEDGER: &str = r#"{"version":1,"accounts":[{"id":"a","name":"Account","bank":"Bank","iban":"","balance":100,"color":"blue","kind":"Cash"}],"transactions":[{"id":"t","accountId":"a","merchant":"Shop","note":"","date":"2026-01-01","amount":-1,"category":"Groceries"}],"budgets":[{"id":"b","category":"Groceries","limit":100}],"drafts":[{"id":"d","accountId":"a","recipient":"Person","iban":"","amount":1,"reference":""}]}"#;

    #[test]
    fn new_writes_and_imports_reject_unknown_fields_at_every_level() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        assert!(validate_data(COMPLETE_LEDGER).is_ok());
        session
            .setup(directory.path(), PASS, COMPLETE_LEDGER)
            .unwrap();
        let before = fs::read(vault_path(directory.path())).unwrap();
        for path in ["root", "accounts", "transactions", "budgets", "drafts"] {
            let mut ledger: serde_json::Value = serde_json::from_str(COMPLETE_LEDGER).unwrap();
            let object = if path == "root" {
                ledger.as_object_mut().unwrap()
            } else {
                ledger[path][0].as_object_mut().unwrap()
            };
            object.insert(
                "unexpected".into(),
                serde_json::json!({"secret": "preserve"}),
            );
            let data = serde_json::to_string(&ledger).unwrap();
            assert!(validate_data(&data).is_err(), "{path}");
            assert!(session.save(directory.path(), &data).is_err(), "{path}");
            assert_eq!(fs::read(vault_path(directory.path())).unwrap(), before);
            let import_dir = tempfile::tempdir().unwrap();
            let source = import_dir.path().join("ledger.json");
            fs::write(&source, &data).unwrap();
            let import_session = VaultSession::new();
            assert!(
                import_session
                    .setup(import_dir.path(), PASS, &data)
                    .is_err(),
                "{path}"
            );
            assert!(
                import_session
                    .migrate(import_dir.path(), PASS, "ledger.json")
                    .is_err(),
                "{path}"
            );
            assert!(!vault_exists(import_dir.path()));
            assert_eq!(fs::read_to_string(source).unwrap(), data);
        }
    }

    #[test]
    fn positional_structs_are_rejected_for_writes_but_legacy_remains_recoverable() {
        let account = r#"["a","Account","Bank","",100,"blue","Cash"]"#;
        let transaction = r#"["t","a","Shop","","2026-01-01",-1,"Groceries"]"#;
        let budget = r#"["b","Groceries",100]"#;
        let draft = r#"["d","a","Person","",1,""]"#;
        let originals = [
            r#"{"id":"a","name":"Account","bank":"Bank","iban":"","balance":100,"color":"blue","kind":"Cash"}"#,
            r#"{"id":"t","accountId":"a","merchant":"Shop","note":"","date":"2026-01-01","amount":-1,"category":"Groceries"}"#,
            r#"{"id":"b","category":"Groceries","limit":100}"#,
            r#"{"id":"d","accountId":"a","recipient":"Person","iban":"","amount":1,"reference":""}"#,
        ];
        let mut cases: Vec<String> = originals
            .iter()
            .zip([account, transaction, budget, draft])
            .map(|(original, positional)| COMPLETE_LEDGER.replace(original, positional))
            .collect();
        cases.push(format!(
            "[1,[{}],[{}],[{}],[{}]]",
            originals[0], originals[1], originals[2], originals[3]
        ));
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session
            .setup(directory.path(), PASS, COMPLETE_LEDGER)
            .unwrap();
        let before = fs::read(vault_path(directory.path())).unwrap();
        for data in cases {
            assert!(validate_ledger(&data, false).is_ok());
            assert!(session.save(directory.path(), &data).is_err());
            assert_eq!(fs::read(vault_path(directory.path())).unwrap(), before);
            let import_dir = tempfile::tempdir().unwrap();
            let source = import_dir.path().join("ledger.json");
            fs::write(&source, &data).unwrap();
            let imported = VaultSession::new();
            assert!(imported.setup(import_dir.path(), PASS, &data).is_err());
            assert!(imported
                .migrate(import_dir.path(), PASS, "ledger.json")
                .is_err());
            assert!(!vault_exists(import_dir.path()));
            assert_eq!(fs::read_to_string(source).unwrap(), data);
            let key = [7_u8; 32];
            let envelope = create_envelope(PASS, &key, data.as_bytes(), false).unwrap();
            fs::write(
                vault_path(import_dir.path()),
                serde_json::to_vec(&envelope).unwrap(),
            )
            .unwrap();
            imported.unlock(import_dir.path(), PASS).unwrap();
            assert_eq!(
                imported.load(import_dir.path()).unwrap().as_deref(),
                Some(data.as_str())
            );
        }
    }

    #[test]
    fn corrected_setup_preserves_over_limit_plaintext_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("ledger.json");
        let legacy =
            COMPLETE_LEDGER.replace("\"Shop\"", &format!("\"{}\"", "x".repeat(MAX_TEXT + 1)));
        fs::write(&source, &legacy).unwrap();
        let session = VaultSession::new();
        assert!(session
            .migrate(directory.path(), PASS, "ledger.json")
            .is_err());
        assert_eq!(
            session.status(directory.path()).unwrap().legacy_directory,
            directory.path().to_string_lossy()
        );
        session
            .setup(directory.path(), PASS, COMPLETE_LEDGER)
            .unwrap();
        assert_eq!(fs::read_to_string(source).unwrap(), legacy);
        assert_eq!(
            session.load(directory.path()).unwrap().as_deref(),
            Some(COMPLETE_LEDGER)
        );
    }

    #[test]
    fn authenticated_legacy_unknown_fields_survive_unlock_and_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let legacy = r#"{"version":1,"extra":{"preserve":[1,2]},"accounts":[{"id":"a","name":"Account","bank":"Bank","iban":"","balance":100,"color":"blue","kind":"Cash","extra":"account"}],"transactions":[{"id":"t","accountId":"a","merchant":"Shop","note":"","date":"2026-01-01","amount":-1,"category":"Groceries","extra":"transaction"}],"budgets":[{"id":"b","category":"Groceries","limit":100,"extra":"budget"}],"drafts":[{"id":"d","accountId":"a","recipient":"Person","iban":"","amount":1,"reference":"","extra":"draft"}]}"#;
        let key = [7_u8; 32];
        let envelope = create_envelope(PASS, &key, legacy.as_bytes(), false).unwrap();
        let encoded = serde_json::to_vec(&envelope).unwrap();
        fs::write(vault_path(directory.path()), &encoded).unwrap();
        fs::write(previous_path(directory.path()), &encoded).unwrap();
        let session = VaultSession::new();
        assert!(validate_data(legacy).is_err());
        session.unlock(directory.path(), PASS).unwrap();
        assert_eq!(
            session.load(directory.path()).unwrap().as_deref(),
            Some(legacy)
        );
        assert!(session.save(directory.path(), legacy).is_err());
        assert_eq!(fs::read(vault_path(directory.path())).unwrap(), encoded);
        session.lock().unwrap();
        assert!(session
            .recover_previous_with_cleanup(directory.path(), "wrong passphrase", || Ok(()))
            .is_err());
        assert_eq!(fs::read(previous_path(directory.path())).unwrap(), encoded);
        session
            .recover_previous_with_cleanup_and_entropy(
                directory.path(),
                PASS,
                || Ok(()),
                |bytes| {
                    bytes.fill(0);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(
            session.load(directory.path()).unwrap().as_deref(),
            Some(legacy)
        );
        assert_eq!(fs::read(previous_path(directory.path())).unwrap(), encoded);
        session.lock().unwrap();
        session.unlock(directory.path(), PASS).unwrap();
        assert_eq!(
            session.load(directory.path()).unwrap().as_deref(),
            Some(legacy)
        );
    }

    #[test]
    fn authenticated_legacy_limits_allow_unlock_and_recovery_but_not_writes() {
        let directory = tempfile::tempdir().unwrap();
        let passphrase = "legacy aes-gcm fixture passphrase";
        let mut envelope: VaultFile =
            serde_json::from_str(include_str!("../tests/fixtures/vault-v1-aes-gcm-0.10.json"))
                .unwrap();
        let key = unwrap_key(passphrase, &envelope).unwrap();
        let budgets = r#"{"id":"b","category":"Groceries","limit":1},"#.repeat(MAX_BUDGETS);
        let ledger = format!(
            r#"{{"version":1,"accounts":[{{"id":"a","name":"{}","bank":"","iban":"","balance":0,"color":"","kind":"Cash"}}],"transactions":[],"budgets":[{}{{"id":"last","category":"Groceries","limit":1}}],"drafts":[]}}"#,
            "x".repeat(MAX_TEXT + 1),
            budgets
        );
        let nonce = decode_exact::<12>(&envelope.data_nonce).unwrap();
        envelope.ciphertext =
            B64.encode(encrypt(&key, &nonce, ledger.as_bytes(), DATA_AAD).unwrap());
        let original = serde_json::to_vec(&envelope).unwrap();
        fs::write(vault_path(directory.path()), &original).unwrap();
        let session = VaultSession::new();
        assert!(session
            .unlock(directory.path(), "wrong passphrase")
            .is_err());
        assert!(!session.status(directory.path()).unwrap().unlocked);
        session.unlock(directory.path(), passphrase).unwrap();
        assert_eq!(
            session.load(directory.path()).unwrap().as_deref(),
            Some(ledger.as_str())
        );
        assert!(session.save(directory.path(), &ledger).is_err());
        assert_eq!(fs::read(vault_path(directory.path())).unwrap(), original);
        session.lock().unwrap();
        fs::write(previous_path(directory.path()), &original).unwrap();
        fs::write(vault_path(directory.path()), b"damaged current vault").unwrap();
        assert!(session
            .recover_previous_with_cleanup(directory.path(), "wrong passphrase", || {
                panic!("authentication failure must not delete the biometric key")
            })
            .is_err());
        assert_eq!(
            fs::read(vault_path(directory.path())).unwrap(),
            b"damaged current vault"
        );
        assert_eq!(fs::read(previous_path(directory.path())).unwrap(), original);
        session
            .recover_previous_with_cleanup_and_entropy(
                directory.path(),
                passphrase,
                || Ok(()),
                |bytes| {
                    bytes.fill(0);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(
            session.load(directory.path()).unwrap().as_deref(),
            Some(ledger.as_str())
        );
        assert_eq!(fs::read(previous_path(directory.path())).unwrap(), original);
        assert_eq!(
            fs::read(directory.path().join("vault.rejected-0.enc")).unwrap(),
            b"damaged current vault"
        );
        assert!(session.save(directory.path(), &ledger).is_err());
        let new_directory = tempfile::tempdir().unwrap();
        let new_session = VaultSession::new();
        assert!(new_session
            .setup(new_directory.path(), PASS, &ledger)
            .is_err());
        let text_only = ledger.replace(&budgets, "");
        let collection_only = ledger.replace(&"x".repeat(MAX_TEXT + 1), "x");
        assert!(new_session
            .setup(new_directory.path(), PASS, &text_only)
            .is_err());
        assert!(new_session
            .setup(new_directory.path(), PASS, &collection_only)
            .is_err());
        fs::write(new_directory.path().join("ledger.json"), &ledger).unwrap();
        assert!(new_session
            .migrate(new_directory.path(), PASS, "ledger.json")
            .is_err());
        assert!(!vault_exists(new_directory.path()));
    }

    #[test]
    fn migration_rejects_oversized_and_over_limit_json_without_changing_sources() {
        let over_collection =
            format!(
            r#"{{"version":1,"accounts":[{}],"transactions":[],"budgets":[],"drafts":[]}}"#,
            std::iter::repeat_n(
                r#"{"id":"a","name":"a","bank":"","iban":"","balance":0,"color":"","kind":"Cash"}"#,
                MAX_ACCOUNTS + 1,
            ).collect::<Vec<_>>().join(",")
        );
        let mut oversized = LEDGER.to_string();
        oversized.push_str(&" ".repeat(MAX_LEDGER + 1));
        for rejected in [over_collection, oversized] {
            let directory = tempfile::tempdir().unwrap();
            let sources = ["ledger.json", "ledger.previous.json", "ledger.next.json"];
            for source in sources {
                fs::write(directory.path().join(source), &rejected).unwrap();
            }
            let session = VaultSession::new();
            assert!(session
                .migrate(directory.path(), PASS, "ledger.json")
                .is_err());
            assert!(!vault_exists(directory.path()));
            assert!(!directory.path().join("vault.next.enc").exists());
            for source in sources {
                assert_eq!(
                    fs::read(directory.path().join(source)).unwrap(),
                    rejected.as_bytes()
                );
            }
        }
    }

    #[test]
    fn legacy_argon2id_derivation_remains_compatible() {
        let salt = [1_u8; 16];
        let derived = derive_key("fixture passphrase for KDF", &salt).unwrap();
        // Fixed vector generated with argon2 0.5 before the 0.6 dependency update.
        assert_eq!(
            derived.as_ref(),
            &[
                0x51, 0x20, 0x43, 0xe6, 0xcc, 0x9e, 0xf6, 0xb4, 0xda, 0xd3, 0xec, 0x94, 0x86, 0x52,
                0x0e, 0x6c, 0x42, 0x35, 0x75, 0x9f, 0xd8, 0x87, 0x52, 0xeb, 0xf7, 0xf8, 0xa0, 0x6a,
                0x02, 0xfb, 0x79, 0x83,
            ]
        );
    }

    #[test]
    fn os_rng_material_is_fresh_across_keys_salts_and_aead_nonces() {
        let first_key = random_key().unwrap();
        let second_key = random_key().unwrap();
        assert_ne!(&*first_key, &*second_key);

        let mut first = create_envelope(PASS, &first_key, LEDGER.as_bytes(), false).unwrap();
        let second = create_envelope(PASS, &second_key, LEDGER.as_bytes(), false).unwrap();
        assert_ne!(first.salt, second.salt);
        assert_ne!(first.key_nonce, second.key_nonce);
        assert_ne!(first.data_nonce, second.data_nonce);

        let mut seen_nonces = std::collections::HashSet::new();
        seen_nonces.insert(first.data_nonce.clone());
        for _ in 0..64 {
            encrypt_data(&first_key, LEDGER.as_bytes(), &mut first).unwrap();
            assert!(seen_nonces.insert(first.data_nonce.clone()));
        }
    }

    #[test]
    fn setup_encrypts_and_unlocks_and_lock_clears_session() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup(directory.path(), PASS, LEDGER).unwrap();
        let raw = fs::read_to_string(vault_path(directory.path())).unwrap();
        assert!(!raw.contains("accounts"));
        session.lock().unwrap();
        assert!(session
            .load(directory.path())
            .unwrap_err()
            .contains("locked"));
        session.unlock(directory.path(), PASS).unwrap();
        assert_eq!(session.load(directory.path()).unwrap().unwrap(), LEDGER);
    }

    #[test]
    fn aes_gcm_010_vault_fixture_unlocks_with_authenticated_ledger() {
        // Independently generated with aes-gcm 0.10.3; see tests/fixtures/README.md.
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            vault_path(directory.path()),
            include_str!("../tests/fixtures/vault-v1-aes-gcm-0.10.json"),
        )
        .unwrap();
        let session = VaultSession::new();

        session
            .unlock(directory.path(), "legacy aes-gcm fixture passphrase")
            .unwrap();

        assert_eq!(
            session.load(directory.path()).unwrap().as_deref(),
            Some(LEDGER)
        );
    }

    #[test]
    fn wrong_passphrase_and_tampering_fail_closed() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup(directory.path(), PASS, LEDGER).unwrap();
        session.lock().unwrap();
        assert!(session
            .unlock(directory.path(), "wrong passphrase entirely")
            .is_err());
        assert!(!session.status(directory.path()).unwrap().unlocked);
        let mut envelope = read_vault(directory.path()).unwrap();
        envelope.ciphertext = B64.encode(b"tampered ciphertext");
        fs::write(
            vault_path(directory.path()),
            serde_json::to_vec(&envelope).unwrap(),
        )
        .unwrap();
        assert!(session.unlock(directory.path(), PASS).is_err());
        assert!(!session.status(directory.path()).unwrap().unlocked);
    }

    #[test]
    fn migration_requires_explicit_source_and_preserves_all_legacy_files() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("ledger.json"), LEDGER).unwrap();
        fs::write(directory.path().join("ledger.previous.json"), LEDGER).unwrap();
        fs::write(directory.path().join("ledger.next.json"), LEDGER).unwrap();
        let session = VaultSession::new();
        assert!(session
            .migrate(directory.path(), PASS, "../ledger.json")
            .is_err());
        session
            .migrate(directory.path(), PASS, "ledger.previous.json")
            .unwrap();
        assert_eq!(legacy_files(directory.path()).len(), 3);
        assert_eq!(session.load(directory.path()).unwrap().unwrap(), LEDGER);
    }

    #[test]
    fn invalid_json_does_not_create_or_replace_vault() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        assert!(session.setup(directory.path(), PASS, "not-json").is_err());
        assert!(!vault_exists(directory.path()));
    }

    #[test]
    fn valid_json_with_wrong_schema_is_rejected_without_migration_or_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("ledger.json"), "{}").unwrap();
        fs::write(directory.path().join("ledger.previous.json"), LEDGER).unwrap();
        let session = VaultSession::new();
        assert!(session
            .migrate(directory.path(), PASS, "ledger.json")
            .is_err());
        assert!(!vault_exists(directory.path()));
        assert_eq!(legacy_files(directory.path()).len(), 2);
    }

    #[test]
    fn ledger_references_and_dates_are_validated_before_encryption() {
        let invalid = r#"{"version":1,"accounts":[],"transactions":[{"id":"t1","accountId":"missing","merchant":"Coffee","note":"","date":"2026-02-30","amount":-450,"category":"Food & drink"}],"budgets":[],"drafts":[]}"#;
        assert!(validate_data(invalid).is_err());
        assert!(!valid_date("2026-02-30"));
        assert!(valid_date("2024-02-29"));
    }

    #[test]
    fn a_second_session_cannot_own_the_same_directory() {
        let directory = tempfile::tempdir().unwrap();
        let first = VaultSession::open(directory.path()).unwrap();
        assert!(VaultSession::open(directory.path()).is_err());
        drop(first);
        assert!(VaultSession::open(directory.path()).is_ok());
    }

    #[test]
    fn previous_snapshot_recovery_authenticates_and_preserves_rejected_copy() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup(directory.path(), PASS, LEDGER).unwrap();
        let newer = r#"{"version":1,"accounts":[],"transactions":[],"budgets":[{"id":"b1","category":"Groceries","limit":100}],"drafts":[]}"#;
        session.save(directory.path(), newer).unwrap();
        session.lock().unwrap();
        fs::write(vault_path(directory.path()), b"damaged current file").unwrap();
        assert!(session
            .recover_previous(directory.path(), "wrong passphrase")
            .is_err());
        assert_eq!(
            fs::read(vault_path(directory.path())).unwrap(),
            b"damaged current file"
        );
        session
            .recover_previous_with_cleanup(directory.path(), PASS, || Ok(()))
            .unwrap();
        assert_eq!(session.load(directory.path()).unwrap().unwrap(), LEDGER);
        assert!(!session.status(directory.path()).unwrap().biometric_enabled);
        assert!(fs::read_dir(directory.path()).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("vault.rejected-")));
        assert!(previous_path(directory.path()).is_file());
    }

    #[test]
    fn recovery_keeps_biometric_cleanup_retry_visible_when_provider_fails() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup(directory.path(), PASS, LEDGER).unwrap();
        let mut envelope: VaultFile =
            serde_json::from_slice(&fs::read(vault_path(directory.path())).unwrap()).unwrap();
        envelope.biometric_enabled = true;
        fs::write(
            vault_path(directory.path()),
            serde_json::to_vec(&envelope).unwrap(),
        )
        .unwrap();
        session.save(directory.path(), LEDGER).unwrap();
        session.lock().unwrap();

        session
            .recover_previous_with_cleanup(directory.path(), PASS, || {
                Err("mock Keychain cleanup failure".into())
            })
            .unwrap();

        assert!(session.status(directory.path()).unwrap().biometric_enabled);
    }

    #[test]
    fn recovery_entropy_failure_preserves_vault_files_and_skips_biometric_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup(directory.path(), PASS, LEDGER).unwrap();
        let mut envelope: VaultFile =
            serde_json::from_slice(&fs::read(vault_path(directory.path())).unwrap()).unwrap();
        envelope.biometric_enabled = true;
        fs::write(
            vault_path(directory.path()),
            serde_json::to_vec(&envelope).unwrap(),
        )
        .unwrap();
        session.save(directory.path(), LEDGER).unwrap();
        session.lock().unwrap();
        fs::write(vault_path(directory.path()), b"damaged current vault").unwrap();
        let before: std::collections::BTreeMap<_, _> = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.file_name().unwrap().to_owned(),
                    fs::read(path).unwrap(),
                )
            })
            .collect();

        let mut cleanup_called = false;
        let error = session
            .recover_previous_with_cleanup_and_entropy(
                directory.path(),
                PASS,
                || {
                    cleanup_called = true;
                    Ok(())
                },
                |_| Err("injected entropy failure".into()),
            )
            .unwrap_err();

        assert!(error.contains("injected entropy failure"));
        assert!(!cleanup_called);
        let after: std::collections::BTreeMap<_, _> = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.file_name().unwrap().to_owned(),
                    fs::read(path).unwrap(),
                )
            })
            .collect();
        assert_eq!(after, before);
        assert!(!session.status(directory.path()).unwrap().unlocked);
    }

    #[test]
    fn failed_current_replacement_keeps_vault_readable_and_allows_key_cleanup_retry() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup(directory.path(), PASS, LEDGER).unwrap();
        let current_path = vault_path(directory.path());

        let error = session
            .set_biometric_with(
                directory.path(),
                true,
                |_| Ok(()),
                || Err("mock delete failure".into()),
                |directory, envelope| {
                    write_vault_with(directory, envelope, |from, to| {
                        if to == current_path {
                            Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "injected current replacement failure",
                            ))
                        } else {
                            fs::rename(from, to)
                        }
                    })
                },
            )
            .unwrap_err();

        assert!(error.contains("Could not finalize encrypted vault"));
        assert!(error.contains("mock delete failure"));
        assert!(error.contains("Remove saved Touch ID key"));
        assert!(current_path.is_file());
        assert!(previous_path(directory.path()).is_file());
        assert_eq!(
            session.load(directory.path()).unwrap().as_deref(),
            Some(LEDGER)
        );
        assert!(!session.status(directory.path()).unwrap().biometric_enabled);

        session
            .set_biometric_with(directory.path(), false, |_| Ok(()), || Ok(()), write_vault)
            .unwrap();
        assert!(!session.status(directory.path()).unwrap().biometric_enabled);
    }

    #[test]
    fn previous_snapshot_rotation_failure_preserves_both_existing_files() {
        let directory = tempfile::tempdir().unwrap();
        let session = VaultSession::new();
        session.setup(directory.path(), PASS, LEDGER).unwrap();
        let newer = r#"{"version":1,"accounts":[],"transactions":[],"budgets":[{"id":"b1","category":"Groceries","limit":100}],"drafts":[]}"#;
        session.save(directory.path(), newer).unwrap();
        let current_before = fs::read(vault_path(directory.path())).unwrap();
        let previous_before = fs::read(previous_path(directory.path())).unwrap();
        let mut envelope = read_vault(directory.path()).unwrap();
        envelope.biometric_enabled = true;

        let error = write_vault_with(directory.path(), &envelope, |from, to| {
            if to == previous_path(directory.path()) {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected previous rotation failure",
                ))
            } else {
                fs::rename(from, to)
            }
        })
        .unwrap_err();

        assert!(error.contains("Could not preserve previous encrypted vault"));
        assert_eq!(
            fs::read(vault_path(directory.path())).unwrap(),
            current_before
        );
        assert_eq!(
            fs::read(previous_path(directory.path())).unwrap(),
            previous_before
        );
        assert_eq!(
            session.load(directory.path()).unwrap().as_deref(),
            Some(newer)
        );
    }
}
