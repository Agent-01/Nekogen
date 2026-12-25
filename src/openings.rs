use crate::chess::{dfrc_fen, frc_fen, Board, PieceType, XorShift64, STARTPOS_FEN};
use crate::config::Variant;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone)]
pub struct Opening {
    pub fen: String,
    pub chess960: bool,
}

pub struct OpeningSource {
    variant: Variant,
    books: Vec<Opening>,
    sequential: bool,
    cursor: AtomicUsize,
}

impl OpeningSource {
    pub fn new(variant: Variant, book_path: Option<&str>, book_order: &str) -> Result<Self, String> {
        let sequential = book_order.trim().eq_ignore_ascii_case("sequential");
        let books = if variant == Variant::Book {
            let p = book_path.ok_or("variant = 'book' requires book_path")?;
            let loaded = load_openings_file(Path::new(p))?;
            if loaded.is_empty() {
                return Err(format!("No valid openings found in '{p}'"));
            }
            loaded
        } else {
            Vec::new()
        };
        Ok(Self {
            variant,
            books,
            sequential,
            cursor: AtomicUsize::new(0),
        })
    }

    pub fn book_len(&self) -> usize {
        self.books.len()
    }

    pub fn next_opening(&self, rng: &mut XorShift64) -> Opening {
        match self.variant {
            Variant::Standard => Opening {
                fen: STARTPOS_FEN.to_string(),
                chess960: false,
            },
            Variant::Frc => {
                let idx = rng.next_usize(960) as u16;
                Opening {
                    fen: frc_fen(idx),
                    chess960: true,
                }
            }
            Variant::Dfrc => {
                let w = rng.next_usize(960) as u16;
                let b = rng.next_usize(960) as u16;
                Opening {
                    fen: dfrc_fen(w, b),
                    chess960: true,
                }
            }
            Variant::Book => {
                let idx = if self.sequential {
                    self.cursor.fetch_add(1, Ordering::Relaxed) % self.books.len()
                } else {
                    rng.next_usize(self.books.len())
                };
                self.books[idx].clone()
            }
        }
    }
}

pub fn load_openings_file(path: &Path) -> Result<Vec<Opening>, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read opening book '{}': {e}", path.display()))?;
    let is_pgn = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("pgn"))
        .unwrap_or(false)
        || text.contains("[Event ");

    if is_pgn {
        Ok(parse_pgn_openings(&text))
    } else {
        Ok(parse_epd_fen_openings(&text))
    }
}

fn parse_epd_fen_openings(text: &str) -> Vec<Opening> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        // Strip EPD operations after ';' or 6 fields
        let clean = line.split(';').next().unwrap_or(line).trim();
        let fields: Vec<&str> = clean.split_whitespace().collect();
        if fields.len() < 4 {
            continue;
        }
        let fen = if fields.len() >= 6 {
            fields[..6].join(" ")
        } else {
            format!("{} 0 1", fields[..4].join(" "))
        };
        let chess960 = fields[2]
            .chars()
            .any(|c| matches!(c, 'A'..='H' | 'a'..='h') && !matches!(c, 'K' | 'Q' | 'k' | 'q'));
        if Board::from_fen(&fen, chess960).is_ok() {
            out.push(Opening { fen, chess960 });
        }
    }
    out
}

fn parse_pgn_openings(text: &str) -> Vec<Opening> {
    let mut out = Vec::new();
    let mut start_fen = STARTPOS_FEN.to_string();
    let mut chess960 = false;
    let mut moves_buf = String::new();
    let mut in_moves = false;

    let flush = |fen: &str, c960: bool, mbuf: &str, out: &mut Vec<Opening>| {
        if mbuf.trim().is_empty() {
            return;
        }
        let Ok(mut board) = Board::from_fen(fen, c960) else {
            return;
        };
        // Remove {...} comments and (...) variations
        let mut stripped = String::with_capacity(mbuf.len());
        let mut brace = 0i32;
        let mut paren = 0i32;
        for ch in mbuf.chars() {
            match ch {
                '{' => brace += 1,
                '}' => brace = (brace - 1).max(0),
                '(' if brace == 0 => paren += 1,
                ')' if brace == 0 => paren = (paren - 1).max(0),
                _ if brace == 0 && paren == 0 => stripped.push(ch),
                _ => {}
            }
        }
        let mut applied = 0;
        for tok in stripped.split_whitespace() {
            if tok.ends_with('.') || tok.starts_with('$') {
                continue;
            }
            if matches!(tok, "1-0" | "0-1" | "1/2-1/2" | "*") {
                break;
            }
            // Handle "1.e4" without space
            let san = tok.rsplit('.').next().unwrap_or(tok);
            if san.is_empty() {
                continue;
            }
            if let Some(m) = parse_san(&board, san) {
                board.make_move(m);
                applied += 1;
            } else {
                break;
            }
        }
        if applied > 0 {
            out.push(Opening {
                fen: board.to_fen(),
                chess960: c960,
            });
        }
    };

    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            if in_moves {
                flush(&start_fen, chess960, &moves_buf, &mut out);
                moves_buf.clear();
                start_fen = STARTPOS_FEN.to_string();
                chess960 = false;
                in_moves = false;
            }
            if let Some(rest) = line.strip_prefix("[FEN \"") {
                if let Some(val) = rest.strip_suffix("\"]") {
                    start_fen = val.to_string();
                }
            } else if let Some(rest) = line.strip_prefix("[Variant \"") {
                if rest.to_ascii_lowercase().contains("960")
                    || rest.to_ascii_lowercase().contains("fischer")
                {
                    chess960 = true;
                }
            }
        } else if !line.is_empty() {
            in_moves = true;
            moves_buf.push(' ');
            moves_buf.push_str(line);
        } else if in_moves && !moves_buf.trim().is_empty() {
            flush(&start_fen, chess960, &moves_buf, &mut out);
            moves_buf.clear();
            start_fen = STARTPOS_FEN.to_string();
            chess960 = false;
            in_moves = false;
        }
    }
    if in_moves {
        flush(&start_fen, chess960, &moves_buf, &mut out);
    }
    out
}

pub fn parse_san(board: &Board, raw: &str) -> Option<crate::chess::Move> {
    let s = raw.trim().trim_end_matches(|c| matches!(c, '+' | '#' | '!' | '?'));
    let legal = board.generate_legal();

    if s == "O-O" || s == "0-0" {
        return legal
            .into_iter()
            .find(|m| m.kind == crate::chess::MoveKind::Castle && m.to > m.from);
    }
    if s == "O-O-O" || s == "0-0-0" {
        return legal
            .into_iter()
            .find(|m| m.kind == crate::chess::MoveKind::Castle && m.to < m.from);
    }

    let (main, promo) = match s.split_once('=') {
        Some((m, p)) => (m, p.chars().next().and_then(PieceType::from_char)),
        None => (s, None),
    };
    let main = main.replace('x', "");
    if main.len() < 2 {
        return None;
    }

    let bytes = main.as_bytes();
    let dst_f = bytes[bytes.len() - 2].checked_sub(b'a')?;
    let dst_r = bytes[bytes.len() - 1].checked_sub(b'1')?;
    if dst_f >= 8 || dst_r >= 8 {
        return None;
    }
    let dst = (dst_r << 3) | dst_f;

    let prefix = &bytes[..bytes.len() - 2];
    let (pt, disamb) = if !prefix.is_empty() && matches!(prefix[0], b'N' | b'B' | b'R' | b'Q' | b'K') {
        (PieceType::from_char(prefix[0] as char)?, &prefix[1..])
    } else {
        (PieceType::Pawn, prefix)
    };

    let mut file_hint: Option<u8> = None;
    let mut rank_hint: Option<u8> = None;
    for &b in disamb {
        if (b'a'..=b'h').contains(&b) {
            file_hint = Some(b - b'a');
        } else if (b'1'..=b'8').contains(&b) {
            rank_hint = Some(b - b'1');
        }
    }

    legal.into_iter().find(|m| {
        if m.to != dst || m.promo_pt() != promo {
            return false;
        }
        let Some((_, mpt)) = board.mailbox[m.from as usize] else {
            return false;
        };
        if mpt != pt {
            return false;
        }
        if let Some(fh) = file_hint {
            if (m.from & 7) != fh {
                return false;
            }
        }
        if let Some(rh) = rank_hint {
            if (m.from >> 3) != rh {
                return false;
            }
        }
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_pgn_openings() {
        let pgn = r#"
[Event "Test"]
1. e4 e5 2. Nf3 Nc6 3. Bb5 a6 *

[Event "Test 2"]
1. d4 {comment} d5 2. c4 (2. Nf3 Nf6) e6 1/2-1/2
"#;
        let ops = parse_pgn_openings(pgn);
        assert_eq!(ops.len(), 2);
        assert!(ops[0].fen.contains("w KQkq - 0 4"), "got {}", ops[0].fen);
        assert!(ops[1].fen.contains("w KQkq - 0 3"));
    }

    #[test]
    fn test_parse_epd_openings() {
        let epd = "# comment\nrnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq -; id \"e4\";\n";
        let ops = parse_epd_fen_openings(epd);
        assert_eq!(ops.len(), 1);
        assert_eq!(
            ops[0].fen,
            "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1"
        );
    }
}
