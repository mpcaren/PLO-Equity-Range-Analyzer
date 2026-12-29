//! Hand categories: small expressions such as `AA:ds, rundown` (starting
//! hands) or `set, nfd:wrap` (hands on the current board).
//!
//! `,` or `|` means or, `:` or `&` (or just a space) means and, `!` means
//! not, and parentheses group. And binds tighter than or, so `AA:ds, KK`
//! is "double-suited aces, or any kings". Case does not matter. [`HELP`]
//! lists every term.
//!
//! Terms about the five hole cards work everywhere; terms about the board
//! need one, and are rejected when parsing a [`Scope::Start`] expression.

use crate::eval::tables;

/// What an expression is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// the hole cards alone
    Start,
    /// the hole cards together with a board
    Board,
}

/// (scope, term, meaning), in display order
pub const HELP: &[(Scope, &str, &str)] = &[
    (Scope::Start, "AA  KQJT  AAK", "holds at least these ranks"),
    (Scope::Start, "QQ+  99-QQ", "holds a pocket pair this high / in this span"),
    (Scope::Start, "As  AhKh", "holds these exact cards"),
    (Scope::Start, "ds", "double-suited: two suits with two or more cards"),
    (Scope::Start, "ss", "single-suited: exactly one suit with two or more cards"),
    (Scope::Start, "sa", "suited ace: an ace with another card of its suit"),
    (Scope::Start, "pp  2pp  ppp", "a pocket pair / two different pairs / three of a rank"),
    (Scope::Start, "rundown", "five different ranks in a row, at most one gap"),
    (Scope::Start, "run4", "four different ranks in a row, no gap"),
    (Scope::Start, "broadway", "all five cards ten or higher"),
    (Scope::Board, "pair 2p trips straight flush full quads sf", "best hand now is exactly this; add + for \"or better\""),
    (Scope::Board, "set", "a pocket pair that hits the board"),
    (Scope::Board, "toppair  top2  overpair", "holds the top board card / the top two / a pair above the board"),
    (Scope::Board, "nuts", "the best hand possible right now"),
    (Scope::Board, "fd  nfd", "flush draw / draw to the highest flush"),
    (Scope::Board, "gs", "straight draw with up to 7 outs"),
    (Scope::Board, "oe", "straight draw with 8 or more outs"),
    (Scope::Board, "wrap  bigwrap", "straight draw with 9 or more / 13 or more outs"),
];

#[derive(Clone, Debug, PartialEq)]
enum Test {
    /// at least these rank counts, and all of these cards
    Holds { counts: [u8; 13], cards: u64 },
    /// a pocket pair with a rank in lo..=hi
    PairIn(u8, u8),
    DoubleSuited,
    SingleSuited,
    SuitedAce,
    DoublePaired,
    ThreeOfRank,
    Rundown,
    Run4,
    Broadway,
    /// made-hand category on the board, exactly or at least
    Made { cat: u8, or_better: bool },
    Set,
    TopPair,
    TopTwo,
    OverPair,
    Nuts,
    FlushDraw,
    NutFlushDraw,
    /// a straight draw with this many outs
    StraightOuts(u8, u8),
}

impl Test {
    fn needs_board(&self) -> bool {
        use Test::*;
        matches!(
            self,
            Made { .. } | Set | TopPair | TopTwo | OverPair | Nuts | FlushDraw | NutFlushDraw | StraightOuts(..)
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Or(Vec<Node>),
    And(Vec<Node>),
    Not(Box<Node>),
    Is(Test),
}

/// A parsed expression.
#[derive(Clone, Debug, PartialEq)]
pub struct HandExpr {
    text: String,
    root: Node,
}

/* ---------------- parsing ---------------- */

struct Parser<'a> {
    toks: Vec<(&'a str, char)>,
    at: usize,
    scope: Scope,
}

const RANKS: &str = "23456789TJQKA";
/// deepest nesting accepted (expressions are typed by hand)
const MAX_DEPTH: usize = 32;

fn lex(s: &str) -> Result<Vec<(&str, char)>, String> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices() {
        let word = c.is_ascii_alphanumeric() || c == '+' || c == '-';
        if word {
            start.get_or_insert(i);
            continue;
        }
        if let Some(a) = start.take() {
            out.push((&s[a..i], 'w'));
        }
        match c {
            ',' | '|' => out.push(("", ',')),
            ':' | '&' => out.push(("", ':')),
            '!' | '(' | ')' => out.push(("", c)),
            c if c.is_whitespace() => {}
            c => return Err(format!("unexpected “{c}”")),
        }
    }
    if let Some(a) = start {
        out.push((&s[a..], 'w'));
    }
    Ok(out)
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.toks.get(self.at).map(|t| t.1)
    }

    fn or(&mut self, depth: usize) -> Result<Node, String> {
        if depth > MAX_DEPTH {
            return Err("too many nested parentheses".into());
        }
        let mut v = vec![self.and(depth)?];
        while self.peek() == Some(',') {
            self.at += 1;
            // a trailing comma while typing is fine
            if matches!(self.peek(), None | Some(')')) {
                break;
            }
            v.push(self.and(depth)?);
        }
        Ok(if v.len() == 1 { v.pop().unwrap() } else { Node::Or(v) })
    }

    fn and(&mut self, depth: usize) -> Result<Node, String> {
        let mut v = vec![self.unary(depth)?];
        loop {
            match self.peek() {
                Some(':') => self.at += 1,
                Some('w' | '!' | '(') => {}
                _ => break,
            }
            v.push(self.unary(depth)?);
        }
        Ok(if v.len() == 1 { v.pop().unwrap() } else { Node::And(v) })
    }

    fn unary(&mut self, depth: usize) -> Result<Node, String> {
        let mut negate = false;
        while self.peek() == Some('!') {
            self.at += 1;
            negate = !negate;
        }
        let n = match self.toks.get(self.at).copied() {
            Some((_, '(')) => {
                self.at += 1;
                let n = self.or(depth + 1)?;
                if self.peek() != Some(')') {
                    return Err("missing “)”".into());
                }
                self.at += 1;
                n
            }
            Some((w, 'w')) => {
                self.at += 1;
                let t = term(w)?;
                if self.scope == Scope::Start && t.needs_board() {
                    return Err(format!("“{w}” depends on the board — use it in the board filter"));
                }
                Node::Is(t)
            }
            None => return Err("something is missing at the end".into()),
            Some((_, c)) => return Err(format!("unexpected “{c}”")),
        };
        Ok(if negate { Node::Not(Box::new(n)) } else { n })
    }
}

fn rank_of(c: char) -> Option<u8> {
    RANKS.find(c.to_ascii_uppercase()).map(|i| i as u8)
}

fn term(word: &str) -> Result<Test, String> {
    use Test::*;
    let w = word.to_ascii_lowercase();
    let made = |s: &str| -> Option<u8> {
        Some(match s {
            "pair" | "1p" => 1,
            "2p" | "twopair" => 2,
            "trips" => 3,
            "straight" => 4,
            "flush" => 5,
            "full" | "fh" | "boat" | "fullhouse" => 6,
            "quads" => 7,
            "sf" | "straightflush" => 8,
            _ => return None,
        })
    };
    if let Some(cat) = made(&w) {
        return Ok(Made { cat, or_better: false });
    }
    if let Some(cat) = w.strip_suffix('+').and_then(made) {
        return Ok(Made { cat, or_better: true });
    }
    let named = match w.as_str() {
        "ds" | "doublesuited" => Some(DoubleSuited),
        "ss" | "singlesuited" => Some(SingleSuited),
        "sa" | "suitedace" => Some(SuitedAce),
        "pp" => Some(PairIn(0, 12)),
        "2pp" => Some(DoublePaired),
        "ppp" => Some(ThreeOfRank),
        "rundown" => Some(Rundown),
        "run4" => Some(Run4),
        "broadway" | "bw" => Some(Broadway),
        "set" => Some(Set),
        "toppair" | "tp" => Some(TopPair),
        "top2" | "toptwo" => Some(TopTwo),
        "overpair" | "op" => Some(OverPair),
        "nuts" => Some(Nuts),
        "fd" => Some(FlushDraw),
        "nfd" => Some(NutFlushDraw),
        "gs" | "gutshot" => Some(StraightOuts(1, 7)),
        "oe" | "oesd" => Some(StraightOuts(8, 52)),
        "wrap" => Some(StraightOuts(9, 52)),
        "bigwrap" => Some(StraightOuts(13, 52)),
        _ => None,
    };
    if let Some(t) = named {
        return Ok(t);
    }
    let unknown = || format!("“{word}” is not a hand type");
    // QQ+ and 99-QQ
    let pair = |s: &str| -> Option<u8> {
        let mut c = s.chars();
        let (a, b) = (rank_of(c.next()?)?, rank_of(c.next()?)?);
        (a == b && c.next().is_none()).then_some(a)
    };
    if let Some(p) = w.strip_suffix('+') {
        return pair(p).map(|lo| PairIn(lo, 12)).ok_or_else(unknown);
    }
    if let Some((a, b)) = w.split_once('-') {
        return match (pair(a), pair(b)) {
            (Some(a), Some(b)) => Ok(PairIn(a.min(b), a.max(b))),
            _ => Err(unknown()),
        };
    }
    // ranks and cards: AA, KQJT, AsKs, AAxxx
    let (mut counts, mut cards, mut n) = ([0u8; 13], 0u64, 0);
    let mut it = w.chars().peekable();
    while let Some(c) = it.next() {
        if c == 'x' {
            n += 1;
            continue;
        }
        let r = rank_of(c).ok_or_else(unknown)?;
        counts[r as usize] += 1;
        n += 1;
        if let Some(s) = it.peek().and_then(|c| "cdhs".find(*c)) {
            it.next();
            let bit = 1u64 << (r as usize * 4 + s);
            if cards & bit != 0 {
                return Err(format!("“{word}” repeats a card"));
            }
            cards |= bit;
        }
    }
    if n > 5 {
        return Err(format!("“{word}” is more than five cards"));
    }
    if counts.iter().any(|&c| c > 4) {
        return Err(format!("“{word}” has five of a rank"));
    }
    if counts.iter().all(|&c| c == 0) {
        return Err(unknown());
    }
    Ok(Holds { counts, cards })
}

impl HandExpr {
    /// Parse an expression; `Ok(None)` for blank text. The error is a short
    /// message for the person who typed it.
    pub fn parse(text: &str, scope: Scope) -> Result<Option<HandExpr>, String> {
        let toks = lex(text)?;
        if toks.is_empty() {
            return Ok(None);
        }
        let mut p = Parser { toks, at: 0, scope };
        let root = p.or(0)?;
        match p.peek() {
            None => Ok(Some(HandExpr { text: text.trim().to_string(), root })),
            Some(')') => Err("“)” without “(”".into()),
            Some(c) => Err(format!("unexpected “{c}”")),
        }
    }

    /// the text it was parsed from
    pub fn text(&self) -> &str {
        &self.text
    }

    /// does a holding match, ignoring any board? Board terms never match.
    pub fn matches_hole(&self, cards: &[u8; 5]) -> bool {
        eval(&self.root, &Hand::new(cards), None)
    }

    /// does a holding match on this board?
    pub fn matches_on(&self, cards: &[u8; 5], board: &BoardCtx) -> bool {
        eval(&self.root, &Hand::new(cards), Some(board))
    }
}

/* ---------------- matching ---------------- */

struct Hand {
    cards: [u8; 5],
    mask: u64,
    counts: [u8; 13],
    /// ranks held in each suit
    suits: [u16; 4],
    ranks: u16,
}

impl Hand {
    #[inline]
    fn new(cards: &[u8; 5]) -> Hand {
        let mut h = Hand { cards: *cards, mask: 0, counts: [0; 13], suits: [0; 4], ranks: 0 };
        for &c in cards {
            let (r, s) = ((c >> 2) as usize, (c & 3) as usize);
            h.mask |= 1 << c;
            h.counts[r] += 1;
            h.suits[s] |= 1 << r;
            h.ranks |= 1 << r;
        }
        h
    }

    /// one bit per pair of different ranks held
    fn rank_pairs(&self) -> u128 {
        let mut out = 0u128;
        let mut m = self.ranks;
        while m != 0 {
            let a = m.trailing_zeros();
            m &= m - 1;
            let mut r = m;
            while r != 0 {
                out |= 1 << pair_bit(a, r.trailing_zeros());
                r &= r - 1;
            }
        }
        out
    }
}

/// bit index of a pair of ranks a < b
#[inline]
fn pair_bit(a: u32, b: u32) -> u32 {
    b * (b - 1) / 2 + a
}

/// the rank windows that make a straight, as rank masks (wheel first)
fn windows() -> impl Iterator<Item = u16> {
    std::iter::once(0x100F).chain((0..9).map(|lo| 0x1F << lo))
}

/// rank pairs that complete a straight with three ranks from `board`
fn straight_pairs(board: u16) -> u128 {
    let mut out = 0u128;
    for w in windows() {
        for b in 1..13u32 {
            for a in 0..b {
                let two = 1u16 << a | 1 << b;
                if two & w == two && (w & !two) & !board == 0 {
                    out |= 1 << pair_bit(a, b);
                }
            }
        }
    }
    out
}

/// A board prepared for matching many holdings.
pub struct BoardCtx {
    /// every three-card subset
    triples: Vec<[usize; 3]>,
    ranks: u16,
    counts: [u8; 13],
    suits: [u16; 4],
    /// highest and second-highest rank on the board
    top: u8,
    second: Option<u8>,
    /// value of the best possible hand
    nuts: u32,
    straight_now: u128,
    straight_with: [u128; 13],
    complete: bool,
}

impl BoardCtx {
    /// `board`: 3 to 5 distinct cards
    pub fn new(board: &[usize]) -> BoardCtx {
        let mut triples = Vec::new();
        for i in 0..board.len() {
            for j in i + 1..board.len() {
                for k in j + 1..board.len() {
                    triples.push([board[i], board[j], board[k]]);
                }
            }
        }
        let (mut ranks, mut counts, mut suits) = (0u16, [0u8; 13], [0u16; 4]);
        for &c in board {
            ranks |= 1 << (c >> 2);
            counts[c >> 2] += 1;
            suits[c & 3] |= 1 << (c >> 2);
        }
        let top = 15 - ranks.leading_zeros() as u8;
        let rest = ranks & !(1 << top);
        let mut ctx = BoardCtx {
            triples,
            ranks,
            counts,
            suits,
            top,
            second: (rest != 0).then(|| 15 - rest.leading_zeros() as u8),
            nuts: 0,
            straight_now: straight_pairs(ranks),
            straight_with: std::array::from_fn(|r| straight_pairs(ranks | 1 << r)),
            complete: board.len() == 5,
        };
        let deck: Vec<usize> = (0..52).filter(|c| !board.contains(c)).collect();
        for (i, &a) in deck.iter().enumerate() {
            for &b in &deck[i + 1..] {
                ctx.nuts = ctx.nuts.max(ctx.best_with(a, b));
            }
        }
        ctx
    }

    #[inline]
    fn best_with(&self, a: usize, b: usize) -> u32 {
        let t = tables();
        self.triples.iter().map(|&[x, y, z]| t.eval5([a, b, x, y, z])).max().unwrap_or(0)
    }

    /// value of the best Omaha hand right now (category = value >> 24)
    fn value(&self, h: &Hand) -> u32 {
        let c = h.cards.map(|x| x as usize);
        let mut best = 0;
        for i in 0..5 {
            for j in i + 1..5 {
                best = best.max(self.best_with(c[i], c[j]));
            }
        }
        best
    }

    /// cards that would give this hand its first straight
    fn straight_outs(&self, h: &Hand) -> u8 {
        if self.complete {
            return 0;
        }
        let pairs = h.rank_pairs();
        if pairs & self.straight_now != 0 {
            return 0;
        }
        (0..13)
            .filter(|&r| pairs & self.straight_with[r] != 0)
            .map(|r| 4 - self.counts[r] - h.counts[r])
            .sum()
    }
}

fn eval(n: &Node, h: &Hand, b: Option<&BoardCtx>) -> bool {
    match n {
        Node::Or(v) => v.iter().any(|x| eval(x, h, b)),
        Node::And(v) => v.iter().all(|x| eval(x, h, b)),
        Node::Not(x) => !eval(x, h, b),
        Node::Is(t) => test(t, h, b),
    }
}

fn test(t: &Test, h: &Hand, b: Option<&BoardCtx>) -> bool {
    use Test::*;
    let suited = || h.suits.iter().filter(|m| m.count_ones() >= 2).count();
    match t {
        Holds { counts, cards } => h.mask & cards == *cards && h.counts.iter().zip(counts).all(|(a, b)| a >= b),
        PairIn(lo, hi) => (*lo..=*hi).any(|r| h.counts[r as usize] >= 2),
        DoubleSuited => suited() == 2,
        SingleSuited => suited() == 1,
        SuitedAce => h.suits.iter().any(|&m| m & 1 << 12 != 0 && m.count_ones() >= 2),
        DoublePaired => h.counts.iter().filter(|&&c| c >= 2).count() == 2,
        ThreeOfRank => h.counts.iter().any(|&c| c >= 3),
        Rundown => {
            // aces also count low
            let span = |m: u32| 32 - m.leading_zeros() - m.trailing_zeros();
            let low = (h.ranks as u32 & !(1 << 12)) << 1 | u32::from(h.ranks >> 12 & 1);
            h.ranks.count_ones() == 5 && (span(h.ranks as u32) <= 6 || span(low) <= 6)
        }
        Run4 => {
            let m = (h.ranks as u32) << 1 | u32::from(h.ranks >> 12 & 1);
            (0..11).any(|lo| m >> lo & 0xF == 0xF)
        }
        Broadway => h.ranks & 0xFF == 0,
        _ => b.is_some_and(|b| test_board(t, h, b)),
    }
}

fn test_board(t: &Test, h: &Hand, b: &BoardCtx) -> bool {
    use Test::*;
    match t {
        Made { cat, or_better } => {
            let c = (b.value(h) >> 24) as u8;
            if *or_better { c >= *cat } else { c == *cat }
        }
        Set => (0..13).any(|r| h.counts[r] >= 2 && b.counts[r] == 1),
        TopPair => h.counts[b.top as usize] >= 1,
        TopTwo => h.counts[b.top as usize] >= 1 && b.second.is_some_and(|s| h.counts[s as usize] >= 1),
        OverPair => (b.top + 1..13).any(|r| h.counts[r as usize] >= 2),
        Nuts => b.value(h) == b.nuts,
        FlushDraw => !b.complete && (0..4).any(|s| b.suits[s].count_ones() == 2 && h.suits[s].count_ones() >= 2),
        NutFlushDraw => {
            !b.complete
                && (0..4).any(|s| {
                    let free = !b.suits[s] & 0x1FFF;
                    let best = 1u16 << (15 - free.leading_zeros());
                    b.suits[s].count_ones() == 2 && h.suits[s].count_ones() >= 2 && h.suits[s] & best != 0
                })
        }
        StraightOuts(lo, hi) => (*lo..=*hi).contains(&b.straight_outs(h)),
        _ => false,
    }
}

const RANK_WORDS: [&str; 13] = ["Twos", "Threes", "Fours", "Fives", "Sixes", "Sevens", "Eights", "Nines", "Tens", "Jacks", "Queens", "Kings", "Aces"];

/// A short name for a hand, as a player would call it: "Aces, double-suited"
/// without a board, "Top set with a flush draw" on one.
pub fn describe(cards: &[u8; 5], board: Option<&BoardCtx>) -> String {
    use Test::*;
    let h = Hand::new(cards);
    let is = |t: Test| test(&t, &h, board);
    let Some(b) = board else {
        let pairs: Vec<usize> = (0..13).rev().filter(|&r| h.counts[r] >= 2).collect();
        let name = match pairs[..] {
            _ if is(Rundown) => "Rundown".into(),
            [r] if h.counts[r] >= 3 => format!("Three {}", RANK_WORDS[r].to_lowercase()),
            [r] => RANK_WORDS[r].to_string(),
            [r, q, ..] => format!("{} and {}", RANK_WORDS[r], RANK_WORDS[q].to_lowercase()),
            [] if is(Broadway) => "Broadway cards".into(),
            [] if is(Run4) => "Four in a row".into(),
            [] => {
                let top = 15 - h.ranks.leading_zeros() as usize;
                ["Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten", "Jack", "Queen", "King", "Ace"][top].to_string() + "-high"
            }
        };
        return name + if is(DoubleSuited) { ", double-suited" } else if is(SingleSuited) { ", suited" } else { "" };
    };
    let nuts = is(Nuts);
    let mut made = match b.value(&h) >> 24 {
        8 => "Straight flush",
        7 => "Quads",
        6 => "Full house",
        5 if nuts => "Nut flush",
        5 => "Flush",
        4 if nuts => "Nut straight",
        4 => "Straight",
        3 if is(Set) => match (0..13).rev().filter(|&r| b.counts[r] > 0).position(|r| h.counts[r] >= 2) {
            Some(0) => "Top set",
            Some(1) => "Middle set",
            _ => "Set",
        },
        3 => "Trips",
        2 if is(TopTwo) => "Top two pair",
        2 => "Two pair",
        1 if is(OverPair) => "Overpair",
        1 if is(TopPair) => "Top pair",
        1 => "Pair",
        _ => "",
    }
    .to_string();
    let mut draws = Vec::new();
    if is(NutFlushDraw) {
        draws.push("nut flush draw");
    } else if is(FlushDraw) {
        draws.push("flush draw");
    }
    match b.straight_outs(&h) {
        _ if b.value(&h) >> 24 >= 5 => {} // already better than a straight
        9.. => draws.push("wrap"),
        8 => draws.push("straight draw"),
        1.. if draws.is_empty() => draws.push("gutshot"),
        _ => {}
    }
    let draws = draws.join(" and a ");
    if made.is_empty() {
        if draws.is_empty() {
            return "No pair".into();
        }
        return draws[..1].to_uppercase() + &draws[1..];
    }
    // draws are beside the point with a full house or better
    if !draws.is_empty() && b.value(&h) >> 24 < 6 {
        made += " with a ";
        made += &draws;
    }
    made
}

impl std::fmt::Debug for BoardCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BoardCtx(ranks {:013b})", self.ranks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::parse_cards;

    fn hand(s: &str) -> [u8; 5] {
        let v: Vec<u8> = parse_cards(s, 5).unwrap().into_iter().map(|c| c as u8).collect();
        v.try_into().unwrap()
    }
    fn start(e: &str, h: &str) -> bool {
        HandExpr::parse(e, Scope::Start).unwrap().unwrap().matches_hole(&hand(h))
    }
    fn on(e: &str, h: &str, b: &str) -> bool {
        let ctx = BoardCtx::new(&parse_cards(b, 5).unwrap());
        HandExpr::parse(e, Scope::Board).unwrap().unwrap().matches_on(&hand(h), &ctx)
    }

    #[test]
    fn starting_hands() {
        for (e, h, want) in [
            ("AA", "AhAdKcKd7c", true),
            ("aa", "AhKdKcQd7c", false),
            ("AAxxx", "AhAdKcQd7c", true),
            ("AAK", "AhAdKcQd7c", true),
            ("KQJT", "KhQdJcTd2c", true),
            ("QQ+", "KhKdJcTd2c", true),
            ("QQ+", "JhJdAcTd2c", false),
            ("99-QQ", "JhJdAcTd2c", true),
            ("QQ-99", "8h8dAcTd2c", false),
            ("AsKs", "AsKs2c3d4h", true),
            ("AsKs", "AsKh2c3d4h", false),
            ("ds", "AhKhQdJd2c", true),
            ("ds", "AhKhQh2h3d", false),
            ("ss", "AhKhQh2h3d", true),
            ("ss", "AhKhQdJc2s", true),
            ("sa", "AhKdQhJc2s", true),
            ("sa", "AhKdQdJc2s", false),
            ("pp", "AhKdQdJcAs", true),
            ("2pp", "AhAdKcKd7c", true),
            ("2pp", "AhAdAcKd7c", false),
            ("ppp", "AhAdAcKd7c", true),
            ("rundown", "9s8s7d6h5c", true),
            ("rundown", "Ts8s7d6h5c", true),
            ("rundown", "Js8s7d6h5c", false),
            ("rundown", "Ah2s3d4h6c", true),
            ("rundown", "AhKsQdJhTc", true),
            ("rundown", "9s9d7d6h5c", false),
            ("run4", "9s8s7d6h2c", true),
            ("run4", "Ah2s3d4h9c", true),
            ("run4", "9s8s7d5h2c", false),
            ("broadway", "AhKsQdJhTc", true),
            ("broadway", "AhKsQdJh9c", false),
            // operators: and binds tighter than or, space means and
            ("AA:ds, KK", "AhAdKc7s2c", false),
            ("AA:ds, KK", "KhKd3c7s2c", true),
            ("AA ds", "AhKhAdQd2c", true),
            ("AA:!ds", "AhKhAdQd2c", false),
            ("(AA,KK):ds", "KhQhKdJd2c", true),
            ("!!AA", "AhAdKcQd7c", true),
            ("AA,", "AhAdKcQd7c", true),
        ] {
            assert_eq!(start(e, h), want, "{e} vs {h}");
        }
    }

    #[test]
    fn board_hands() {
        for (e, h, b, want) in [
            ("set", "7h7dAcKd2c", "7sQhJd", true),
            ("set", "7h8dAcKd2c", "7sQhJd", false),
            ("trips+", "7h7dAcKd2c", "7sQhJd", true),
            ("2p", "QcJcAcKd2c", "7sQhJd", true),
            ("pair", "QcJcAcKd2c", "7sQhJd", false),
            ("top2", "QcJcAc4d2c", "7sQhJd", true),
            ("toppair", "QcTcAc4d2c", "7sQhJd", true),
            ("overpair", "KcKhAc4d2c", "7sQhJd", true),
            ("overpair", "JcJhAc4d2c", "7sQhJd", false),
            // Omaha: one spade in hand never makes or draws to a flush
            ("flush", "AsKd2c3h4h", "7s8sJs", false),
            ("flush", "AsKs2c3h4h", "7s8sJs", true),
            ("nuts", "AsKs2c3h4h", "7s8sQs", true),
            ("nuts", "AsKd2c3h4h", "7s8sQs", false),
            ("fd", "9sKs2c3h4h", "7s8sJd", true),
            ("nfd", "9sKs2c3h4h", "7s8sJd", false),
            ("nfd", "9sAs2c3h4h", "7s8sJd", true),
            ("nfd", "9sKs2c3h4h", "As8sJd", true),
            ("fd", "9sKd2c3h4h", "7s8sJd", false),
            // no draws on the river
            ("fd", "9sKs2c3h4h", "7s8sJd2d2h", false),
            ("gs,oe", "JhTd7c6s2d", "9s8d2c3c4h", false),
            // the 20-out wrap: J T 7 6 on 9 8 x
            ("bigwrap", "JhTd7c6sKd", "9s8d2c", true),
            ("wrap", "JhTd7c6sKd", "9s8d2c", true),
            ("gs", "KhQd3c3s2d", "Js9d2c", true),
            ("oe", "KhQd3c3s2d", "Js9d2c", false),
            // a made straight is not a draw
            ("oe", "QhJd3c3s2d", "Ts9d8c", false),
            ("straight", "QhJd3c3s2d", "Ts9d8c", true),
            // hole-card terms work in a board filter too
            ("AA:nfd", "AsAh5s3h4h", "7s8sJd", true),
        ] {
            assert_eq!(on(e, h, b), want, "{e} vs {h} on {b}");
        }
    }

    #[test]
    fn wrap_out_counts() {
        let outs = |h: &str, b: &str| BoardCtx::new(&parse_cards(b, 5).unwrap()).straight_outs(&Hand::new(&hand(h)));
        assert_eq!(outs("JhTd7c6sKd", "9s8d2c"), 20);
        assert_eq!(outs("JhTd3c3s3d", "9s8d2c"), 8); // open-ended
        assert_eq!(outs("KhQd3c3s3d", "Js9d2c"), 4); // needs a ten
    }

    #[test]
    fn mistakes_are_explained() {
        let err = |s: &str, k| HandExpr::parse(s, k).unwrap_err();
        assert!(err("bogus", Scope::Start).contains("not a hand type"));
        assert!(err("AA:fd", Scope::Start).contains("depends on the board"));
        assert!(err("(AA", Scope::Start).contains("missing “)”"));
        assert!(err("AA)", Scope::Start).contains("without"));
        assert!(err("AA:", Scope::Start).contains("missing"));
        assert!(err("AAAAA", Scope::Start).contains("five of a rank"));
        assert!(err("AsAs", Scope::Start).contains("repeats"));
        assert!(err("AKQJT9", Scope::Start).contains("more than five"));
        assert!(err("AK+", Scope::Start).contains("not a hand type"));
        assert!(err("AA#", Scope::Start).contains("unexpected"));
        assert!(err("xx", Scope::Start).contains("not a hand type"));
        assert!(err(&"(".repeat(100), Scope::Start).contains("nested"));
        assert_eq!(HandExpr::parse("  ", Scope::Start), Ok(None));
    }

    #[test]
    fn names() {
        let mut wrong = Vec::new();
        for (h, b, want) in [
            ("AhAdKcKd7c", "", "Aces and kings, double-suited"),
            ("AhAsKc9d7c", "", "Aces, suited"),
            ("AhAsKc9d7d", "", "Aces, suited"),
            ("9s8h7d6h5c", "", "Rundown, suited"),
            ("8h8d8c2d2s", "", "Eights and twos, suited"),
            ("8h8d8c3s2h", "", "Three eights, suited"),
            ("Kh9d8c3s2h", "", "King-high, suited"),
            ("QsQdTh9h8d", "QhJh4s", "Top set with a flush draw and a wrap"),
            ("JsJcAcTd3s", "QhJh4s", "Middle set with a gutshot"),
            ("AhAdKhTc9c", "QhJh4s", "Overpair with a nut flush draw and a wrap"),
            ("KhQsJc3s9d", "Th9s4c", "Pair with a wrap"),
            ("2h2s3c3sKd", "Th9s4c", "Pair"),
            ("7h8s2c3sKd", "ThQs4c", "No pair"),
            ("Kd9c2d3s4h", "QsJdTh", "Straight"),
            ("AdKd4c2d3s", "QsJdTd", "Nut straight with a nut flush draw"),
            ("AdKd5c5d3s", "QdJd4d", "Nut flush"),
            ("QsKdJd5c3s", "QdQc4d", "Trips with a flush draw"),
            ("4sQh5c5d3s", "QdQc4d", "Full house"),
        ] {
            let b = parse_cards(b, 5).unwrap();
            let ctx = (!b.is_empty()).then(|| BoardCtx::new(&b));
            let got = describe(&hand(h), ctx.as_ref());
            if got != want {
                wrong.push(format!("{h}: {got}, not {want}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// every term in the help text parses
    #[test]
    fn help_is_accurate() {
        for (scope, terms, _) in HELP {
            for t in terms.split_whitespace() {
                HandExpr::parse(t, *scope).unwrap_or_else(|e| panic!("{t}: {e}"));
            }
        }
    }

    /// known counts over all C(52,5) holdings
    #[test]
    fn starting_hand_counts() {
        let count = |e: &str| {
            let x = HandExpr::parse(e, Scope::Start).unwrap().unwrap();
            let mut n = 0u32;
            for a in 0..48u8 {
                for b in a + 1..49 {
                    for c in b + 1..50 {
                        for d in c + 1..51 {
                            for e in d + 1..52 {
                                n += u32::from(x.matches_hole(&[a, b, c, d, e]));
                            }
                        }
                    }
                }
            }
            n
        };
        // C(4,2)C(48,3) + C(4,3)C(48,2) + C(48,1)
        assert_eq!(count("AA"), 6 * 17296 + 4 * 1128 + 48);
        // five different ranks: C(13,5) * 4^5
        assert_eq!(count("!pp"), 1287 * 1024);
        // 2+2+1 and 3+2 suit patterns
        assert_eq!(count("ds"), 6 * 78 * 78 * 26 + 12 * 286 * 78);
    }
}
