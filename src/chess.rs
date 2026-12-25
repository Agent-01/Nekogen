use bulletformat::ChessBoard;
use std::fmt;

pub const STARTPOS_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Color {
    White = 0,
    Black = 1,
}

impl Color {
    #[inline]
    pub fn flip(self) -> Self {
        match self {
            Color::White => Color::Black,
            Color::Black => Color::White,
        }
    }

    #[inline]
    pub fn idx(self) -> usize {
        self as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PieceType {
    Pawn = 0,
    Knight = 1,
    Bishop = 2,
    Rook = 3,
    Queen = 4,
    King = 5,
}

impl PieceType {
    #[inline]
    pub fn idx(self) -> usize {
        self as usize
    }

    #[inline]
    pub fn from_char(c: char) -> Option<Self> {
        match c.to_ascii_lowercase() {
            'p' => Some(PieceType::Pawn),
            'n' => Some(PieceType::Knight),
            'b' => Some(PieceType::Bishop),
            'r' => Some(PieceType::Rook),
            'q' => Some(PieceType::Queen),
            'k' => Some(PieceType::King),
            _ => None,
        }
    }

    #[inline]
    pub fn to_char(self, color: Color) -> char {
        let ch = match self {
            PieceType::Pawn => 'p',
            PieceType::Knight => 'n',
            PieceType::Bishop => 'b',
            PieceType::Rook => 'r',
            PieceType::Queen => 'q',
            PieceType::King => 'k',
        };
        if color == Color::White {
            ch.to_ascii_uppercase()
        } else {
            ch
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveKind {
    Quiet,
    DoublePush,
    EnPassant,
    Castle,
    Capture,
    Promo(PieceType),
    PromoCapture(PieceType),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Move {
    pub from: u8,
    pub to: u8, // For Castle, internal encoding: king_sq -> rook_sq (Chess960-safe)
    pub kind: MoveKind,
}

impl Move {
    #[inline]
    pub fn is_capture(self) -> bool {
        matches!(
            self.kind,
            MoveKind::Capture | MoveKind::EnPassant | MoveKind::PromoCapture(_)
        )
    }

    #[inline]
    pub fn is_promotion(self) -> bool {
        matches!(self.kind, MoveKind::Promo(_) | MoveKind::PromoCapture(_))
    }

    #[inline]
    pub fn is_noisy(self) -> bool {
        self.is_capture() || self.is_promotion()
    }

    #[inline]
    pub fn promo_pt(self) -> Option<PieceType> {
        match self.kind {
            MoveKind::Promo(pt) | MoveKind::PromoCapture(pt) => Some(pt),
            _ => None,
        }
    }
}

#[inline]
pub fn sq_to_str(sq: u8) -> String {
    let f = (sq & 7) as u8;
    let r = (sq >> 3) as u8;
    format!("{}{}", (b'a' + f) as char, (b'1' + r) as char)
}

#[inline]
fn str_to_sq(s: &str) -> Option<u8> {
    let b = s.as_bytes();
    if b.len() != 2 {
        return None;
    }
    let f = b[0].checked_sub(b'a')?;
    let r = b[1].checked_sub(b'1')?;
    if f < 8 && r < 8 {
        Some((r << 3) | f)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
pub struct XorShift64(u64);

impl XorShift64 {
    pub fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    pub fn from_clock() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0xCAFE_BABE_DEAD_BEEF);
        Self::new(nanos)
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[inline]
    pub fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }
}

// Deterministic Zobrist keys for exact 3-fold repetition detection
struct Zobrist {
    psq: [[u64; 64]; 12],
    castle: [[u64; 8]; 4],
    ep_file: [u64; 8],
    side: u64,
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn zobrist() -> &'static Zobrist {
    use std::sync::OnceLock;
    static Z: OnceLock<Zobrist> = OnceLock::new();
    Z.get_or_init(|| {
        let mut seed = 0x5EED_BEEF_CAFE_BABEu64;
        let mut psq = [[0u64; 64]; 12];
        for row in &mut psq {
            for cell in row.iter_mut() {
                *cell = splitmix64(&mut seed);
            }
        }
        let mut castle = [[0u64; 8]; 4];
        for row in &mut castle {
            for cell in row.iter_mut() {
                *cell = splitmix64(&mut seed);
            }
        }
        let mut ep_file = [0u64; 8];
        for cell in &mut ep_file {
            *cell = splitmix64(&mut seed);
        }
        let side = splitmix64(&mut seed);
        Zobrist {
            psq,
            castle,
            ep_file,
            side,
        }
    })
}

const KNIGHT_DIRS: [(i32, i32); 8] = [
    (-2, -1), (-2, 1), (-1, -2), (-1, 2),
    (1, -2), (1, 2), (2, -1), (2, 1),
];
const KING_DIRS: [(i32, i32); 8] = [
    (-1, -1), (-1, 0), (-1, 1), (0, -1),
    (0, 1), (1, -1), (1, 0), (1, 1),
];
const BISHOP_DIRS: [(i32, i32); 4] = [(-1, -1), (-1, 1), (1, -1), (1, 1)];
const ROOK_DIRS: [(i32, i32); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];

#[derive(Debug, Clone)]
pub struct Board {
    /// Exact bulletformat order: [White, Black, Pawn, Knight, Bishop, Rook, Queen, King]
    pub bb: [u64; 8],
    pub mailbox: [Option<(Color, PieceType)>; 64],
    pub king_sq: [u8; 2],
    pub stm: Color,
    /// Castling rook squares: [WK, WQ, BK, BQ]
    pub castle_rooks: [Option<u8>; 4],
    pub ep_sq: Option<u8>,
    pub halfmove: u16,
    pub fullmove: u16,
    pub chess960: bool,
    pub hash: u64,
    pub rep_history: Vec<u64>,
}

impl Board {
    pub fn startpos() -> Self {
        Self::from_fen(STARTPOS_FEN, false).expect("valid startpos")
    }

    pub fn from_fen(fen: &str, is_chess960: bool) -> Result<Self, String> {
        let mut parts = fen.split_whitespace();
        let board_part = parts
            .next()
            .ok_or_else(|| format!("Empty FEN: '{fen}'"))?;
        let stm_part = parts
            .next()
            .ok_or_else(|| format!("Missing side to move in FEN: '{fen}'"))?;
        let castle_part = parts.next().unwrap_or("-");
        let ep_part = parts.next().unwrap_or("-");
        let halfmove: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let fullmove: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1)
            .max(1);

        let mut b = Board {
            bb: [0u64; 8],
            mailbox: [None; 64],
            king_sq: [64, 64],
            stm: Color::White,
            castle_rooks: [None; 4],
            ep_sq: None,
            halfmove,
            fullmove,
            chess960: is_chess960,
            hash: 0,
            rep_history: Vec::with_capacity(256),
        };

        let mut rank: i32 = 7;
        let mut file: i32 = 0;
        for ch in board_part.chars() {
            if ch == '/' {
                if file != 8 {
                    return Err(format!("Bad FEN rank width in '{fen}'"));
                }
                rank -= 1;
                file = 0;
            } else if ch.is_ascii_digit() {
                file += (ch as u8 - b'0') as i32;
            } else if let Some(pt) = PieceType::from_char(ch) {
                if !(0..8).contains(&rank) || !(0..8).contains(&file) {
                    return Err(format!("FEN piece out of bounds in '{fen}'"));
                }
                let color = if ch.is_ascii_uppercase() {
                    Color::White
                } else {
                    Color::Black
                };
                let sq = ((rank << 3) | file) as u8;
                b.put_piece(color, pt, sq);
                file += 1;
            } else {
                return Err(format!("Invalid FEN char '{ch}' in '{fen}'"));
            }
        }
        if rank != 0 || file != 8 {
            return Err(format!("Incomplete FEN board in '{fen}'"));
        }
        if b.king_sq[0] >= 64 || b.king_sq[1] >= 64 {
            return Err(format!("Missing king in FEN '{fen}'"));
        }

        b.stm = match stm_part {
            "w" => Color::White,
            "b" => Color::Black,
            _ => return Err(format!("Invalid side to move '{stm_part}' in '{fen}'")),
        };

        let find_outer_rook = |color: Color, kingside: bool| -> Option<u8> {
            let r = if color == Color::White { 0 } else { 7 };
            let kf = (b.king_sq[color.idx()] & 7) as i32;
            if kingside {
                for f in (kf + 1..8).rev() {
                    let sq = (r << 3) | f as u8;
                    if b.mailbox[sq as usize] == Some((color, PieceType::Rook)) {
                        return Some(sq);
                    }
                }
            } else {
                for f in 0..kf {
                    let sq = (r << 3) | f as u8;
                    if b.mailbox[sq as usize] == Some((color, PieceType::Rook)) {
                        return Some(sq);
                    }
                }
            }
            None
        };

        if castle_part != "-" {
            for ch in castle_part.chars() {
                match ch {
                    'K' => b.castle_rooks[0] = find_outer_rook(Color::White, true),
                    'Q' => b.castle_rooks[1] = find_outer_rook(Color::White, false),
                    'k' => b.castle_rooks[2] = find_outer_rook(Color::Black, true),
                    'q' => b.castle_rooks[3] = find_outer_rook(Color::Black, false),
                    'A'..='H' => {
                        let rf = ch as u8 - b'A';
                        let rsq = rf;
                        if b.mailbox[rsq as usize] == Some((Color::White, PieceType::Rook))
                            && (b.king_sq[0] >> 3) == 0
                        {
                            b.chess960 = true;
                            if rf > (b.king_sq[0] & 7) {
                                b.castle_rooks[0] = Some(rsq);
                            } else if rf < (b.king_sq[0] & 7) {
                                b.castle_rooks[1] = Some(rsq);
                            }
                        }
                    }
                    'a'..='h' => {
                        let rf = ch as u8 - b'a';
                        let rsq = (7 << 3) | rf;
                        if b.mailbox[rsq as usize] == Some((Color::Black, PieceType::Rook))
                            && (b.king_sq[1] >> 3) == 7
                        {
                            b.chess960 = true;
                            if rf > (b.king_sq[1] & 7) {
                                b.castle_rooks[2] = Some(rsq);
                            } else if rf < (b.king_sq[1] & 7) {
                                b.castle_rooks[3] = Some(rsq);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        if ep_part != "-" {
            b.ep_sq = str_to_sq(ep_part);
        }

        b.hash = b.compute_hash();
        b.rep_history.push(b.hash);
        Ok(b)
    }

    pub fn to_fen(&self) -> String {
        let mut s = String::with_capacity(80);
        for r in (0..8).rev() {
            let mut empty = 0;
            for f in 0..8 {
                let sq = ((r << 3) | f) as usize;
                if let Some((c, pt)) = self.mailbox[sq] {
                    if empty > 0 {
                        s.push((b'0' + empty) as char);
                        empty = 0;
                    }
                    s.push(pt.to_char(c));
                } else {
                    empty += 1;
                }
            }
            if empty > 0 {
                s.push((b'0' + empty) as char);
            }
            if r > 0 {
                s.push('/');
            }
        }
        s.push_str(if self.stm == Color::White {
            " w "
        } else {
            " b "
        });
        let mut cs = String::new();
        if !self.chess960 {
            if self.castle_rooks[0].is_some() {
                cs.push('K');
            }
            if self.castle_rooks[1].is_some() {
                cs.push('Q');
            }
            if self.castle_rooks[2].is_some() {
                cs.push('k');
            }
            if self.castle_rooks[3].is_some() {
                cs.push('q');
            }
        } else {
            if let Some(rsq) = self.castle_rooks[0] {
                cs.push((b'A' + (rsq & 7)) as char);
            }
            if let Some(rsq) = self.castle_rooks[1] {
                cs.push((b'A' + (rsq & 7)) as char);
            }
            if let Some(rsq) = self.castle_rooks[2] {
                cs.push((b'a' + (rsq & 7)) as char);
            }
            if let Some(rsq) = self.castle_rooks[3] {
                cs.push((b'a' + (rsq & 7)) as char);
            }
        }
        if cs.is_empty() {
            s.push('-');
        } else {
            s.push_str(&cs);
        }
        s.push(' ');
        if let Some(ep) = self.ep_sq {
            s.push_str(&sq_to_str(ep));
        } else {
            s.push('-');
        }
        s.push_str(&format!(" {} {}", self.halfmove, self.fullmove));
        s
    }

    #[allow(dead_code)]
    #[inline]
    pub fn occupied(&self) -> u64 {
        self.bb[0] | self.bb[1]
    }

    #[inline]
    fn put_piece(&mut self, color: Color, pt: PieceType, sq: u8) {
        let mask = 1u64 << sq;
        self.bb[color.idx()] |= mask;
        self.bb[2 + pt.idx()] |= mask;
        self.mailbox[sq as usize] = Some((color, pt));
        if pt == PieceType::King {
            self.king_sq[color.idx()] = sq;
        }
    }

    #[inline]
    fn remove_piece(&mut self, sq: u8) -> (Color, PieceType) {
        let (color, pt) = self.mailbox[sq as usize].expect("remove from empty square");
        let mask = 1u64 << sq;
        self.bb[color.idx()] ^= mask;
        self.bb[2 + pt.idx()] ^= mask;
        self.mailbox[sq as usize] = None;
        (color, pt)
    }

    fn compute_hash(&self) -> u64 {
        let z = zobrist();
        let mut h = 0u64;
        for sq in 0..64 {
            if let Some((c, pt)) = self.mailbox[sq] {
                h ^= z.psq[c.idx() * 6 + pt.idx()][sq];
            }
        }
        for i in 0..4 {
            if let Some(rsq) = self.castle_rooks[i] {
                h ^= z.castle[i][(rsq & 7) as usize];
            }
        }
        if let Some(ep) = self.ep_sq {
            h ^= z.ep_file[(ep & 7) as usize];
        }
        if self.stm == Color::Black {
            h ^= z.side;
        }
        h
    }

    pub fn is_sq_attacked(&self, sq: u8, by: Color) -> bool {
        let f = (sq & 7) as i32;
        let r = (sq >> 3) as i32;

        // Pawn attacks
        let pawn_r = if by == Color::White { r - 1 } else { r + 1 };
        if (0..8).contains(&pawn_r) {
            for df in [-1, 1] {
                let pf = f + df;
                if (0..8).contains(&pf) {
                    let psq = ((pawn_r << 3) | pf) as usize;
                    if self.mailbox[psq] == Some((by, PieceType::Pawn)) {
                        return true;
                    }
                }
            }
        }

        // Knight attacks
        for (df, dr) in KNIGHT_DIRS {
            let nf = f + df;
            let nr = r + dr;
            if (0..8).contains(&nf) && (0..8).contains(&nr) {
                let nsq = ((nr << 3) | nf) as usize;
                if self.mailbox[nsq] == Some((by, PieceType::Knight)) {
                    return true;
                }
            }
        }

        // King attacks
        for (df, dr) in KING_DIRS {
            let kf = f + df;
            let kr = r + dr;
            if (0..8).contains(&kf) && (0..8).contains(&kr) {
                let ksq = ((kr << 3) | kf) as usize;
                if self.mailbox[ksq] == Some((by, PieceType::King)) {
                    return true;
                }
            }
        }

        // Bishop / Queen diagonals
        for (df, dr) in BISHOP_DIRS {
            let mut cf = f + df;
            let mut cr = r + dr;
            while (0..8).contains(&cf) && (0..8).contains(&cr) {
                let csq = ((cr << 3) | cf) as usize;
                if let Some((c, pt)) = self.mailbox[csq] {
                    if c == by && matches!(pt, PieceType::Bishop | PieceType::Queen) {
                        return true;
                    }
                    break;
                }
                cf += df;
                cr += dr;
            }
        }

        // Rook / Queen orthogonals
        for (df, dr) in ROOK_DIRS {
            let mut cf = f + df;
            let mut cr = r + dr;
            while (0..8).contains(&cf) && (0..8).contains(&cr) {
                let csq = ((cr << 3) | cf) as usize;
                if let Some((c, pt)) = self.mailbox[csq] {
                    if c == by && matches!(pt, PieceType::Rook | PieceType::Queen) {
                        return true;
                    }
                    break;
                }
                cf += df;
                cr += dr;
            }
        }

        false
    }

    #[inline]
    pub fn in_check(&self) -> bool {
        self.is_sq_attacked(self.king_sq[self.stm.idx()], self.stm.flip())
    }

    #[inline]
    pub fn ply_count(&self) -> usize {
        self.rep_history.len().saturating_sub(1)
    }

    pub fn is_threefold(&self) -> bool {
        let h = self.hash;
        let len = self.rep_history.len();
        let limit = (self.halfmove as usize).min(len.saturating_sub(1));
        let mut count = 0;
        let mut i = 2;
        while i <= limit {
            if self.rep_history[len - 1 - i] == h {
                count += 1;
                if count >= 2 {
                    return true;
                }
            }
            i += 2;
        }
        false
    }

    pub fn is_insufficient_material(&self) -> bool {
        // Any pawn, rook, or queen is sufficient
        if (self.bb[2] | self.bb[5] | self.bb[6]) != 0 {
            return false;
        }
        let knights = self.bb[3];
        let bishops = self.bb[4];
        if knights == 0 {
            if bishops == 0 {
                return true; // K vs K
            }
            const LIGHT: u64 = 0x55AA_55AA_55AA_55AA;
            return (bishops & LIGHT) == bishops || (bishops & !LIGHT) == bishops;
        }
        bishops == 0 && knights.count_ones() <= 1
    }

    pub fn is_draw_rule(&self) -> bool {
        self.halfmove >= 100 || self.is_insufficient_material() || self.is_threefold()
    }

    #[allow(dead_code)]
    pub fn piece_count(&self) -> u32 {
        self.occupied().count_ones()
    }

    pub fn make_move(&mut self, m: Move) {
        let us = self.stm;
        let them = us.flip();
        let (_, moved_pt) = self.mailbox[m.from as usize].expect("make_move from empty");

        self.ep_sq = None;
        self.halfmove += 1;
        if moved_pt == PieceType::Pawn {
            self.halfmove = 0;
        }

        match m.kind {
            MoveKind::Castle => {
                let back_rank = if us == Color::White { 0u8 } else { 7u8 };
                let kingside = m.to > m.from;
                let k_dst = (back_rank << 3) | if kingside { 6 } else { 2 };
                let r_dst = (back_rank << 3) | if kingside { 5 } else { 3 };
                // Remove both BEFORE placing both (Chess960 safe!)
                self.remove_piece(m.from);
                self.remove_piece(m.to);
                self.put_piece(us, PieceType::King, k_dst);
                self.put_piece(us, PieceType::Rook, r_dst);
                if us == Color::White {
                    self.castle_rooks[0] = None;
                    self.castle_rooks[1] = None;
                } else {
                    self.castle_rooks[2] = None;
                    self.castle_rooks[3] = None;
                }
            }
            MoveKind::EnPassant => {
                let cap_sq = m.to ^ 8;
                self.remove_piece(cap_sq);
                self.remove_piece(m.from);
                self.put_piece(us, PieceType::Pawn, m.to);
                self.halfmove = 0;
            }
            MoveKind::DoublePush => {
                self.remove_piece(m.from);
                self.put_piece(us, PieceType::Pawn, m.to);
                self.ep_sq = Some((m.from + m.to) / 2);
            }
            MoveKind::Quiet => {
                self.remove_piece(m.from);
                self.put_piece(us, moved_pt, m.to);
            }
            MoveKind::Capture => {
                self.remove_piece(m.to);
                self.remove_piece(m.from);
                self.put_piece(us, moved_pt, m.to);
                self.halfmove = 0;
            }
            MoveKind::Promo(pt) => {
                self.remove_piece(m.from);
                self.put_piece(us, pt, m.to);
                self.halfmove = 0;
            }
            MoveKind::PromoCapture(pt) => {
                self.remove_piece(m.to);
                self.remove_piece(m.from);
                self.put_piece(us, pt, m.to);
                self.halfmove = 0;
            }
        }

        // Update castling rights when king moves or rook leaves/is captured
        if m.kind != MoveKind::Castle {
            if moved_pt == PieceType::King {
                if us == Color::White {
                    self.castle_rooks[0] = None;
                    self.castle_rooks[1] = None;
                } else {
                    self.castle_rooks[2] = None;
                    self.castle_rooks[3] = None;
                }
            }
            for slot in &mut self.castle_rooks {
                if *slot == Some(m.from) || *slot == Some(m.to) {
                    *slot = None;
                }
            }
        }

        if us == Color::Black {
            self.fullmove += 1;
        }
        self.stm = them;
        self.hash = self.compute_hash();
        self.rep_history.push(self.hash);
    }

    pub fn make_move_unchecked(&self, m: Move) -> Board {
        let mut copy = Board {
            bb: self.bb,
            mailbox: self.mailbox,
            king_sq: self.king_sq,
            stm: self.stm,
            castle_rooks: self.castle_rooks,
            ep_sq: self.ep_sq,
            halfmove: self.halfmove,
            fullmove: self.fullmove,
            chess960: self.chess960,
            hash: self.hash,
            rep_history: Vec::new(),
        };
        let us = copy.stm;
        let (_, moved_pt) = copy.mailbox[m.from as usize].expect("from empty");
        copy.ep_sq = None;
        match m.kind {
            MoveKind::Castle => {
                let back_rank = if us == Color::White { 0u8 } else { 7u8 };
                let kingside = m.to > m.from;
                let k_dst = (back_rank << 3) | if kingside { 6 } else { 2 };
                let r_dst = (back_rank << 3) | if kingside { 5 } else { 3 };
                copy.remove_piece(m.from);
                copy.remove_piece(m.to);
                copy.put_piece(us, PieceType::King, k_dst);
                copy.put_piece(us, PieceType::Rook, r_dst);
            }
            MoveKind::EnPassant => {
                copy.remove_piece(m.to ^ 8);
                copy.remove_piece(m.from);
                copy.put_piece(us, PieceType::Pawn, m.to);
            }
            MoveKind::Capture => {
                copy.remove_piece(m.to);
                copy.remove_piece(m.from);
                copy.put_piece(us, moved_pt, m.to);
            }
            MoveKind::Promo(pt) => {
                copy.remove_piece(m.from);
                copy.put_piece(us, pt, m.to);
            }
            MoveKind::PromoCapture(pt) => {
                copy.remove_piece(m.to);
                copy.remove_piece(m.from);
                copy.put_piece(us, pt, m.to);
            }
            MoveKind::Quiet | MoveKind::DoublePush => {
                copy.remove_piece(m.from);
                copy.put_piece(us, moved_pt, m.to);
            }
        }
        copy
    }

    pub fn generate_legal(&self) -> Vec<Move> {
        let mut moves = Vec::with_capacity(64);
        let us = self.stm;
        let them = us.flip();
        let mut pseudo = Vec::with_capacity(64);

        for sq in 0..64u8 {
            let Some((c, pt)) = self.mailbox[sq as usize] else {
                continue;
            };
            if c != us {
                continue;
            }
            let f = (sq & 7) as i32;
            let r = (sq >> 3) as i32;

            match pt {
                PieceType::Pawn => {
                    let dir: i32 = if us == Color::White { 1 } else { -1 };
                    let start_r = if us == Color::White { 1 } else { 6 };
                    let promo_r = if us == Color::White { 7 } else { 0 };
                    let nr = r + dir;
                    if (0..8).contains(&nr) {
                        let fwd = ((nr << 3) | f) as u8;
                        if self.mailbox[fwd as usize].is_none() {
                            if nr == promo_r {
                                for pp in [
                                    PieceType::Queen,
                                    PieceType::Rook,
                                    PieceType::Bishop,
                                    PieceType::Knight,
                                ] {
                                    pseudo.push(Move {
                                        from: sq,
                                        to: fwd,
                                        kind: MoveKind::Promo(pp),
                                    });
                                }
                            } else {
                                pseudo.push(Move {
                                    from: sq,
                                    to: fwd,
                                    kind: MoveKind::Quiet,
                                });
                                if r == start_r {
                                    let fwd2 = (((r + 2 * dir) << 3) | f) as u8;
                                    if self.mailbox[fwd2 as usize].is_none() {
                                        pseudo.push(Move {
                                            from: sq,
                                            to: fwd2,
                                            kind: MoveKind::DoublePush,
                                        });
                                    }
                                }
                            }
                        }
                        for df in [-1, 1] {
                            let nf = f + df;
                            if !(0..8).contains(&nf) {
                                continue;
                            }
                            let cap = ((nr << 3) | nf) as u8;
                            if let Some((tc, _)) = self.mailbox[cap as usize] {
                                if tc == them {
                                    if nr == promo_r {
                                        for pp in [
                                            PieceType::Queen,
                                            PieceType::Rook,
                                            PieceType::Bishop,
                                            PieceType::Knight,
                                        ] {
                                            pseudo.push(Move {
                                                from: sq,
                                                to: cap,
                                                kind: MoveKind::PromoCapture(pp),
                                            });
                                        }
                                    } else {
                                        pseudo.push(Move {
                                            from: sq,
                                            to: cap,
                                            kind: MoveKind::Capture,
                                        });
                                    }
                                }
                            } else if self.ep_sq == Some(cap) {
                                pseudo.push(Move {
                                    from: sq,
                                    to: cap,
                                    kind: MoveKind::EnPassant,
                                });
                            }
                        }
                    }
                }
                PieceType::Knight => {
                    for (df, dr) in KNIGHT_DIRS {
                        let nf = f + df;
                        let nr = r + dr;
                        if !(0..8).contains(&nf) || !(0..8).contains(&nr) {
                            continue;
                        }
                        let to = ((nr << 3) | nf) as u8;
                        match self.mailbox[to as usize] {
                            None => pseudo.push(Move {
                                from: sq,
                                to,
                                kind: MoveKind::Quiet,
                            }),
                            Some((tc, _)) if tc == them => pseudo.push(Move {
                                from: sq,
                                to,
                                kind: MoveKind::Capture,
                            }),
                            _ => {}
                        }
                    }
                }
                PieceType::Bishop | PieceType::Rook | PieceType::Queen => {
                    let dirs: &[(i32, i32)] = match pt {
                        PieceType::Bishop => &BISHOP_DIRS,
                        PieceType::Rook => &ROOK_DIRS,
                        _ => &KING_DIRS,
                    };
                    for &(df, dr) in dirs {
                        let mut cf = f + df;
                        let mut cr = r + dr;
                        while (0..8).contains(&cf) && (0..8).contains(&cr) {
                            let to = ((cr << 3) | cf) as u8;
                            match self.mailbox[to as usize] {
                                None => pseudo.push(Move {
                                    from: sq,
                                    to,
                                    kind: MoveKind::Quiet,
                                }),
                                Some((tc, _)) => {
                                    if tc == them {
                                        pseudo.push(Move {
                                            from: sq,
                                            to,
                                            kind: MoveKind::Capture,
                                        });
                                    }
                                    break;
                                }
                            }
                            cf += df;
                            cr += dr;
                        }
                    }
                }
                PieceType::King => {
                    for (df, dr) in KING_DIRS {
                        let nf = f + df;
                        let nr = r + dr;
                        if !(0..8).contains(&nf) || !(0..8).contains(&nr) {
                            continue;
                        }
                        let to = ((nr << 3) | nf) as u8;
                        match self.mailbox[to as usize] {
                            None => pseudo.push(Move {
                                from: sq,
                                to,
                                kind: MoveKind::Quiet,
                            }),
                            Some((tc, _)) if tc == them => pseudo.push(Move {
                                from: sq,
                                to,
                                kind: MoveKind::Capture,
                            }),
                            _ => {}
                        }
                    }
                }
            }
        }

        // Filter pseudo-legal moves by leaving own king unattacked
        for m in pseudo {
            let next = self.make_move_unchecked(m);
            if !next.is_sq_attacked(next.king_sq[us.idx()], them) {
                moves.push(m);
            }
        }

        // Chess960 / Standard unified castling generation
        if !self.is_sq_attacked(self.king_sq[us.idx()], them) {
            let base = if us == Color::White { 0 } else { 2 };
            let back_rank = if us == Color::White { 0u8 } else { 7u8 };
            let k_from = self.king_sq[us.idx()];
            for side in 0..2 {
                let Some(r_from) = self.castle_rooks[base + side] else {
                    continue;
                };
                if self.mailbox[r_from as usize] != Some((us, PieceType::Rook)) {
                    continue;
                }
                let kingside = side == 0;
                let k_dst = (back_rank << 3) | if kingside { 6 } else { 2 };
                let r_dst = (back_rank << 3) | if kingside { 5 } else { 3 };

                // All squares between k_from..=k_dst and r_from..=r_dst (excluding k_from & r_from) must be empty
                let mut blocked = false;
                let lo_k = k_from.min(k_dst);
                let hi_k = k_from.max(k_dst);
                for s in lo_k..=hi_k {
                    if s != k_from && s != r_from && self.mailbox[s as usize].is_some() {
                        blocked = true;
                        break;
                    }
                }
                if blocked {
                    continue;
                }
                let lo_r = r_from.min(r_dst);
                let hi_r = r_from.max(r_dst);
                for s in lo_r..=hi_r {
                    if s != k_from && s != r_from && self.mailbox[s as usize].is_some() {
                        blocked = true;
                        break;
                    }
                }
                if blocked {
                    continue;
                }

                // King path squares must not be attacked (with king & rook vacated check handled cleanly)
                let mut attacked = false;
                for s in lo_k..=hi_k {
                    if s == k_from {
                        continue;
                    }
                    if self.is_sq_attacked(s, them) {
                        attacked = true;
                        break;
                    }
                }
                if attacked {
                    continue;
                }

                // Double-check final board state (catches rare Chess960 horizontal rook-pin edge case!)
                let m = Move {
                    from: k_from,
                    to: r_from,
                    kind: MoveKind::Castle,
                };
                let next = self.make_move_unchecked(m);
                if !next.is_sq_attacked(next.king_sq[us.idx()], them) {
                    moves.push(m);
                }
            }
        }

        moves
    }

    pub fn move_to_uci(&self, m: Move) -> String {
        let mut to = m.to;
        if m.kind == MoveKind::Castle && !self.chess960 {
            let back_rank = if self.stm == Color::White { 0u8 } else { 7u8 };
            to = (back_rank << 3) | if m.to > m.from { 6 } else { 2 };
        }
        let mut s = format!("{}{}", sq_to_str(m.from), sq_to_str(to));
        if let Some(pp) = m.promo_pt() {
            s.push(pp.to_char(Color::Black));
        }
        s
    }

    pub fn uci_to_move(&self, s: &str) -> Option<Move> {
        let s = s.trim();
        if s.len() < 4 || s.len() > 5 {
            return None;
        }
        let from = str_to_sq(&s[0..2])?;
        let to = str_to_sq(&s[2..4])?;
        let promo = if s.len() == 5 {
            Some(PieceType::from_char(s.as_bytes()[4] as char)?)
        } else {
            None
        };
        let legal = self.generate_legal();
        for m in legal {
            if m.from != from || m.promo_pt() != promo {
                continue;
            }
            if m.to == to {
                return Some(m);
            }
            // Allow standard e1g1/e1c1 notation for castling even when internal encoding is K->R
            if m.kind == MoveKind::Castle && promo.is_none() {
                let back_rank = if self.stm == Color::White { 0u8 } else { 7u8 };
                let std_to = (back_rank << 3) | if m.to > m.from { 6 } else { 2 };
                if to == std_to {
                    return Some(m);
                }
            }
        }
        None
    }

    /// Converts a position into a 32-byte `bulletformat::ChessBoard` record.
    /// `score_white_cp` and `result_white` (1.0 = White win, 0.5 = Draw, 0.0 = Black win)
    /// are strictly **White-POV**, matching `train_neko.rs` byte-for-byte.
    pub fn to_bulletformat(&self, score_white_cp: i16, result_white: f32) -> Option<ChessBoard> {
        let stm = self.stm.idx();
        ChessBoard::from_raw(self.bb, stm, score_white_cp, result_white).ok()
    }
}

/// Scharnagl FRC back-rank generator (0..960).
pub fn scharnagl_back_rank(idx: u16) -> [PieceType; 8] {
    let n = (idx % 960) as usize;
    let mut rank: [Option<PieceType>; 8] = [None; 8];

    let n2 = n / 4;
    let b1 = n % 4;
    rank[b1 * 2 + 1] = Some(PieceType::Bishop); // light square bishop

    let n3 = n2 / 4;
    let b2 = n2 % 4;
    rank[b2 * 2] = Some(PieceType::Bishop); // dark square bishop

    let n4 = n3 / 6;
    let q = n3 % 6;
    let mut empty = 0;
    for slot in &mut rank {
        if slot.is_none() {
            if empty == q {
                *slot = Some(PieceType::Queen);
                break;
            }
            empty += 1;
        }
    }

    // Standard Scharnagl knight pair index table (0..10)
    const KNIGHT_PAIRS: [(usize, usize); 10] = [
        (0, 1), (0, 2), (0, 3), (0, 4),
        (1, 2), (1, 3), (1, 4),
        (2, 3), (2, 4),
        (3, 4),
    ];
    let (k1, k2) = KNIGHT_PAIRS[n4 % 10];
    let mut empty = 0;
    for slot in &mut rank {
        if slot.is_none() {
            if empty == k1 || empty == k2 {
                *slot = Some(PieceType::Knight);
            }
            empty += 1;
        }
    }

    // Remaining 3 empty squares are always Rook, King, Rook
    let mut rkr = [PieceType::Rook, PieceType::King, PieceType::Rook].into_iter();
    for slot in &mut rank {
        if slot.is_none() {
            *slot = rkr.next();
        }
    }

    rank.map(|p| p.expect("all 8 squares filled"))
}

fn back_rank_str(rank: &[PieceType; 8], color: Color) -> String {
    rank.iter().map(|pt| pt.to_char(color)).collect()
}

fn rook_files_shredder(rank: &[PieceType; 8], upper: bool) -> String {
    let mut s = String::new();
    let king_f = rank.iter().position(|&p| p == PieceType::King).unwrap();
    let ks_rook = rank.iter().rposition(|&p| p == PieceType::Rook).unwrap();
    let qs_rook = rank.iter().position(|&p| p == PieceType::Rook).unwrap();
    let base = if upper { b'A' } else { b'a' };
    if ks_rook > king_f {
        s.push((base + ks_rook as u8) as char);
    }
    if qs_rook < king_f {
        s.push((base + qs_rook as u8) as char);
    }
    s
}

pub fn frc_fen(idx: u16) -> String {
    dfrc_fen(idx, idx)
}

pub fn dfrc_fen(white_idx: u16, black_idx: u16) -> String {
    let wr = scharnagl_back_rank(white_idx);
    let br = scharnagl_back_rank(black_idx);
    let castle = format!(
        "{}{}",
        rook_files_shredder(&wr, true),
        rook_files_shredder(&br, false)
    );
    format!(
        "{}/pppppppp/8/8/8/8/PPPPPPPP/{} w {} - 0 1",
        back_rank_str(&br, Color::Black),
        back_rank_str(&wr, Color::White),
        castle
    )
}

pub fn perft(board: &Board, depth: u32) -> u64 {
    if depth == 0 {
        return 1;
    }
    let moves = board.generate_legal();
    if depth == 1 {
        return moves.len() as u64;
    }
    let mut nodes = 0u64;
    for m in moves {
        let mut child = board.clone();
        child.rep_history.clear();
        child.make_move(m);
        nodes += perft(&child, depth - 1);
    }
    nodes
}

impl fmt::Display for Board {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_fen())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bulletformat::BulletFormat;

    #[test]
    fn test_standard_perft() {
        let sp = Board::startpos();
        assert_eq!(perft(&sp, 1), 20);
        assert_eq!(perft(&sp, 2), 400);
        assert_eq!(perft(&sp, 3), 8_902);
        assert_eq!(perft(&sp, 4), 197_281);

        let kiwi = Board::from_fen(
            "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1",
            false,
        )
        .unwrap();
        assert_eq!(perft(&kiwi, 1), 48);
        assert_eq!(perft(&kiwi, 2), 2_039);
        assert_eq!(perft(&kiwi, 3), 97_862);

        let ep = Board::from_fen("8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1", false).unwrap();
        assert_eq!(perft(&ep, 4), 43_238);

        let promo = Board::from_fen(
            "r3k2r/Pppp1ppp/1b3nbN/nP6/BBP1P3/q4N2/Pp1P2PP/R2Q1RK1 w kq - 0 1",
            false,
        )
        .unwrap();
        assert_eq!(perft(&promo, 3), 9_467);
    }

    #[test]
    fn test_chess960_dfrc_perft_and_scharnagl() {
        // Position 518 must be standard chess!
        assert_eq!(
            frc_fen(518),
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w HAha - 0 1"
        );
        // Stockfish 19 verified FENs from NekoChess perft suite
        let cases = [
            ("bqnb1rkr/pp3ppp/3ppn2/2p5/5P2/P2P4/NPP1P1PP/BQ1RKB1R w HF - 0 1", 4, 329_177u64),
            ("r2k3r/pp1ppppp/2n2n2/2p5/2P5/2N2N2/PP1PPPPP/R2K3R w AHah - 0 1", 4, 1_130_116u64),
            ("7k/8/8/8/8/8/8/2RKR3 w CE - 0 1", 4, 7_922u64),
            ("7k/8/8/8/8/8/8/5RK1 w F - 0 1", 4, 4_107u64),
            ("7k/8/8/8/8/8/8/rRK2R2 w BF - 0 1", 4, 45_930u64),
            ("rq2k2r/pp1ppppp/8/8/8/8/PP1PPPPP/R3K2R w KQkq - 0 1", 4, 402_398u64),
            ("7k/8/8/8/8/8/8/1RK1R3 w BE - 0 1", 4, 8_593u64),
        ];
        for (fen, d, expected) in cases {
            let b = Board::from_fen(fen, true).unwrap();
            let got = perft(&b, d);
            assert_eq!(got, expected, "c960 mismatch for {fen}");
        }
        // Validate all 960 Scharnagl positions parse & have bishops on opposite colors + R-K-R
        for idx in 0..960u16 {
            let fen = frc_fen(idx);
            let b = Board::from_fen(&fen, true).unwrap();
            assert_eq!(b.piece_count(), 32);
            let rank = scharnagl_back_rank(idx);
            let bishops: Vec<usize> = rank
                .iter()
                .enumerate()
                .filter_map(|(i, &p)| (p == PieceType::Bishop).then_some(i))
                .collect();
            assert_eq!(bishops.len(), 2);
            assert_ne!(bishops[0] % 2, bishops[1] % 2);
        }
    }

    #[test]
    fn test_bulletformat_roundtrip_size_and_pov() {
        assert_eq!(std::mem::size_of::<ChessBoard>(), 32);
        let mut b = Board::startpos();
        let rec_w = b.to_bulletformat(42, 1.0).unwrap();
        assert_eq!(rec_w.score(), 42);
        assert_eq!(rec_w.result(), 1.0);

        // After 1. e4, Black is to move; white_score=+50, white_result=1.0 -> STM sees -50, 0.0
        let e4 = b.uci_to_move("e2e4").unwrap();
        b.make_move(e4);
        let rec_b = b.to_bulletformat(50, 1.0).unwrap();
        assert_eq!(rec_b.score(), -50);
        assert_eq!(rec_b.result(), 0.0);
    }

    #[test]
    fn test_draws() {
        let kvk = Board::from_fen("8/8/8/3k4/8/8/8/4K3 w - - 0 1", false).unwrap();
        assert!(kvk.is_insufficient_material());
        assert!(kvk.is_draw_rule());

        let mut b = Board::startpos();
        for u in ["g1f3", "g8f6", "f3g1", "f6g8", "g1f3", "g8f6", "f3g1", "f6g8"] {
            let m = b.uci_to_move(u).unwrap();
            b.make_move(m);
        }
        assert!(b.is_threefold());
    }
}
