//! Equity: Monte Carlo and exact enumeration, single or double board,
//! with fixed, random and range (percentile band) players.
//!
//! The work split, per-thread seeds and sampling order are the same as in
//! the C engine, so a seeded run returns bit-identical numbers.
//!
//! Pot shares are accumulated as integers: single board in units of 1/60
//! pot (1/cnt for cnt <= 6 is a whole number of units), double board in
//! units of 1/120. Sums are exact and independent of the thread split.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::eval::{choose64, tables, BView, OHand, PTab, NCAT};
use crate::handtypes::{BoardCtx, HandExpr};
use crate::rng::{splitmix64, Rng};
use crate::{par_each, take_card, Base, Engine, Error, Progress, RankKey, RankList, Result, MAX_PLAYERS};

/// A range of holdings. Percentiles run from 0 (weakest) to 100.
///
/// It is read in the order a hand is played. `pre` and `start` say which
/// hands get dealt in at all: a band of the preflop table, and a
/// starting-hand type. `chain` then keeps a band of what is left on each
/// earlier street (flop, then turn), and `lo..hi` a band on the current
/// board, each time ranked against the other survivors. `made` then keeps
/// only hands of a type on the current board, and `streets` those that also
/// pass the filters of each street dealt so far.
///
/// With no board, `lo..hi` is a band of the preflop table; `pre` narrows
/// the same table and `chain` and `made` do not apply.
#[derive(Clone, Debug, PartialEq)]
pub struct RangeSpec {
    pub lo: f64,
    pub hi: f64,
    pub chain: Vec<(f64, f64)>,
    pub pre: Option<(f64, f64)>,
    pub start: Option<HandExpr>,
    pub made: Option<HandExpr>,
    pub streets: Vec<StreetFilter>,
}

/// What a range keeps on one street, whatever the later cards. It applies
/// once the board has that many cards (both boards, if there are two).
#[derive(Clone, Debug, PartialEq)]
pub struct StreetFilter {
    /// cards on the board then: 0 (preflop), 3, 4 or 5
    pub cards: usize,
    /// the hundredths of all hands that stay, ranked on that street: bit 0
    /// is the weakest 1%, bit 99 the strongest
    pub cells: Option<u128>,
    /// a hand type on that street's board
    pub made: Option<HandExpr>,
}

/// every bit of [`StreetFilter::cells`]
pub const ALL_CELLS: u128 = (1 << 100) - 1;

/// the hundredth a place in a ranking of `n` hands falls in
#[inline]
pub(crate) fn cell_of(place: u32, n: u32) -> usize {
    (place as u64 * 100 / n as u64) as usize
}

impl RangeSpec {
    /// a plain percentile band
    pub fn band(lo: f64, hi: f64) -> RangeSpec {
        RangeSpec { lo, hi, chain: vec![], pre: None, start: None, made: None, streets: vec![] }
    }

    fn base(&self) -> Base {
        Base { pre: self.pre, start: self.start.clone() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Player {
    /// five known cards
    Fixed([usize; 5]),
    /// a random hand every trial
    Random,
    /// a random hand from a range every trial
    Range(RangeSpec),
}

#[derive(Clone, Debug, Default)]
pub struct EquityResult {
    /// pot share per player, 0..1 (sums to 1)
    pub equity: Vec<f64>,
    /// fraction won outright (double board: clean scoop)
    pub win: Vec<f64>,
    /// fraction tied / split
    pub tie: Vec<f64>,
    /// 95% confidence half-width on equity (0 when exact)
    pub ci95: Vec<f64>,
    /// trials run, or runouts enumerated
    pub samples: u64,
    pub exact: bool,
    /// per player, fraction of showdowns ending in each made-hand category
    pub hand_type: Vec<[f64; NCAT]>,
    /// board B, double-board mode only
    pub hand_type_b: Vec<[f64; NCAT]>,
    /// for range players, how many hands of the range the known cards leave
    pub combos: Vec<Option<u32>>,
}

/// what a filtered hand list depends on: the ranking (None = the preflop
/// table), its band, the preflop / starting / board filters, the boards,
/// and the filters by street
pub(crate) type ListKey = (Option<RankKey>, (f64, f64), Base, Option<HandExpr>, Vec<Vec<usize>>, Vec<StreetFilter>);

/// the hands of a range, weakest first
#[derive(Clone)]
pub(crate) enum HandList {
    /// a slice of a ranking
    Slice(Arc<RankList>, usize, usize),
    /// picked out by a filter
    Picked(Arc<Vec<[u8; 5]>>),
}

impl HandList {
    pub(crate) fn cards(&self) -> &[[u8; 5]] {
        match self {
            HandList::Slice(l, lo, hi) => &l.cards[*lo..*hi],
            HandList::Picked(v) => v,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PType {
    Fixed,
    Random,
    Range,
}

const SHARE_U1: u64 = 60;
const SHARE_U2: u64 = 120;
const SHARE_OF: [u64; MAX_PLAYERS + 1] = [0, 60, 30, 20, 15, 12, 10];
/// clashing draws in a row before a deal is given up as impossible
const MAX_TRIES: u32 = 100_000;
/// with three or more ranges: trials between fresh deals, clashing draws
/// allowed per hand, and fresh deals tried before giving up
const RESTART: u64 = 32;
const REDRAWS: u32 = 1000;
const MAX_DEALS: u32 = 200;
/// evaluate this many boards or more before a fixed hand gets a PTab
const PTAB_MIN_BOARDS: u64 = 20_000;

#[derive(Clone)]
pub(crate) struct Setup<'a> {
    np: usize,
    nboard: usize,
    bcard: [usize; 5],
    db: bool,
    nboard2: usize,
    bcard2: [usize; 5],
    oh: [OHand; MAX_PLAYERS],
    pt: [Option<&'a PTab>; MAX_PLAYERS],
    ptype: [PType; MAX_PLAYERS],
    rtab: [&'a [[u8; 5]]; MAX_PLAYERS],
    nrand: usize,
    nrange: usize,
    avail: Vec<usize>,
    base_used: u64,
}

#[derive(Clone)]
struct Acc {
    trials: u64,
    sum: [u64; MAX_PLAYERS],
    sum2: [u64; MAX_PLAYERS],
    nwin: [u64; MAX_PLAYERS],
    ntie: [u64; MAX_PLAYERS],
    ht: [[u64; NCAT]; MAX_PLAYERS],
    ht_b: [[u64; NCAT]; MAX_PLAYERS],
    failed: bool,
    cancelled: bool,
}

impl Acc {
    fn new(trials: u64) -> Acc {
        Acc {
            trials,
            sum: [0; MAX_PLAYERS],
            sum2: [0; MAX_PLAYERS],
            nwin: [0; MAX_PLAYERS],
            ntie: [0; MAX_PLAYERS],
            ht: [[0; NCAT]; MAX_PLAYERS],
            ht_b: [[0; NCAT]; MAX_PLAYERS],
            failed: false,
            cancelled: false,
        }
    }
}

#[inline(always)]
fn prefetch(p: &[u8; 5]) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        // SAFETY: a prefetch is a hint; it never faults, and p is a valid reference
        std::arch::x86_64::_mm_prefetch(p.as_ptr() as *const i8, std::arch::x86_64::_MM_HINT_T0);
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = p;
}

impl Setup<'_> {
    #[inline(always)]
    fn eval(&self, p: usize, rh: &[OHand; MAX_PLAYERS], v: &BView) -> u16 {
        if let Some(pt) = self.pt[p] {
            return pt.eval(v);
        }
        let t = tables();
        t.ohand_eval(if self.ptype[p] == PType::Fixed { &self.oh[p] } else { &rh[p] }, v)
    }

    #[inline(always)]
    fn score(&self, bc: &[usize; 5], rh: &[OHand; MAX_PLAYERS], w: &mut Acc) {
        let t = tables();
        let v = t.bview(bc);
        let mut x = [0u16; MAX_PLAYERS];
        let (mut best, mut cnt) = (0u16, 0usize);
        for p in 0..self.np {
            let y = self.eval(p, rh, &v);
            x[p] = y;
            w.ht[p][t.ord_cat[y as usize] as usize] += 1;
            if p == 0 || y > best {
                best = y;
                cnt = 1;
            } else if y == best {
                cnt += 1;
            }
        }
        let share = SHARE_OF[cnt];
        for p in 0..self.np {
            if x[p] == best {
                w.sum[p] += share;
                w.sum2[p] += share * share;
                if cnt == 1 { w.nwin[p] += 1 } else { w.ntie[p] += 1 }
            }
        }
    }

    /// double board: each board pays half the pot to its best hand(s)
    #[inline(always)]
    fn score_db(&self, ba: &[usize; 5], bb: &[usize; 5], rh: &[OHand; MAX_PLAYERS], w: &mut Acc) {
        let t = tables();
        let (wa, wb) = (t.bview(ba), t.bview(bb));
        let mut xa = [0u16; MAX_PLAYERS];
        let mut xb = [0u16; MAX_PLAYERS];
        let (mut besta, mut bestb, mut ca, mut cb) = (0u16, 0u16, 0usize, 0usize);
        for p in 0..self.np {
            let (a, b) = (self.eval(p, rh, &wa), self.eval(p, rh, &wb));
            xa[p] = a;
            xb[p] = b;
            w.ht[p][t.ord_cat[a as usize] as usize] += 1;
            w.ht_b[p][t.ord_cat[b as usize] as usize] += 1;
            if p == 0 || a > besta {
                besta = a;
                ca = 1;
            } else if a == besta {
                ca += 1;
            }
            if p == 0 || b > bestb {
                bestb = b;
                cb = 1;
            } else if b == bestb {
                cb += 1;
            }
        }
        for p in 0..self.np {
            let (ina, inb) = (xa[p] == besta, xb[p] == bestb);
            if !ina && !inb {
                continue;
            }
            let share = (if ina { SHARE_OF[ca] } else { 0 }) + (if inb { SHARE_OF[cb] } else { 0 });
            w.sum[p] += share;
            w.sum2[p] += share * share;
            if ina && inb && ca == 1 && cb == 1 { w.nwin[p] += 1 } else { w.ntie[p] += 1 }
        }
    }

    /// Deal every range player a hand, so that each legal combination of
    /// hands is equally likely. Redrawing only the later player when two
    /// hands share a card would favour the earlier player's hands.
    ///
    /// With one or two ranges, all are redrawn on a clash. With more that
    /// takes too long, so the hands `held` from the last trial are redrawn
    /// one player at a time around the others, which has the same long-run
    /// distribution; every `RESTART` trials they are dealt afresh. Returns
    /// the used cards, or None if no legal deal was found.
    #[inline]
    fn deal_ranges(&self, rng: &mut Rng, ranged: &[usize], trial: u64, held: &mut [u64; MAX_PLAYERS], rh: &mut [OHand; MAX_PLAYERS]) -> Option<u64> {
        let t = tables();
        // a hand of p's range clear of `avoid`
        let draw = |rng: &mut Rng, p: usize, avoid: u64, tries: &mut u32, max: u32| loop {
            let cd = &self.rtab[p][rng.below(self.rtab[p].len() as u32) as usize];
            let m = mask_of(cd);
            if m & avoid == 0 {
                return Some((cd, m));
            }
            *tries += 1;
            if *tries >= max {
                return None;
            }
        };
        if let [p] = *ranged {
            let (cd, m) = draw(rng, p, self.base_used, &mut 0, MAX_TRIES)?;
            rh[p] = t.ohand(cd);
            return Some(self.base_used | m);
        }
        if let [p, q] = *ranged {
            let mut tries = 0;
            loop {
                let (c1, m1) = draw(rng, p, self.base_used, &mut tries, MAX_TRIES)?;
                let (c2, m2) = draw(rng, q, self.base_used, &mut tries, MAX_TRIES)?;
                if m1 & m2 == 0 {
                    rh[p] = t.ohand(c1);
                    rh[q] = t.ohand(c2);
                    return Some(self.base_used | m1 | m2);
                }
                tries += 1;
                if tries >= MAX_TRIES {
                    return None;
                }
            }
        }
        let mut sweeps = 1;
        if trial.is_multiple_of(RESTART) {
            // hands already dealt may leave a later player none: start over
            let mut deals = 0;
            'deal: loop {
                let mut used = self.base_used;
                for &p in ranged {
                    let Some((cd, m)) = draw(rng, p, used, &mut 0, REDRAWS) else {
                        deals += 1;
                        if deals >= MAX_DEALS {
                            return None;
                        }
                        continue 'deal;
                    };
                    rh[p] = t.ohand(cd);
                    held[p] = m;
                    used |= m;
                }
                break;
            }
            sweeps = 2;
        }
        let mut used = ranged.iter().fold(self.base_used, |u, &p| u | held[p]);
        for _ in 0..sweeps {
            for &p in ranged {
                // the hand held now is always possible, so keep it if
                // nothing else turns up
                if let Some((cd, m)) = draw(rng, p, used & !held[p], &mut 0, REDRAWS) {
                    rh[p] = t.ohand(cd);
                    used = used & !held[p] | m;
                    held[p] = m;
                }
            }
        }
        Some(used)
    }

    fn run_mc(&self, w: &mut Acc, seed: u64, cancel: &AtomicBool) {
        let t = tables();
        let mut rng = Rng::new(seed);
        let mut deck = self.avail.clone();
        let n = deck.len();
        let need = 5 - self.nboard;
        let need2 = if self.db { 5 - self.nboard2 } else { 0 };
        let ndraw = need + need2 + 5 * self.nrand;
        let mut bc = self.bcard;
        let mut bc2 = self.bcard2;
        let mut rh = [OHand::default(); MAX_PLAYERS];
        let ranged: Vec<usize> = (0..self.np).filter(|&p| self.ptype[p] == PType::Range).collect();
        let mut held = [0u64; MAX_PLAYERS];

        for tr in 0..w.trials {
            if tr & 4095 == 0 && cancel.load(Ordering::Relaxed) {
                w.cancelled = true;
                return;
            }
            if self.nrange == 0 {
                // partial Fisher-Yates draw
                for i in 0..ndraw {
                    let j = i + rng.below((n - i) as u32) as usize;
                    deck.swap(i, j);
                }
                bc[self.nboard..self.nboard + need].copy_from_slice(&deck[..need]);
                bc2[self.nboard2..self.nboard2 + need2].copy_from_slice(&deck[need..need + need2]);
                let mut di = need + need2;
                for p in 0..self.np {
                    if self.ptype[p] == PType::Random {
                        let hc: [usize; 5] = deck[di..di + 5].try_into().unwrap();
                        rh[p] = t.ohand(&hc);
                        di += 5;
                    }
                }
            } else {
                // range players' hands, then boards and random hands from
                // the cards they leave (by rejection)
                let Some(mut used) = self.deal_ranges(&mut rng, &ranged, tr, &mut held, &mut rh) else {
                    w.failed = true;
                    return;
                };
                let draw = |rng: &mut Rng, used: &mut u64| loop {
                    let cx = deck[rng.below(n as u32) as usize];
                    if *used >> cx & 1 == 0 {
                        *used |= 1u64 << cx;
                        return cx;
                    }
                };
                for i in 0..need {
                    bc[self.nboard + i] = draw(&mut rng, &mut used);
                }
                for i in 0..need2 {
                    bc2[self.nboard2 + i] = draw(&mut rng, &mut used);
                }
                for p in 0..self.np {
                    if self.ptype[p] != PType::Random {
                        continue;
                    }
                    let mut hc = [0usize; 5];
                    for c in &mut hc {
                        *c = draw(&mut rng, &mut used);
                    }
                    rh[p] = t.ohand(&hc);
                }
                // the rank tables are large and sampled at random: guess the
                // next trial's picks (first draw each, assuming no rejection)
                // from a copy of the generator and start fetching them now
                let mut pk = rng.clone();
                for &p in &ranged {
                    let ix = pk.below(self.rtab[p].len() as u32);
                    prefetch(&self.rtab[p][ix as usize]);
                }
            }
            if self.db {
                self.score_db(&bc, &bc2, &rh, w);
            } else {
                self.score(&bc, &rh, w);
            }
        }
    }

    /// exact: score runouts [e0, e1) in lexicographic order
    fn run_exact(&self, w: &mut Acc, e0: u64, e1: u64, cancel: &AtomicBool) {
        let k = 5 - self.nboard;
        let n = self.avail.len();
        w.trials = 0;
        if e1 <= e0 {
            return;
        }
        if self.nboard == 0 && (0..self.np).all(|p| self.pt[p].is_some()) {
            return self.run_exact_preflop(w, e0, e1, cancel);
        }
        let mut bc = self.bcard;
        let rh = [OHand::default(); MAX_PLAYERS];
        let mut idx = [0usize; 5];
        comb_unrank(e0, k, n, &mut idx);
        for e in e0..e1 {
            if (e - e0) & 4095 == 0 && cancel.load(Ordering::Relaxed) {
                w.cancelled = true;
                return;
            }
            for i in 0..k {
                bc[self.nboard + i] = self.avail[idx[i]];
            }
            self.score(&bc, &rh, w);
            comb_next(&mut idx[..k], n);
        }
        w.trials = e1 - e0;
    }

    /// exact, no known board cards, every hand with a PTab: the deck is in
    /// card order, so each board's ranks come out sorted and its rank
    /// multiset index, suit counts and suit masks are kept as prefix sums
    /// over the 5 positions, updated from the first position that changed
    fn run_exact_preflop(&self, w: &mut Acc, e0: u64, e1: u64, cancel: &AtomicBool) {
        let t = tables();
        let n = self.avail.len();
        let np = self.np;
        let pts: Vec<&PTab> = (0..np).map(|p| self.pt[p].unwrap()).collect();
        let mut idx = [0usize; 5];
        let mut pp = [0u32; 6];
        let mut ss = [0u32; 6];
        let mut mm = [0u64; 6];
        comb_unrank(e0, 5, n, &mut idx);
        let mut from = 0;
        for e in e0..e1 {
            if (e - e0) & 65535 == 0 && cancel.load(Ordering::Relaxed) {
                w.cancelled = true;
                return;
            }
            for i in from..5 {
                let c = self.avail[idx[i]];
                pp[i + 1] = pp[i] + t.rs_colex[i][c >> 2] as u32;
                ss[i + 1] = ss[i] + t.c_snib[c];
                mm[i + 1] = mm[i] | (t.c_rbit[c] as u64) << (16 * (c & 3));
            }
            let bi = pp[5] as usize;
            let f = (ss[5] + 0x5555) & 0x8888;
            let (fs, fi) = if f != 0 {
                let s = (f.trailing_zeros() / 4) as usize;
                (s as i8, t.fm_idx[((mm[5] >> (16 * s)) & 0x1FFF) as usize] as usize)
            } else {
                (-1, 0)
            };
            let mut x = [0u16; MAX_PLAYERS];
            let (mut best, mut cnt) = (0u16, 0usize);
            for p in 0..np {
                let mut y = pts[p].nf_at(bi);
                if fs >= 0 {
                    y = y.max(pts[p].fl_at(fs as usize, fi));
                }
                x[p] = y;
                w.ht[p][t.ord_cat[y as usize] as usize] += 1;
                if p == 0 || y > best {
                    best = y;
                    cnt = 1;
                } else if y == best {
                    cnt += 1;
                }
            }
            let share = SHARE_OF[cnt];
            for p in 0..np {
                if x[p] == best {
                    w.sum[p] += share;
                    w.sum2[p] += share * share;
                    if cnt == 1 { w.nwin[p] += 1 } else { w.ntie[p] += 1 }
                }
            }
            // advance; `from` = first position that changed
            let mut i = 4isize;
            while i >= 0 && idx[i as usize] == n - 5 + i as usize {
                i -= 1;
            }
            if i < 0 {
                break;
            }
            let i = i as usize;
            idx[i] += 1;
            for j in i + 1..5 {
                idx[j] = idx[j - 1] + 1;
            }
            from = i;
        }
        w.trials = e1 - e0;
    }

    /// exact double board over flat ranks [e0, e1): e = boardA * nB + boardB,
    /// board B drawn from the cards board A leaves
    fn run_exact_db(&self, w: &mut Acc, e0: u64, e1: u64, cancel: &AtomicBool) {
        let (k1, k2, n) = (5 - self.nboard, 5 - self.nboard2, self.avail.len());
        w.trials = 0;
        if e1 <= e0 {
            return;
        }
        let mut ba = self.bcard;
        let mut bb = self.bcard2;
        let rh = [OHand::default(); MAX_PLAYERS];
        let nb = choose64((n - k1) as i64, k2 as i64);
        let mut i1 = [0usize; 5];
        let mut i2 = [0usize; 5];
        comb_unrank(e0 / nb, k1, n, &mut i1);
        comb_unrank(e0 % nb, k2, n - k1, &mut i2);
        let mut rem = [0usize; 52];
        let mut nr = 0;
        let mut fresh = true;
        for e in e0..e1 {
            if (e - e0) & 4095 == 0 && cancel.load(Ordering::Relaxed) {
                w.cancelled = true;
                return;
            }
            if fresh {
                for i in 0..k1 {
                    ba[self.nboard + i] = self.avail[i1[i]];
                }
                nr = 0;
                let mut s = 0;
                for i in 0..n {
                    if s < k1 && i1[s] == i {
                        s += 1;
                        continue;
                    }
                    rem[nr] = self.avail[i];
                    nr += 1;
                }
                fresh = false;
            }
            for i in 0..k2 {
                bb[self.nboard2 + i] = rem[i2[i]];
            }
            self.score_db(&ba, &bb, &rh, w);
            if !comb_next(&mut i2[..k2], nr) {
                for (i, x) in i2[..k2].iter_mut().enumerate() {
                    *x = i;
                }
                comb_next(&mut i1[..k1], n);
                fresh = true;
            }
        }
        w.trials = e1 - e0;
    }
}

/// idx <- the rank-th (0-based) k-combination of [0, n) in lexicographic order
fn comb_unrank(mut rank: u64, k: usize, n: usize, idx: &mut [usize; 5]) {
    let mut x = 0usize;
    for i in 0..k {
        loop {
            let c = choose64((n - 1 - x) as i64, (k - 1 - i) as i64);
            if rank < c {
                break;
            }
            rank -= c;
            x += 1;
        }
        idx[i] = x;
        x += 1;
    }
}

/// advance a k-combination of [0, n); false when exhausted
fn comb_next(idx: &mut [usize], n: usize) -> bool {
    let k = idx.len();
    let mut i = k as isize - 1;
    while i >= 0 && idx[i as usize] == n - k + i as usize {
        i -= 1;
    }
    if i < 0 {
        return false;
    }
    let i = i as usize;
    idx[i] += 1;
    for j in i + 1..k {
        idx[j] = idx[j - 1] + 1;
    }
    true
}

#[inline]
pub(crate) fn mask_of(h: &[u8; 5]) -> u64 {
    h.iter().fold(0, |m, &c| m | 1 << c)
}

/// A checked request with every range worked out, ready to simulate.
pub(crate) struct Prep {
    pub np: usize,
    pub db: bool,
    pub board: Vec<usize>,
    pub board2: Vec<usize>,
    /// every known card: boards, dead cards and fixed hands
    pub used: u64,
    pub ptype: [PType; MAX_PLAYERS],
    pub fixed: [[usize; 5]; MAX_PLAYERS],
    pub hands: [Option<HandList>; MAX_PLAYERS],
}

impl Prep {
    pub fn list(&self, p: usize) -> &[[u8; 5]] {
        self.hands[p].as_ref().map_or(&[], |h| h.cards())
    }

    pub fn setup(&self) -> Result<Setup<'_>> {
        let t = tables();
        let mut st = Setup {
            np: self.np,
            nboard: self.board.len(),
            bcard: [0; 5],
            db: self.db,
            nboard2: self.board2.len(),
            bcard2: [0; 5],
            oh: [OHand::default(); MAX_PLAYERS],
            pt: [None; MAX_PLAYERS],
            ptype: self.ptype,
            rtab: std::array::from_fn(|p| self.list(p)),
            nrand: 0,
            nrange: 0,
            avail: (0..52).filter(|&c| self.used >> c & 1 == 0).collect(),
            base_used: self.used,
        };
        st.bcard[..self.board.len()].copy_from_slice(&self.board);
        st.bcard2[..self.board2.len()].copy_from_slice(&self.board2);
        for p in 0..self.np {
            match self.ptype[p] {
                PType::Fixed => st.oh[p] = t.ohand(&self.fixed[p]),
                PType::Random => st.nrand += 1,
                PType::Range => st.nrange += 1,
            }
        }
        st.check_deck()?;
        Ok(st)
    }
}

impl Setup<'_> {
    fn runouts(&self) -> (usize, usize) {
        (5 - self.nboard, if self.db { 5 - self.nboard2 } else { 0 })
    }

    fn check_deck(&self) -> Result<()> {
        let (need, need2) = self.runouts();
        if self.avail.len() < need + need2 + 5 * (self.nrand + self.nrange) {
            return Err(Error::Deck);
        }
        Ok(())
    }

    fn know(&mut self, cards: u64) {
        self.base_used |= cards;
        let used = self.base_used;
        self.avail.retain(|&c| used >> c & 1 == 0);
    }

    /// deal one more known card to the board
    pub fn with_card(&self, c: usize) -> Result<Self> {
        let mut st = self.clone();
        st.bcard[st.nboard] = c;
        st.nboard += 1;
        st.know(1 << c);
        st.check_deck()?;
        Ok(st)
    }

    /// give player `p` (random or on a range) a known hand
    pub fn with_hand(&self, p: usize, h: &[u8; 5]) -> Result<Self> {
        let mut st = self.clone();
        match st.ptype[p] {
            PType::Random => st.nrand -= 1,
            PType::Range => st.nrange -= 1,
            PType::Fixed => return Err(Error::Arg),
        }
        st.ptype[p] = PType::Fixed;
        st.oh[p] = tables().ohand(h);
        st.know(mask_of(h));
        st.check_deck()?;
        Ok(st)
    }

    /// Player `p`'s equity on the calling thread: exact if everything else
    /// is known and there are at most `trials` runouts, else simulated.
    pub fn equity_of(&self, p: usize, trials: u64, seed: u64, cancel: &AtomicBool) -> Result<f64> {
        Ok(self.equities(trials, seed, cancel)?[p])
    }

    /// the same for everyone
    pub fn equities(&self, trials: u64, seed: u64, cancel: &AtomicBool) -> Result<[f64; MAX_PLAYERS]> {
        let (need, need2) = self.runouts();
        let n = self.avail.len();
        let combos = choose64(n as i64, need as i64) * choose64((n - need) as i64, need2 as i64);
        let mut w = Acc::new(trials);
        if self.nrand + self.nrange == 0 && combos <= trials {
            if self.db { self.run_exact_db(&mut w, 0, combos, cancel) } else { self.run_exact(&mut w, 0, combos, cancel) }
        } else {
            self.run_mc(&mut w, seed, cancel);
        }
        if w.cancelled {
            return Err(Error::Cancelled);
        }
        if w.failed {
            return Err(Error::Range);
        }
        let unit = if self.db { SHARE_U2 } else { SHARE_U1 } as f64 * w.trials as f64;
        Ok(std::array::from_fn(|p| if p < self.np { w.sum[p] as f64 / unit } else { 0.0 }))
    }
}

impl Engine {
    /// Equity on one board (`board2` = None) or split between two boards
    /// (`board2` = Some, double-board mode; pass Some(&[]) for two empty
    /// boards). Exact enumeration is used when every player is fixed and
    /// the runout count is at most `max_enum`; otherwise `trials` Monte
    /// Carlo trials (`seed` makes runs reproducible).
    #[allow(clippy::too_many_arguments)]
    pub fn equity(
        &mut self,
        players: &[Player],
        board: &[usize],
        board2: Option<&[usize]>,
        dead: &[usize],
        trials: u64,
        max_enum: u64,
        seed: u64,
    ) -> Result<EquityResult> {
        let prep = self.prepare(players, board, board2, dead, &mut |_, _| {})?;
        self.simulate(&prep.setup()?, trials, max_enum, seed)
    }

    /// Check a request and work out its ranges (`progress` reports ranking
    /// builds).
    pub(crate) fn prepare(&mut self, players: &[Player], board: &[usize], board2: Option<&[usize]>, dead: &[usize], progress: Progress) -> Result<Prep> {
        let np = players.len();
        if !(2..=MAX_PLAYERS).contains(&np) {
            return Err(Error::Players);
        }
        let db = board2.is_some();
        let board2 = board2.unwrap_or(&[]);
        if !matches!(board.len(), 0 | 3 | 4 | 5) || (db && !matches!(board2.len(), 0 | 3 | 4 | 5)) {
            return Err(Error::Board);
        }
        let mut prep = Prep {
            np,
            db,
            board: board.to_vec(),
            board2: board2.to_vec(),
            used: 0,
            ptype: [PType::Random; MAX_PLAYERS],
            fixed: [[0; 5]; MAX_PLAYERS],
            hands: Default::default(),
        };
        for (p, pl) in players.iter().enumerate() {
            match pl {
                Player::Fixed(c) => {
                    prep.ptype[p] = PType::Fixed;
                    for &x in c {
                        take_card(x, &mut prep.used)?;
                    }
                    prep.fixed[p] = *c;
                }
                Player::Random => {}
                Player::Range(r) => {
                    if r.hi.min(100.0) <= r.lo.max(0.0) || r.chain.len() > crate::CHAIN_MAX || r.streets.iter().any(|s| !matches!(s.cards, 0 | 3 | 4 | 5)) {
                        return Err(Error::Arg);
                    }
                    prep.ptype[p] = PType::Range;
                }
            }
        }
        for &c in board.iter().chain(board2).chain(dead) {
            take_card(c, &mut prep.used)?;
        }
        for (p, pl) in players.iter().enumerate() {
            if let Player::Range(r) = pl {
                prep.hands[p] = Some(self.range_hands(r, board, db.then_some(board2), progress)?);
            }
        }
        if self.cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(prep)
    }

    /// The hands of a range on this board (or pair of boards), weakest
    /// first. Percentiles come from the preflop table with no board, else
    /// from the board ranking, built on demand; a double board needs both
    /// boards ranked, or neither.
    pub(crate) fn range_hands(&mut self, r: &RangeSpec, board: &[usize], board2: Option<&[usize]>, progress: Progress) -> Result<HandList> {
        let (lo, hi) = (r.lo.max(0.0), r.hi.min(100.0));
        let base = r.base();
        let runouts = self.flop_runouts.max(1);
        let key = match board2 {
            None if board.is_empty() => None,
            None => Some(Engine::street_key(board, base.clone(), &r.chain, runouts)),
            Some(b2) if board.is_empty() && b2.is_empty() => None,
            Some(b2) if board.len() >= 3 && b2.len() >= 3 => Some(RankKey::new(&[board, b2], runouts, base.clone())),
            Some(_) => return Err(Error::Ranks),
        };
        let list = match &key {
            Some(k) => self.rank(k, progress)?,
            None => self.preflop.clone().ok_or(Error::Ranks)?,
        };
        let n = list.len();
        let i0 = (lo / 100.0 * n as f64) as u32;
        let i1 = ((hi / 100.0 * n as f64) as u32).min(n).max(i0 + 1);
        // with no board the preflop filters are applied here; with one they
        // already shaped the ranking and only the board filter is left
        let made = r.made.as_ref().filter(|_| key.is_some());
        let dealt = board2.map_or(board.len(), |b2| board.len().min(b2.len()));
        let streets: Vec<StreetFilter> =
            r.streets.iter().filter(|s| s.cards <= dealt && (s.cells.is_some_and(|c| c & ALL_CELLS != ALL_CELLS) || s.cards > 0 && s.made.is_some())).cloned().collect();
        if made.is_none() && streets.is_empty() && (key.is_some() || r.pre.is_none() && r.start.is_none()) {
            return Ok(HandList::Slice(list, i0 as usize, i1 as usize));
        }

        let boards: Vec<Vec<usize>> = match (&key, board2) {
            (None, _) => vec![],
            (_, None) => vec![board.to_vec()],
            (_, Some(b2)) => vec![board.to_vec(), b2.to_vec()],
        };
        let lk: ListKey = (key, (lo, hi), base, made.cloned(), boards, streets);
        if let Some(i) = self.filtered.iter().position(|(k, _)| *k == lk) {
            let hit = self.filtered.remove(i);
            let v = hit.1.clone();
            self.filtered.push(hit);
            return Ok(v);
        }
        let ctx: Vec<BoardCtx> = lk.4.iter().map(|b| BoardCtx::new(b)).collect();
        let mut by_street = Vec::with_capacity(lk.5.len());
        for s in &lk.5 {
            let cells = match s.cells {
                Some(c) => Some((self.street_ranking(s.cards, board, board2, progress)?, c)),
                None => None,
            };
            let ctx: Vec<BoardCtx> = if s.cards == 0 { vec![] } else { lk.4.iter().map(|b| BoardCtx::new(&b[..s.cards])).collect() };
            by_street.push((cells, ctx, s.made.as_ref().filter(|_| s.cards > 0)));
        }
        let t = tables();
        let slice = &list.cards[i0 as usize..i1 as usize];
        let mut keep = vec![false; slice.len()];
        par_each(&mut keep, self.threads, &|i, k: &mut bool| {
            let h = &slice[i];
            *k = match (&lk.0, &lk.3) {
                (Some(_), Some(x)) => ctx.iter().any(|b| x.matches_on(h, b)),
                (Some(_), None) => true,
                (None, _) => {
                    r.start.as_ref().is_none_or(|x| x.matches_hole(h))
                        && r.pre.is_none_or(|(a, b)| {
                            let pct = ((i0 as usize + i) as f64 + 0.5) * 100.0 / n as f64;
                            pct >= a && pct < b
                        })
                }
            } && by_street.iter().all(|(cells, ctx, made)| {
                cells.as_ref().is_none_or(|(l, keep)| {
                    let place = l.of_colex[t.colex5(h.map(|x| x as usize)) as usize];
                    place != crate::INVALID && keep >> cell_of(place, l.len()) & 1 == 1
                }) && made.is_none_or(|x| ctx.iter().any(|b| x.matches_on(h, b)))
            });
        });
        let picked: Vec<[u8; 5]> = slice.iter().zip(&keep).filter(|(_, &k)| k).map(|(h, _)| *h).collect();
        if picked.is_empty() {
            return Err(Error::NoHands);
        }
        let v = HandList::Picked(Arc::new(picked));
        if self.filtered.len() >= crate::CACHE_MAX {
            self.filtered.remove(0);
        }
        self.filtered.push((lk, v.clone()));
        Ok(v)
    }

    /// all hands ranked on a street (`cards` on the board, 0 = preflop) of
    /// these boards; with two boards, on both together
    pub(crate) fn street_ranking(&mut self, cards: usize, board: &[usize], board2: Option<&[usize]>, progress: Progress) -> Result<Arc<RankList>> {
        if cards == 0 {
            return self.preflop.clone().ok_or(Error::Ranks);
        }
        let runouts = self.flop_runouts.max(1);
        let key = match (board.get(..cards), board2.map(|b| b.get(..cards))) {
            (Some(b), None) => RankKey::new(&[b], runouts, Base::default()),
            (Some(b), Some(Some(b2))) => RankKey::new(&[b, b2], runouts, Base::default()),
            _ => return Err(Error::Board),
        };
        self.rank(&key, progress)
    }

    /// the ranking behind a range on one board, before its band and board
    /// filter: the hands that got there, weakest first
    pub(crate) fn range_ranking(&mut self, r: &RangeSpec, board: &[usize], progress: Progress) -> Result<Arc<RankList>> {
        let key = Engine::street_key(board, r.base(), &r.chain, self.flop_runouts.max(1));
        self.rank(&key, progress)
    }

    /// hands of a range that the known cards leave possible
    fn count_possible(&self, hands: &[[u8; 5]], used: u64) -> u32 {
        let nt = self.threads.clamp(1, 64);
        let mut n = vec![0u32; nt];
        par_each(&mut n, nt, &|k, n: &mut u32| {
            *n = hands[hands.len() * k / nt..hands.len() * (k + 1) / nt].iter().filter(|h| mask_of(h) & used == 0).count() as u32;
        });
        n.iter().sum()
    }

    /// Run a prepared request: exact when every hand is known and there are
    /// at most `max_enum` runouts, else `trials` Monte Carlo trials.
    pub(crate) fn simulate(&self, st: &Setup, trials: u64, max_enum: u64, seed: u64) -> Result<EquityResult> {
        let (np, db) = (st.np, st.db);
        let t = tables();
        let (need, need2) = st.runouts();
        let n_avail = st.avail.len();
        let combos = choose64(n_avail as i64, need as i64) * choose64((n_avail - need) as i64, need2 as i64);
        let exact = st.nrand == 0 && st.nrange == 0 && combos > 0 && combos <= max_enum;
        if !exact && trials == 0 {
            return Err(Error::Trials);
        }
        let mut possible = vec![None; np];
        for p in 0..np {
            if st.ptype[p] == PType::Range {
                let n = self.count_possible(st.rtab[p], st.base_used);
                if n == 0 {
                    return Err(Error::Range);
                }
                possible[p] = Some(n);
            }
        }

        // fixed hands scored against many boards get their own tables
        let nboards = (if exact { combos } else { trials }) * if db { 2 } else { 1 };
        let ptabs: Vec<Option<PTab>> = (0..np)
            .map(|p| (st.ptype[p] == PType::Fixed && nboards >= PTAB_MIN_BOARDS).then(|| t.ptab(&st.oh[p])))
            .collect();
        let mut st = st.clone();
        for p in 0..np {
            st.pt[p] = ptabs[p].as_ref();
        }
        let cancel = &*self.cancel;

        let units = if exact { combos } else { trials };
        let mut nt = self.threads.clamp(1, 64) as u64;
        if exact {
            // below ~16k runouts per thread, spawning costs more than it saves
            nt = nt.min((combos / 16384).max(1));
        }
        let nt = nt.min(units) as usize;
        let per = units / nt as u64;
        let rem = units % nt as u64;
        // (accumulator, MC seed or exact range start, exact range end)
        let mut ws: Vec<(Acc, u64, u64)> = Vec::with_capacity(nt);
        let mut at = 0u64;
        for i in 0..nt {
            if exact {
                let len = per + u64::from((i as u64) < rem);
                ws.push((Acc::new(0), at, at + len));
                at += len;
            } else {
                let mut s = seed.wrapping_add(i as u64);
                ws.push((Acc::new(per + if i == 0 { rem } else { 0 }), splitmix64(&mut s), 0));
            }
        }
        let st_ref = &st;
        let work = move |w: &mut Acc, a: u64, b: u64| {
            if !exact {
                st_ref.run_mc(w, a, cancel)
            } else if db {
                st_ref.run_exact_db(w, a, b, cancel)
            } else {
                st_ref.run_exact(w, a, b, cancel)
            }
        };
        if nt == 1 {
            let (w, a, b) = &mut ws[0];
            work(w, *a, *b);
        } else {
            std::thread::scope(|sc| {
                for (w, a, b) in ws.iter_mut() {
                    let (a, b) = (*a, *b);
                    sc.spawn(move || work(w, a, b));
                }
            });
        }
        if ws.iter().any(|(w, _, _)| w.cancelled) {
            return Err(Error::Cancelled);
        }
        if ws.iter().any(|(w, _, _)| w.failed) {
            return Err(Error::Range);
        }

        let mut tot = Acc::new(0);
        for (w, _, _) in &ws {
            tot.trials += w.trials;
            for p in 0..np {
                tot.sum[p] += w.sum[p];
                tot.sum2[p] += w.sum2[p];
                tot.nwin[p] += w.nwin[p];
                tot.ntie[p] += w.ntie[p];
                for c in 0..NCAT {
                    tot.ht[p][c] += w.ht[p][c];
                    tot.ht_b[p][c] += w.ht_b[p][c];
                }
            }
        }
        let n = tot.trials as f64;
        let u = if db { SHARE_U2 } else { SHARE_U1 } as f64;
        let mut out = EquityResult { samples: tot.trials, exact, combos: possible, ..Default::default() };
        for p in 0..np {
            let eq = tot.sum[p] as f64 / (u * n);
            let var = (tot.sum2[p] as f64 / (u * u * n) - eq * eq).max(0.0);
            out.equity.push(eq);
            out.win.push(tot.nwin[p] as f64 / n);
            out.tie.push(tot.ntie[p] as f64 / n);
            out.ci95.push(if exact { 0.0 } else { 1.96 * (var / n).sqrt() });
            out.hand_type.push(tot.ht[p].map(|c| c as f64 / n));
            out.hand_type_b.push(if db { tot.ht_b[p].map(|c| c as f64 / n) } else { [0.0; NCAT] });
        }
        Ok(out)
    }
}
