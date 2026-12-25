use crate::config::{EngineConfig, SearchLimit};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct SearchOutput {
    pub best_move: String,
    pub score_cp: i32,
    pub is_mate: bool,
    pub depth: u32,
    pub nodes: u64,
    pub aborted: bool,
}

#[allow(dead_code)]
pub struct UciEngine {
    pub name: String,
    pub path: String,
    pub args: Vec<String>,
    pub uci_options: BTreeMap<String, String>,
    pub chess960: bool,
    pub startup_timeout: Duration,
    pub move_timeout: Duration,
    pub score_scale: f64,
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
    _stdout_thread: JoinHandle<()>,
    _stderr_thread: JoinHandle<()>,
}

impl UciEngine {
    pub fn spawn(cfg: &EngineConfig, chess960: bool) -> Result<Self, String> {
        let mut cmd = Command::new(&cfg.path);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn engine '{}' ({}): {e}", cfg.name, cfg.path))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("Engine '{}' missing stdin pipe", cfg.name))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("Engine '{}' missing stdout pipe", cfg.name))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| format!("Engine '{}' missing stderr pipe", cfg.name))?;

        let (tx, rx) = mpsc::channel::<String>();
        let stdout_thread = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        // Always drain stderr so chatty engines (e.g. LCZero) never deadlock on a full pipe!
        let stderr_thread = thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines() {
                if line.is_err() {
                    break;
                }
            }
        });

        let mut eng = Self {
            name: cfg.name.clone(),
            path: cfg.path.clone(),
            args: cfg.args.clone(),
            uci_options: cfg.uci_options.clone(),
            chess960,
            startup_timeout: Duration::from_secs(cfg.startup_timeout_secs.max(5)),
            move_timeout: Duration::from_secs(cfg.move_timeout_secs.max(5)),
            score_scale: cfg.score_scale,
            child,
            stdin,
            rx,
            _stdout_thread: stdout_thread,
            _stderr_thread: stderr_thread,
        };

        eng.handshake()?;
        Ok(eng)
    }

    fn send(&mut self, cmd: &str) -> Result<(), String> {
        self.stdin
            .write_all(cmd.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("Failed writing '{cmd}' to '{}': {e}", self.name))
    }

    fn wait_for<F>(&mut self, timeout: Duration, mut pred: F) -> Result<String, String>
    where
        F: FnMut(&str) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(format!("Timed out waiting for engine '{}'", self.name));
            }
            match self.rx.recv_timeout(deadline - now) {
                Ok(line) => {
                    let trimmed = line.trim();
                    if pred(trimmed) {
                        return Ok(trimmed.to_string());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("Timed out waiting for engine '{}'", self.name));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!("Engine '{}' terminated unexpectedly", self.name));
                }
            }
        }
    }

    fn handshake(&mut self) -> Result<(), String> {
        self.send("uci")?;
        self.wait_for(self.startup_timeout, |l| l == "uciok")?;

        // Apply configured options (skip UCI_Chess960 if we override it below)
        let opts: Vec<(String, String)> = self
            .uci_options
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in opts {
            if k.eq_ignore_ascii_case("UCI_Chess960") {
                continue;
            }
            self.send(&format!("setoption name {k} value {v}"))?;
        }
        self.send(&format!(
            "setoption name UCI_Chess960 value {}",
            if self.chess960 { "true" } else { "false" }
        ))?;

        self.send("isready")?;
        self.wait_for(self.startup_timeout, |l| l == "readyok")?;
        Ok(())
    }

    pub fn new_game(&mut self) -> Result<(), String> {
        self.send("ucinewgame")?;
        self.send("isready")?;
        self.wait_for(self.startup_timeout, |l| l == "readyok")?;
        Ok(())
    }

    pub fn search(
        &mut self,
        start_fen: &str,
        uci_moves: &[String],
        limit: &SearchLimit,
        clock_white_ms: u64,
        clock_black_ms: u64,
        inc_ms: u64,
        stop_flag: &AtomicBool,
    ) -> Result<SearchOutput, String> {
        let mut pos_cmd = if start_fen == crate::chess::STARTPOS_FEN && !self.chess960 {
            "position startpos".to_string()
        } else {
            format!("position fen {start_fen}")
        };
        if !uci_moves.is_empty() {
            pos_cmd.push_str(" moves ");
            pos_cmd.push_str(&uci_moves.join(" "));
        }
        self.send(&pos_cmd)?;

        let go_cmd = match *limit {
            SearchLimit::Nodes(n) => format!("go nodes {n}"),
            SearchLimit::Depth(d) => format!("go depth {d}"),
            SearchLimit::MovetimeMs(ms) => format!("go movetime {ms}"),
            SearchLimit::Clock { .. } => format!(
                "go wtime {} btime {} winc {inc_ms} binc {inc_ms}",
                clock_white_ms.max(1),
                clock_black_ms.max(1)
            ),
        };
        self.send(&go_cmd)?;

        let mut score_cp = 0i32;
        let mut is_mate = false;
        let mut depth = 0u32;
        let mut nodes = 0u64;
        let mut sent_stop = false;
        let mut deadline = Instant::now() + self.move_timeout;

        loop {
            if stop_flag.load(Ordering::Relaxed) && !sent_stop {
                let _ = self.send("stop");
                sent_stop = true;
                deadline = Instant::now() + Duration::from_secs(3);
            }
            let now = Instant::now();
            if now >= deadline {
                if !sent_stop {
                    let _ = self.send("stop");
                    sent_stop = true;
                    deadline = Instant::now() + Duration::from_secs(2);
                    continue;
                }
                return Err(format!("Engine '{}' timed out during search", self.name));
            }
            let poll = Duration::from_millis(50).min(deadline - now);
            match self.rx.recv_timeout(poll) {
                Ok(line) => {
                    let s = line.trim();
                    if s.starts_with("info ") {
                        parse_info_line(s, &mut score_cp, &mut is_mate, &mut depth, &mut nodes);
                    } else if let Some(rest) = s.strip_prefix("bestmove ") {
                        let bm = rest.split_whitespace().next().unwrap_or("0000").to_string();
                        let scaled = if is_mate {
                            score_cp
                        } else {
                            (score_cp as f64 * self.score_scale).round() as i32
                        };
                        return Ok(SearchOutput {
                            best_move: bm,
                            score_cp: scaled,
                            is_mate,
                            depth,
                            nodes,
                            aborted: sent_stop,
                        });
                    }
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!("Engine '{}' disconnected during search", self.name));
                }
            }
        }
    }
}

fn parse_info_line(
    line: &str,
    score_cp: &mut i32,
    is_mate: &mut bool,
    depth: &mut u32,
    nodes: &mut u64,
) {
    let mut toks = line.split_whitespace();
    while let Some(tok) = toks.next() {
        match tok {
            "depth" => {
                if let Some(v) = toks.next().and_then(|s| s.parse::<u32>().ok()) {
                    *depth = v;
                }
            }
            "nodes" => {
                if let Some(v) = toks.next().and_then(|s| s.parse::<u64>().ok()) {
                    *nodes = v;
                }
            }
            "score" => {
                if let Some(kind) = toks.next() {
                    if let Some(val) = toks.next().and_then(|s| s.parse::<i32>().ok()) {
                        match kind {
                            "cp" => {
                                *score_cp = val;
                                *is_mate = false;
                            }
                            "mate" => {
                                *is_mate = true;
                                *score_cp = if val > 0 {
                                    30_000 - val.min(1000)
                                } else {
                                    -30_000 - val.max(-1000)
                                };
                            }
                            _ => {}
                        }
                    }
                }
            }
            "lowerbound" | "upperbound" => {}
            _ => {}
        }
    }
}

impl Drop for UciEngine {
    fn drop(&mut self) {
        let _ = self.send("quit");
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(250) {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
