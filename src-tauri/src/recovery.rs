use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::STANDARD, Engine};
use pbkdf2::pbkdf2_hmac;
use serde::Deserialize;
use sha2::Sha256;
#[cfg(any(test, target_os = "macos"))]
use std::fs;
#[cfg(target_os = "macos")]
use std::io::Write;
use std::{
    fs::File,
    io::Read,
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
    if raw.iter().copied().find(|byte| !byte.is_ascii_whitespace()) != Some(b'{') {
        return Err("Unsupported or ambiguous encrypted backup.".into());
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

#[cfg(target_os = "macos")]
fn c_name(name: &std::ffi::OsStr) -> Result<std::ffi::CString, String> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(name.as_bytes()).map_err(|_| "Invalid recovery destination.".to_string())
}

#[cfg(target_os = "macos")]
fn verify_no_inherited_acl(file: &File) -> Result<(), String> {
    use std::{ffi::c_void, os::fd::AsRawFd};
    unsafe extern "C" {
        fn acl_get_fd_np(fd: i32, kind: i32) -> *mut c_void;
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
    unsafe {
        acl_free(acl);
    }
    // A non-null ACL is rejected, including an empty ACL; the platform's
    // documented error contract does not prove that an error means no entries.
    Err(
        "The destination has access permissions that cannot be accepted; choose a private folder."
            .into(),
    )
}
// Pathname publication is safe only while the staging directory cannot be
// modified by another user. All operations after opening it are relative to
// the same directory descriptor, even if an ancestor is renamed.
#[cfg(target_os = "macos")]
fn write_private(destination: &Path, plaintext: &[u8]) -> Result<(), String> {
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let failure = || {
        "The destination cannot guarantee private recovery staging; choose a private local folder."
            .to_string()
    };
    let parent = destination.parent().ok_or_else(failure)?;
    let destination_name = c_name(destination.file_name().ok_or_else(failure)?)?;
    // Resolve each component from an anchored root descriptor. Ancestors must
    // be controlled by root, not by the user or another unprivileged account:
    // otherwise the selected path can be redirected before it is opened.
    let mut directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open("/")
        .map_err(|_| failure())?;
    let components: Vec<_> = parent.components().collect();
    if !matches!(components.first(), Some(std::path::Component::RootDir)) {
        return Err(failure());
    }
    for component in components.iter().skip(1) {
        let metadata = directory.metadata().map_err(|_| failure())?;
        if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 || unsafe { libc::geteuid() } == 0 {
            return Err(failure());
        }
        verify_no_inherited_acl(&directory)?;
        let std::path::Component::Normal(name) = component else {
            return Err(failure());
        };
        let name = c_name(name)?;
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(failure());
        }
        directory = unsafe { File::from_raw_fd(fd) };
    }
    write_private_in_directory(&directory, parent, &destination_name, plaintext)
}

#[cfg(target_os = "macos")]
fn write_private_in_directory(
    directory: &File,
    parent: &Path,
    destination_name: &std::ffi::CStr,
    plaintext: &[u8],
) -> Result<(), String> {
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::MetadataExt,
    };
    let failure = || {
        "The destination cannot guarantee private recovery staging; choose a private local folder."
            .to_string()
    };
    let metadata = directory.metadata().map_err(|_| failure())?;
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
        return Err(failure());
    }
    verify_no_inherited_acl(directory)?;
    let mut mount = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::fstatfs(directory.as_raw_fd(), mount.as_mut_ptr()) } != 0 {
        return Err(failure());
    }
    let mount = unsafe { mount.assume_init() };
    let fs_type = unsafe { std::ffi::CStr::from_ptr(mount.f_fstypename.as_ptr()) }.to_bytes();
    if !private_filesystem(mount.f_flags as i32, fs_type) {
        return Err(failure());
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| failure())?;
    let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let stage =
        std::ffi::CString::new(format!(".geldapp-recovery-{name}.tmp")).map_err(|_| failure())?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            stage.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            0o600,
        )
    };
    if fd < 0 {
        return Err(failure());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    let result = (|| {
        let metadata = file.metadata().map_err(|_| failure())?;
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(failure());
        }
        verify_no_inherited_acl(&file)?;
        file.write_all(plaintext)
            .map_err(|_| "Could not write recovery data.".to_string())?;
        file.sync_all()
            .map_err(|_| "Could not sync recovery data.".to_string())?;
        if unsafe {
            libc::linkat(
                directory.as_raw_fd(),
                stage.as_ptr(),
                directory.as_raw_fd(),
                destination_name.as_ptr(),
                0,
            )
        } != 0
        {
            return Err(
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::AlreadyExists {
                    "The destination already exists; no file was replaced.".into()
                } else {
                    "Could not publish the recovery file without replacing an existing file.".into()
                },
            );
        }
        Ok(())
    })();
    let cleanup = unsafe { libc::unlinkat(directory.as_raw_fd(), stage.as_ptr(), 0) };
    match (result, cleanup) {
        (Ok(()), 0) => Ok(()),
        (Ok(()), _) => Err(format!(
            "Recovery was saved, but private staging could not be removed from {}.",
            parent.display()
        )),
        (Err(error), 0) => Err(error),
        (Err(error), _) => Err(format!(
            "{error} Private staging could not be removed from {}.",
            parent.display()
        )),
    }
}

#[cfg(target_os = "macos")]
fn private_filesystem(flags: i32, fs_type: &[u8]) -> bool {
    flags & libc::MNT_LOCAL != 0
        && flags & libc::MNT_IGNORE_OWNERSHIP == 0
        && matches!(fs_type, b"apfs" | b"hfs")
}

// No handle-bound, no-replace publication has been established on these
// platforms. Refuse rather than publish a potentially substituted pathname.
#[cfg(not(target_os = "macos"))]
fn write_private(_destination: &Path, _plaintext: &[u8]) -> Result<(), String> {
    Err("Private recovery extraction is not supported on this platform.".into())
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
    extract_with_auth(
        session,
        (generation, id),
        password,
        select_backup,
        select_destination,
        writer,
        authenticate,
    )
}

fn extract_with_auth<F, G, W, A>(
    session: &crate::vault::VaultSession,
    (generation, id): (u32, u32),
    password: Zeroizing<String>,
    select_backup: F,
    select_destination: G,
    writer: W,
    auth: A,
) -> Result<bool, String>
where
    F: FnOnce() -> Result<Option<PathBuf>, String>,
    G: FnOnce() -> Result<Option<PathBuf>, String>,
    W: FnOnce(&Path, &[u8]) -> Result<(), String>,
    A: FnOnce(&Path, &str) -> Result<Zeroizing<Vec<u8>>, String>,
{
    session.start_recovery(generation, id)?;
    let result = (|| {
        let Some(backup) = select_backup()? else {
            return Ok(false);
        };
        session.check_recovery(generation, id)?;
        let plaintext = auth(&backup, &password)?;
        drop(password);
        session.check_recovery(generation, id)?;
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
    fn cancelled_attempt_never_authenticates_or_opens_destination_picker() {
        let session = VaultSession::new();
        let id = session.begin_recovery(0).unwrap();
        let result = extract_with_auth(
            &session,
            (0, id),
            secret(),
            || {
                session.cancel_recovery(id);
                Ok(Some(PathBuf::from("unused")))
            },
            || panic!("cancelled attempt opened destination picker"),
            |_, _| panic!("cancelled attempt wrote data"),
            |_, _| panic!("cancelled attempt authenticated"),
        );
        assert!(result.is_err());

        let id = session.begin_recovery(0).unwrap();
        let result = extract_with_auth(
            &session,
            (0, id),
            secret(),
            || Ok(Some(PathBuf::from("unused"))),
            || panic!("cancelled attempt opened destination picker"),
            |_, _| panic!("cancelled attempt wrote data"),
            |_, _| {
                session.lock_for_reason("session-lock", false);
                Ok(Zeroizing::new(b"private".to_vec()))
            },
        );
        assert!(result.is_err());
    }

    #[test]
    fn envelope_requires_exactly_named_fields() {
        let dir = tempfile::tempdir().unwrap();
        let valid: serde_json::Value = serde_json::from_str(&BACKUP).unwrap();
        let mut extra = valid.clone();
        extra["extra"] = serde_json::json!(true);
        let mut missing = valid.clone();
        missing.as_object_mut().unwrap().remove("salt");
        let positional = serde_json::json!([
            "geldapp-encrypted",
            1,
            "PBKDF2-SHA256",
            600000,
            valid["salt"],
            valid["iv"],
            valid["ciphertext"]
        ]);
        for invalid in [extra, missing, positional] {
            let path = dir.path().join("invalid.geld");
            fs::write(&path, invalid.to_string()).unwrap();
            assert!(authenticate(&path, "wrong")
                .unwrap_err()
                .contains("Unsupported"));
        }
        assert_eq!(
            *authenticate(&fixture(dir.path()), PASSWORD).unwrap(),
            *LEGACY
        );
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
                    fs::write(path, data).map_err(|error| error.to_string())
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

    #[cfg(target_os = "macos")]
    fn write_in_test_directory(path: &Path, data: &[u8]) -> Result<(), String> {
        let parent = path.parent().unwrap();
        let directory = File::open(parent).map_err(|error| error.to_string())?;
        write_private_in_directory(
            &directory,
            parent,
            &c_name(path.file_name().unwrap())?,
            data,
        )
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn user_mutable_ancestor_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        assert!(write_private(&nested.join("out.json"), &LEGACY).is_err());
        assert!(!nested.join("out.json").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn collision_and_failed_write_never_replace_destination() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("existing.json");
        fs::write(&output, b"original").unwrap();
        assert!(write_in_test_directory(&output, &LEGACY)
            .unwrap_err()
            .contains("already exists"));
        assert_eq!(fs::read(&output).unwrap(), b"original");
        assert!(write_private(&output.join("missing.json"), &LEGACY).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn private_save_rejects_shared_or_acl_directories_and_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("out.json");
        write_in_test_directory(&output, &LEGACY).unwrap();
        assert_eq!(fs::read(&output).unwrap(), *LEGACY);
        assert_eq!(
            fs::metadata(&output).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_file(&output).unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(write_in_test_directory(&output, &LEGACY).is_err());
        assert!(!output.exists());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.path().join("link");
        symlink(dir.path(), &link).unwrap();
        assert!(write_private(&link.join("out.json"), &LEGACY).is_err());
        fs::remove_file(&link).unwrap();
        let status = std::process::Command::new("chmod")
            .args([
                "+a",
                "everyone allow read,write,file_inherit,directory_inherit",
            ])
            .arg(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        let inherited = dir.path().join("inherited");
        fs::write(&inherited, b"").unwrap();
        assert!(verify_no_inherited_acl(&File::open(&inherited).unwrap()).is_err());
        fs::remove_file(inherited).unwrap();
        assert!(write_in_test_directory(&output, &LEGACY).is_err());
        assert!(!output.exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn filesystem_flags_fail_closed() {
        assert!(private_filesystem(libc::MNT_LOCAL, b"apfs"));
        assert!(private_filesystem(libc::MNT_LOCAL, b"hfs"));
        assert!(!private_filesystem(
            libc::MNT_LOCAL | libc::MNT_IGNORE_OWNERSHIP,
            b"apfs"
        ));
        assert!(!private_filesystem(0, b"apfs"));
        assert!(!private_filesystem(libc::MNT_LOCAL, b"unknown"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn unsupported_platform_fails_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("out.json");
        assert!(write_private(&output, &LEGACY).is_err());
        assert!(!output.exists());
    }
}
