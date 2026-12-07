use serde::Serialize;
use std::{path::PathBuf, sync::Arc};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
use zeroize::Zeroizing;

#[cfg(all(feature = "e2e", not(debug_assertions)))]
compile_error!("The e2e WebDriver server may only be built in debug mode.");

mod recovery;
mod vault;
use vault::VaultSession;

#[cfg(target_os = "macos")]
mod lifecycle_macos;
#[cfg(target_os = "windows")]
mod lifecycle_windows;

struct VaultState(Arc<VaultSession>);

#[derive(Clone, Serialize)]
pub(crate) struct SessionActiveEvent {
    generation: u32,
    session_active: bool,
}

pub(crate) fn publish_os_activity(
    app: &tauri::AppHandle,
    session: &VaultSession,
    reason: &str,
    active: bool,
) {
    let was_active = session.session_activity().1;
    if let Some(event) = session.set_os_active(active, reason) {
        let _ = app.emit("vault-locked", event);
    } else if active && !was_active {
        let (generation, session_active) = session.session_activity();
        let _ = app.emit(
            "vault-session-active",
            SessionActiveEvent {
                generation,
                session_active,
            },
        );
    }
}

fn data_directory(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    #[cfg(feature = "e2e")]
    {
        const TEST_IDENTIFIER: &str = "app.geldapp.desktop.e2e";
        if app.config().identifier != TEST_IDENTIFIER {
            return Err("The native e2e build requires its isolated Tauri configuration.".into());
        }
        let directory = std::env::var_os("GELDAPP_E2E_DATA_DIR")
            .map(PathBuf::from)
            .ok_or_else(|| {
                "GELDAPP_E2E_DATA_DIR must point to a temporary test directory.".to_string()
            })?;
        let temp_root = std::env::var_os("RUNNER_TEMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let expected_parent = temp_root
            .canonicalize()
            .map_err(|_| "Could not locate the temporary test directory.".to_string())?;
        let actual_parent = directory.parent()
            .and_then(|parent| parent.canonicalize().ok())
            .ok_or_else(|| "The native e2e data directory must be a direct child of the temporary test directory.".to_string())?;
        if actual_parent != expected_parent
            || !directory
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("geldapp-e2e-"))
            || std::fs::symlink_metadata(&directory)
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Err("The native e2e data directory must be a new, isolated geldapp-e2e-* directory under the runner temporary directory.".into());
        }
        Ok(directory)
    }

    #[cfg(not(feature = "e2e"))]
    app.path()
        .app_data_dir()
        .map_err(|_| "Could not locate GeldApp storage".to_string())
}

async fn blocking<T, F>(task: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|_| "Vault operation failed unexpectedly".to_string())
}

#[tauri::command]
async fn vault_status(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
) -> Result<vault::Status, String> {
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.status(&directory)).await?
}

#[tauri::command]
async fn vault_session_snapshot(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
) -> Result<vault::SessionSnapshot, String> {
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.session_snapshot()).await?
}

#[tauri::command]
async fn setup_vault(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    passphrase: String,
    data: String,
    generation: u32,
) -> Result<(), String> {
    let passphrase = Zeroizing::new(passphrase);
    let data = Zeroizing::new(data);
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.setup_at(generation, &directory, &passphrase, &data)).await?
}

#[tauri::command]
async fn migrate_legacy_vault(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    passphrase: String,
    source: String,
    generation: u32,
) -> Result<(), String> {
    let passphrase = Zeroizing::new(passphrase);
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.migrate_at(generation, &directory, &passphrase, &source)).await?
}

#[tauri::command]
async fn unlock_vault(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    passphrase: String,
    generation: u32,
) -> Result<(), String> {
    let passphrase = Zeroizing::new(passphrase);
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.unlock_at(generation, &directory, &passphrase)).await?
}

#[tauri::command]
async fn unlock_biometric(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    generation: u32,
) -> Result<(), String> {
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.unlock_biometric_at(generation, &directory)).await?
}

#[tauri::command]
async fn recover_previous_vault(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    passphrase: String,
    generation: u32,
) -> Result<(), String> {
    let passphrase = Zeroizing::new(passphrase);
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.recover_previous_at(generation, &directory, &passphrase)).await?
}

#[tauri::command]
async fn lock_vault(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    generation: u32,
) -> Result<(), String> {
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    let event = blocking(move || session.lock_manual_at(generation)).await??;
    let _ = app.emit("vault-locked", event);
    Ok(())
}

#[tauri::command]
async fn vault_activity(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    generation: u32,
) -> Result<(), String> {
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.record_activity(generation)).await?
}

#[tauri::command]
async fn begin_recovery(
    state: tauri::State<'_, VaultState>,
    generation: u32,
) -> Result<u32, String> {
    state.0.begin_recovery(generation)
}

#[tauri::command]
async fn cancel_recovery(state: tauri::State<'_, VaultState>, id: u32) -> Result<(), String> {
    state.0.cancel_recovery(id);
    Ok(())
}

#[tauri::command]
async fn extract_recovery(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    generation: u32,
    id: u32,
    passphrase: String,
) -> Result<bool, String> {
    let session = state.0.clone();
    let passphrase = Zeroizing::new(passphrase);
    blocking(move || {
        recovery::extract(
            &session,
            generation,
            id,
            passphrase,
            || {
                app.dialog()
                    .file()
                    .set_title("Select encrypted recovery copy")
                    .add_filter("GeldApp backup", &["geld"])
                    .blocking_pick_file()
                    .map(|path| {
                        path.into_path()
                            .map_err(|_| "Could not use selected recovery copy.".to_string())
                    })
                    .transpose()
            },
            || {
                app.dialog()
                    .file()
                    .set_title("Save unencrypted recovery JSON")
                    .set_file_name("GeldApp-recovery.json")
                    .add_filter("JSON", &["json"])
                    .blocking_save_file()
                    .map(|path| {
                        path.into_path()
                            .map_err(|_| "Could not use selected recovery destination.".to_string())
                    })
                    .transpose()
            },
        )
    })
    .await?
}

#[tauri::command]
async fn load_ledger(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    generation: u32,
) -> Result<Option<String>, String> {
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.load_at(generation, &directory)).await?
}

#[tauri::command]
async fn save_ledger(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    data: String,
    generation: u32,
) -> Result<(), String> {
    let data = Zeroizing::new(data);
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.save_at(generation, &directory, &data)).await?
}

#[tauri::command]
async fn restore_corrected_ledger(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    data: String,
    expected: String,
    generation: u32,
) -> Result<(), String> {
    let data = Zeroizing::new(data);
    let expected = Zeroizing::new(expected);
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.restore_corrected_at(generation, &directory, &data, &expected)).await?
}

#[tauri::command]
async fn set_vault_biometric(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    enabled: bool,
    generation: u32,
) -> Result<(), String> {
    let directory = data_directory(&app)?;
    let session = state.0.clone();
    emit_idle_lock(&app, &session);
    blocking(move || session.set_biometric_at(generation, &directory, enabled)).await?
}

fn emit_idle_lock(app: &tauri::AppHandle, session: &VaultSession) {
    if let Some(event) = session.enforce_idle_timeout() {
        let _ = app.emit("vault-locked", event);
    }
}

#[cfg(feature = "e2e")]
#[tauri::command]
async fn e2e_os_event(
    app: tauri::AppHandle,
    state: tauri::State<'_, VaultState>,
    reason: String,
    active: bool,
    emit_event: bool,
) -> Result<(), String> {
    if !["idle", "sleep", "session-lock"].contains(&reason.as_str()) {
        return Err("Unsupported isolated lifecycle event".into());
    }
    let session = state.0.clone();
    if reason == "idle" {
        let event = session.lock_for_reason("idle", true);
        if emit_event {
            app.emit("vault-locked", event)
                .map_err(|_| "Could not notify the interface that the vault locked".to_string())?;
        }
    } else if emit_event {
        publish_os_activity(&app, &session, &reason, active);
    } else {
        let _ = session.set_os_active(active, &reason);
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(feature = "e2e")]
    eprintln!("GELDAPP_E2E phase=run-entry");

    let builder = tauri::Builder::default().plugin(tauri_plugin_dialog::init());
    #[cfg(feature = "e2e")]
    let builder = builder
        .plugin(tauri_plugin_wdio::init())
        .plugin(tauri_plugin_wdio_webdriver::init());

    #[cfg(feature = "e2e")]
    eprintln!("GELDAPP_E2E phase=webdriver-plugins-registered");

    let builder = builder.setup(|app| {
        #[cfg(feature = "e2e")]
        eprintln!("GELDAPP_E2E phase=app-setup-entry");

        let directory = data_directory(app.handle()).map_err(std::io::Error::other)?;
        #[cfg(feature = "e2e")]
        eprintln!("GELDAPP_E2E phase=fixture-directory-accepted");

        let session = VaultSession::open(&directory).map_err(std::io::Error::other)?;
        #[cfg(feature = "e2e")]
        eprintln!("GELDAPP_E2E phase=vault-session-open");

        let session = Arc::new(session);
        app.manage(VaultState(session.clone()));
        #[cfg(target_os = "macos")]
        lifecycle_macos::register(app.handle().clone(), session.clone());
        #[cfg(target_os = "windows")]
        {
            let window = app
                .get_webview_window("main")
                .ok_or_else(|| std::io::Error::other("The main app window is unavailable"))?;
            lifecycle_windows::register(&window, app.handle().clone(), session.clone())
                .map_err(std::io::Error::other)?;
        }
        let event_app = app.handle().clone();
        std::thread::Builder::new()
            .name("geldapp-auto-lock".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if let Some(event) = session.enforce_idle_timeout() {
                    let _ = event_app.emit("vault-locked", event);
                }
            })
            .map_err(std::io::Error::other)?;
        Ok(())
    });

    #[cfg(not(feature = "e2e"))]
    let app = builder.invoke_handler(tauri::generate_handler![
        vault_status,
        vault_session_snapshot,
        setup_vault,
        migrate_legacy_vault,
        unlock_vault,
        unlock_biometric,
        recover_previous_vault,
        lock_vault,
        load_ledger,
        save_ledger,
        restore_corrected_ledger,
        set_vault_biometric,
        vault_activity,
        begin_recovery,
        cancel_recovery,
        extract_recovery,
    ]);

    #[cfg(feature = "e2e")]
    let app = builder.invoke_handler(tauri::generate_handler![
        vault_status,
        vault_session_snapshot,
        setup_vault,
        migrate_legacy_vault,
        unlock_vault,
        unlock_biometric,
        recover_previous_vault,
        lock_vault,
        load_ledger,
        save_ledger,
        restore_corrected_ledger,
        set_vault_biometric,
        vault_activity,
        begin_recovery,
        cancel_recovery,
        extract_recovery,
        e2e_os_event,
    ]);

    #[cfg(feature = "e2e")]
    eprintln!("GELDAPP_E2E phase=event-loop-start");

    app.run(tauri::generate_context!())
        .expect("Could not start GeldApp");

    #[cfg(feature = "e2e")]
    eprintln!("GELDAPP_E2E phase=app-exited");
}
