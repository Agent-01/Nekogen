use crate::chess::{perft, Board, XorShift64};
use bulletformat::{BulletFormat, ChessBoard};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const REC_BYTES: usize = std::mem::size_of::<ChessBoard>();
const DEFAULT_MAX_BUCKETS: usize = 256;

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(base_dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(base_dir)
            .map_err(|e| format!("Failed creating temp base dir '{}': {e}", base_dir.display()))?;
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for attempt in 0u32..1000 {
            let candidate = base_dir.join(format!(".nekogen_merge_tmp_{pid}_{nanos}_{attempt}"));
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "Failed creating temp dir '{}': {e}",
                        candidate.display()
                    ));
                }
            }
        }
        Err("Failed creating unique temporary directory for merge".to_string())
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn canonicalize_output(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        return fs::canonicalize(path)
            .map_err(|e| format!("Failed resolving output path '{}': {e}", path.display()));
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("Invalid output file path '{}'", path.display()))?;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let canon_parent = fs::canonicalize(parent)
        .map_err(|e| format!("Failed resolving output directory '{}': {e}", parent.display()))?;
    Ok(canon_parent.join(file_name))
}

fn read_aligned_chunk(reader: &mut BufReader<File>, buf: &mut [u8]) -> Result<usize, String> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("Read error: {e}")),
        }
    }
    if filled % REC_BYTES != 0 {
        return Err(format!(
            "Unexpected truncated record while reading ({filled} bytes not divisible by {REC_BYTES})"
        ));
    }
    Ok(filled)
}

fn round_down_rec(bytes: u64) -> usize {
    let aligned = (bytes / REC_BYTES as u64) * REC_BYTES as u64;
    (aligned as usize).max(REC_BYTES)
}

fn shuffle_and_write_files(
    inputs: &[PathBuf],
    total_bytes: u64,
    out: &mut BufWriter<File>,
    hasher: &mut Sha256,
    rng: &mut XorShift64,
    delete_inputs_after: bool,
) -> Result<(), String> {
    let count = (total_bytes / REC_BYTES as u64) as usize;
    let mut all = vec![ChessBoard::default(); count];
    let mut offset = 0usize;
    for inp in inputs {
        let mut f = File::open(inp)
            .map_err(|e| format!("Failed opening '{}': {e}", inp.display()))?;
        let bytes = fs::metadata(inp)
            .map_err(|e| format!("Failed reading '{}': {e}", inp.display()))?
            .len();
        if bytes % REC_BYTES as u64 != 0 {
            return Err(format!(
                "Input '{}' is misaligned ({bytes} bytes not divisible by {REC_BYTES})",
                inp.display()
            ));
        }
        let n = (bytes / REC_BYTES as u64) as usize;
        if n > 0 {
            let dst = unsafe {
                std::slice::from_raw_parts_mut(
                    all[offset..].as_mut_ptr().cast::<u8>(),
                    bytes as usize,
                )
            };
            f.read_exact(dst)
                .map_err(|e| format!("Failed reading '{}': {e}", inp.display()))?;
            offset += n;
        }
    }
    debug_assert_eq!(offset, count);

    for i in (1..all.len()).rev() {
        let j = rng.next_usize(i + 1);
        all.swap(i, j);
    }

    let raw = unsafe {
        std::slice::from_raw_parts(all.as_ptr().cast::<u8>(), all.len() * REC_BYTES)
    };
    out.write_all(raw)
        .map_err(|e| format!("Failed writing shuffled output: {e}"))?;
    hasher.update(raw);

    if delete_inputs_after {
        for inp in inputs {
            let _ = fs::remove_file(inp);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn external_shuffle_into(
    inputs: &[PathBuf],
    out: &mut BufWriter<File>,
    hasher: &mut Sha256,
    rng: &mut XorShift64,
    mem_budget_bytes: u64,
    max_buckets: usize,
    tmp_root: &Path,
    depth: usize,
    delete_inputs_after: bool,
) -> Result<(), String> {
    let mut total_bytes = 0u64;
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
        total_bytes = total_bytes
            .checked_add(sz)
            .ok_or_else(|| "Total dataset size overflows u64".to_string())?;
    }
    if total_bytes == 0 {
        if delete_inputs_after {
            for inp in inputs {
                let _ = fs::remove_file(inp);
            }
        }
        return Ok(());
    }

    if total_bytes <= mem_budget_bytes {
        return shuffle_and_write_files(inputs, total_bytes, out, hasher, rng, delete_inputs_after);
    }

    let target = (mem_budget_bytes * 3 / 4).max(REC_BYTES as u64);
    let num_buckets = ((total_bytes + target - 1) / target)
        .clamp(2, max_buckets.max(2) as u64) as usize;
    let buf_cap = round_down_rec(
        (mem_budget_bytes / 4 / num_buckets as u64)
            .clamp(8 * 1024, 1024 * 1024),
    );
    let read_cap = round_down_rec(
        (mem_budget_bytes / 8).clamp(64 * 1024, 4 * 1024 * 1024),
    );

    if depth == 0 {
        println!(
            "External shuffle: {} records ({:.2} MB) across {num_buckets} temp buckets (RAM budget: {:.2} MB)...",
            total_bytes / REC_BYTES as u64,
            total_bytes as f64 / (1024.0 * 1024.0),
            mem_budget_bytes as f64 / (1024.0 * 1024.0)
        );
    }

    let nonce = rng.next_u64();
    let mut bucket_paths = Vec::with_capacity(num_buckets);
    let mut bucket_writers = Vec::with_capacity(num_buckets);
    for b in 0..num_buckets {
        let bp = tmp_root.join(format!("d{depth}_b{b}_{nonce:016x}.tmp"));
        let f = File::create(&bp)
            .map_err(|e| format!("Failed creating temp bucket '{}': {e}", bp.display()))?;
        bucket_writers.push(BufWriter::with_capacity(buf_cap, f));
        bucket_paths.push(bp);
    }

    // Pass 1: scatter every record independently & uniformly into K buckets.
    // Combining uniform bucket assignment with independent Fisher-Yates inside each
    // bucket produces an exact uniform global random permutation in bounded RAM.
    let mut read_buf = vec![0u8; read_cap];
    for inp in inputs {
        let f = File::open(inp)
            .map_err(|e| format!("Failed opening '{}': {e}", inp.display()))?;
        let mut r = BufReader::with_capacity(read_cap, f);
        loop {
            let n = read_aligned_chunk(&mut r, &mut read_buf)?;
            if n == 0 {
                break;
            }
            for rec in read_buf[..n].chunks_exact(REC_BYTES) {
                let b = rng.next_usize(num_buckets);
                bucket_writers[b]
                    .write_all(rec)
                    .map_err(|e| format!("Failed writing temp bucket {b}: {e}"))?;
            }
        }
    }

    // Flush and close every Pass-1 writer before opening Pass-2 files (Windows locks & FD limit).
    for (b, mut w) in bucket_writers.into_iter().enumerate() {
        w.flush()
            .map_err(|e| format!("Failed flushing temp bucket {b}: {e}"))?;
    }

    if delete_inputs_after {
        for inp in inputs {
            let _ = fs::remove_file(inp);
        }
    }

    // Pass 2: shuffle each bucket in RAM (or split recursively if still > mem_budget_bytes).
    for bp in bucket_paths {
        external_shuffle_into(
            &[bp],
            out,
            hasher,
            rng,
            mem_budget_bytes,
            max_buckets,
            tmp_root,
            depth + 1,
            true,
        )?;
    }
    Ok(())
}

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

pub fn merge_data(
    out_path: &Path,
    inputs: &[PathBuf],
    shuffle: bool,
    seed: u64,
    mem_mb: usize,
    temp_dir: Option<&Path>,
) -> Result<(), String> {
    if mem_mb == 0 {
        return Err("--mem-mb must be at least 1".to_string());
    }
    let mem_budget_bytes = (mem_mb as u64).saturating_mul(1024 * 1024);
    merge_data_impl(
        out_path,
        inputs,
        shuffle,
        seed,
        mem_budget_bytes,
        DEFAULT_MAX_BUCKETS,
        temp_dir,
    )
}

fn merge_data_impl(
    out_path: &Path,
    inputs: &[PathBuf],
    shuffle: bool,
    seed: u64,
    mem_budget_bytes: u64,
    max_buckets: usize,
    temp_dir: Option<&Path>,
) -> Result<(), String> {
    if inputs.is_empty() {
        return Err("Provide at least one input .data file".to_string());
    }
    let mem_budget_bytes = mem_budget_bytes.max((64 * REC_BYTES) as u64);

    let mut total_bytes = 0u64;
    let mut canon_inputs = Vec::with_capacity(inputs.len());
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
        total_bytes = total_bytes
            .checked_add(sz)
            .ok_or_else(|| "Total dataset size overflows u64".to_string())?;
        let canon = fs::canonicalize(inp)
            .map_err(|e| format!("Failed resolving input path '{}': {e}", inp.display()))?;
        canon_inputs.push(canon);
    }
    let total_recs = total_bytes / REC_BYTES as u64;

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let canon_out = canonicalize_output(out_path)?;
    if canon_inputs.iter().any(|p| p == &canon_out) {
        return Err(format!(
            "Output file '{}' must not be the same as any input file",
            out_path.display()
        ));
    }

    let mut hasher = Sha256::new();
    let io_cap = round_down_rec((mem_budget_bytes / 8).clamp(64 * 1024, 4 * 1024 * 1024));
    let mut w = BufWriter::with_capacity(
        io_cap,
        File::create(out_path).map_err(|e| format!("Failed creating '{}': {e}", out_path.display()))?,
    );

    if total_recs == 0 {
        w.flush().map_err(|e| e.to_string())?;
        let _ = w.get_ref().sync_data();
    } else if shuffle {
        let mut rng = if seed == 0 {
            XorShift64::from_clock()
        } else {
            XorShift64::new(seed)
        };
        if total_bytes <= mem_budget_bytes {
            println!(
                "Shuffling {total_recs} record(s) ({:.2} MB) in memory...",
                total_bytes as f64 / (1024.0 * 1024.0)
            );
            shuffle_and_write_files(inputs, total_bytes, &mut w, &mut hasher, &mut rng, false)?;
        } else {
            let base_tmp = match temp_dir {
                Some(td) => td,
                None => match out_path.parent() {
                    Some(p) if !p.as_os_str().is_empty() => p,
                    _ => Path::new("."),
                },
            };
            let tmp_guard = TempDirGuard::create(base_tmp)?;
            external_shuffle_into(
                inputs,
                &mut w,
                &mut hasher,
                &mut rng,
                mem_budget_bytes,
                max_buckets,
                &tmp_guard.path,
                0,
                false,
            )?;
        }
        w.flush().map_err(|e| e.to_string())?;
        let _ = w.get_ref().sync_data();
    } else {
        let mut buf = vec![0u8; io_cap];
        for inp in inputs {
            let mut r = BufReader::with_capacity(
                io_cap,
                File::open(inp).map_err(|e| format!("Failed opening '{}': {e}", inp.display()))?,
            );
            loop {
                let n = read_aligned_chunk(&mut r, &mut buf)?;
                if n == 0 {
                    break;
                }
                w.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                hasher.update(&buf[..n]);
            }
        }
        w.flush().map_err(|e| e.to_string())?;
        let _ = w.get_ref().sync_data();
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_rec(id: u64) -> ChessBoard {
        let wk = (id % 64) as u32;
        let bk = ((id / 64 + 17) % 64) as u32;
        let bk = if bk == wk { (bk + 1) % 64 } else { bk };
        let w_bb = 1u64 << wk;
        let b_bb = 1u64 << bk;
        let mut bb = [0u64; 8];
        bb[0] = w_bb;
        bb[1] = b_bb;
        bb[7] = w_bb | b_bb;
        let score = ((id % 2001) as i16) - 1000;
        let res = match id % 3 {
            0 => 0.0,
            1 => 0.5,
            _ => 1.0,
        };
        ChessBoard::from_raw(bb, (id & 1) as usize, score, res).expect("valid synthetic record")
    }

    fn write_recs(path: &Path, recs: &[ChessBoard]) {
        let raw = unsafe {
            std::slice::from_raw_parts(recs.as_ptr().cast::<u8>(), recs.len() * REC_BYTES)
        };
        fs::write(path, raw).expect("write synthetic .data");
    }

    fn read_raw_recs(path: &Path) -> Vec<[u8; REC_BYTES]> {
        let bytes = fs::read(path).expect("read .data");
        assert_eq!(bytes.len() % REC_BYTES, 0);
        bytes
            .chunks_exact(REC_BYTES)
            .map(|c| {
                let mut arr = [0u8; REC_BYTES];
                arr.copy_from_slice(c);
                arr
            })
            .collect()
    }

    fn sorted_recs(mut recs: Vec<[u8; REC_BYTES]>) -> Vec<[u8; REC_BYTES]> {
        recs.sort_unstable();
        recs
    }

    fn test_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("nekogen_test_{name}_{}_{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn assert_no_tmp_leftovers(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            assert!(
                !name.starts_with(".nekogen_merge_tmp_"),
                "leftover temp dir found: {name}"
            );
        }
    }

    #[test]
    fn test_merge_streaming_concat() {
        let dir = test_dir("concat");
        let a = dir.join("a.data");
        let b = dir.join("b.data");
        let out = dir.join("out.data");
        let ra: Vec<_> = (0..120).map(make_rec).collect();
        let rb: Vec<_> = (120..250).map(make_rec).collect();
        write_recs(&a, &ra);
        write_recs(&b, &rb);

        merge_data_impl(&out, &[a.clone(), b.clone()], false, 0, 64 * 1024, 256, None).unwrap();
        let mut expected = read_raw_recs(&a);
        expected.extend(read_raw_recs(&b));
        assert_eq!(read_raw_recs(&out), expected);
        assert_no_tmp_leftovers(&dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_merge_in_memory_shuffle() {
        let dir = test_dir("inmem");
        let a = dir.join("a.data");
        let b = dir.join("b.data");
        let o1 = dir.join("o1.data");
        let o2 = dir.join("o2.data");
        let ra: Vec<_> = (0..250).map(make_rec).collect();
        let rb: Vec<_> = (250..500).map(make_rec).collect();
        write_recs(&a, &ra);
        write_recs(&b, &rb);

        merge_data_impl(&o1, &[a.clone(), b.clone()], true, 42, 1024 * 1024, 256, None).unwrap();
        merge_data_impl(&o2, &[a.clone(), b.clone()], true, 42, 1024 * 1024, 256, None).unwrap();

        let mut expected = read_raw_recs(&a);
        expected.extend(read_raw_recs(&b));
        let got1 = read_raw_recs(&o1);
        let got2 = read_raw_recs(&o2);
        assert_eq!(got1, got2);
        assert_ne!(got1, expected);
        assert_eq!(sorted_recs(got1), sorted_recs(expected));
        assert_no_tmp_leftovers(&dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_merge_external_bucket_shuffle() {
        let dir = test_dir("ext");
        let a = dir.join("a.data");
        let b = dir.join("b.data");
        let c = dir.join("c.data");
        let o1 = dir.join("o1.data");
        let o2 = dir.join("o2.data");
        let ra: Vec<_> = (0..700).map(make_rec).collect();
        let rb: Vec<_> = (700..1400).map(make_rec).collect();
        let rc: Vec<_> = (1400..2000).map(make_rec).collect();
        write_recs(&a, &ra);
        write_recs(&b, &rb);
        write_recs(&c, &rc);

        // 2000 * 32 = 64 KB total with 8 KB budget -> multi-bucket external shuffle
        let inputs = [a.clone(), b.clone(), c.clone()];
        merge_data_impl(&o1, &inputs, true, 1337, 8 * 1024, 256, Some(&dir)).unwrap();
        merge_data_impl(&o2, &inputs, true, 1337, 8 * 1024, 256, Some(&dir)).unwrap();

        let mut expected = read_raw_recs(&a);
        expected.extend(read_raw_recs(&b));
        expected.extend(read_raw_recs(&c));
        let got1 = read_raw_recs(&o1);
        let got2 = read_raw_recs(&o2);
        assert_eq!(got1.len(), 2000);
        assert_eq!(got1, got2);
        assert_ne!(got1, expected);
        assert_eq!(sorted_recs(got1), sorted_recs(expected));
        assert_no_tmp_leftovers(&dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_merge_recursive_external_shuffle() {
        let dir = test_dir("rec");
        let a = dir.join("a.data");
        let b = dir.join("b.data");
        let out = dir.join("out.data");
        let ra: Vec<_> = (0..1000).map(make_rec).collect();
        let rb: Vec<_> = (1000..2000).map(make_rec).collect();
        write_recs(&a, &ra);
        write_recs(&b, &rb);

        // 64 KB total, 4 KB budget, max_buckets=4 -> forces recursive multi-level splits
        merge_data_impl(&out, &[a.clone(), b.clone()], true, 99, 4 * 1024, 4, Some(&dir)).unwrap();

        let mut expected = read_raw_recs(&a);
        expected.extend(read_raw_recs(&b));
        let got = read_raw_recs(&out);
        assert_eq!(got.len(), 2000);
        assert_ne!(got, expected);
        assert_eq!(sorted_recs(got), sorted_recs(expected));
        assert_no_tmp_leftovers(&dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_merge_rejects_output_colliding_with_input() {
        let dir = test_dir("collide");
        let a = dir.join("a.data");
        let b = dir.join("b.data");
        let ra: Vec<_> = (0..10).map(make_rec).collect();
        let rb: Vec<_> = (10..20).map(make_rec).collect();
        write_recs(&a, &ra);
        write_recs(&b, &rb);

        let before = fs::read(&a).unwrap();
        let err = merge_data_impl(&a, &[a.clone(), b], true, 1, 64 * 1024, 256, None)
            .expect_err("must reject overwriting input");
        assert!(err.contains("must not be the same"));
        assert_eq!(fs::read(&a).unwrap(), before);
        let _ = fs::remove_dir_all(&dir);
    }
}
