//! Portable merge metadata. A merge has no single engine, host, or run time.
//! Keep it distinct from RunMetadata so a merge is never treated as another
//! generated game batch during the automatic search for completed runs.
use crate::export::{check_cancelled, Dataset};
use crate::tools::REC_BYTES;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub(crate) fn companion(path: &Path, extension: &str) -> PathBuf {
    if path.extension().is_some_and(|ext| ext == "data") {
        path.with_extension(extension)
    } else {
        path.with_added_extension(extension)
    }
}

// Shared subset of a generated run and a previous merge. Never follow paths
// from the JSON. Associate a sidecar only with bytes this merge actually read.
#[derive(Deserialize)]
struct Details {
    run_id: Option<String>,
    data_file: String,
    data_bytes: u64,
    record_bytes: usize,
    total_positions: u64,
    sha256: String,
    contributor: String,
    total_games: Option<u64>,
    white_wins: Option<u64>,
    draws: Option<u64>,
    black_wins: Option<u64>,
}

fn matching_details(input: &Dataset) -> Option<Details> {
    let path = companion(&input.path, "meta.json");
    if !input.originals.as_ref()?.matches(&input.path) {
        return None;
    }
    let (file, _) = crate::publication::open_input(&path).ok()?;
    let details: Details = serde_json::from_reader(BufReader::new(file)).ok()?;
    (details.data_file.rsplit(['/', '\\']).next() == input.path.file_name()?.to_str()
        && details.data_bytes == input.bytes
        && details.record_bytes == REC_BYTES
        && details.total_positions == input.bytes / REC_BYTES as u64
        && details.sha256.eq_ignore_ascii_case(&input.sha256))
    .then_some(details)
}

pub(crate) fn matching_pair(input: &Dataset) -> bool {
    matching_details(input).is_some_and(|m| {
        m.run_id
            .as_deref()
            .is_some_and(|id| input.path.file_stem().and_then(|n| n.to_str()) == Some(id))
    })
}

#[derive(Default)]
struct Contributors {
    seen: HashSet<String>,
    names: Vec<String>,
}

impl Contributors {
    fn add(&mut self, text: &str) {
        // Also handle previously combined names. Keep literal '&' in R&D.
        for name in text.split(" & ").map(str::trim) {
            if !name.is_empty() && self.seen.insert(name.to_owned()) {
                self.names.push(name.to_owned());
            }
        }
    }
}

#[derive(Default)]
struct Games {
    total_games: u64,
    white_wins: u64,
    draws: u64,
    black_wins: u64,
}

impl Games {
    fn include(self, details: &Details) -> Option<Self> {
        let (games, white, draws, black) = (
            details.total_games?,
            details.white_wins?,
            details.draws?,
            details.black_wins?,
        );
        if white.checked_add(draws)?.checked_add(black)? != games {
            return None;
        }
        Some(Self {
            total_games: self.total_games.checked_add(games)?,
            white_wins: self.white_wins.checked_add(white)?,
            draws: self.draws.checked_add(draws)?,
            black_wins: self.black_wins.checked_add(black)?,
        })
    }
}

#[derive(Serialize)]
struct Source<'a> {
    data_file: &'a str,
    data_bytes: u64,
    sha256: &'a str,
    contributor: Option<String>,
}

fn filename(path: &Path) -> Result<&str, String> {
    path.file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid dataset name '{}'", path.display()))
}

pub(crate) fn merged_json(
    merged: &Dataset,
    inputs: &[Dataset],
    shuffled: bool,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>, String> {
    let mut contributors = Contributors::default();
    let mut games = Some(Games::default());
    let mut sources = Vec::with_capacity(inputs.len());
    for input in inputs {
        check_cancelled(cancelled)?;
        let details = matching_details(input);
        games = games.and_then(|total| total.include(details.as_ref()?));
        let contributor = details.map(|m| m.contributor.trim().to_owned());
        if let Some(name) = &contributor {
            contributors.add(name);
        }
        sources.push(Source {
            data_file: filename(&input.path)?,
            data_bytes: input.bytes,
            sha256: &input.sha256,
            contributor,
        });
    }

    // Raw CLI inputs can lack metadata. A missing game count must not turn
    // into a plausible-looking partial total. Positions always come from bytes.
    let data_file = filename(&merged.path)?;
    let json = serde_json::json!({
        "kind": "merge",
        "run_id": data_file.strip_suffix(".data").unwrap_or(data_file),
        "nekogen_version": env!("CARGO_PKG_VERSION"),
        "merged_at": chrono::Utc::now(),
        "data_file": data_file,
        "record_bytes": REC_BYTES,
        "data_bytes": merged.bytes,
        "total_positions": merged.bytes / REC_BYTES as u64,
        "sha256": merged.sha256,
        "shuffled": shuffled,
        "contributor": contributors.names.join(" & "),
        "total_games": games.as_ref().map(|g| g.total_games),
        "white_wins": games.as_ref().map(|g| g.white_wins),
        "draws": games.as_ref().map(|g| g.draws),
        "black_wins": games.as_ref().map(|g| g.black_wins),
        "sources": sources,
    });
    serde_json::to_vec_pretty(&json).map_err(|e| format!("Cannot serialize merge metadata: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_before_deduplication_and_preserve_first_spelling_and_order() {
        let mut names = Contributors::default();
        for s in ["  Ada  ", " Béa & Ada ", " ", "Béa", "R&D", "Ada  &  Ren  "] {
            names.add(s);
        }
        assert_eq!(names.names.join(" & "), "Ada & Béa & R&D & Ren");
    }

    #[test]
    fn missing_or_stale_sidecars_never_invent_statistics() {
        let dir = tempfile::tempdir().unwrap();
        let mut input = Dataset {
            originals: None,
            path: dir.path().join("raw.data"),
            bytes: 32,
            sha256: "0".repeat(64),
        };
        std::fs::write(&input.path, [0; 32]).unwrap();
        let sidecar = companion(&input.path, "meta.json");
        let cancelled = AtomicBool::new(false);
        for stale in [false, true] {
            if stale {
                std::fs::write(
                    &sidecar,
                    serde_json::json!({
                        "data_file": "raw.data", "record_bytes":32, "total_positions":1,
                        "data_bytes":32, "sha256":"1".repeat(64), "contributor":"Wrong",
                        "total_games":1, "white_wins":1, "draws":0, "black_wins":0
                    })
                    .to_string(),
                )
                .unwrap();
            }
            input.originals = crate::cleanup::Originals::snapshot(&input.path);
            let bytes =
                merged_json(&input, std::slice::from_ref(&input), true, &cancelled).unwrap();
            let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(doc["total_positions"], 1);
            assert!(doc["total_games"].is_null());
            assert!(doc["white_wins"].is_null());
            assert_eq!(doc["contributor"], "");
            assert_eq!(doc["shuffled"], true);
        }
    }
}
