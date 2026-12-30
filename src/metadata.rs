//! Portable merge metadata. A merge has no single engine, host, or run time.
//! Keep direct inputs distinct from the hashes inherited from older merges.
use crate::export::{check_cancelled, Dataset};
use crate::tools::REC_BYTES;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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
    kind: Option<String>,
    shuffled: Option<bool>,
    sources: Option<Vec<RecordedSource>>,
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

#[derive(Deserialize)]
struct RecordedSource {
    data_file: String,
    data_bytes: u64,
    sha256: String,
    #[serde(flatten)]
    lineage: Lineage,
}

// A group records one way of constructing a dataset. Two verified copies
// can have the same bytes but different groupings (e.g. A+B+C and AB+C).
#[derive(Debug, Clone, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct SourceGroup {
    pub sha256: String,
    pub source_hashes: Vec<String>,
}

// Keep direct inputs and the earlier links between them, so resolving AB
// later still reveals the repeat in a merge of AB and BC. A flat set loses
// this information when an intermediate file is removed.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub(crate) struct Lineage {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_hashes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_history: Vec<SourceGroup>,
}

impl Lineage {
    pub fn add_group(&mut self, root: &str, sha256: &str, hashes: &[String]) {
        if hashes.is_empty() {
            return;
        }
        if root == sha256 && self.source_hashes.is_empty() {
            self.source_hashes = hashes.to_vec();
        } else {
            self.source_history.push(SourceGroup {
                sha256: sha256.to_owned(),
                source_hashes: hashes.to_vec(),
            });
        }
    }

    fn normalize(&mut self, root: &str) -> Option<()> {
        if self.source_hashes.is_empty() && !self.source_history.is_empty() {
            return None;
        }
        for group in &mut self.source_history {
            if !valid_hash(&group.sha256) || group.source_hashes.is_empty() {
                return None;
            }
            group.sha256.make_ascii_lowercase();
        }
        for h in self.source_hashes.iter_mut().chain(
            self.source_history
                .iter_mut()
                .flat_map(|group| &mut group.source_hashes),
        ) {
            if !valid_hash(h) {
                return None;
            }
            h.make_ascii_lowercase();
        }
        self.source_history.sort_unstable();
        self.source_history.dedup();
        // An unrelated link must never alter the history of a different
        // dataset in the picker. Walk only groups reachable from this input.
        let mut links = std::collections::HashMap::new();
        for group in &self.source_history {
            links
                .entry(group.sha256.as_str())
                .or_insert_with(Vec::new)
                .extend(group.source_hashes.iter().map(String::as_str));
        }
        let mut pending = vec![root];
        pending.extend(self.source_hashes.iter().map(String::as_str));
        while let Some(hash) = pending.pop() {
            if let Some(children) = links.remove(hash) {
                pending.extend(children);
            }
        }
        links.is_empty().then_some(())
    }
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Details {
    fn matches(&self, input: &Dataset) -> bool {
        self.data_file.rsplit(['/', '\\']).next() == input.path.file_name().and_then(|s| s.to_str())
            && self.data_bytes == input.bytes
            && self.record_bytes == REC_BYTES
            && self.total_positions.checked_mul(REC_BYTES as u64) == Some(input.bytes)
            && self.sha256.eq_ignore_ascii_case(&input.sha256)
    }

    fn lineage(&self) -> Option<Lineage> {
        if self.kind.as_deref() != Some("merge") {
            return None;
        }
        let mut total = 0u64;
        let mut lineage = Lineage::default();
        let root = self.sha256.to_ascii_lowercase();
        for source in self.sources.as_ref()? {
            if source.data_file.is_empty()
                || source.data_bytes % REC_BYTES as u64 != 0
                || !valid_hash(&source.sha256)
                || (source.lineage.source_hashes.is_empty()
                    && !source.lineage.source_history.is_empty())
            {
                return None;
            }
            total = total.checked_add(source.data_bytes)?;
            if source.data_bytes == 0 {
                continue;
            }
            let hash = source.sha256.to_ascii_lowercase();
            // Preserve multiplicity in each group. A one-input copy can
            // share its source's digest and should inherit its links.
            if hash != root {
                lineage.source_hashes.push(hash.clone());
            } else if source.data_bytes != self.data_bytes {
                return None;
            }
            lineage.add_group(&root, &hash, &source.lineage.source_hashes);
            lineage
                .source_history
                .extend_from_slice(&source.lineage.source_history);
        }
        lineage.normalize(&root)?;
        (total == self.data_bytes && total != 0).then_some(lineage)
    }
}

// For plain merges the source files are consecutive byte ranges. Check
// them during the whole-file scan, even when a range crosses buffer boundaries.
// Shuffling removes those boundaries, so only the overall hash is verifiable.
fn verify_contents(
    input: &Dataset,
    details: &Details,
    buf: &mut [u8],
    cancelled: &AtomicBool,
) -> Option<()> {
    let Some(sources) = details
        .sources
        .as_ref()
        .filter(|_| details.shuffled != Some(true))
    else {
        return input.stream_verified(buf, cancelled, |_| Ok(())).ok();
    };
    let mut parts = sources.iter().filter(|s| s.data_bytes > 0).peekable();
    let mut offset = 0;
    let mut digest = Sha256::new();
    input
        .stream_verified(buf, cancelled, |mut bytes| {
            while !bytes.is_empty() {
                let part = parts
                    .peek()
                    .ok_or_else(|| std::io::Error::other("Missing source"))?;
                let n = (part.data_bytes - offset).min(bytes.len() as u64) as usize;
                digest.update(&bytes[..n]);
                bytes = &bytes[n..];
                offset += n as u64;
                if offset == part.data_bytes {
                    if !format!("{:x}", digest.finalize_reset()).eq_ignore_ascii_case(&part.sha256)
                    {
                        return Err(std::io::Error::other("Source hash mismatch"));
                    }
                    parts.next();
                    offset = 0;
                }
            }
            Ok(())
        })
        .ok()?;
    parts.next().is_none().then_some(())
}

// Never use a name from the sidecar to locate another file. Only the sibling
// pair opened by the directory scan can supply a dataset and its metadata.
pub(crate) fn verified_candidate(
    path: &Path,
    buf: &mut [u8],
    cancelled: &AtomicBool,
) -> Option<Dataset> {
    let originals = crate::cleanup::Originals::snapshot(path)?;
    let (file, _) = crate::publication::open_input(&companion(path, "meta.json")).ok()?;
    let value: serde_json::Value = serde_json::from_reader(BufReader::new(file)).ok()?;
    let is_merge = value.get("kind").is_some() || value.get("sources").is_some();
    if !is_merge {
        // A generated run must have the full finalization record.
        crate::writer::RunMetadata::deserialize(&value).ok()?;
    }
    let details: Details = serde_json::from_value(value).ok()?;
    let lineage = if is_merge {
        details.lineage()?
    } else {
        Lineage::default()
    };
    let input = Dataset {
        path: path.to_owned(),
        bytes: path.metadata().ok()?.len(),
        sha256: details.sha256.to_ascii_lowercase(),
        lineage,
        originals: Some(originals),
    };
    if input.bytes == 0
        || !valid_hash(&input.sha256)
        || !details.matches(&input)
        || details.run_id.as_deref()? != path.file_stem()?.to_str()?
    {
        return None;
    }
    verify_contents(&input, &details, buf, cancelled)?;
    input.originals.as_ref()?.matches(path).then_some(input)
}

fn matching_details(input: &Dataset) -> Option<Details> {
    let path = companion(&input.path, "meta.json");
    if !input.originals.as_ref()?.matches(&input.path) {
        return None;
    }
    let (file, _) = crate::publication::open_input(&path).ok()?;
    let details: Details = serde_json::from_reader(BufReader::new(file)).ok()?;
    details.matches(input).then_some(details)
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
    #[serde(flatten)]
    lineage: Lineage,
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
        // The quit scan can fill in legacy links while their files still
        // exist. Explicit CLI merges inherit hashes from each paired JSON.
        let lineage = if input.lineage.source_hashes.is_empty() {
            details
                .as_ref()
                .and_then(Details::lineage)
                .unwrap_or_default()
        } else {
            input.lineage.clone()
        };
        let contributor = details.map(|m| m.contributor.trim().to_owned());
        if let Some(name) = &contributor {
            contributors.add(name);
        }
        sources.push(Source {
            data_file: filename(&input.path)?,
            data_bytes: input.bytes,
            sha256: &input.sha256,
            lineage,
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
            lineage: Default::default(),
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
