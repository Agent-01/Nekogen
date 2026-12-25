use crate::chess::{perft, Board, XorShift64};
use bulletformat::{BulletFormat, ChessBoard};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::time::Instant;

const REC_BYTES: usize = std::mem::size_of::<ChessBoard>();

pub fn inspect_data(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("Failed reading metadata for '{}': {e}", path.display()))?;
    let size = meta.len();
    if size % REC_BYTES as u64 != 0 {
        return Err(format!(
            "Invalid .data alignment: {} bytes is not divisible by {REC_BYTES}",
            size
        ));
    }
    let total = size / REC_BYTES as u64;
    let mut reader = BufReader::with_capacity(1024 * 1024, File::open(path).map_err(|e| e.to_string())?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 32 * 1024 * REC_BYTES];

    let mut wins = 0u64;
    let mut draws = 0u64;
    let mut losses = 0u64;
    let mut score_sum = 0.0f64;
    let mut abs_score_sum = 0.0f64;
    let mut min_score = i16::MAX;
    let mut max_score = i16::MIN;
    let mut piece_hist = [0u64; 33];

    loop {
        let mut filled = 0usize;
        while filled < buf.len() {
            match reader.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) => return Err(format!("Read error: {e}")),
            }
        }
        if filled == 0 {
            break;
        }
        hasher.update(&buf[..filled]);
        let count = filled / REC_BYTES;
        let recs: &[ChessBoard] = unsafe {
            std::slice::from_raw_parts(buf.as_ptr().cast::<ChessBoard>(), count)
        };
        for r in recs {
            let sc = r.score();
            let res = r.result();
            if res > 0.75 {
                wins += 1;
            } else if res < 0.25 {
                losses += 1;
            } else {
                draws += 1;
            }
            score_sum += sc as f64;
            abs_score_sum += (sc as f64).abs();
            min_score = min_score.min(sc);
            max_score = max_score.max(sc);
            let pc = r.occ().count_ones() as usize;
            if pc <= 32 {
                piece_hist[pc] += 1;
            }
        }
    }

    let sha256: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    println!("File      : {}", path.display());
    println!("Size      : {size} bytes ({:.2} MB)", size as f64 / (1024.0 * 1024.0));
    println!("Records   : {total} ({REC_BYTES} bytes/record, aligned OK)");
    println!("SHA-256   : {sha256}");
    if total > 0 {
        println!(
            "STM W/D/L : {wins} ({:.1}%) / {draws} ({:.1}%) / {losses} ({:.1}%)",
            wins as f64 * 100.0 / total as f64,
            draws as f64 * 100.0 / total as f64,
            losses as f64 * 100.0 / total as f64
        );
        println!(
            "Scores cp : mean={:+.1} | mean|s|={:.1} | min={min_score} | max={max_score}",
            score_sum / total as f64,
            abs_score_sum / total as f64
        );
        let avg_pc: f64 = piece_hist
            .iter()
            .enumerate()
            .map(|(pc, &cnt)| (pc as f64) * (cnt as f64))
            .sum::<f64>()
            / total as f64;
        println!("Pieces    : avg={avg_pc:.2}");
    }
    Ok(())
}

pub fn merge_data(out_path: &Path, inputs: &[std::path::PathBuf], shuffle: bool, seed: u64) -> Result<(), String> {
    if inputs.is_empty() {
        return Err("Provide at least one input .data file".to_string());
    }
    let mut total_recs = 0usize;
    for inp in inputs {
        let sz = fs::metadata(inp)
            .map_err(|e| format!("Failed reading '{}': {e}", inp.display()))?
            .len();
        if sz % REC_BYTES as u64 != 0 {
            return Err(format!(
                "Input '{}' is misaligned ({sz} bytes not divisible by {REC_BYTES})",
                inp.display()
            ));
        }
        total_recs += (sz / REC_BYTES as u64) as usize;
    }

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }

    let mut hasher = Sha256::new();
    if shuffle {
        println!("Loading {total_recs} record(s) from {} file(s) for shuffling...", inputs.len());
        let mut all = vec![ChessBoard::default(); total_recs];
        let mut offset = 0usize;
        for inp in inputs {
            let mut f = File::open(inp).map_err(|e| e.to_string())?;
            let bytes = fs::metadata(inp).map_err(|e| e.to_string())?.len() as usize;
            let count = bytes / REC_BYTES;
            let dst = unsafe {
                std::slice::from_raw_parts_mut(all[offset..].as_mut_ptr().cast::<u8>(), bytes)
            };
            f.read_exact(dst).map_err(|e| e.to_string())?;
            offset += count;
        }
        let mut rng = if seed == 0 {
            XorShift64::from_clock()
        } else {
            XorShift64::new(seed)
        };
        for i in (1..all.len()).rev() {
            let j = rng.next_usize(i + 1);
            all.swap(i, j);
        }
        let mut w = BufWriter::with_capacity(1024 * 1024, File::create(out_path).map_err(|e| e.to_string())?);
        let raw = unsafe {
            std::slice::from_raw_parts(all.as_ptr().cast::<u8>(), all.len() * REC_BYTES)
        };
        w.write_all(raw).map_err(|e| e.to_string())?;
        w.flush().map_err(|e| e.to_string())?;
        hasher.update(raw);
    } else {
        let mut w = BufWriter::with_capacity(1024 * 1024, File::create(out_path).map_err(|e| e.to_string())?);
        let mut buf = vec![0u8; 1024 * 1024];
        for inp in inputs {
            let mut r = BufReader::with_capacity(1024 * 1024, File::open(inp).map_err(|e| e.to_string())?);
            loop {
                let n = r.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                w.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                hasher.update(&buf[..n]);
            }
        }
        w.flush().map_err(|e| e.to_string())?;
    }

    let sha256: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    println!(
        "Merged {} file(s) -> {} ({total_recs} records, shuffled={shuffle}, sha256={sha256})",
        inputs.len(),
        out_path.display()
    );
    Ok(())
}

pub fn run_perft_selftest() -> Result<(), String> {
    let cases = [
        ("startpos-d4", "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1", false, 4, 197_281u64),
        ("kiwipete-d3", "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1", false, 3, 97_862u64),
        ("pos3-ep-d4", "8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1", false, 4, 43_238u64),
        ("pos4-promo-d3", "r3k2r/Pppp1ppp/1b3nbN/nP6/BBP1P3/q4N2/Pp1P2PP/R2Q1RK1 w kq - 0 1", false, 3, 9_467u64),
        ("c960-sp-0", "bqnb1rkr/pp3ppp/3ppn2/2p5/5P2/P2P4/NPP1P1PP/BQ1RKB1R w HF - 0 1", true, 4, 329_177u64),
        ("c960-rook-edge", "r2k3r/pp1ppppp/2n2n2/2p5/2P5/2N2N2/PP1PPPPP/R2K3R w AHah - 0 1", true, 4, 1_130_116u64),
        ("c960-swap-kr", "7k/8/8/8/8/8/8/2RKR3 w CE - 0 1", true, 4, 7_922u64),
        ("c960-pinned-rook-q", "7k/8/8/8/8/8/8/rRK2R2 w BF - 0 1", true, 4, 45_930u64),
        ("c960-k-on-c1-r-b1", "7k/8/8/8/8/8/8/1RK1R3 w BE - 0 1", true, 4, 8_593u64),
    ];

    for (name, fen, c960, depth, expected) in cases {
        let t0 = Instant::now();
        let b = Board::from_fen(fen, c960)?;
        let got = perft(&b, depth);
        let ms = t0.elapsed().as_millis();
        if got != expected {
            return Err(format!("FAIL {name}: got {got}, expected {expected}"));
        }
        println!("[PASS] {name:20} d={depth} nodes={got:10} ({ms} ms)");
    }

    // bulletformat 32-byte round-trip check
    let mut b = Board::startpos();
    let rec_w = b.to_bulletformat(42, 1.0).ok_or("bulletformat white failed")?;
    let e4 = b.uci_to_move("e2e4").ok_or("e2e4 invalid")?;
    b.make_move(e4);
    let rec_b = b.to_bulletformat(50, 1.0).ok_or("bulletformat black failed")?;
    if rec_w.score() != 42 || rec_w.result() != 1.0 || rec_b.score() != -50 || rec_b.result() != 0.0 {
        return Err("bulletformat STM round-trip check failed".to_string());
    }
    println!("[PASS] bulletformat 32-byte round-trip (W/B POV exact)");
    println!("ALL PERFT & FORMAT SELFTESTS PASSED");
    Ok(())
}
