//! A player's range: which hands they are dealt, and which of those they
//! still hold on each street. A street narrows by a band of the hands left,
//! by hand types on that board, and by painted squares: hundredths of all
//! hands, ranked on that street.

use plo5::api::{cells_str, parse_cells, parse_player_spec};
use plo5::handtypes::{HandExpr, Scope};
use plo5::{Player, ALL_CELLS};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::calc::{fmt_num, Boards};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Band {
    pub lo: f64,
    pub hi: f64,
}

impl Default for Band {
    fn default() -> Self {
        Band::FULL
    }
}

impl Band {
    pub const FULL: Band = Band { lo: 0.0, hi: 100.0 };

    pub fn new(lo: i32, hi: i32) -> Band {
        Band { lo: lo.clamp(0, 99) as f64, hi: hi.clamp(1, 100) as f64 }
    }
    pub fn active(&self) -> bool {
        self.lo > 0.0 || self.hi < 100.0
    }
    fn empty(&self) -> bool {
        self.hi <= self.lo
    }
    fn clamped(self) -> Band {
        Band { lo: self.lo.clamp(0.0, 100.0), hi: self.hi.clamp(0.0, 100.0) }
    }
    /// is it the top `n` percent for one of these?
    pub fn is_top(&self, tops: &[i32]) -> bool {
        self.hi == 100.0 && tops.iter().any(|&t| self.lo == 100.0 - t as f64)
    }
    fn text(&self) -> String {
        format!("{}-{}", fmt_num(self.lo), fmt_num(self.hi))
    }
    /// "top 40%"
    fn words(&self) -> String {
        match (self.lo, self.hi) {
            (lo, 100.0) => format!("top {}%", fmt_num(100.0 - lo)),
            (0.0, hi) => format!("bottom {}%", fmt_num(hi)),
            (lo, hi) => format!("{}% to {}%", fmt_num(100.0 - hi), fmt_num(100.0 - lo)),
        }
    }
    fn cells(&self) -> u128 {
        (0..100).filter(|&i| i as f64 + 0.5 >= self.lo && (i as f64 + 0.5) < self.hi).fold(0, |m, i| m | 1 << i)
    }
}

/// painted squares: bit i is the hundredth i of all hands, 0 the weakest
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cells(pub u128);

impl Default for Cells {
    fn default() -> Self {
        Cells(ALL_CELLS)
    }
}

impl Cells {
    pub fn all(&self) -> bool {
        self.0 == ALL_CELLS
    }
    /// the band these squares make, if they are in one piece
    fn band(&self) -> Option<Band> {
        let (lo, n) = (self.0.trailing_zeros(), self.0.count_ones());
        (n > 0 && self.0 >> lo == (1 << n) - 1).then(|| Band { lo: lo as f64, hi: (lo + n) as f64 })
    }
}

impl Serialize for Cells {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&cells_str(self.0))
    }
}

impl<'de> Deserialize<'de> for Cells {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(if s == "none" { Cells(0) } else { parse_cells(&s).map(Cells).unwrap_or_default() })
    }
}

/// what a range keeps on one street
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Street {
    /// of the hands left, by strength
    pub band: Band,
    /// hand types on the board
    pub made: String,
    pub cells: Cells,
}

/// Also what a saved range holds. Fields added later must have defaults:
/// state files outlive app versions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "RangeFile")]
pub struct Range {
    /// before the flop: a band or painted squares, and starting-hand types
    pub pre: Band,
    pub pre_cells: Cells,
    pub start: String,
    /// flop, turn, river
    pub streets: [Street; 3],
    /// the band and types of a file from before streets were kept apart;
    /// `settle` puts them where they belong
    #[serde(skip)]
    old: Option<(Band, String)>,
}

/// how files hold a range, old ones too
#[derive(Deserialize, Default)]
#[serde(default)]
struct RangeFile {
    pre: Band,
    pre_cells: Cells,
    start: String,
    streets: Option<[Street; 3]>,
    lo: Option<f64>,
    hi: Option<f64>,
    chain: [Band; 2],
    made: String,
}

impl From<RangeFile> for Range {
    fn from(f: RangeFile) -> Range {
        let mut r = Range { pre: f.pre, pre_cells: f.pre_cells, start: f.start, ..Range::default() };
        match f.streets {
            Some(s) => r.streets = s,
            None => {
                r.streets[0].band = f.chain[0];
                r.streets[1].band = f.chain[1];
                r.old = Some((Band { lo: f.lo.unwrap_or(0.0), hi: f.hi.unwrap_or(100.0) }, f.made));
            }
        }
        r
    }
}

/// longest hand-type text accepted
const EXPR_MAX: usize = 200;
/// street names in specs, and in words
pub const STREET_KEYS: [&str; 4] = ["pre", "flop", "turn", "river"];

/// the hand types with buttons, and what they are called in a sentence
const WORDS: [(&str, &str); 16] = [
    ("pp", "pairs"),
    ("AA", "aces"),
    ("rundown", "rundowns"),
    ("ds", "double-suited"),
    ("sa", "suited ace"),
    ("2p+", "two pair or better"),
    ("set", "a set"),
    ("wrap", "a wrap"),
    ("oe", "an open-ender"),
    ("fd", "a flush draw"),
    ("nfd", "the nut flush draw"),
    ("overpair", "an overpair"),
    ("trips", "trips"),
    ("straight", "a straight"),
    ("flush", "a flush"),
    ("full+", "a full house or better"),
];

/// hand types in words, or as typed if there are no words for one of them
fn type_words(text: &str) -> String {
    let word = |t: &str| WORDS.iter().find(|w| w.0.eq_ignore_ascii_case(t.trim())).map(|w| w.1);
    let v: Option<Vec<&str>> = text.split([',', '|']).filter(|t| !t.trim().is_empty()).map(word).collect();
    match v.as_deref() {
        None => text.trim().to_string(),
        Some([]) => String::new(),
        Some([one]) => one.to_string(),
        Some([first @ .., last]) => {
            let first = first.join(", ");
            format!("{first}{} or {last}", if first.contains(" or ") { "," } else { "" })
        }
    }
}

pub fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

impl Range {
    /// dealt from the top `top` percent
    pub fn top(top: f64) -> Range {
        Range { pre: Band { lo: 100.0 - top, hi: 100.0 }, ..Range::default() }
    }

    pub fn sane(mut self) -> Range {
        self.pre = self.pre.clamped();
        let text = |t: &mut String| {
            t.retain(|c| !c.is_control());
            if t.chars().count() > EXPR_MAX {
                t.clear();
            }
        };
        text(&mut self.start);
        for s in &mut self.streets {
            s.band = s.band.clamped();
            text(&mut s.made);
        }
        self
    }

    /// an old file's range applied to the street its table was on
    pub fn settle(&mut self, street: usize) {
        let Some((band, made)) = self.old.take() else { return };
        if street > 0 {
            self.streets[street - 1].band = band;
        } else if band.active() && !self.pre.active() {
            self.pre = band;
        }
        self.streets[street.max(1) - 1].made = made;
    }

    /// does it need the ranking of all starting hands?
    pub fn needs_table(&self, street: usize) -> bool {
        street == 0 || self.pre.active() || !self.pre_cells.all()
    }

    /// what is painted in on a street, 0 before the flop
    pub fn painted(&self, street: usize) -> u128 {
        if street == 0 { self.pre_cells.0 & self.pre.cells() } else { self.streets[street - 1].cells.0 }
    }

    pub fn paint(&mut self, street: usize, cells: u128) {
        let cells = Cells(cells & ALL_CELLS);
        if street > 0 {
            self.streets[street - 1].cells = cells;
        } else if let Some(b) = cells.band() {
            // one piece: the same as a band, which reads better
            (self.pre, self.pre_cells) = (b, Cells::default());
        } else {
            (self.pre, self.pre_cells) = (Band::FULL, cells);
        }
    }

    /// does the band of street k (0 = flop) apply?
    fn band_applies(b: Boards, k: usize) -> bool {
        k + 1 == b.street || b.single > 0 && k < b.street
    }

    /// why it holds nothing or cannot be read, or None
    pub fn problem(&self, b: Boards) -> Option<String> {
        if self.pre.empty() || self.painted(0) == 0 {
            return Some("nothing is left before the flop".into());
        }
        if let Err(e) = HandExpr::parse(&self.start, Scope::Start) {
            return Some(format!("starting hands: {e}"));
        }
        for (k, s) in self.streets.iter().enumerate().take(b.street) {
            if Range::band_applies(b, k) && s.band.empty() || s.cells.0 == 0 {
                return Some(format!("nothing is left on the {}", STREET_KEYS[k + 1]));
            }
            if let Err(e) = HandExpr::parse(&s.made, Scope::Board) {
                return Some(format!("on the {}: {e}", STREET_KEYS[k + 1]));
            }
        }
        None
    }

    /// the engine's spec for this range (see engine/src/api.rs), leaving
    /// out what does not apply to the boards yet
    pub fn spec(&self, b: Boards) -> String {
        let mut s = String::new();
        let pre = b.street > 0 && self.pre.active();
        let start = self.start.trim();
        if pre || !start.is_empty() {
            s += &format!("[{}{}{start}]", if pre { self.pre.text() } else { String::new() }, if start.is_empty() { "" } else { ";" });
        }
        let on = &self.streets[..b.street];
        match on.split_last() {
            None => s += &self.pre.text(),
            Some((now, before)) => {
                if b.single > 0 {
                    let n = before.iter().rposition(|x| x.band.active()).map_or(0, |i| i + 1);
                    before[..n].iter().for_each(|x| s += &format!("{}>", x.band.text()));
                }
                s += &now.band.text();
                if !now.made.trim().is_empty() {
                    s += &format!("{{{}}}", now.made.trim());
                }
            }
        }
        if !self.pre_cells.all() {
            s += &format!("/pre {}", cells_str(self.pre_cells.0));
        }
        for (k, x) in on.iter().enumerate() {
            let cells = if x.cells.all() { String::new() } else { format!(" {}", cells_str(x.cells.0)) };
            let made = if k + 1 == b.street || x.made.trim().is_empty() { String::new() } else { format!(" {{{}}}", x.made.trim()) };
            if !(cells.is_empty() && made.is_empty()) {
                s += &format!("/{}{cells}{made}", STREET_KEYS[k + 1]);
            }
        }
        s
    }

    /// read the text `spec` writes, or "40%" for the top 40%; streets the
    /// board has not reached stay as they are
    pub fn parse(&self, text: &str, b: Boards) -> Result<Range, String> {
        let t = text.trim();
        let bad = || "Write a range as 60-100, the weakest and strongest percent, or as 40%, the top 40%.".to_string();
        let t = match t.strip_suffix('%').filter(|n| !n.contains('-')) {
            Some(n) => {
                let top: f64 = n.trim().trim_start_matches(|c: char| c.is_alphabetic() || c == ' ').parse().map_err(|_| bad())?;
                format!("{}-100", fmt_num(100.0 - top))
            }
            None if t.is_empty() => "0-100".into(),
            // [70-100;AA] alone: all of those, whatever they make
            None => match t.split_once(']') {
                Some((pre, rest)) if t.starts_with('[') && (rest.trim().is_empty() || rest.trim_start().starts_with(['{', '/'])) => format!("{pre}]0-100{rest}"),
                _ => t.into(),
            },
        };
        let spec = match parse_player_spec(&t) {
            Ok(Player::Range(s)) => s,
            Err(e) if !e.starts_with("cannot parse") => return Err(capital(&e)),
            _ => return Err(bad()),
        };
        let mut r = self.clone();
        let band = |(lo, hi): (f64, f64)| Band { lo, hi };
        let text = |x: &Option<HandExpr>| x.as_ref().map_or(String::new(), |x| x.text().to_string());
        r.start = text(&spec.start);
        r.pre = spec.pre.map_or(Band::FULL, band);
        r.pre_cells = Cells::default();
        r.streets[..b.street].iter_mut().for_each(|s| *s = Street::default());
        let main = Band { lo: spec.lo, hi: spec.hi };
        if b.street == 0 {
            if spec.made.is_some() || !spec.chain.is_empty() {
                return Err("Parts after > and in { } need a flop.".into());
            }
            if main.active() {
                r.pre = main;
            }
        } else {
            if spec.chain.len() >= b.street || b.single == 0 && !spec.chain.is_empty() {
                return Err("There are more parts between > than streets.".into());
            }
            for (s, &c) in r.streets.iter_mut().zip(&spec.chain) {
                s.band = band(c);
            }
            r.streets[b.street - 1].band = main;
            r.streets[b.street - 1].made = text(&spec.made);
        }
        for f in &spec.streets {
            let cells = f.cells.unwrap_or(ALL_CELLS);
            if f.cards == 0 {
                r.pre_cells.0 &= cells;
                continue;
            }
            let s = &mut r.streets[f.cards - 3];
            s.cells.0 &= cells;
            match (&f.made, s.made.is_empty()) {
                (Some(m), true) => s.made = m.text().into(),
                (Some(m), false) => s.made = format!("({}):({})", s.made, m.text()),
                _ => {}
            }
        }
        Ok(r)
    }

    /// In words, in two parts: the hands dealt, and what is left of them on
    /// the board. `here`: about this table, not about any.
    pub fn words(&self, b: Boards, here: bool) -> (String, String) {
        let mut pre = Vec::new();
        if self.pre.active() {
            pre.push(self.pre.words());
        }
        if !self.pre_cells.all() {
            pre.push(format!("a painted {}%", self.pre_cells.0.count_ones()));
        }
        let start = type_words(&self.start);
        let first = match (pre.join(", "), start) {
            (p, s) if p.is_empty() && s.is_empty() => "Any hand".into(),
            (p, s) if s.is_empty() => format!("{} of hands", capital(&p)),
            (p, s) if p.is_empty() => capital(&s),
            (p, s) => format!("{}: {s}", capital(&p)),
        };
        let mut after = Vec::new();
        for (k, s) in self.streets.iter().enumerate().take(b.street) {
            let street = format!("{} {}", if here && k + 1 == b.street { "this" } else { "the" }, STREET_KEYS[k + 1]);
            let mut v = Vec::new();
            if Range::band_applies(b, k) && s.band.active() {
                v.push(s.band.words());
            }
            if !s.cells.all() {
                v.push(format!("a painted {}%", s.cells.0.count_ones()));
            }
            let made = type_words(&s.made);
            match (v.join(", "), made) {
                (v, m) if v.is_empty() && m.is_empty() => {}
                (v, m) if m.is_empty() => after.push(format!("then {v} on {street}")),
                // the last street goes without saying
                (v, m) if v.is_empty() => after.push(if here && k + 1 == b.street { m } else { format!("{m} on {street}") }),
                (v, m) => after.push(format!("then {v} on {street}: {m}")),
            }
        }
        (first, after.join(", "))
    }

    /// one line for lists
    pub fn label(&self, b: Boards) -> String {
        match self.words(b, false) {
            (a, s) if s.is_empty() => a,
            (a, s) => format!("{a}, {s}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOP: Boards = Boards { street: 1, single: 3 };
    const TURN: Boards = Boards { street: 2, single: 4 };
    const NONE: Boards = Boards { street: 0, single: 0 };
    const TWO: Boards = Boards { street: 2, single: 0 };

    #[test]
    fn specs_read_back() {
        let mut r = Range::top(40.0);
        assert_eq!(r.spec(NONE), "60-100");
        assert_eq!(r.spec(FLOP), "[60-100]0-100");
        r.start = "AA:ds".into();
        r.streets[0].band = Band::new(30, 100);
        r.streets[0].made = "fd, wrap".into();
        r.streets[1].made = "set".into();
        // the flop's part stays when the turn comes
        assert_eq!(r.spec(NONE), "[;AA:ds]60-100");
        assert_eq!(r.spec(FLOP), "[60-100;AA:ds]30-100{fd, wrap}");
        assert_eq!(r.spec(TURN), "[60-100;AA:ds]30-100>0-100{set}/flop {fd, wrap}");
        assert_eq!(r.spec(TWO), "[60-100;AA:ds]0-100{set}/flop {fd, wrap}");
        r.paint(0, r.painted(0) | 1);
        r.paint(2, ALL_CELLS ^ (0b11 << 50));
        assert_eq!(r.spec(TURN), "[;AA:ds]30-100>0-100{set}/pre 0-1+60-100/flop {fd, wrap}/turn 0-50+52-100");
        for b in [NONE, FLOP, TURN] {
            let text = r.spec(b);
            assert!(parse_player_spec(&text).is_ok(), "{text}");
            assert_eq!(r.parse(&text, b).unwrap().spec(TURN), r.spec(TURN), "{text}");
        }
        assert_eq!(Range::default().parse("40%", NONE).unwrap(), Range::top(40.0));
        assert_eq!(Range::default().parse(" top 40%", FLOP).unwrap().streets[0].band, Band::new(60, 100));
        assert_eq!(Range::default().parse("[70-100;AA:ds]", FLOP).unwrap().spec(FLOP), "[70-100;AA:ds]0-100");
        assert_eq!(Range::default().parse("[70-100] {set}", FLOP).unwrap().spec(FLOP), "[70-100]0-100{set}");
        for (t, b) in [("huh", FLOP), ("AhAdKcKd7c", FLOP), ("0-100{set}", NONE), ("0-50>0-50", FLOP), ("0-50>0-50", TWO), ("0-100{sets}", FLOP), ("", FLOP)] {
            assert_eq!(Range::default().parse(t, b).is_ok(), t.is_empty(), "{t}");
        }
    }

    #[test]
    fn painting() {
        let mut r = Range::top(40.0);
        r.paint(0, r.painted(0) | 1 << 59);
        assert_eq!((r.pre, r.pre_cells.all()), (Band::new(59, 100), true));
        r.paint(0, r.painted(0) ^ 1 << 70);
        assert_eq!((r.pre.active(), r.pre_cells.0.count_ones()), (false, 40));
        r.paint(0, 0);
        assert!(r.problem(NONE).unwrap().contains("before the flop"));
        r.paint(0, ALL_CELLS);
        assert_eq!(r, Range::default());
        r.paint(1, 0);
        assert_eq!(r.problem(NONE), None);
        assert!(r.problem(FLOP).unwrap().contains("flop"));
    }

    #[test]
    fn in_words() {
        let mut r = Range::top(40.0);
        r.streets[0].band = Band::new(40, 100);
        let two = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(r.words(FLOP, true), two("Top 40% of hands", "then top 60% on this flop"));
        r.streets[0] = Street { made: "2p+, wrap".into(), ..Street::default() };
        assert_eq!(r.words(FLOP, true), two("Top 40% of hands", "two pair or better, or a wrap"));
        assert_eq!(r.words(TURN, true).1, "two pair or better, or a wrap on the flop");
        r = Range { start: "AA".into(), ..Range::default() };
        assert_eq!(r.words(NONE, true), two("Aces", ""));
        assert_eq!(Range::default().label(Boards::ALL), "Any hand");
        r.start = "AA:ds".into();
        assert_eq!(r.label(Boards::ALL), "AA:ds");
    }

    /// what one version saves, it can read back; and files from before
    /// streets were kept apart still load
    #[test]
    fn files() {
        let mut r = Range { start: "rundown".into(), ..Range::top(50.0) };
        r.streets[0] = Street { band: Band::new(30, 90), made: "wrap".into(), cells: Cells(0b1011) };
        r.streets[2].cells = Cells(0);
        let text = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Range>(&text).unwrap(), r);
        let old = r#"{"lo":30,"hi":90,"pre":{"lo":50,"hi":100},"chain":[{"lo":20,"hi":100},{"lo":0,"hi":100}],"start":"AA","made":"set"}"#;
        let read = |street| {
            let mut r: Range = serde_json::from_str(old).unwrap();
            r.settle(street);
            r
        };
        assert_eq!(read(1).spec(FLOP), "[50-100;AA]30-90{set}");
        assert_eq!(read(2).spec(TURN), "[50-100;AA]20-100>30-90{set}");
        let mut plain: Range = serde_json::from_str(r#"{"lo":60,"hi":100}"#).unwrap();
        plain.settle(0);
        assert_eq!(plain, Range::top(40.0));
        let bad = Range { pre: Band { lo: -5.0, hi: 900.0 }, start: "x".repeat(5000), ..Range::default() }.sane();
        assert_eq!((bad.pre, bad.start.len()), (Band::FULL, 0));
    }
}
