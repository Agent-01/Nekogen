//! Local evidence for ZIPs written here. Never open an archive as a ZIP
//! during cleanup or take file paths from its metadata.
use crate::export::{check_cancelled, Dataset};
use crate::publication::{open_input, unchanged};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata};
use std::io::{Read, Seek, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    path_sha256: String,
    zip_sha256: String,
    zip_bytes: u64,
    data_sha256: String,
    data_bytes: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    meta_sha256: Option<String>,
}

#[cfg(not(test))]
fn state_root() -> Option<PathBuf> {
    let absolute = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    #[cfg(windows)]
    return absolute("LOCALAPPDATA");
    #[cfg(target_os = "macos")]
    return absolute("HOME").map(|home| home.join("Library/Application Support"));
    #[cfg(all(unix, not(target_os = "macos")))]
    absolute("XDG_STATE_HOME").or_else(|| absolute("HOME").map(|home| home.join(".local/state")))
}

// Avoid polluting a developer's real profile or mutating global environment
// variables shared by concurrently running tests.
#[cfg(test)]
fn state_root() -> Option<PathBuf> {
    thread_local! { static ROOT: tempfile::TempDir = tempfile::tempdir().unwrap(); }
    Some(ROOT.with(|dir| dir.path().to_owned()))
}

fn app_dir(root: &Path) -> PathBuf {
    root.join(if cfg!(any(windows, target_os = "macos")) {
        "Nekogen"
    } else {
        "nekogen"
    })
}

fn check_private(meta: &Metadata, private: bool) -> Result<(), String> {
    #[cfg(unix)]
    if meta.uid() != nix::unistd::geteuid().as_raw()
        || meta.mode() & (if private { 0o077 } else { 0o022 }) != 0
    {
        return Err("Untrusted ZIP checksum ownership or permissions".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let _ = private;
        // Windows inherits the user's LOCALAPPDATA permissions. Reject
        // junctions and other reparse points as well as symbolic links.
        if meta.file_attributes() & 0x400 != 0 {
            return Err("Redirected ZIP checksum path".into());
        }
    }
    Ok(())
}

fn state_dir(create: bool) -> Result<PathBuf, String> {
    let root = state_root().ok_or("No per-user state directory available")?;
    let app = app_dir(&root);
    let dir = app.join("zip-checksums");
    for path in [&root, &app, &dir] {
        if create {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            builder.mode(0o700);
            builder
                .recursive(true)
                .create(path)
                .map_err(|e| format!("Cannot create '{}': {e}", path.display()))?;
        }
        let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
        if !meta.is_dir() {
            return Err(format!(
                "Expected a local directory at '{}'",
                path.display()
            ));
        }
        check_private(&meta, path == &dir)?;
    }
    dir.canonicalize().map_err(|e| e.to_string())
}

#[cfg(unix)]
fn identity(_: &File, meta: &Metadata) -> Result<(u64, u64), String> {
    Ok((meta.dev(), meta.ino()))
}
#[cfg(windows)]
fn identity(file: &File, _: &Metadata) -> Result<(u64, u64), String> {
    let info = winapi_util::file::information(file).map_err(|e| e.to_string())?;
    Ok((info.volume_serial_number(), info.file_index()))
}

// The identity and birth time distinguish a freshly recreated ZIP at the
// same name. Never replace an older record, even when the inputs match.
fn key(data: &Path, zip: &Path) -> Result<String, String> {
    let mut hash = Sha256::new();
    for path in [data, zip] {
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err(format!("Expected a regular file: '{}'", path.display()));
        }
        let resolved = path.canonicalize().map_err(|e| e.to_string())?;
        hash.update(resolved.as_os_str().as_encoded_bytes());
        hash.update([0]);
    }
    let (file, meta) = open_input(zip)?;
    let (volume, index) = identity(&file, &meta)?;
    hash.update(volume.to_le_bytes());
    hash.update(index.to_le_bytes());
    let created = meta
        .created()
        .or_else(|_| meta.modified())
        .map_err(|e| e.to_string())?;
    hash.update(
        created
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_le_bytes(),
    );
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn receipt_path(data: &Path, zip: &Path) -> Option<PathBuf> {
    Some(
        state_dir(false)
            .ok()?
            .join(format!("{}.json", key(data, zip).ok()?)),
    )
}

// Limit reads even if a file grows continuously. Verify an exact length,
// including EOF, and poll between chunks throughout the final ZIP pass.
fn digest(
    mut file: &File,
    size: u64,
    buf: &mut [u8],
    cancelled: &AtomicBool,
) -> Result<String, String> {
    check_cancelled(cancelled)?;
    if buf.is_empty() {
        return Err("Missing ZIP checksum buffer".into());
    }
    file.rewind().map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut left = size;
    while left != 0 {
        check_cancelled(cancelled)?;
        let n = left.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n])
            .map_err(|e| format!("Checksum read failed: {e}"))?;
        hash.update(&buf[..n]);
        left -= n as u64;
    }
    if file.read(&mut buf[..1]).map_err(|e| e.to_string())? != 0 {
        return Err("File grew during checksum verification".into());
    }
    check_cancelled(cancelled)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) struct Finished {
    meta: Metadata,
    id: (u64, u64),
    sha256: String,
}

pub(crate) fn measure(
    file: &File,
    buf: &mut [u8],
    cancelled: &AtomicBool,
) -> Result<Finished, String> {
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let sha256 = digest(file, meta.len(), buf, cancelled)?;
    if !unchanged(&meta, &file.metadata().map_err(|e| e.to_string())?) {
        return Err("ZIP changed during checksum calculation".into());
    }
    Ok(Finished {
        id: identity(file, &meta)?,
        meta,
        sha256,
    })
}

impl Finished {
    // The archive has already been committed. Receipt failure is nonfatal.
    pub(crate) fn record(
        self,
        data: &Dataset,
        zip: &Path,
        json: Option<&[u8]>,
        cancelled: &AtomicBool,
    ) {
        println!("ZIP SHA-256: {}", self.sha256);
        match self.save(data, zip, json, cancelled) {
            Ok(path) => println!("ZIP checksum record: {}", path.display()),
            Err(e) => eprintln!("Warning: ZIP saved without a trusted checksum record ({e}). This ZIP will be kept during cleanup."),
        }
    }

    fn save(
        &self,
        data: &Dataset,
        zip: &Path,
        json: Option<&[u8]>,
        cancelled: &AtomicBool,
    ) -> Result<PathBuf, String> {
        check_cancelled(cancelled)?;
        let key = key(&data.path, zip)?;
        let dir = state_dir(true)?;
        let path = dir.join(format!("{key}.json"));
        let receipt = Receipt {
            path_sha256: key,
            zip_sha256: self.sha256.clone(),
            zip_bytes: self.meta.len(),
            data_sha256: data.sha256.clone(),
            data_bytes: data.bytes,
            meta_sha256: json.map(|bytes| format!("{:x}", Sha256::digest(bytes))),
        };
        let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&mut temp, &receipt).map_err(|e| e.to_string())?;
        temp.flush()
            .and_then(|_| temp.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        let (file, now) = open_input(zip)?;
        // Windows clears the temporary-file attribute on publication and
        // may defer the last-write timestamp until the writer closes.
        #[cfg(unix)]
        let same = crate::publication::matches_file(&self.meta, &now);
        #[cfg(windows)]
        let same = self.meta.len() == now.len();
        if !same
            || identity(&file, &now)? != self.id
            || receipt_path(&data.path, zip).as_ref() != Some(&path)
        {
            return Err("ZIP changed before checksum publication".into());
        }
        check_cancelled(cancelled)?;
        temp.persist_noclobber(&path)
            .map_err(|e| format!("Cannot save '{}': {e}", path.display()))?;
        Ok(path)
    }
}

fn check_digest(
    path: &Path,
    bytes: Option<u64>,
    expected: &str,
    buf: &mut [u8],
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let before = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !before.is_file() {
        return Err(format!("Expected a regular file: '{}'", path.display()));
    }
    let (file, meta) = open_input(path)?;
    if !unchanged(&before, &meta)
        || bytes.is_some_and(|n| n != meta.len())
        || digest(&file, meta.len(), buf, cancelled)? != expected
        || !path
            .symlink_metadata()
            .is_ok_and(|now| unchanged(&meta, &now))
    {
        return Err(format!("Checksum mismatch for '{}'", path.display()));
    }
    Ok(())
}

pub(crate) fn verify(
    data: &Dataset,
    zip: &Path,
    receipt: &Path,
    buf: &mut [u8],
    cancelled: &AtomicBool,
) -> Result<(), String> {
    check_cancelled(cancelled)?;
    let key = key(&data.path, zip)?;
    if state_dir(false)?.join(format!("{key}.json")) != receipt {
        return Err("Untrusted ZIP checksum path".into());
    }
    let before = receipt.symlink_metadata().map_err(|e| e.to_string())?;
    const MAX_RECORD: u64 = 4096;
    if !before.is_file() || before.len() > MAX_RECORD {
        return Err("Invalid ZIP checksum record".into());
    }
    check_private(&before, true)?;
    let (file, meta) = open_input(receipt)?;
    if !unchanged(&before, &meta) {
        return Err("Invalid ZIP checksum record".into());
    }
    let record: Receipt = serde_json::from_reader(file.take(MAX_RECORD + 1))
        .map_err(|e| format!("Invalid ZIP checksum record: {e}"))?;
    if record.path_sha256 != key
        || record.data_bytes != data.bytes
        || !record.data_sha256.eq_ignore_ascii_case(&data.sha256)
    {
        return Err("ZIP checksum record belongs to different data".into());
    }
    if let Some(hash) = record.meta_sha256 {
        check_digest(
            &crate::metadata::companion(&data.path, "meta.json"),
            None,
            &hash,
            buf,
            cancelled,
        )?;
    }
    check_digest(
        zip,
        Some(record.zip_bytes),
        &record.zip_sha256,
        buf,
        cancelled,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::write_zip;
    use tempfile::tempdir;

    fn dataset(root: &Path) -> Dataset {
        let path = root.join("sample.data");
        let bytes = [8; 64];
        fs::write(&path, bytes).unwrap();
        Dataset {
            path,
            sha256: format!("{:x}", Sha256::digest(bytes)),
            bytes: bytes.len() as u64,
            lineage: Default::default(),
            originals: None,
        }
    }

    #[test]
    fn hashes_finished_zip_including_rewritten_headers_and_binds_both_sources() {
        let dir = tempdir().unwrap();
        let data = dataset(dir.path());
        let zip = dir.path().join("sample.zip");
        let json = data.path.with_extension("meta.json");
        let cancel = AtomicBool::new(false);
        fs::write(&json, b"{}").unwrap();
        write_zip(&data, Some((&json, b"{}")), &zip, &cancel).unwrap();
        let receipt = receipt_path(&data.path, &zip).unwrap();
        let record: Receipt = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
        let bytes = fs::read(&zip).unwrap();
        assert_eq!(record.zip_bytes, bytes.len() as u64);
        assert_eq!(record.zip_sha256, format!("{:x}", Sha256::digest(&bytes)));
        verify(&data, &zip, &receipt, &mut [0; 7], &cancel).unwrap();
        fs::write(&json, b"[]").unwrap();
        assert!(verify(&data, &zip, &receipt, &mut [0; 7], &cancel).is_err());
        fs::write(&json, b"{}").unwrap();
        let mut altered = data.clone();
        altered.sha256 = "0".repeat(64);
        assert!(verify(&altered, &zip, &receipt, &mut [0; 7], &cancel).is_err());
        let wrong = dir.path().join("other.json");
        fs::copy(&receipt, &wrong).unwrap();
        assert!(verify(&data, &zip, &wrong, &mut [0; 7], &cancel).is_err());
        let mut changed = bytes;
        changed[0] ^= 1;
        fs::write(&zip, changed).unwrap();
        assert!(verify(&data, &zip, &receipt, &mut [0; 7], &cancel).is_err());
    }

    #[test]
    fn data_only_receipt_is_private_and_recreated_archives_get_distinct_keys() {
        let dir = tempdir().unwrap();
        let data = dataset(dir.path());
        let zip = dir.path().join("sample.zip");
        let cancel = AtomicBool::new(false);
        write_zip(&data, None, &zip, &cancel).unwrap();
        let receipt = receipt_path(&data.path, &zip).unwrap();
        let original = fs::read(&receipt).unwrap();
        let record: Receipt = serde_json::from_slice(&original).unwrap();
        assert!(record.meta_sha256.is_none());
        #[cfg(unix)]
        {
            assert_eq!(receipt.metadata().unwrap().mode() & 0o077, 0);
            assert_eq!(
                receipt.parent().unwrap().metadata().unwrap().mode() & 0o077,
                0
            );
        }
        verify(&data, &zip, &receipt, &mut [0; 4], &cancel).unwrap();
        let stop = AtomicBool::new(true);
        assert_eq!(
            verify(&data, &zip, &receipt, &mut [0; 4], &stop).unwrap_err(),
            crate::export::CANCELLED
        );
        fs::rename(&zip, dir.path().join("old.zip")).unwrap();
        write_zip(&data, None, &zip, &cancel).unwrap();
        let next = receipt_path(&data.path, &zip).unwrap();
        assert_ne!(next, receipt);
        assert_eq!(fs::read(&receipt).unwrap(), original);
        assert!(verify(&data, &zip, &receipt, &mut [0; 4], &cancel).is_err());
        verify(&data, &zip, &next, &mut [0; 4], &cancel).unwrap();
        fs::write(&next, b"{}").unwrap();
        assert!(verify(&data, &zip, &next, &mut [0; 4], &cancel).is_err());
    }

    #[test]
    fn lookup_has_no_side_effects_and_saving_never_replaces_a_record() {
        let dir = tempdir().unwrap();
        let data = dataset(dir.path());
        let zip = dir.path().join("sample.zip");
        fs::write(&zip, b"opaque").unwrap();
        let cancel = AtomicBool::new(false);
        assert!(receipt_path(&data.path, &zip).is_none());
        assert!(!app_dir(&state_root().unwrap()).exists());
        let file = File::open(&zip).unwrap();
        let done = measure(&file, &mut [0; 3], &cancel).unwrap();
        let receipt = done.save(&data, &zip, None, &cancel).unwrap();
        fs::write(&receipt, b"keep").unwrap();
        assert!(done.save(&data, &zip, None, &cancel).is_err());
        assert_eq!(fs::read(receipt).unwrap(), b"keep");
    }

    #[cfg(unix)]
    #[test]
    fn redirected_state_cannot_authorize_cleanup_or_prevent_zip_creation() {
        let dir = tempdir().unwrap();
        let data = dataset(dir.path());
        let zip = dir.path().join("sample.zip");
        let cancel = AtomicBool::new(false);
        let parent = state_root().unwrap();
        let elsewhere = tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), app_dir(&parent)).unwrap();
        write_zip(&data, None, &zip, &cancel).unwrap();
        assert!(zip.is_file());
        assert_eq!(elsewhere.path().read_dir().unwrap().count(), 0);
    }
}
