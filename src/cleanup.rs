//! Opt-in removal of the verified pairs used in one successful merge.
//! Never derive deletion paths from user-provided JSON.
use crate::export::{check_cancelled, Dataset};
use crate::metadata::{companion, matching_pair};
use crate::publication::{matches_file, open_input, unchanged};
use crate::tools::STREAM_BYTES;
use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Debug)]
struct Original {
    path: PathBuf,
    initial: Metadata,
    id: (u64, u64),
}

#[cfg(unix)]
fn file_id(_: &Path, meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn file_id(path: &Path, _: &Metadata) -> Option<(u64, u64)> {
    let file = winapi_util::Handle::from_path(path).ok()?;
    let info = winapi_util::file::information(&file).ok()?;
    Some((info.volume_serial_number(), info.file_index()))
}

impl Original {
    fn snapshot(path: &Path) -> Option<Self> {
        let initial = path.symlink_metadata().ok()?;
        if !initial.is_file() {
            return None;
        }
        Some(Self {
            path: path.canonicalize().ok()?,
            id: file_id(path, &initial)?,
            initial,
        })
    }

    fn matches(&self, path: &Path, renamed: bool) -> bool {
        path.symlink_metadata().is_ok_and(|now| {
            let same = if renamed { matches_file } else { unchanged };
            same(&self.initial, &now) && file_id(path, &now) == Some(self.id)
        })
    }

    fn check(&self, renamed: bool) -> Result<(), String> {
        if self.matches(&self.path, renamed) {
            Ok(())
        } else {
            Err(format!(
                "File changed before cleanup: '{}'",
                self.path.display()
            ))
        }
    }
}

// Capture both identities before reading any data. A file arriving after a
// merge, even a byte-for-byte copy, cannot authorize metadata or deletion.
#[derive(Clone, Debug)]
pub(crate) struct Originals {
    data: Original,
    json: Original,
}

impl Originals {
    pub(crate) fn snapshot(path: &Path) -> Option<Box<Self>> {
        Some(Box::new(Self {
            data: Original::snapshot(path)?,
            json: Original::snapshot(&companion(path, "meta.json"))?,
        }))
    }

    pub(crate) fn matches(&self, path: &Path) -> bool {
        self.data.matches(path, false) && self.json.matches(&companion(path, "meta.json"), false)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Pair<'a> {
    data: &'a Original,
    json: &'a Original,
    input: &'a Dataset,
}

impl Pair<'_> {
    pub(crate) fn path(&self) -> &Path {
        &self.data.path
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.data
            .initial
            .len()
            .saturating_add(self.json.initial.len())
    }
}

pub(crate) fn candidates<'a>(
    inputs: &'a [Dataset],
    cancelled: &AtomicBool,
) -> Result<Vec<Pair<'a>>, String> {
    let mut seen = HashSet::new();
    let mut pairs = Vec::new();
    for input in inputs {
        check_cancelled(cancelled)?;
        if input.bytes == 0 || input.path.extension().is_none_or(|e| e != "data") {
            continue;
        }
        let Some(originals) = input.originals.as_deref() else {
            continue;
        };
        let Originals { data, json } = originals;
        if data.initial.len() == input.bytes && matching_pair(input) && seen.insert(&data.path) {
            pairs.push(Pair { data, json, input });
        }
    }
    Ok(pairs)
}

pub(crate) fn list(pairs: &[Pair]) {
    println!("Only these original files will be permanently deleted:");
    for pair in pairs {
        println!("  {:?} and {:?}", pair.data.path, pair.json.path);
    }
}

// A private directory on the same filesystem makes rename cheap. Never let a
// TempDir destructor recursively delete files we may still need to restore.
fn staging_dir(path: &Path) -> Result<PathBuf, String> {
    let mut b = tempfile::Builder::new();
    b.prefix(".nekogen-cleanup-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(fs::Permissions::from_mode(0o700));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    b.tempdir_in(parent)
        .map(|dir| dir.keep())
        .map_err(|e| format!("Cannot stage cleanup in '{}': {e}", parent.display()))
}

// Stage each pair together. Roll back on a failed move, a changed input or a
// cancellation, without overwriting another file that arrived at the old path.
struct Staged<'a> {
    dir: PathBuf,
    moved: Vec<(&'a Original, PathBuf)>,
}

impl<'a> Staged<'a> {
    fn stage(pair: &Pair<'a>, moved_ids: &mut HashSet<(u64, u64)>) -> Result<Self, String> {
        let mut stage = Self {
            dir: staging_dir(&pair.data.path)?,
            moved: Vec::new(),
        };
        for original in [pair.json, pair.data] {
            // A rename updates ctime for every name of a hard-linked file.
            // Ignore that field only for identities we have already moved.
            original.check(!moved_ids.insert(original.id))?;
            let target = stage
                .dir
                .join(original.path.file_name().ok_or("Missing file name")?);
            fs::rename(&original.path, &target)
                .map_err(|e| format!("Cannot stage '{}': {e}", original.path.display()))?;
            stage.moved.push((original, target));
        }
        stage.check()?;
        Ok(stage)
    }

    fn check(&self) -> Result<(), String> {
        for (original, path) in &self.moved {
            // Renaming can change ctime.
            if !original.matches(path, true) {
                return Err(format!(
                    "File changed while moving '{}'",
                    original.path.display()
                ));
            }
        }
        Ok(())
    }

    fn delete(&mut self) -> Result<(), String> {
        while let Some((_, path)) = self.moved.last() {
            fs::remove_file(path).map_err(|e| {
                format!(
                    "Cleanup incomplete, cannot remove '{}': {e}",
                    path.display()
                )
            })?;
            self.moved.pop();
        }
        Ok(())
    }
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        for (original, path) in self.moved.iter().rev() {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let restored = {
                use rustix::fs::{renameat_with, RenameFlags, CWD};
                renameat_with(CWD, path, CWD, &original.path, RenameFlags::NOREPLACE)
            };
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let restored = fs::hard_link(path, &original.path).and_then(|_| fs::remove_file(path));
            if let Err(e) = restored {
                eprintln!(
                    "Could not restore '{}'. Check '{}': {e}",
                    original.path.display(),
                    path.display()
                );
            }
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

// Prefer a copy-on-write clone on APFS and on Linux filesystems with
// reflinks. A hard link would share any in-place truncation of the result.
fn recovery_copy(
    merged: &Dataset,
    source: &fs::File,
    backup: &Path,
    buf: &mut [u8],
    cancelled: &AtomicBool,
) -> Result<(), String> {
    use std::io::Write;
    #[cfg(target_os = "macos")]
    let cloned = rustix::fs::fclonefileat(
        source,
        rustix::fs::CWD,
        backup,
        rustix::fs::CloneFlags::empty(),
    )
    .is_ok();
    #[cfg(target_os = "linux")]
    let cloned = {
        let file = fs::File::create_new(backup).map_err(|e| e.to_string())?;
        rustix::fs::ioctl_ficlone(&file, source).is_ok()
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let cloned = {
        let _ = source;
        false
    };

    if cloned {
        let copy = Dataset {
            path: backup.to_owned(),
            ..merged.clone()
        };
        copy.stream_verified(buf, cancelled, |_| Ok(()))?;
        fs::File::open(backup)
            .and_then(|file| file.sync_all())
            .map_err(|e| e.to_string())
    } else {
        crate::space::check_recovery(backup.parent().unwrap(), merged.bytes)?;
        #[cfg(target_os = "linux")]
        let file = fs::File::options().write(true).truncate(true).open(backup);
        #[cfg(not(target_os = "linux"))]
        let file = fs::File::create_new(backup);
        let mut file = file.map_err(|e| format!("Cannot make recovery copy: {e}"))?;
        merged.stream_verified(buf, cancelled, |chunk| file.write_all(chunk))?;
        file.sync_all()
            .map_err(|e| format!("Cannot sync recovery copy: {e}"))
    }
}

pub(crate) fn remove_originals(
    merged: &Dataset,
    pairs: &[Pair],
    cancelled: &AtomicBool,
) -> Result<(), String> {
    check_cancelled(cancelled)?;
    println!("Verifying the merge and original files before cleanup...");
    let (file, opened) = open_input(&merged.path)?;
    file.try_lock_shared()
        .map_err(|e| format!("Cannot lock merged data for cleanup: {e}"))?;
    let mut buf = vec![0; STREAM_BYTES];
    for pair in pairs {
        check_cancelled(cancelled)?;
        pair.data.check(false)?;
        pair.json.check(false)?;
        pair.input
            .stream_verified(&mut buf, cancelled, |_| Ok(()))?;
        if !matching_pair(pair.input) {
            return Err(format!("Metadata changed: '{}'", pair.json.path.display()));
        }
    }

    check_cancelled(cancelled)?;
    let initial = Original {
        path: merged.path.clone(),
        id: file_id(&merged.path, &opened).ok_or("Cannot identify merged data")?,
        initial: opened,
    };
    let check_output = || {
        if initial.matches(&merged.path, false) {
            Ok(())
        } else {
            Err("Merged file changed during cleanup".to_string())
        }
    };
    let dir = staging_dir(&merged.path)?;
    let backup = dir.join("merged.data");
    let mut deleting = false;
    let result = (|| {
        check_output()?;
        recovery_copy(merged, &file, &backup, &mut buf, cancelled)?;
        check_output()?;
        let mut staged = Vec::new();
        let mut moved_ids = HashSet::new();
        for pair in pairs {
            check_cancelled(cancelled)?;
            staged.push(Staged::stage(pair, &mut moved_ids)?);
        }
        for stage in &mut staged {
            check_cancelled(cancelled)?;
            stage.check()?;
            check_output()?;
            deleting = true;
            stage.delete()?;
        }
        check_output()
    })();
    if deleting && check_output().is_err() {
        return Err(format!(
            "Merged file changed. Recovery file retained at '{}'",
            backup.display()
        ));
    }
    if let Err(e) = fs::remove_file(&backup) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(format!(
                "Cannot remove recovery file '{}': {e}",
                backup.display()
            ));
        }
    }
    fs::remove_dir(&dir)
        .map_err(|e| format!("Check the cleanup directory '{}': {e}", dir.display()))?;
    result?;
    println!("Deleted {} original data and JSON pair(s).", pairs.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_survives_edits_to_the_published_file() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("published.data");
        let backup = dir.path().join("merged.data");
        let bytes = [5; 64];
        fs::write(&output, bytes).unwrap();
        let data = Dataset {
            path: output.clone(),
            lineage: Default::default(),
            originals: None,
            bytes: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(bytes)),
        };
        let file = fs::File::open(&output).unwrap();
        recovery_copy(&data, &file, &backup, &mut [0; 32], &AtomicBool::new(false)).unwrap();
        fs::write(output, b"replaced").unwrap();
        assert_eq!(fs::read(backup).unwrap(), bytes);
    }

    #[test]
    fn staging_rolls_back_on_conflict_without_replacing_a_new_file() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("source.data");
        let json = companion(&data, "meta.json");
        fs::write(&data, [1; 32]).unwrap();
        fs::write(&json, b"metadata").unwrap();
        let pair = Pair {
            data: &Original::snapshot(&data).unwrap(),
            json: &Original::snapshot(&json).unwrap(),
            input: &Dataset {
                path: data.clone(),
                lineage: Default::default(),
                originals: None,
                bytes: 32,
                sha256: String::new(),
            },
        };
        // If the second move fails, the first (metadata) move is undone.
        fs::write(&data, b"other data").unwrap();
        assert!(Staged::stage(&pair, &mut HashSet::new()).is_err());
        assert_eq!(fs::read(&json).unwrap(), b"metadata");
        assert_eq!(fs::read(&data).unwrap(), b"other data");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);

        let pair = Pair {
            data: &Original::snapshot(&data).unwrap(),
            json: &Original::snapshot(&json).unwrap(),
            ..pair
        };
        let staged = Staged::stage(&pair, &mut HashSet::new()).unwrap();
        let saved = staged.dir.join("source.data");
        fs::write(&data, b"new arrival").unwrap();
        drop(staged);
        assert_eq!(fs::read(&json).unwrap(), b"metadata");
        assert_eq!(fs::read(&data).unwrap(), b"new arrival");
        assert_eq!(fs::read(saved).unwrap(), b"other data");
    }
}
