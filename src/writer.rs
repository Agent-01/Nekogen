use crate::config::{format_duration, Config};
use bulletformat::ChessBoard;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchupStats {
    pub games: u64,
    pub positions: u64,
    pub white_wins: u64,
    pub draws: u64,
    pub black_wins: u64,
}

impl Default for MatchupStats {
    fn default() -> Self {
        Self {
            games: 0,
            positions: 0,
            white_wins: 0,
            draws: 0,
            black_wins: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunMetadata {
    pub run_id: String,
    pub nekogen_version: String,
    pub contributor: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub elapsed_secs: f64,
    pub stop_reason: String,
    pub os: String,
    pub arch: String,
    pub threads: usize,
    pub variant: String,
    pub data_file: String,
    pub pgn_file: Option<String>,
    pub log_file: String,
    pub record_bytes: usize,
    pub total_games: u64,
    pub total_positions: u64,
    pub positions_per_sec: f64,
    pub games_per_min: f64,
    pub white_wins: u64,
    pub draws: u64,
    pub black_wins: u64,
    pub crashed_games: u64,
    pub discarded_unbalanced: u64,
    pub filtered_min_ply: u64,
    pub filtered_in_check: u64,
    pub filtered_noisy: u64,
    pub filtered_score: u64,
    pub filtered_label_mode: u64,
    pub filtered_sample: u64,
    pub sha256: String,
    pub data_bytes: u64,
    pub matchups: BTreeMap<String, MatchupStats>,
}

#[derive(Default)]
pub struct LiveStats {
    pub total_games: u64,
    pub total_positions: u64,
    pub white_wins: u64,
    pub draws: u64,
    pub black_wins: u64,
    pub crashed_games: u64,
    pub discarded_unbalanced: u64,
    pub filtered_min_ply: u64,
    pub filtered_in_check: u64,
    pub filtered_noisy: u64,
    pub filtered_score: u64,
    pub filtered_label_mode: u64,
    pub filtered_sample: u64,
    pub matchups: BTreeMap<String, MatchupStats>,
}

#[derive(Default)]
pub struct GameFilterCounts {
    pub min_ply: u64,
    pub in_check: u64,
    pub noisy: u64,
    pub score: u64,
    pub label_mode: u64,
    pub sample: u64,
}

pub struct GameCommit {
    pub matchup_key: String,
    pub result_white: f32,
    pub records: Vec<ChessBoard>,
    pub pgn: Option<String>,
    pub filters: GameFilterCounts,
}

struct SinkInner {
    data_writer: BufWriter<File>,
    pgn_writer: Option<BufWriter<File>>,
    log_writer: BufWriter<File>,
    hasher: Sha256,
    data_bytes: u64,
    stats: LiveStats,
}

pub struct DataSink {
    pub run_id: String,
    pub started_at: DateTime<Utc>,
    pub started_instant: Instant,
    pub data_path: PathBuf,
    pub pgn_path: Option<PathBuf>,
    pub log_path: PathBuf,
    pub meta_path: PathBuf,
    inner: Mutex<SinkInner>,
}

impl DataSink {
    pub fn new(cfg: &Config) -> Result<Self, String> {
        let data_dir = Path::new(&cfg.output.data_dir);
        let log_dir = Path::new(&cfg.output.log_dir);
        fs::create_dir_all(data_dir)
            .map_err(|e| format!("Failed creating data dir '{}': {e}", data_dir.display()))?;
        fs::create_dir_all(log_dir)
            .map_err(|e| format!("Failed creating log dir '{}': {e}", log_dir.display()))?;

        let started_at = Utc::now();
        let stamp = started_at.format("%Y%m%d_%H%M%S");
        let clean_name: String = cfg
            .output
            .run_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let run_id = format!("{clean_name}_{stamp}");

        let data_path = data_dir.join(format!("{run_id}.data"));
        let meta_path = data_dir.join(format!("{run_id}.meta.json"));
        let log_path = log_dir.join(format!("nekogen_{run_id}.log"));
        let pgn_path = cfg
            .output
            .write_pgn
            .then(|| data_dir.join(format!("{run_id}.pgn")));

        let data_file = File::create(&data_path)
            .map_err(|e| format!("Failed creating '{}': {e}", data_path.display()))?;
        let pgn_writer = if let Some(ref pp) = pgn_path {
            Some(BufWriter::new(
                File::create(pp)
                    .map_err(|e| format!("Failed creating '{}': {e}", pp.display()))?,
            ))
        } else {
            None
        };
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| format!("Failed creating '{}': {e}", log_path.display()))?;

        Ok(Self {
            run_id,
            started_at,
            started_instant: Instant::now(),
            data_path,
            pgn_path,
            log_path,
            meta_path,
            inner: Mutex::new(SinkInner {
                data_writer: BufWriter::with_capacity(256 * 1024, data_file),
                pgn_writer,
                log_writer: BufWriter::new(log_file),
                hasher: Sha256::new(),
                data_bytes: 0,
                stats: LiveStats::default(),
            }),
        })
    }

    pub fn log_line(&self, msg: &str) {
        let ts = Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let full = format!("[{ts}] {msg}");
        println!("{full}");
        if let Ok(mut g) = self.inner.lock() {
            let _ = writeln!(g.log_writer, "{full}");
            let _ = g.log_writer.flush();
        }
    }

    pub fn commit_game(&self, commit: GameCommit) -> Result<(u64, u64), String> {
        let mut g = self.inner.lock().map_err(|_| "DataSink mutex poisoned")?;

        if !commit.records.is_empty() {
            let raw_bytes: &[u8] = unsafe {
                std::slice::from_raw_parts(
                    commit.records.as_ptr().cast::<u8>(),
                    commit.records.len() * std::mem::size_of::<ChessBoard>(),
                )
            };
            g.data_writer
                .write_all(raw_bytes)
                .map_err(|e| format!("Failed writing data: {e}"))?;
            g.hasher.update(raw_bytes);
            g.data_bytes += raw_bytes.len() as u64;
        }

        if let (Some(ref mut pw), Some(ref pgn)) = (&mut g.pgn_writer, &commit.pgn) {
            let _ = writeln!(pw, "{pgn}\n");
        }

        let pos_added = commit.records.len() as u64;
        g.stats.total_games += 1;
        g.stats.total_positions += pos_added;
        g.stats.filtered_min_ply += commit.filters.min_ply;
        g.stats.filtered_in_check += commit.filters.in_check;
        g.stats.filtered_noisy += commit.filters.noisy;
        g.stats.filtered_score += commit.filters.score;
        g.stats.filtered_label_mode += commit.filters.label_mode;
        g.stats.filtered_sample += commit.filters.sample;

        if commit.result_white > 0.75 {
            g.stats.white_wins += 1;
        } else if commit.result_white < 0.25 {
            g.stats.black_wins += 1;
        } else {
            g.stats.draws += 1;
        }
        let ms = g.stats.matchups.entry(commit.matchup_key).or_default();
        ms.games += 1;
        ms.positions += pos_added;
        if commit.result_white > 0.75 {
            ms.white_wins += 1;
        } else if commit.result_white < 0.25 {
            ms.black_wins += 1;
        } else {
            ms.draws += 1;
        }

        Ok((g.stats.total_games, g.stats.total_positions))
    }

    pub fn record_crash(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.stats.crashed_games += 1;
        }
    }

    pub fn record_unbalanced(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.stats.discarded_unbalanced += 1;
        }
    }

    pub fn format_status(&self, max_duration: Option<Duration>) -> String {
        let elapsed = self.started_instant.elapsed();
        let secs = elapsed.as_secs_f64().max(0.001);
        let rem_str = match max_duration {
            Some(total) => format_duration(total.saturating_sub(elapsed)),
            None => "inf".to_string(),
        };
        let Ok(g) = self.inner.lock() else {
            return "stats unavailable".to_string();
        };
        let pos_s = g.stats.total_positions as f64 / secs;
        let gpm = g.stats.total_games as f64 * 60.0 / secs;
        format!(
            "elapsed={} rem={} | games={} ({:.1}/m) | pos={} ({:.0}/s) | W/D/L={}/{}/{} | crashes={} | {:.2} MB",
            format_duration(elapsed),
            rem_str,
            g.stats.total_games,
            gpm,
            g.stats.total_positions,
            pos_s,
            g.stats.white_wins,
            g.stats.draws,
            g.stats.black_wins,
            g.stats.crashed_games,
            g.data_bytes as f64 / (1024.0 * 1024.0)
        )
    }

    pub fn finalize(&self, cfg: &Config, threads: usize, stop_reason: &str) -> Result<RunMetadata, String> {
        let finished_at = Utc::now();
        let elapsed_secs = self.started_instant.elapsed().as_secs_f64().max(0.001);
        let mut g = self.inner.lock().map_err(|_| "DataSink mutex poisoned")?;
        g.data_writer
            .flush()
            .map_err(|e| format!("Failed flushing data: {e}"))?;
        if let Some(ref mut pw) = g.pgn_writer {
            let _ = pw.flush();
        }
        let _ = g.log_writer.flush();

        let digest = g.hasher.clone().finalize();
        let sha256 = digest.iter().map(|b| format!("{b:02x}")).collect::<String>();

        let meta = RunMetadata {
            run_id: self.run_id.clone(),
            nekogen_version: env!("CARGO_PKG_VERSION").to_string(),
            contributor: cfg.general.contributor.clone(),
            started_at: self.started_at,
            finished_at,
            elapsed_secs,
            stop_reason: stop_reason.to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            threads,
            variant: cfg.game.variant.to_string(),
            data_file: self.data_path.display().to_string(),
            pgn_file: self.pgn_path.as_ref().map(|p| p.display().to_string()),
            log_file: self.log_path.display().to_string(),
            record_bytes: std::mem::size_of::<ChessBoard>(),
            total_games: g.stats.total_games,
            total_positions: g.stats.total_positions,
            positions_per_sec: g.stats.total_positions as f64 / elapsed_secs,
            games_per_min: g.stats.total_games as f64 * 60.0 / elapsed_secs,
            white_wins: g.stats.white_wins,
            draws: g.stats.draws,
            black_wins: g.stats.black_wins,
            crashed_games: g.stats.crashed_games,
            discarded_unbalanced: g.stats.discarded_unbalanced,
            filtered_min_ply: g.stats.filtered_min_ply,
            filtered_in_check: g.stats.filtered_in_check,
            filtered_noisy: g.stats.filtered_noisy,
            filtered_score: g.stats.filtered_score,
            filtered_label_mode: g.stats.filtered_label_mode,
            filtered_sample: g.stats.filtered_sample,
            sha256,
            data_bytes: g.data_bytes,
            matchups: g.stats.matchups.clone(),
        };

        let json = serde_json::to_string_pretty(&meta)
            .map_err(|e| format!("Failed serializing metadata: {e}"))?;
        fs::write(&self.meta_path, json)
            .map_err(|e| format!("Failed writing metadata '{}': {e}", self.meta_path.display()))?;

        let _ = writeln!(
            g.log_writer,
            "[{}] RUN COMPLETE reason={} games={} positions={} sha256={} meta={}",
            finished_at.format("%Y-%m-%dT%H:%M:%SZ"),
            meta.stop_reason,
            meta.total_games,
            meta.total_positions,
            meta.sha256,
            self.meta_path.display()
        );
        let _ = g.log_writer.flush();

        Ok(meta)
    }
}
