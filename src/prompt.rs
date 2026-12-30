use crate::export::{check_cancelled, merge_verified, write_json, write_zip, Dataset};
use crate::menu::{self, confirm, Compression, Confirmation, FileAction, FileChoice, Questions};
use crate::metadata::{companion, merged_json};
use crate::tools::{REC_BYTES, STREAM_BYTES};
use crate::writer::RunMetadata;
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

// A .data file can still be growing. Only trust the metadata written by
// DataSink::finalize, and always read the sibling file, never a path from JSON.
fn completed_run(path: &Path, buf: &mut [u8], cancelled: &AtomicBool) -> Option<Dataset> {
    let originals = crate::cleanup::Originals::snapshot(path)?;
    let json = path.with_extension("meta.json");
    let (file, _) = crate::publication::open_input(&json).ok()?;
    let meta: RunMetadata = serde_json::from_reader(BufReader::new(file)).ok()?;
    let bytes = path.metadata().ok()?.len();
    if path.file_stem()?.to_str()? != meta.run_id
        || path.file_name()?.to_str()? != meta.data_file.rsplit(['/', '\\']).next()?
        || meta.record_bytes != REC_BYTES
        || bytes == 0
        || bytes != meta.data_bytes
        || bytes != meta.total_positions.checked_mul(REC_BYTES as u64)?
    {
        return None;
    }
    let input = Dataset {
        path: path.to_owned(),
        originals: Some(originals),
        bytes,
        sha256: meta.sha256.to_ascii_lowercase(),
    };
    input.stream_verified(buf, cancelled, |_| Ok(())).ok()?;
    Some(input)
}

fn prior_runs(current: &Dataset, cancelled: &AtomicBool) -> io::Result<Vec<Dataset>> {
    let dir = current
        .path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        let entry = entry?;
        let path = entry.path();
        if path != current.path
            && path.extension().is_some_and(|ext| ext == "data")
            && entry.file_type()?.is_file()
            && path.with_extension("meta.json").exists()
        {
            files.push(path);
        }
    }
    let mut verified = Vec::new();
    if !files.is_empty() {
        println!(
            "Checking {} earlier dataset(s) against their metadata...",
            files.len()
        );
        files.sort();
        let mut seen = HashSet::from([current.sha256.clone()]);
        let mut buf = vec![0; STREAM_BYTES];
        for path in files {
            let run = completed_run(&path, &mut buf, cancelled);
            if cancelled.load(Ordering::Relaxed) {
                return Ok(Vec::new());
            }
            match run {
                Some(input) if seen.insert(input.sha256.clone()) => verified.push(input),
                Some(_) => println!("Skipping identical dataset '{}'.", path.display()),
                None => println!(
                    "Skipping incomplete or mismatched dataset '{}'.",
                    path.display()
                ),
            }
        }
    }
    Ok(verified)
}

pub fn offer_export(
    meta: &RunMetadata,
    mut input: impl Questions,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    check_cancelled(cancelled)?;
    let source = Dataset {
        path: PathBuf::from(&meta.data_file),
        originals: crate::cleanup::Originals::snapshot(Path::new(&meta.data_file)),
        bytes: meta.data_bytes,
        sha256: meta.sha256.to_ascii_lowercase(),
    };
    let exports = source.path.with_file_name("exports");
    let earlier = prior_runs(&source, cancelled).unwrap_or_else(|e| {
        eprintln!("Cannot check earlier datasets, skipping merge ({e}).");
        Vec::new()
    });

    let mut inputs = vec![source];
    if !earlier.is_empty() {
        let files: Vec<_> = earlier
            .iter()
            .map(|run| {
                let name = run.path.file_name().unwrap_or_default().to_string_lossy();
                FileChoice::new(&name, run.bytes)
            })
            .collect();
        let selected = menu::select_files(
            &mut input,
            &files,
            FileAction::AddToRun(inputs[0].bytes),
            cancelled,
        )?;
        if !selected.is_empty() {
            let destination = exports.join(format!("{}_merged.data", meta.run_id));
            inputs.extend(selected.into_iter().map(|i| earlier[i].clone()));
            println!("Merging {} datasets...", inputs.len());
            let merged = merge_verified(&inputs, &destination, cancelled)?;
            println!(
                "Merged {} positions into {}",
                merged.bytes / REC_BYTES as u64,
                merged.path.display()
            );
            return after_merge(&merged, &inputs, false, &mut input, cancelled);
        }
    }

    // The run's JSON is already complete. Reuse the exact serialization
    // from DataSink::finalize, without asking to generate it a second time.
    let json = serde_json::to_vec_pretty(meta).map_err(|e| e.to_string())?;
    let destination = exports.join(format!("{}.zip", meta.run_id));
    compress(&inputs[0], Some(&json), &destination, &mut input, cancelled)
}

pub(crate) fn select_cli_inputs(
    keyboard: &mut impl Questions,
    plan: &mut crate::tools::MergePlan<'_>,
) -> Result<bool, String> {
    let files: Vec<_> = plan
        .files()
        .map(|(path, bytes)| FileChoice::new(&path.to_string_lossy(), bytes))
        .collect();
    let selected = menu::select_files(
        keyboard,
        &files,
        FileAction::Merge,
        &crate::shutdown::MERGE_CANCELLED,
    )?;
    plan.select(&selected);
    Ok(!selected.is_empty())
}

pub(crate) fn offer_cli_export(
    input: &mut impl Questions,
    merged: &Dataset,
    sources: &[Dataset],
    shuffled: bool,
) -> Result<(), String> {
    let cancelled = &crate::shutdown::MERGE_CANCELLED;
    after_merge(merged, sources, shuffled, input, cancelled)
        .map_err(|e| format!("Optional export failed: {e}"))
}

fn after_merge(
    merged: &Dataset,
    inputs: &[Dataset],
    shuffled: bool,
    input: &mut impl Questions,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let json = if confirm(Confirmation::WriteJson, input, cancelled)? {
        let path = companion(&merged.path, "meta.json");
        let bytes = merged_json(merged, inputs, shuffled, cancelled)?;
        println!("Verifying merged data before saving JSON...");
        write_json(merged, &path, &bytes, cancelled)?;
        println!("Saved {}", path.display());
        Some(bytes)
    } else {
        None
    };
    compress(
        merged,
        json.as_deref(),
        &companion(&merged.path, "zip"),
        input,
        cancelled,
    )?;
    offer_cleanup(merged, inputs, input, cancelled)
}

fn offer_cleanup(
    merged: &Dataset,
    inputs: &[Dataset],
    input: &mut impl Questions,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let pairs = crate::cleanup::candidates(inputs, cancelled)?;
    let Some(first) = pairs.first() else {
        return Ok(());
    };
    // Retain the differing directory names when two inputs share a filename.
    let common = first.path().parent().and_then(|parent| {
        parent
            .ancestors()
            .find(|dir| pairs.iter().all(|pair| pair.path().starts_with(dir)))
    });
    let files: Vec<_> = pairs
        .iter()
        .map(|pair| {
            let path = pair.path();
            let name = common
                .and_then(|dir| path.strip_prefix(dir).ok())
                .unwrap_or(path);
            FileChoice::new(&name.to_string_lossy(), pair.bytes())
        })
        .collect();
    let checked = menu::select_files(input, &files, FileAction::Cleanup, cancelled)?;
    if checked.is_empty() {
        return Ok(());
    }

    // Keep the same verified identities through display, confirmation and
    // removal. Never resolve a displayed name back to a filesystem path.
    let selected: Vec<_> = checked.into_iter().map(|i| pairs[i]).collect();
    check_cancelled(cancelled)?;
    crate::cleanup::list(&selected);
    if confirm(Confirmation::Cleanup, input, cancelled)? {
        crate::cleanup::remove_originals(merged, &selected, cancelled)?;
    }
    Ok(())
}

fn compress(
    data: &Dataset,
    json: Option<&[u8]>,
    destination: &Path,
    input: &mut impl Questions,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    check_cancelled(cancelled)?;
    println!("Selected dataset: {}", data.path.display());
    let path = companion(&data.path, "meta.json");
    let include = if let Some(bytes) = json {
        match menu::compression(input, cancelled)? {
            Compression::Both => Some((path.as_path(), bytes)),
            Compression::Data => None,
            Compression::Skip => return Ok(()),
        }
    } else if confirm(Confirmation::Compress, input, cancelled)? {
        None
    } else {
        return Ok(());
    };

    println!("Compressing {} ...", data.path.display());
    write_zip(data, include, destination, cancelled)?;
    println!("Saved {}", destination.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, PRESET_NEKOCHESS};
    use crate::writer::{DataSink, GameCommit};
    use bulletformat::ChessBoard;
    use std::fs::File;
    use std::io::Read;
    use tempfile::tempdir;
    use zip::ZipArchive;

    fn offer_export(
        meta: &RunMetadata,
        lines: impl Iterator<Item = String>,
        cancelled: &AtomicBool,
    ) -> Result<(), String> {
        super::offer_export(meta, menu::Script(lines), cancelled)
    }

    fn run(dir: &Path, name: &str, score: i16) -> RunMetadata {
        let mut cfg: Config = toml::from_str(PRESET_NEKOCHESS).unwrap();
        cfg.output.data_dir = dir.to_string_lossy().into_owned();
        cfg.output.log_dir = cfg.output.data_dir.clone();
        cfg.output.run_name = name.to_string();
        let sink = DataSink::new(&cfg).unwrap();
        sink.commit_game(GameCommit {
            matchup_key: "self".into(),
            result_white: 0.5,
            records: vec![ChessBoard {
                score,
                ..Default::default()
            }],
            pgn: None,
            filters: Default::default(),
        })
        .unwrap();
        sink.finalize(&cfg, 1, "user_command").unwrap()
    }

    #[test]
    fn incomplete_and_identical_runs_skip_merge_and_ask_about_compression() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let current = run(root, "current", 1);
        run(root, "identical", 1);
        let corrupt = run(root, "corrupt", 2);
        fs::write(corrupt.data_file, [9; REC_BYTES]).unwrap();
        let truncated = run(root, "truncated", 3);
        fs::write(truncated.data_file, [9; 11]).unwrap();
        let invalid = run(root, "invalid", 4);
        fs::write(
            Path::new(&invalid.data_file).with_extension("meta.json"),
            "{}",
        )
        .unwrap();
        fs::write(root.join("orphan.data"), [5; REC_BYTES]).unwrap();
        run(&root.join("exports"), "nested", 6);

        offer_export(&current, ["2".into()].into_iter(), &AtomicBool::new(false)).unwrap();
        let zip = root.join("exports").join(format!("{}.zip", current.run_id));
        let mut data = Vec::new();
        ZipArchive::new(File::open(zip).unwrap())
            .unwrap()
            .by_index(0)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, fs::read(current.data_file).unwrap());
    }

    #[test]
    fn merge_completes_before_compression_question() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let b = run(root, "b", 2);
        let a = run(root, "a", 1);
        run(root, "copy", 1);
        let current = run(root, "current", 3);
        let expected: Vec<_> = [&current, &a, &b]
            .into_iter()
            .flat_map(|m| fs::read(&m.data_file).unwrap())
            .collect();
        let plain = root
            .join("exports")
            .join(format!("{}_merged.data", current.run_id));
        let zip = plain.with_extension("zip");
        let answers = ["invalid", "YES", "n", "y"].into_iter().map(|s| {
            if s == "n" || s == "y" {
                assert_eq!(fs::read(&plain).unwrap(), expected);
                assert!(!zip.exists());
            }
            s.to_owned()
        });
        offer_export(&current, answers, &AtomicBool::new(false)).unwrap();
        let mut decoded = Vec::new();
        ZipArchive::new(File::open(zip).unwrap())
            .unwrap()
            .by_index(0)
            .unwrap()
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, expected);
        assert_eq!(fs::read(plain).unwrap(), expected);
    }

    #[test]
    fn cleanup_needs_checked_pairs_and_a_separate_confirmation() {
        for (selection, confirmation, delete_current) in [
            ("", "y", false),
            ("y", "y", false),
            (" ", "", false),
            (" ", "yes", true),
        ] {
            let dir = tempdir().unwrap();
            let earlier = run(dir.path(), "earlier", 1);
            let current = run(dir.path(), "current", 2);
            let answers = ["y", "n", "n", selection, confirmation]
                .into_iter()
                .map(str::to_owned);
            offer_export(&current, answers, &AtomicBool::new(false)).unwrap();
            for (run, keep) in [(&current, !delete_current), (&earlier, true)] {
                let path = Path::new(&run.data_file);
                assert_eq!(path.exists(), keep, "{selection:?} then {confirmation:?}");
                assert_eq!(path.with_extension("meta.json").exists(), keep);
            }
        }
    }

    #[test]
    fn empty_answers_or_eof_keep_only_originals() {
        let dir = tempdir().unwrap();
        run(dir.path(), "earlier", 1);
        let current = run(dir.path(), "current", 2);
        for answers in [
            vec![],
            vec!["".into(), "".into()],
            vec!["n".into(), "No".into()],
        ] {
            offer_export(&current, answers.into_iter(), &AtomicBool::new(false)).unwrap();
            assert!(!dir.path().join("exports").exists());
        }
    }

    #[test]
    fn changed_prior_run_cannot_be_merged_after_confirmation() {
        for size in [REC_BYTES, REC_BYTES * 2] {
            let dir = tempdir().unwrap();
            let prior = run(dir.path(), "prior", 1);
            let current = run(dir.path(), "current", 2);
            let answers = std::iter::once_with(|| {
                fs::write(&prior.data_file, vec![9; size]).unwrap();
                "y".into()
            });
            let err = offer_export(&current, answers, &AtomicBool::new(false)).unwrap_err();
            assert!(err.contains(&prior.data_file));
            let exports = dir.path().join("exports");
            assert!(!exports.exists() || fs::read_dir(exports).unwrap().next().is_none());
        }
    }

    #[test]
    fn compression_checks_both_current_and_merged_sources_after_confirmation() {
        for merge in [false, true] {
            let dir = tempdir().unwrap();
            let current = run(dir.path(), "current", 1);
            let exports = dir.path().join("exports");
            let source = if merge {
                run(dir.path(), "prior", 2);
                exports.join(format!("{}_merged.data", current.run_id))
            } else {
                PathBuf::from(&current.data_file)
            };
            let answers = merge
                .then(|| ["y".into(), "n".into()])
                .into_iter()
                .flatten()
                .chain(std::iter::once_with(|| {
                    let mut bytes = fs::read(&source).unwrap();
                    bytes[0] ^= 1;
                    fs::write(&source, bytes).unwrap();
                    if merge { "y" } else { "2" }.into()
                }));
            let err = offer_export(&current, answers, &AtomicBool::new(false)).unwrap_err();
            assert!(err.contains(source.to_str().unwrap()));
            assert_eq!(fs::read_dir(exports).unwrap().count(), usize::from(merge));
        }
    }

    #[test]
    fn cancellation_during_prompt_never_starts_an_export() {
        let dir = tempdir().unwrap();
        let current = run(dir.path(), "current", 1);
        run(dir.path(), "prior", 2);
        let cancelled = AtomicBool::new(false);
        let answers = std::iter::once_with(|| {
            cancelled.store(true, Ordering::Release);
            "y".into()
        });
        assert_eq!(
            offer_export(&current, answers, &cancelled).unwrap_err(),
            "Export cancelled"
        );
        assert!(!dir.path().join("exports").exists());
    }
}
