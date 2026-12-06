use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::STANDARD, Engine};
use pbkdf2::pbkdf2_hmac;
use serde::Deserialize;
use sha2::Sha256;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const MAX_BACKUP: u64 = 42_000_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    format: String,
    version: u32,
    kdf: String,
    iterations: u32,
    salt: String,
    iv: String,
    ciphertext: String,
}

fn authenticate(path: &Path, password: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    let file =
        File::open(path).map_err(|_| "Could not open the selected recovery copy.".to_string())?;
    let mut raw = Vec::new();
    file.take(MAX_BACKUP + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "Could not read the selected recovery copy.".to_string())?;
    if raw.len() as u64 > MAX_BACKUP {
        return Err("Encrypted backup exceeds 42 MB.".into());
    }
    let envelope: Envelope = serde_json::from_slice(&raw)
        .map_err(|_| "Unsupported or ambiguous encrypted backup.".to_string())?;
    if envelope.format != "geldapp-encrypted"
        || envelope.version != 1
        || envelope.kdf != "PBKDF2-SHA256"
        || envelope.iterations != 600_000
    {
        return Err("Unsupported encrypted backup.".into());
    }
    let unlock_error = || "Could not unlock backup. Check your passphrase and file.".to_string();
    let salt = STANDARD.decode(envelope.salt).map_err(|_| unlock_error())?;
    let iv = STANDARD.decode(envelope.iv).map_err(|_| unlock_error())?;
    let ciphertext = STANDARD
        .decode(envelope.ciphertext)
        .map_err(|_| unlock_error())?;
    if salt.len() != 16 || iv.len() != 12 {
        return Err(unlock_error());
    }
    let mut key = Zeroizing::new([0u8; 32]);
    pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, 600_000, &mut *key);
    let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|_| unlock_error())?;
    let nonce = Nonce::try_from(iv.as_slice()).map_err(|_| unlock_error())?;
    let plaintext = cipher
        .decrypt(&nonce, ciphertext.as_ref())
        .map_err(|_| unlock_error())?;
    Ok(Zeroizing::new(plaintext))
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(target_os = "macos")]
fn verify_no_inherited_acl(file: &File) -> Result<(), String> {
    use std::{ffi::c_void, os::fd::AsRawFd, ptr};
    unsafe extern "C" {
        fn acl_get_fd_np(fd: i32, kind: i32) -> *mut c_void;
        fn acl_get_entry(acl: *mut c_void, which: i32, entry: *mut *mut c_void) -> i32;
        fn acl_free(acl: *mut c_void) -> i32;
    }
    // macOS extended ACLs can grant access despite mode 0600. Never write to
    // an inherited ACL: a recipient could already have opened the empty file.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), 0x100) };
    if acl.is_null() {
        return if std::io::Error::last_os_error().raw_os_error() == Some(2) {
            Ok(())
        } else {
            Err("Could not verify private staging permissions; choose another destination.".into())
        };
    }
    let mut entry = ptr::null_mut();
    let result = unsafe { acl_get_entry(acl, 0, &mut entry) };
    unsafe {
        acl_free(acl);
    }
    if result == 0 {
        Ok(())
    } else {
        Err("The destination inherits access permissions; choose a private folder.".into())
    }
}

#[cfg(windows)]
fn create_private(path: &Path) -> std::io::Result<File> {
    use std::{
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{LocalFree, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{
            Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL},
    };
    let sddl: Vec<u16> = "D:P(A;;FA;;;OW)\0".encode_utf16().collect();
    let mut descriptor = ptr::null_mut();
    // The protected DACL grants access only to the file owner, not inherited directory ACLs.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    let error = if handle == INVALID_HANDLE_VALUE {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    unsafe {
        LocalFree(descriptor);
    }
    if let Some(error) = error {
        return Err(error);
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

#[cfg(windows)]
fn verify_persistent_acls(file: &File) -> Result<(), String> {
    use std::{os::windows::io::AsRawHandle, ptr};
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
    let mut flags = 0u32;
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
            ptr::null_mut(),
            0,
        )
    };
    // FILE_PERSISTENT_ACLS: filesystems without it can ignore the protected DACL.
    if ok == 0 || flags & 8 == 0 {
        return Err("The destination filesystem cannot guarantee private recovery staging.".into());
    }
    Ok(())
}

fn stage_path(destination: &Path) -> Result<PathBuf, String> {
    let parent = destination
        .parent()
        .ok_or_else(|| "Invalid recovery destination.".to_string())?;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|_| "Could not prepare private recovery staging.".to_string())?;
    let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
    Ok(parent.join(format!(".geldapp-recovery-{name}.tmp")))
}

fn write_private(destination: &Path, plaintext: &[u8]) -> Result<(), String> {
    let stage = stage_path(destination)?;
    let mut file = create_private(&stage)
        .map_err(|_| "Could not create private recovery staging file.".to_string())?;
    let result = (|| {
        #[cfg(target_os = "macos")]
        verify_no_inherited_acl(&file)?;
        #[cfg(windows)]
        verify_persistent_acls(&file)?;
        file.write_all(plaintext)
            .map_err(|_| "Could not write recovery data.".to_string())?;
        file.sync_all()
            .map_err(|_| "Could not sync recovery data.".to_string())?;
        drop(file);
        fs::hard_link(&stage, destination).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                "The destination already exists; no file was replaced.".to_string()
            } else {
                "Could not publish the recovery file without replacing an existing file."
                    .to_string()
            }
        })?;
        Ok(())
    })();
    let cleanup = fs::remove_file(&stage);
    match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(_)) => Err(format!(
            "Recovery was saved, but private staging could not be removed: {}",
            stage.display()
        )),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(_)) => Err(format!(
            "{error} Private staging could not be removed: {}",
            stage.display()
        )),
    }
}

pub fn extract<F, G>(
    session: &crate::vault::VaultSession,
    generation: u32,
    id: u32,
    password: Zeroizing<String>,
    select_backup: F,
    select_destination: G,
) -> Result<bool, String>
where
    F: FnOnce() -> Result<Option<PathBuf>, String>,
    G: FnOnce() -> Result<Option<PathBuf>, String>,
{
    extract_with_writer(
        session,
        generation,
        id,
        password,
        select_backup,
        select_destination,
        write_private,
    )
}

fn extract_with_writer<F, G, W>(
    session: &crate::vault::VaultSession,
    generation: u32,
    id: u32,
    password: Zeroizing<String>,
    select_backup: F,
    select_destination: G,
    writer: W,
) -> Result<bool, String>
where
    F: FnOnce() -> Result<Option<PathBuf>, String>,
    G: FnOnce() -> Result<Option<PathBuf>, String>,
    W: FnOnce(&Path, &[u8]) -> Result<(), String>,
{
    session.start_recovery(generation, id)?;
    let result = (|| {
        let Some(backup) = select_backup()? else {
            return Ok(false);
        };
        let plaintext = authenticate(&backup, &password)?;
        drop(password);
        let Some(destination) = select_destination()? else {
            return Ok(false);
        };
        session.issue_recovery(generation, id)?;
        writer(&destination, &plaintext)?;
        Ok(true)
    })();
    session.cancel_recovery(id);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::VaultSession;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, LazyLock};
    use std::time::Duration;

    const PASSWORD: &str = "recovery test password";
    static LEGACY: LazyLock<Vec<u8>> = LazyLock::new(|| {
        let mut bytes = b"{malformed legacy \xff ".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', 4_097));
        bytes
    });

    static BACKUP: LazyLock<String> = LazyLock::new(|| {
        let salt = [4u8; 16];
        let iv = [8u8; 12];
        let mut key = [0u8; 32];
        pbkdf2_hmac::<Sha256>(PASSWORD.as_bytes(), &salt, 600_000, &mut key);
        let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
        let nonce = Nonce::try_from(iv.as_slice()).unwrap();
        let ciphertext = cipher.encrypt(&nonce, LEGACY.as_slice()).unwrap();
        serde_json::json!({"format":"geldapp-encrypted","version":1,"kdf":"PBKDF2-SHA256","iterations":600000,"salt":STANDARD.encode(salt),"iv":STANDARD.encode(iv),"ciphertext":STANDARD.encode(ciphertext)}).to_string()
    });

    fn fixture(directory: &Path) -> PathBuf {
        let path = directory.join("backup.geld");
        fs::write(&path, BACKUP.as_str()).unwrap();
        path
    }

    fn secret() -> Zeroizing<String> {
        Zeroizing::new(PASSWORD.to_owned())
    }

    #[test]
    fn lock_before_issuance_prevents_writer() {
        let dir = tempfile::tempdir().unwrap();
        let backup = fixture(dir.path());
        let session = VaultSession::new();
        let id = session.begin_recovery(0).unwrap();
        let writes = AtomicUsize::new(0);
        let result = extract_with_writer(
            &session,
            0,
            id,
            secret(),
            || Ok(Some(backup)),
            || {
                session.lock_for_reason("session-lock", false);
                Ok(Some(dir.path().join("out.json")))
            },
            |_, _| {
                writes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        assert!(!dir.path().join("out.json").exists());
    }

    #[test]
    fn issued_writer_does_not_block_lock_and_cannot_be_reused() {
        let dir = tempfile::tempdir().unwrap();
        let backup = fixture(dir.path());
        let destination = dir.path().join("out.json");
        let session = Arc::new(VaultSession::new());
        let id = session.begin_recovery(0).unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker_session = session.clone();
        let output = destination.clone();
        let worker = std::thread::spawn(move || {
            extract_with_writer(
                &worker_session,
                0,
                id,
                secret(),
                || Ok(Some(backup)),
                || Ok(Some(output)),
                |path, data| {
                    entered_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    write_private(path, data)
                },
            )
        });
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(session.start_recovery(0, id).is_err());
        let (locked_tx, locked_rx) = mpsc::channel();
        let locking_session = session.clone();
        let locker = std::thread::spawn(move || {
            locking_session.lock_for_reason("session-lock", false);
            locked_tx.send(()).unwrap();
        });
        locked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("lock waited for recovery writer");
        release_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), Ok(true));
        locker.join().unwrap();
        assert_eq!(fs::read(destination).unwrap(), *LEGACY);
    }

    #[test]
    fn cancellation_wrong_password_and_ambiguous_envelope_do_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let backup = fixture(dir.path());
        let output = dir.path().join("out.json");
        let session = VaultSession::new();
        let id = session.begin_recovery(0).unwrap();
        let result = extract(
            &session,
            0,
            id,
            secret(),
            || Ok(Some(backup.clone())),
            || {
                session.cancel_recovery(id);
                Ok(Some(output.clone()))
            },
        );
        assert!(result.is_err());
        let id = session.begin_recovery(0).unwrap();
        assert!(extract(
            &session,
            0,
            id,
            Zeroizing::new("wrong".into()),
            || Ok(Some(backup.clone())),
            || panic!("destination requested for wrong password")
        )
        .is_err());
        let ambiguous = dir.path().join("ambiguous.geld");
        fs::write(
            &ambiguous,
            BACKUP.replacen("{", "{\"format\":\"geldapp-encrypted\",", 1),
        )
        .unwrap();
        let id = session.begin_recovery(0).unwrap();
        assert!(extract(
            &session,
            0,
            id,
            secret(),
            || Ok(Some(ambiguous)),
            || panic!("destination requested for ambiguous envelope")
        )
        .is_err());
        let id = session.begin_recovery(0).unwrap();
        assert_eq!(
            extract(
                &session,
                0,
                id,
                secret(),
                || Ok(None),
                || panic!("destination requested after cancellation")
            ),
            Ok(false)
        );
        let id = session.begin_recovery(0).unwrap();
        assert_eq!(
            extract(&session, 0, id, secret(), || Ok(Some(backup)), || Ok(None)),
            Ok(false)
        );
        assert!(!output.exists());
    }

    #[test]
    fn failed_issued_write_is_not_retryable() {
        let dir = tempfile::tempdir().unwrap();
        let backup = fixture(dir.path());
        let output = dir.path().join("out.json");
        let session = VaultSession::new();
        let id = session.begin_recovery(0).unwrap();
        let result = extract_with_writer(
            &session,
            0,
            id,
            secret(),
            || Ok(Some(backup)),
            || Ok(Some(output.clone())),
            |_, _| Err("Injected write failure.".into()),
        );
        assert_eq!(result, Err("Injected write failure.".into()));
        assert!(session.start_recovery(0, id).is_err());
        assert!(!output.exists());
    }

    #[test]
    fn collision_and_failed_write_never_replace_destination() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("existing.json");
        fs::write(&output, b"original").unwrap();
        assert!(write_private(&output, &LEGACY)
            .unwrap_err()
            .contains("already exists"));
        assert_eq!(fs::read(&output).unwrap(), b"original");
        assert!(write_private(&output.join("missing.json"), &LEGACY).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
