# Nekogen

**Nekogen** is an open-source, cross-platform, zero-dependency CLI tool for generating high-quality chess NNUE training data in [`bulletformat`](https://github.com/jw1912/bullet) (32-byte `.data` records) using any combination of UCI chess engines — including **NekoChess**, **Stockfish**, **Patricia**, **Reckless**, and **LCZero**.

Built in Rust under the **MIT license**. Prebuilt binaries target **Windows (x86_64, ARM64)**, **Linux (x86_64, ARM64)**, and **macOS (ARM64)**.

---

## Features

- **Custom thread count:** `--threads N` (or `0` to auto-use logical CPUs minus 1).
- **Flexible run length:** `--duration infinite` (default), `45s`, `30m`, `2h`, `1h30m`, `--max-games`, or `--max-positions`.
- **Stop gracefully anytime:**
  - Press **`Ctrl+C`** once to finish the current move/game safely and flush `.data` + `.meta.json` (press twice to force quit).
  - Type **`q` + Enter** (or `stop` / `quit`) in the terminal.
  - Type **`s` + Enter** anytime to print live stats.
  - Create a stop file (`--stop-file STOP`) for unattended scripts.
- **Custom engine combinations:** Self-play or multi-engine sparring with weighted matchups, automatic color-swap pairs, per-engine search limits (`nodes`, `depth`, `movetime_ms`, or `tc`), custom UCI options, and configurable label modes (`mover`, `white`, `black`, or `{ primary = "NekoChess" }`).
- **Multiple chess variants:** `standard`, `frc` (Chess960), `dfrc` (Double Chess960), and `book` (EPD/FEN/PGN opening books).
- **Clean training outputs:**
  - `output/<run_id>.data` — strictly aligned 32-byte `bulletformat::ChessBoard` records.
  - `output/<run_id>.meta.json` — run metadata, OS/arch, throughput, W/D/L, filter counts, per-matchup stats, and **SHA-256 checksum**.
  - `output/<run_id>.pgn` — optional game archive (`--pgn`).
  - `logs/nekogen_<run_id>.log` — timestamped training log.
- **Built-in dataset tools:** `inspect`, `merge [--shuffle]`, `init`, and `perft`.
- **Persistent UCI worker pool:** Engines stay loaded across games (zero respawn overhead), stderr pipes are drained to prevent deadlocks, crashed engines are recovered automatically, and zero orphan processes are left behind on exit.

---

## Quickstart

### 1. Zero-config self-play (1 command)

```bash
# Windows (PowerShell)
.\nekogen.exe run --engine .\nekochess.exe --eval-file .\nekochess.neko --threads 4 --duration 1h --variant dfrc --nodes 5000 --contributor alice

# Linux / macOS
./nekogen run --engine ./nekochess --eval-file ./nekochess.neko --threads 4 --duration 1h --variant dfrc --nodes 5000 --contributor alice
```

Press `Ctrl+C` or type `q` + Enter at any time to stop cleanly. Share the generated `.data` and `.meta.json` files from `output/` (and optionally `logs/`).

### 2. Multi-engine sparring via TOML config

Generate a starter config:

```bash
nekogen init --preset nekochess --output nekogen.toml
# or multi-engine sparring (NekoChess vs Patricia / Stockfish, primary-only labels):
nekogen init --preset multi --output sparring.toml
```

Edit engine paths and options in `sparring.toml`, then run:

```bash
nekogen run --config sparring.toml
```

You can also override config fields from the CLI:

```bash
nekogen run --config sparring.toml --threads 8 --duration 3h30m --contributor bob --pgn
```

See [examples/nekochess_selfplay.toml](examples/nekochess_selfplay.toml) and [examples/nekochess_sparring.toml](examples/nekochess_sparring.toml) for full annotated examples.

### 3. Inspect & merge contributor data

```bash
# Verify 32-byte alignment, SHA-256, W/D/L, score stats, and average piece count
nekogen inspect output/nekochess_selfplay_20261225_120000.data

# Merge multiple contributor files and shuffle into one training file
# Uses a bounded-RAM external bucket shuffle automatically when inputs exceed --mem-mb
nekogen merge merged_shuffled.data output/*.data --shuffle --mem-mb 512
# Optionally place temporary shuffle buckets on a fast SSD/scratch drive:
# nekogen merge merged_shuffled.data output/*.data --shuffle --mem-mb 512 --temp-dir /fast/tmp

# Verify built-in Standard + Chess960/DFRC move generator and bulletformat layout
nekogen perft
```

---

## Label Modes for Multi-Engine Sparring

When sparring NekoChess against stronger or differently styled engines, use `label_mode = { primary = "NekoChess" }` so training labels stay calibrated to NekoChess's evaluation scale while learning from games against diverse opponents:

```toml
[[matchups]]
white = "NekoChess"
black = "Patricia"
weight = 0.25
swap_colors = true
label_mode = { primary = "NekoChess" }
```

Available modes: `"mover"`, `"white"`, `"black"`, `{ primary = "EngineName" }`.

---

## Building From Source

Requires Rust 1.75+ (no C compiler or external chess library needed):

```bash
git clone https://github.com/nightlight-hk/Nekogen.git
cd Nekogen
cargo test --release
cargo build --release
```

Binary output: `target/release/nekogen` (`target\release\nekogen.exe` on Windows).

### Cross-platform targets
- `x86_64-pc-windows-msvc` (Windows x86_64)
- `aarch64-pc-windows-msvc` (Windows ARM64)
- `x86_64-unknown-linux-musl` (Linux x86_64 static binary)
- `aarch64-unknown-linux-musl` (Linux ARM64 static binary)
- `aarch64-apple-darwin` (macOS Apple Silicon)

---

## License

[MIT](LICENSE) © 2026 nightlight-hk
