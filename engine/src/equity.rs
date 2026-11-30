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

use crate::eval::{choose64, tables, BView, OHand, PTab, NCAT};
use crate::rng::{splitmix64, Rng};
use crate::{take_card, Engine, Error, Result, MAX_PLAYERS};

#[derive(Clone, Debug, PartialEq)]
pub enum Player {
    /// five known cards
    Fixed([usize; 5]),
    /// a random hand every trial
    Random,
    /// percentile band `lo..hi` (0 weakest, 100 strongest) of the
    /// distribution for the board in play; `chain` optionally narrows it
    /// street by street: (lo, hi) of the flop, then the turn, survivors
    Range { lo: f64, hi: f64, chain: Vec<(f64, f64)> },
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
}

#[derive(Clone, Copy, PartialEq)]
enum PType {
    Fixed,
    Random,
    Range,
}

const SHARE_U1: u64 = 60;
const SHARE_U2: u64 = 120;
const SHARE_OF: [u64; MAX_PLAYERS + 1] = [0, 60, 30, 20, 15, 12, 10];
/// evaluate this many boards or more before a fixed hand gets a PTab
const PTAB_MIN_BOARDS: u64 = 20_000;

struct Setup<'a> {
    np: usize,
    nboard: usize,
    bcard: [usize; 5],
    db: bool,
    nboard2: usize,
    bcard2: [usize; 5],
    oh: [OHand; MAX_PLAYERS],
    pt: [Option<&'a PTab>; MAX_PLAYERS],
    ptype: [PType; MAX_PLAYERS],
    rlo: [u32; MAX_PLAYERS],
    rhi: [u32; MAX_PLAYERS],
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
                // range players: rejection-sample a combo from the table
                // slice, then fill boards and random hands by rejection
                let mut used = self.base_used;
                for &p in &ranged {
                    let span = self.rhi[p] - self.rlo[p];
                    let mut tries = 0;
                    loop {
                        let ix = self.rlo[p] + rng.below(span);
                        let cd = &self.rtab[p][ix as usize];
                        let m = cd.iter().fold(0u64, |m, &c| m | 1u64 << c);
                        if m & used == 0 {
                            used |= m;
                            rh[p] = t.ohand(cd);
                            break;
                        }
                        tries += 1;
                        if tries >= 100_000 {
                            w.failed = true;
                            return;
                        }
                    }
                }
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
                    let ix = self.rlo[p] + pk.below(self.rhi[p] - self.rlo[p]);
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
        let np = players.len();
        if !(2..=MAX_PLAYERS).contains(&np) {
            return Err(Error::Players);
        }
        let db = board2.is_some();
        let board2 = board2.unwrap_or(&[]);
        if !matches!(board.len(), 0 | 3 | 4 | 5) || (db && !matches!(board2.len(), 0 | 3 | 4 | 5)) {
            return Err(Error::Board);
        }
        let t = tables();

        let mut used = 0u64;
        let mut ptype = [PType::Random; MAX_PLAYERS];
        let mut oh = [OHand::default(); MAX_PLAYERS];
        let mut band = [(0f64, 0f64); MAX_PLAYERS];
        let (mut nrand, mut nrange) = (0, 0);
        for (p, pl) in players.iter().enumerate() {
            match pl {
                Player::Fixed(c) => {
                    ptype[p] = PType::Fixed;
                    for &x in c {
                        take_card(x, &mut used)?;
                    }
                    oh[p] = t.ohand(c);
                }
                Player::Random => {
                    ptype[p] = PType::Random;
                    nrand += 1;
                }
                Player::Range { lo, hi, chain } => {
                    let (lo, hi) = (lo.max(0.0), hi.min(100.0));
                    if hi <= lo || chain.len() > crate::CHAIN_MAX {
                        return Err(Error::Arg);
                    }
                    ptype[p] = PType::Range;
                    band[p] = (lo, hi);
                    nrange += 1;
                }
            }
        }
        let mut bcard = [0usize; 5];
        for (i, &c) in board.iter().enumerate() {
            take_card(c, &mut used)?;
            bcard[i] = c;
        }
        let mut bcard2 = [0usize; 5];
        for (i, &c) in board2.iter().enumerate() {
            take_card(c, &mut used)?;
            bcard2[i] = c;
        }
        for &c in dead {
            take_card(c, &mut used)?;
        }
        let avail: Vec<usize> = (0..52).filter(|&c| used >> c & 1 == 0).collect();

        // range players: the static preflop table with no board, else the
        // board-conditional table (built on demand and cached); double
        // board needs both boards ranked (or neither). A chained player
        // (single board only) gets its own narrowed ranking.
        let is_chained = |p: usize| matches!(&players[p], Player::Range { chain, .. } if !db && !chain.is_empty() && board.len() >= 3);
        // 0 preflop, 1 board, 2 two-board, 3 the player's chain
        let mut psrc = [0u8; MAX_PLAYERS];
        if nrange > 0 {
            let need_shared = (0..np).any(|p| ptype[p] == PType::Range && !is_chained(p));
            let mut shared = 0u8;
            if need_shared {
                if db {
                    if board.is_empty() && board2.is_empty() {
                        if !self.ranks_loaded() {
                            return Err(Error::Ranks);
                        }
                    } else if board.len() >= 3 && board2.len() >= 3 {
                        self.board_ranks_build2(board, board2, 0, &mut |_, _| {})?;
                        shared = 2;
                    } else {
                        return Err(Error::Ranks);
                    }
                } else if !board.is_empty() {
                    self.board_ranks_build(board, 0, &mut |_, _| {})?;
                    shared = 1;
                } else if !self.ranks_loaded() {
                    return Err(Error::Ranks);
                }
            }
            for p in 0..np {
                if ptype[p] != PType::Range {
                    continue;
                }
                if is_chained(p) {
                    let Player::Range { chain, .. } = &players[p] else { unreachable!() };
                    let lo: Vec<f64> = chain.iter().map(|c| c.0).collect();
                    let hi: Vec<f64> = chain.iter().map(|c| c.1).collect();
                    self.chain_rank_build(p, board, &lo, &hi, 0, &mut |_, _| {})?;
                    psrc[p] = 3;
                } else {
                    psrc[p] = shared;
                }
            }
        }
        if self.cancelled() {
            return Err(Error::Cancelled);
        }

        let mut rtab: [&[[u8; 5]]; MAX_PLAYERS] = [&[]; MAX_PLAYERS];
        let mut rlo = [0u32; MAX_PLAYERS];
        let mut rhi = [0u32; MAX_PLAYERS];
        for p in 0..np {
            if ptype[p] != PType::Range {
                continue;
            }
            let list = match psrc[p] {
                3 => self.chain_table(p),
                2 => self.board_table2(board, board2),
                1 => self.board_table(board),
                _ => self.ranks(),
            }
            .ok_or(Error::Ranks)?;
            let n = list.len();
            rtab[p] = &list.cards;
            rlo[p] = (band[p].0 / 100.0 * n as f64) as u32;
            rhi[p] = ((band[p].1 / 100.0 * n as f64) as u32).min(n);
            if rhi[p] <= rlo[p] {
                rhi[p] = rlo[p] + 1;
            }
        }

        let need = 5 - board.len();
        let need2 = if db { 5 - board2.len() } else { 0 };
        if avail.len() < need + need2 + 5 * (nrand + nrange) {
            return Err(Error::Deck);
        }
        let combos = choose64(avail.len() as i64, need as i64) * choose64((avail.len() - need) as i64, need2 as i64);
        let exact = nrand == 0 && nrange == 0 && combos > 0 && combos <= max_enum;
        if !exact && trials == 0 {
            return Err(Error::Trials);
        }

        // fixed hands scored against many boards get their own tables
        let nboards = (if exact { combos } else { trials }) * if db { 2 } else { 1 };
        let ptabs: Vec<Option<PTab>> = (0..np)
            .map(|p| (ptype[p] == PType::Fixed && nboards >= PTAB_MIN_BOARDS).then(|| t.ptab(&oh[p])))
            .collect();
        let mut pt: [Option<&PTab>; MAX_PLAYERS] = [None; MAX_PLAYERS];
        for p in 0..np {
            pt[p] = ptabs[p].as_ref();
        }

        let st = Setup {
            np,
            nboard: board.len(),
            bcard,
            db,
            nboard2: if db { board2.len() } else { 0 },
            bcard2,
            oh,
            pt,
            ptype,
            rlo,
            rhi,
            rtab,
            nrand,
            nrange,
            avail,
            base_used: used,
        };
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
        let mut out = EquityResult { samples: tot.trials, exact, ..Default::default() };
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
