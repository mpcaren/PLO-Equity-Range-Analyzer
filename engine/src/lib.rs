//! PLO5 engine: 5-card Pot Limit Omaha equity, percentile rankings and
//! stack-off analysis. A Rust port of the C engine in `src/` — same
//! algorithms, same random streams and the same rank-table file, so
//! seeded results match the C tools exactly.
//!
//! Card id = rank*4 + suit (rank 0='2'..12='A'; suit 0=c 1=d 2=h 3=s).
//! Omaha rules: exactly 2 hole cards + exactly 3 board cards, best of the
//! C(5,2) x C(5,3) = 100 combinations (evaluated through rank-multiset
//! tables, see [`eval`]).
//!
//! [`Engine`] owns the caches the C library kept in globals (the preflop
//! rank table and recent board rankings). Methods that can run long accept
//! a progress callback and stop early with [`Error::Cancelled`] once
//! [`Engine::cancel_flag`] is set.
//!
//! Beyond the C engine: ranges can be narrowed by a preflop band and by
//! hand categories ([`RangeSpec`], [`handtypes`]), and there is next-card
//! and equity-distribution analysis ([`analysis`]).

// index loops intentionally mirror the C engine line for line
#![allow(clippy::needless_range_loop)]

pub mod analysis;
pub mod api;
pub mod cards;
pub mod eval;
mod equity;
pub mod handtypes;
pub mod rng;
pub mod spr;

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub use equity::{EquityResult, Player, RangeSpec, StreetFilter, ALL_CELLS};
use eval::{sort_small, tables, OHand, NRS};
use handtypes::HandExpr;
use rng::{splitmix64, Rng};

pub const MAX_PLAYERS: usize = 6;
pub const CHAIN_MAX: usize = 2;
/// runouts of a flop, C(49,2): ranking over all of them is exact
pub const FLOP_RUNOUTS: usize = 1176;
/// rankings kept for reuse (about 20 MB each)
const CACHE_MAX: usize = 10;
/// number of 5-card holdings, C(52,5)
pub const NCOMBO: usize = 2_598_960;
const RANK_MAGIC: &[u8; 8] = b"PLO5RNK1";
const INVALID: u32 = u32::MAX;

/// Engine errors; the numeric codes match the C engine's PLO5_ERR_*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Players,
    Board,
    Card,
    Dup,
    Deck,
    Trials,
    Arg,
    Ranks,
    Io,
    Range,
    Cancelled,
    /// a range's filters leave no hand at all (Rust engine only)
    NoHands,
}

impl Error {
    pub fn code(self) -> i32 {
        match self {
            Error::Players => -1,
            Error::Board => -2,
            Error::Card => -3,
            Error::Dup => -4,
            Error::Deck => -5,
            Error::Trials => -6,
            Error::Arg => -7,
            Error::Ranks => -8,
            Error::Io => -9,
            Error::Range => -10,
            Error::Cancelled => -11,
            Error::NoHands => -12,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Error::Players => "need 2..6 players",
            Error::Board => "board must have 0, 3, 4 or 5 cards",
            Error::Card => "invalid card",
            Error::Dup => "duplicate card",
            Error::Deck => "not enough cards left in deck",
            Error::Trials => "no trials and enumeration not possible",
            Error::Ranks => "preflop rank table missing - build it once in Settings (or run plo5setup)",
            Error::Io => "cannot read/write rank file",
            Error::Range => "range cannot be dealt with these dead cards",
            Error::Cancelled => "cancelled",
            Error::NoHands => "no hand fits this range and its filters",
            Error::Arg => "invalid arguments",
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// progress callback: (done, total)
pub type Progress<'a> = &'a mut dyn FnMut(u32, u32);

/// A strength ranking: holdings weakest first, plus a colex-index lookup
/// (u32::MAX for holdings not in this ranking).
pub struct RankList {
    pub cards: Vec<[u8; 5]>,
    pub of_colex: Vec<u32>,
}

impl RankList {
    pub fn len(&self) -> u32 {
        self.cards.len() as u32
    }

    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// percentile of a hand (0..100, 100 strongest), or None if absent
    pub fn percentile(&self, cards: &[usize; 5]) -> Option<f64> {
        if cards.iter().any(|&c| c > 51) {
            return None;
        }
        let mut c = *cards;
        sort_small(&mut c);
        let r = self.of_colex[tables().colex5(c) as usize];
        if r == INVALID {
            return None;
        }
        Some((r as f64 + 0.5) * 100.0 / self.len() as f64)
    }

    /// the hand at a percentile (clamped to 0..100)
    pub fn hand_at(&self, pct: f64) -> [usize; 5] {
        let pct = pct.clamp(0.0, 100.0);
        let n = self.len();
        let mut i = (pct / 100.0 * n as f64) as u32;
        if i >= n {
            i = n - 1;
        }
        self.cards[i as usize].map(|c| c as usize)
    }
}

/// Which holdings start out in a ranking: everything, or only those in a
/// band of the preflop table and / or of a starting-hand type.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Base {
    pre: Option<(f64, f64)>,
    start: Option<HandExpr>,
}

impl Base {
    fn is_all(&self) -> bool {
        self.pre.is_none() && self.start.is_none()
    }
}

/// Everything a ranking depends on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RankKey {
    /// one board, or two for the combined distribution; each sorted, and
    /// the pair in a fixed order
    boards: Vec<Vec<usize>>,
    /// runouts sampled per flop (0 when no flop is involved)
    runouts: usize,
    base: Base,
    /// the previous street's ranking and the band of it that continues
    parent: Option<Box<(RankKey, f64, f64)>>,
}

impl RankKey {
    fn new(boards: &[&[usize]], runouts: usize, base: Base) -> RankKey {
        let mut b: Vec<Vec<usize>> = boards.iter().map(|b| sorted(b)).collect();
        b.sort();
        let flop = b.iter().any(|b| b.len() == 3);
        RankKey { runouts: if flop { runouts.min(FLOP_RUNOUTS) } else { 0 }, boards: b, base, parent: None }
    }

    /// the plain, unfiltered ranking of these boards, whatever its runouts
    fn is_plain(&self, boards: &[&[usize]]) -> bool {
        let want = RankKey::new(boards, 0, Base::default());
        self.boards == want.boards && self.base.is_all() && self.parent.is_none()
    }
}

/// which holdings take part in a ranking
type Filter<'a> = &'a (dyn Fn(&[u8; 5]) -> bool + Sync);

/// The engine and its ranking caches.
pub struct Engine {
    pub threads: usize,
    /// runouts used to rank a flop when a call does not say: 100 like the C
    /// engine, or [`FLOP_RUNOUTS`] for exact rankings
    pub flop_runouts: usize,
    preflop: Option<Arc<RankList>>,
    /// recent rankings, most recently used last
    ranked: Vec<(RankKey, Arc<RankList>)>,
    /// recent hand lists of ranges with a board filter, likewise
    pub(crate) filtered: Vec<(equity::ListKey, equity::HandList)>,
    chain: [Option<Arc<RankList>>; MAX_PLAYERS],
    cancel: Arc<AtomicBool>,
}

pub fn available_threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

fn sorted(b: &[usize]) -> Vec<usize> {
    let mut v = b.to_vec();
    sort_small(&mut v);
    v
}

pub(crate) fn take_card(c: usize, used: &mut u64) -> Result<()> {
    if c > 51 {
        return Err(Error::Card);
    }
    if *used >> c & 1 != 0 {
        return Err(Error::Dup);
    }
    *used |= 1u64 << c;
    Ok(())
}

fn check_board(board: &[usize], used: &mut u64) -> Result<()> {
    if !matches!(board.len(), 3..=5) {
        return Err(Error::Board);
    }
    for &c in board {
        take_card(c, used)?;
    }
    Ok(())
}

/// run `f(index, &mut item)` over `out`, split across `nt` threads
fn par_each<T: Send>(out: &mut [T], nt: usize, f: &(impl Fn(usize, &mut T) + Sync)) {
    let n = out.len();
    let nt = nt.clamp(1, 64).min(n.max(1));
    if nt == 1 {
        for (i, x) in out.iter_mut().enumerate() {
            f(i, x);
        }
        return;
    }
    let per = n.div_ceil(nt);
    std::thread::scope(|s| {
        for (k, chunk) in out.chunks_mut(per).enumerate() {
            s.spawn(move || {
                let base = k * per;
                for (i, x) in chunk.iter_mut().enumerate() {
                    f(base + i, x);
                }
            });
        }
    });
}

/// a raw pointer that threads may share, for scatters whose targets are
/// provably distinct (each use states why)
#[derive(Clone, Copy)]
struct SyncPtr<T>(*mut T);
unsafe impl<T> Send for SyncPtr<T> {}
unsafe impl<T> Sync for SyncPtr<T> {}

impl<T> SyncPtr<T> {
    /// SAFETY: `i` must be in bounds of the allocation and no other thread
    /// may access element `i` concurrently
    #[inline(always)]
    unsafe fn write(self, i: usize, v: T) {
        unsafe { self.0.add(i).write(v) }
    }
}

/// run `f(chunk_index, lo, hi)` for `nt` contiguous chunks of [0, n)
fn par_ranges(n: usize, nt: usize, f: &(impl Fn(usize, usize, usize) + Sync)) {
    let nt = nt.clamp(1, 64).min(n.max(1));
    if nt == 1 {
        f(0, 0, n);
        return;
    }
    std::thread::scope(|s| {
        for k in 0..nt {
            s.spawn(move || f(k, n * k / nt, n * (k + 1) / nt));
        }
    });
}

/// Stable parallel counting sort of `0..keys.len()` by key (< nkeys):
/// returns, for each key, the start of its run in the output, and calls
/// `place(i, pos)` once per element with its distinct output position.
fn par_counting_sort(keys: &[u16], nkeys: usize, nt: usize, place: &(impl Fn(usize, usize) + Sync)) -> Vec<u32> {
    let n = keys.len();
    let nt = nt.clamp(1, 64).min(n.max(1));
    let mut cnt = vec![vec![0u32; nkeys]; nt];
    std::thread::scope(|s| {
        for (k, c) in cnt.iter_mut().enumerate() {
            s.spawn(move || {
                for &x in &keys[n * k / nt..n * (k + 1) / nt] {
                    c[x as usize] += 1;
                }
            });
        }
    });
    let mut start = vec![0u32; nkeys + 1];
    let mut acc = 0u32;
    for key in 0..nkeys {
        start[key] = acc;
        for c in cnt.iter_mut() {
            let x = c[key];
            c[key] = acc;
            acc += x;
        }
    }
    start[nkeys] = acc;
    let cnt = &cnt;
    par_ranges(n, nt, &|k, lo, hi| {
        let mut off = cnt[k].clone();
        for i in lo..hi {
            let key = keys[i] as usize;
            place(i, off[key] as usize);
            off[key] += 1;
        }
    });
    start
}

impl Default for Engine {
    fn default() -> Self {
        Engine::new(0)
    }
}

impl Engine {
    /// `threads` = 0 uses every available core
    pub fn new(threads: usize) -> Engine {
        let _ = tables();
        Engine {
            threads: if threads == 0 { available_threads() } else { threads },
            flop_runouts: 100,
            preflop: None,
            ranked: Vec::new(),
            filtered: Vec::new(),
            chain: Default::default(),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    /// set to true to make the running (and any later) call return
    /// `Error::Cancelled`; reset it to false before the next job
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    #[inline]
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /* ---------------- preflop rank table ---------------- */

    pub fn ranks_loaded(&self) -> bool {
        self.preflop.is_some()
    }

    pub fn ranks(&self) -> Option<&RankList> {
        self.preflop.as_deref()
    }

    fn set_ranks(&mut self, list: RankList) {
        self.preflop = Some(Arc::new(list));
        // rankings behind a preflop band were built from the old table
        self.ranked.clear();
        self.filtered.clear();
    }

    /// load a plo5rank.bin written by this engine or by the C tools
    pub fn ranks_load(&mut self, path: &Path) -> Result<()> {
        let data = fs::read(path).map_err(|_| Error::Io)?;
        let want = 16 + NCOMBO * 5 + NCOMBO * 4;
        if data.len() < want || &data[0..8] != RANK_MAGIC {
            return Err(Error::Io);
        }
        let n = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        if n != NCOMBO {
            return Err(Error::Io);
        }
        let cards: Vec<[u8; 5]> = data[16..16 + NCOMBO * 5]
            .chunks_exact(5)
            .map(|c| [c[0], c[1], c[2], c[3], c[4]])
            .collect();
        if cards.iter().any(|c| c.iter().any(|&x| x > 51)) {
            return Err(Error::Io);
        }
        let off = 16 + NCOMBO * 5;
        let of_colex: Vec<u32> = data[off..off + NCOMBO * 4]
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        if of_colex.iter().any(|&r| r as usize >= NCOMBO) {
            return Err(Error::Io);
        }
        self.set_ranks(RankList { cards, of_colex });
        Ok(())
    }

    /// write the loaded table in the shared plo5rank.bin format
    pub fn ranks_save(&self, path: &Path, trials_per_class: u32) -> Result<()> {
        let t = self.preflop.as_ref().ok_or(Error::Ranks)?;
        let mut buf = Vec::with_capacity(16 + NCOMBO * 9);
        buf.extend_from_slice(RANK_MAGIC);
        buf.extend_from_slice(&(NCOMBO as u32).to_le_bytes());
        buf.extend_from_slice(&trials_per_class.to_le_bytes());
        for c in &t.cards {
            buf.extend_from_slice(c);
        }
        for r in &t.of_colex {
            buf.extend_from_slice(&r.to_le_bytes());
        }
        let mut f = fs::File::create(path).map_err(|_| Error::Io)?;
        f.write_all(&buf).map_err(|_| Error::Io)?;
        f.sync_all().map_err(|_| Error::Io)
    }

    /// percentile of a hand in the preflop table (None if not loaded)
    pub fn hand_percentile(&self, cards: &[usize; 5]) -> Option<f64> {
        self.preflop.as_ref()?.percentile(cards)
    }

    pub fn percentile_hand(&self, pct: f64) -> Result<[usize; 5]> {
        Ok(self.preflop.as_ref().ok_or(Error::Ranks)?.hand_at(pct))
    }

    /// Build the preflop table: every starting hand ranked by heads-up
    /// equity vs a random hand (suit-isomorphic classes share a rank).
    /// Identical to the C generator for the same seed and thread count.
    /// Leaves the table loaded; save it with [`Engine::ranks_save`].
    pub fn ranks_generate(&mut self, trials_per_class: u32, seed: u64, progress: Progress) -> Result<()> {
        let t = tables();
        let trials = trials_per_class.max(1000);

        // the 24 suit permutations
        let mut perms = Vec::with_capacity(24);
        for a in 0..4usize {
            for b in 0..4 {
                if b == a {
                    continue;
                }
                for c in 0..4 {
                    if c == a || c == b {
                        continue;
                    }
                    perms.push([a, b, c, 6 - a - b - c]);
                }
            }
        }

        // pass 1: canonicalize every combo into suit-isomorphism classes
        const CHASH_BITS: u32 = 19;
        const CHASH_SIZE: usize = 1 << CHASH_BITS;
        let mut cls_of = vec![0u32; NCOMBO];
        let mut chk = vec![0u64; CHASH_SIZE];
        let mut chv = vec![0u32; CHASH_SIZE];
        let mut rep: Vec<[u8; 5]> = Vec::with_capacity(140_000);
        for_each_combo(|c| {
            let mut best = u64::MAX;
            for p in &perms {
                let mut m = c.map(|x| (x & !3) | p[x & 3]);
                sort_small(&mut m);
                let key = m[0] as u64 | (m[1] as u64) << 6 | (m[2] as u64) << 12 | (m[3] as u64) << 18 | (m[4] as u64) << 24;
                best = best.min(key);
            }
            let mut h = (best.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - CHASH_BITS)) as usize;
            while chk[h] != 0 && chk[h] != best {
                h = (h + 1) & (CHASH_SIZE - 1);
            }
            if chk[h] == 0 {
                chk[h] = best;
                chv[h] = rep.len() as u32;
                rep.push(c.map(|x| x as u8));
            }
            cls_of[t.colex5(c) as usize] = chv[h];
        });
        drop(chk);
        drop(chv);
        let nc = rep.len();

        // pass 2: MC equity vs random per class, threaded exactly like C
        // (same partition and per-thread seeds, so the same numbers)
        let nt = self.threads.clamp(1, 64).min(nc);
        let mut eq = vec![0f64; nc];
        let done = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let cancel = &self.cancel;
        let rep = &rep;
        std::thread::scope(|s| {
            let per = nc / nt;
            let remn = nc % nt;
            let mut rest: &mut [f64] = &mut eq;
            let mut at = 0usize;
            for i in 0..nt {
                let len = per + usize::from(i < remn);
                let (mine, tail) = rest.split_at_mut(len);
                rest = tail;
                let i0 = at;
                at += len;
                let mut sd = seed.wrapping_add(0x1234).wrapping_add(i as u64);
                let wseed = splitmix64(&mut sd);
                let (done, stop) = (&done, &stop);
                s.spawn(move || {
                    let mut rng = Rng::new(wseed);
                    for (k, out) in mine.iter_mut().enumerate() {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        *out = gen_eq_vs_random(&rep[i0 + k], trials, &mut rng);
                        done.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
            while done.load(Ordering::Relaxed) < nc && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(200));
                if cancel.load(Ordering::Relaxed) {
                    stop.store(true, Ordering::Relaxed);
                }
                progress(done.load(Ordering::Relaxed) as u32, nc as u32);
            }
        });
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }

        // pass 3: order classes by equity, lay out combos weakest first
        let mut ord: Vec<(f64, u32)> = eq.iter().enumerate().map(|(i, &e)| (e, i as u32)).collect();
        ord.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.cmp(&b.1)));
        let mut csize = vec![0u32; nc];
        for &c in &cls_of {
            csize[c as usize] += 1;
        }
        let mut off = vec![0u32; nc];
        let mut cum = 0u32;
        for &(_, id) in &ord {
            off[id as usize] = cum;
            cum += csize[id as usize];
        }
        let mut cards = vec![[0u8; 5]; NCOMBO];
        let mut of_colex = vec![0u32; NCOMBO];
        for_each_combo(|c| {
            let cx = t.colex5(c) as usize;
            let slot = &mut off[cls_of[cx] as usize];
            let pos = *slot;
            *slot += 1;
            cards[pos as usize] = c.map(|x| x as u8);
            of_colex[cx] = pos;
        });
        self.set_ranks(RankList { cards, of_colex });
        progress(nc as u32, nc as u32);
        Ok(())
    }

    /* ---------------- board-conditional rankings ---------------- */

    /// The ranking for `key`, from the cache or built now.
    pub(crate) fn rank(&mut self, key: &RankKey, progress: Progress) -> Result<Arc<RankList>> {
        if let Some(i) = self.ranked.iter().position(|(k, _)| k == key) {
            let hit = self.ranked.remove(i);
            let list = hit.1.clone();
            self.ranked.push(hit);
            return Ok(list);
        }
        let t = tables();
        let list = if let Some(p) = &key.parent {
            let (lo, hi) = (p.1, p.2);
            let prev = self.rank(&p.0, progress)?;
            let n = prev.len() as f64;
            let keep = |c: &[u8; 5]| {
                let r = prev.of_colex[t.colex5(c.map(|x| x as usize)) as usize];
                r != INVALID && {
                    let pct = (r as f64 + 0.5) * 100.0 / n;
                    pct >= lo && pct < hi
                }
            };
            self.build(key, progress, Some(&keep))?
        } else if key.base.is_all() {
            self.build(key, progress, None)?
        } else {
            let pre = match key.base.pre {
                Some(band) => Some((self.preflop.as_ref().ok_or(Error::Ranks)?, band)),
                None => None,
            };
            let start = key.base.start.as_ref();
            let keep = |c: &[u8; 5]| {
                pre.as_ref().is_none_or(|(list, (lo, hi))| {
                    let r = list.of_colex[t.colex5(c.map(|x| x as usize)) as usize];
                    let pct = (r as f64 + 0.5) * 100.0 / NCOMBO as f64;
                    pct >= *lo && pct < *hi
                }) && start.is_none_or(|x| x.matches_hole(c))
            };
            self.build(key, progress, Some(&keep)).map_err(|e| if e == Error::Range { Error::NoHands } else { e })?
        };
        let list = Arc::new(list);
        if self.ranked.len() >= CACHE_MAX {
            self.ranked.remove(0);
        }
        self.ranked.push((key.clone(), list.clone()));
        Ok(list)
    }

    fn build(&self, key: &RankKey, progress: Progress, keep: Option<Filter>) -> Result<RankList> {
        match &key.boards[..] {
            [b] => self.build_core(b, key.runouts, progress, keep),
            [b1, b2] => self.build_two(b1, b2, key.runouts, progress, keep),
            _ => Err(Error::Board),
        }
    }

    /// most recent cached plain ranking of these boards
    fn plain(&self, boards: &[&[usize]]) -> Option<&RankList> {
        self.ranked.iter().rev().find(|(k, _)| k.is_plain(boards)).map(|(_, l)| &**l)
    }

    fn runouts_or_default(&self, n: usize) -> usize {
        if n == 0 { self.flop_runouts.max(1) } else { n }
    }

    /// Rank every holding on a flop/turn/river (recent boards are cached):
    /// river by made-hand strength, turn by mean showdown percentile over
    /// all rivers, flop over `flop_runouts` sampled runouts (0 = the
    /// engine's default; [`FLOP_RUNOUTS`] = all of them, exact).
    pub fn board_ranks_build(&mut self, board: &[usize], flop_runouts: usize, progress: Progress) -> Result<()> {
        check_board(board, &mut 0)?;
        let key = RankKey::new(&[board], self.runouts_or_default(flop_runouts), Base::default());
        self.rank(&key, progress).map(|_| ())
    }

    /// the hand's percentile on `board` (or preflop with an empty board);
    /// None if the matching table is not built or the hand uses a board card
    pub fn hand_percentile_on(&self, cards: &[usize; 5], board: &[usize]) -> Option<f64> {
        if board.is_empty() {
            return self.hand_percentile(cards);
        }
        self.plain(&[board])?.percentile(cards)
    }

    pub fn percentile_hand_on(&self, pct: f64, board: &[usize]) -> Result<[usize; 5]> {
        if board.is_empty() {
            return self.percentile_hand(pct);
        }
        Ok(self.plain(&[board]).ok_or(Error::Ranks)?.hand_at(pct))
    }

    /// Combined two-board distribution: holdings ranked by the sum of
    /// their percentiles on each board (board order does not matter).
    pub fn board_ranks_build2(&mut self, b1: &[usize], b2: &[usize], flop_runouts: usize, progress: Progress) -> Result<()> {
        let mut used = 0u64;
        check_board(b1, &mut used)?;
        check_board(b2, &mut used)?;
        let key = RankKey::new(&[b1, b2], self.runouts_or_default(flop_runouts), Base::default());
        self.rank(&key, progress).map(|_| ())
    }

    fn build_two(&self, b1: &[usize], b2: &[usize], flop_runouts: usize, progress: Progress, keep: Option<Filter>) -> Result<RankList> {
        let t = tables();
        let used = b1.iter().chain(b2).fold(0u64, |m, &c| m | 1 << c);
        let la = self.build_core(b1, flop_runouts, progress, keep)?;
        let lb = self.build_core(b2, flop_runouts, progress, keep)?;
        let (na, nb) = (la.len() as f64, lb.len() as f64);
        let deck: Vec<usize> = (0..52).filter(|&c| used >> c & 1 == 0).collect();
        let mut hold: Vec<[u8; 5]> = Vec::new();
        let mut bs: Vec<(f32, u32)> = Vec::new();
        for_each_combo_of(&deck, |c5| {
            let cx = t.colex5(c5) as usize;
            let (ra, rb) = (la.of_colex[cx], lb.of_colex[cx]);
            if ra == INVALID || rb == INVALID {
                return; // filtered out
            }
            let pa = (ra as f64 + 0.5) / na;
            let pb = (rb as f64 + 0.5) / nb;
            bs.push(((pa + pb) as f32, hold.len() as u32));
            hold.push(c5.map(|x| x as u8));
        });
        if bs.is_empty() {
            return Err(Error::Range);
        }
        drop(la);
        drop(lb);
        Ok(finish_ranking(&hold, bs, self.threads))
    }

    pub fn hand_percentile_2b(&self, cards: &[usize; 5], b1: &[usize], b2: &[usize]) -> Option<f64> {
        self.plain(&[b1, b2])?.percentile(cards)
    }

    pub fn percentile_hand_2b(&self, pct: f64, b1: &[usize], b2: &[usize]) -> Result<[usize; 5]> {
        Ok(self.plain(&[b1, b2]).ok_or(Error::Ranks)?.hand_at(pct))
    }

    /// The key of a ranking on `board` whose holdings came through `base`
    /// and then through a band of each earlier street (`chain`: flop, turn).
    /// Bands for the current street or later do not apply yet.
    pub(crate) fn street_key(board: &[usize], base: Base, chain: &[(f64, f64)], runouts: usize) -> RankKey {
        let mut parent = None;
        for (i, &(lo, hi)) in chain.iter().enumerate() {
            let n = 3 + i;
            if n >= board.len() {
                break;
            }
            let mut k = RankKey::new(&[&board[..n]], runouts, base.clone());
            k.parent = parent;
            parent = Some(Box::new((k, lo, hi)));
        }
        let mut key = RankKey::new(&[board], runouts, base);
        key.parent = parent;
        key
    }

    /// Ranking for a chained (street-narrowing) range in `slot`: survivors
    /// of the flop (and turn) bands, re-ranked on the current board.
    pub fn chain_rank_build(&mut self, slot: usize, board: &[usize], lo: &[f64], hi: &[f64], flop_runouts: usize, progress: Progress) -> Result<()> {
        if slot >= MAX_PLAYERS || lo.len() != hi.len() || lo.len() > CHAIN_MAX {
            return Err(Error::Arg);
        }
        check_board(board, &mut 0)?;
        let chain: Vec<(f64, f64)> = lo.iter().copied().zip(hi.iter().copied()).collect();
        let key = Self::street_key(board, Base::default(), &chain, self.runouts_or_default(flop_runouts));
        self.chain[slot] = Some(self.rank(&key, progress)?);
        Ok(())
    }

    pub fn chain_table(&self, slot: usize) -> Option<&RankList> {
        self.chain.get(slot)?.as_deref()
    }

    /// core builder for one board; restricted to the holdings `keep` accepts
    fn build_core(&self, board: &[usize], flop_runouts: usize, progress: Progress, keep: Option<Filter>) -> Result<RankList> {
        let t = tables();
        let mut used = 0u64;
        check_board(board, &mut used)?;
        let deck: Vec<usize> = (0..52).filter(|&c| used >> c & 1 == 0).collect();
        let nd = deck.len();

        let mut hold: Vec<[u8; 5]> = Vec::with_capacity(eval::choose64(nd as i64, 5) as usize);
        for_each_combo_of(&deck, |c| hold.push(c.map(|x| x as u8)));
        let nh = hold.len();

        // runouts: pairs of extra cards (flop), single river (turn), none (river)
        let mut runs: Vec<(Option<usize>, Option<usize>)> = Vec::new();
        match board.len() {
            5 => runs.push((None, None)),
            4 => runs.extend(deck.iter().map(|&c| (Some(c), None))),
            _ => {
                let mut pa = Vec::new();
                let mut pb = Vec::new();
                for i in 0..nd {
                    for j in i + 1..nd {
                        pa.push(deck[i]);
                        pb.push(deck[j]);
                    }
                }
                let np2 = pa.len();
                let mut rng = Rng::new(0xB0A2D5EED);
                for i in 0..np2 - 1 {
                    let j = i + rng.below((np2 - i) as u32) as usize;
                    pa.swap(i, j);
                    pb.swap(i, j);
                }
                let nrun = flop_runouts.min(np2);
                runs.extend((0..nrun).map(|i| (Some(pa[i]), Some(pb[i]))));
            }
        }

        let alive_of = |hl: &[[u8; 5]]| -> Option<Vec<bool>> {
            keep.map(|keep| {
                let mut alive = vec![false; hl.len()];
                par_each(&mut alive, self.threads, &|h, out: &mut bool| *out = keep(&hl[h]));
                alive
            })
        };
        let nt = self.threads.clamp(1, 64);

        if board.len() == 5 {
            let alive = alive_of(&hold);
            return river_ranking(board, &hold, alive.as_deref(), nt);
        }

        // group holdings by rank multiset (stable counting sort)
        let mut hrk = vec![0u16; nh];
        par_each(&mut hrk, nt, &|h, k: &mut u16| *k = t.rs_index_of(&hold[h]) as u16);
        let mut shold = vec![[0u8; 5]; nh];
        let mut sorig = vec![0u32; nh];
        let start = {
            let (sp, op) = (SyncPtr(shold.as_mut_ptr()), SyncPtr(sorig.as_mut_ptr()));
            // SAFETY: the counting sort hands every holding a distinct position < nh
            par_counting_sort(&hrk, NRS, nt, &|h, p| unsafe {
                sp.write(p, hold[h]);
                op.write(p, h as u32);
            })
        };
        let mut gstart: Vec<u32> = Vec::new();
        let mut gkey: Vec<u16> = Vec::new();
        for k in 0..NRS {
            if start[k + 1] > start[k] {
                gstart.push(start[k]);
                gkey.push(k as u16);
            }
        }
        gstart.push(nh as u32);
        drop(hrk);
        let alive = alive_of(&shold);
        let ng = gkey.len();

        // slices of whole groups with about nh/nt holdings each
        let mut slice_g = vec![0usize; nt + 1];
        let mut g = 0;
        for s in 1..nt {
            let target = (nh * s / nt) as u32;
            while g < ng && gstart[g] < target {
                g += 1;
            }
            slice_g[s] = g;
        }
        slice_g[nt] = ng;
        let slices: Vec<(usize, usize)> = (0..nt).map(|s| (slice_g[s], slice_g[s + 1])).collect();

        let nv = t.vals.len();
        let mut sum = vec![0f32; nh];
        let mut cnt = vec![0u16; nh];
        let mut hists = vec![vec![0u32; RB * nv]; nt];
        let mut nfh = vec![0u16; RB * NRS];
        let mut flh = vec![0u16; RB * 8192];
        let mut pt = vec![0f32; RB * nv];
        let mut hist = vec![0u32; nv];
        let nrun = runs.len();
        let gr = Groups { shold: &shold, alive: alive.as_deref(), gstart: &gstart, gkey: &gkey };

        let mut r0 = 0;
        while r0 < nrun {
            if self.cancelled() {
                return Err(Error::Cancelled);
            }
            let nr = (nrun - r0).min(RB);
            // per-runout tables, in parallel
            let mut meta = vec![RunMeta::default(); nr];
            {
                let mut jobs: Vec<(&mut RunMeta, &mut [u16], &mut [u16])> = meta
                    .iter_mut()
                    .zip(nfh.chunks_mut(NRS))
                    .zip(flh.chunks_mut(8192))
                    .map(|((m, a), b)| (m, a, b))
                    .collect();
                par_each(&mut jobs, nt, &|j, (m, a, b)| {
                    let (ra, rb) = runs[r0 + j];
                    let mut bc = [0usize; 5];
                    bc[..board.len()].copy_from_slice(board);
                    let mut ex = 0u64;
                    for (k, c) in (board.len()..).zip([ra, rb].into_iter().flatten()) {
                        bc[k] = c;
                        ex |= 1u64 << c;
                    }
                    m.exlo = ex as u32;
                    m.exhi = (ex >> 32) as u32 | DEAD;
                    m.fs = t.runout_tables(&bc, a, b);
                });
            }
            let blk = Block { meta: &meta, nfh: &nfh, flh: &flh, pt: &pt, nv };

            // pass A: histograms per slice
            std::thread::scope(|sc| {
                for (h, &(g0, g1)) in hists.iter_mut().zip(&slices) {
                    let (gr, blk) = (&gr, &blk);
                    sc.spawn(move || bt_hist(gr, blk, g0, g1, h));
                }
            });
            for j in 0..nr {
                hist.iter_mut().for_each(|x| *x = 0);
                for h in &hists {
                    for (x, &y) in hist.iter_mut().zip(&h[j * nv..(j + 1) * nv]) {
                        *x += y;
                    }
                }
                let total: u64 = hist.iter().map(|&x| x as u64).sum();
                let scale = if total > 0 { 100.0 / total as f64 } else { 0.0 };
                let mut below = 0u32;
                for (i, x) in pt[j * nv..(j + 1) * nv].iter_mut().enumerate() {
                    *x = ((below as f64 + 0.5 * hist[i] as f64) * scale) as f32;
                    below += hist[i];
                }
            }
            let blk = Block { meta: &meta, nfh: &nfh, flh: &flh, pt: &pt, nv };

            // pass B: fold this block's percentiles into the sums
            std::thread::scope(|sc| {
                let (mut srest, mut crest): (&mut [f32], &mut [u16]) = (&mut sum, &mut cnt);
                let mut at = 0usize;
                for &(g0, g1) in &slices {
                    let end = gstart[g1] as usize;
                    let (s1, s2) = std::mem::take(&mut srest).split_at_mut(end - at);
                    let (c1, c2) = std::mem::take(&mut crest).split_at_mut(end - at);
                    srest = s2;
                    crest = c2;
                    at = end;
                    let (gr, blk) = (&gr, &blk);
                    sc.spawn(move || bt_acc(gr, blk, g0, g1, s1, c1));
                }
            });
            r0 += nr;
            progress(r0 as u32, nrun as u32);
        }

        // scores back to enumeration order (ties break by it); holdings that
        // never scored (did not survive the filter) are left out
        let mut sc = vec![-1f32; nh];
        {
            let scp = SyncPtr(sc.as_mut_ptr());
            let (sum, cnt, sorig) = (&sum, &cnt, &sorig);
            par_ranges(nh, nt, &|_, lo, hi| {
                for p in lo..hi {
                    if cnt[p] > 0 {
                        // SAFETY: sorig is a permutation of 0..nh
                        unsafe { scp.write(sorig[p] as usize, sum[p] / cnt[p] as f32) };
                    }
                }
            });
        }
        drop((sum, cnt, shold, sorig));
        let bs: Vec<(f32, u32)> = sc.iter().enumerate().filter(|(_, &x)| x >= 0.0).map(|(h, &x)| (x, h as u32)).collect();
        if bs.is_empty() {
            return Err(Error::Range);
        }
        Ok(finish_ranking(&hold, bs, nt))
    }
}

/// runouts per block in board rankings
const RB: usize = 64;
/// high card-mask word flag: holding filtered out by an ancestor
const DEAD: u32 = 0x8000_0000;
/// max holdings sharing one rank multiset (4^5)
const GMAX: usize = 1024;

#[derive(Clone, Copy, Default)]
struct RunMeta {
    exlo: u32,
    exhi: u32,
    fs: i8,
}

struct Groups<'a> {
    shold: &'a [[u8; 5]],
    alive: Option<&'a [bool]>,
    gstart: &'a [u32],
    gkey: &'a [u16],
}

struct Block<'a> {
    meta: &'a [RunMeta],
    nfh: &'a [u16],
    flh: &'a [u16],
    pt: &'a [f32],
    nv: usize,
}

/// one group's holdings, unpacked: card masks (dead flag in the high word),
/// suited rank masks, and the holdings with two or more cards of each suit.
/// Fixed-size arrays indexed `& (GMAX - 1)` keep the hot loops free of
/// bounds checks.
struct Unpacked {
    n: usize,
    mlo: Box<[u32; GMAX]>,
    mhi: Box<[u32; GMAX]>,
    sm: Box<[[u16; GMAX]; 4]>,
    sub: Box<[[u16; GMAX]; 4]>,
    nsub: [usize; 4],
    tmp: Box<[f32; GMAX]>,
}

impl Unpacked {
    fn new() -> Unpacked {
        Unpacked {
            n: 0,
            mlo: Box::new([0; GMAX]),
            mhi: Box::new([0; GMAX]),
            sm: Box::new([[0; GMAX]; 4]),
            sub: Box::new([[0; GMAX]; 4]),
            nsub: [0; 4],
            tmp: Box::new([0.0; GMAX]),
        }
    }

    fn load(&mut self, gr: &Groups, g: usize) {
        let (g0, g1) = (gr.gstart[g] as usize, gr.gstart[g + 1] as usize);
        let hs = &gr.shold[g0..g1];
        assert!(hs.len() <= GMAX);
        self.n = hs.len();
        let mut nsub = [0usize; 4];
        for (i, cd) in hs.iter().enumerate() {
            let i = i & (GMAX - 1);
            // card mask, and the four suited rank masks packed 16 bits apiece
            let (mut m, mut packed) = (0u64, 0u64);
            for &c in cd {
                m |= 1u64 << (c & 63);
                packed |= 1u64 << ((c & 3) as u32 * 16 + (c >> 2) as u32);
            }
            let s4 = [packed as u16, (packed >> 16) as u16, (packed >> 32) as u16, (packed >> 48) as u16];
            let dead = gr.alive.is_some_and(|a| !a[g0 + i]);
            self.mlo[i] = m as u32;
            self.mhi[i] = (m >> 32) as u32 | if dead { DEAD } else { 0 };
            for s in 0..4 {
                self.sm[s][i] = s4[s];
                self.sub[s][nsub[s] & (GMAX - 1)] = i as u16;
                nsub[s] += usize::from(s4[s] & s4[s].wrapping_sub(1) != 0);
            }
        }
        self.nsub = nsub;
    }

    #[inline(always)]
    fn conflict(&self, i: usize, m: &RunMeta) -> bool {
        let i = i & (GMAX - 1);
        (self.mlo[i] & m.exlo) | (self.mhi[i] & m.exhi) != 0
    }
}

/// pass A over groups [g0, g1): ordinal histogram per runout of the block.
/// A group's plain holdings (no conflict, no flush improvement) all share
/// the group's non-flush ordinal and are counted in one go.
fn bt_hist(gr: &Groups, blk: &Block, g0: usize, g1: usize, hist: &mut [u32]) {
    let nv = blk.nv;
    let nr = blk.meta.len();
    hist[..nr * nv].iter_mut().for_each(|x| *x = 0);
    let mut u = Unpacked::new();
    for g in g0..g1 {
        u.load(gr, g);
        let key = gr.gkey[g] as usize;
        for (j, m) in blk.meta.iter().enumerate() {
            let v0 = blk.nfh[j * NRS + key];
            let hj = &mut hist[j * nv..(j + 1) * nv];
            let (xl, xh) = (m.exlo, m.exhi);
            let nconf: u32 = u.mlo[..u.n].iter().zip(&u.mhi[..u.n]).map(|(&a, &b)| u32::from((a & xl) | (b & xh) != 0)).sum();
            let mut plain = u.n as u32 - nconf;
            if m.fs >= 0 {
                let s = m.fs as usize;
                let flh = &blk.flh[j * 8192..(j + 1) * 8192];
                for &i in &u.sub[s][..u.nsub[s]] {
                    let i = i as usize & (GMAX - 1);
                    if u.conflict(i, m) {
                        continue;
                    }
                    let f = flh[u.sm[s][i] as usize & 8191];
                    if f > v0 {
                        hj[f as usize] += 1;
                        plain -= 1;
                    }
                }
            }
            hj[v0 as usize] += plain;
        }
    }
}

/// pass B over groups [g0, g1): add each holding's percentile on each
/// runout of the block to its sum, in runout order (a conflicting runout
/// adds +0.0, which leaves the sum unchanged)
fn bt_acc(gr: &Groups, blk: &Block, g0: usize, g1: usize, sum: &mut [f32], cnt: &mut [u16]) {
    let nv = blk.nv;
    let base = gr.gstart[g0] as usize;
    let mut u = Unpacked::new();
    for g in g0..g1 {
        u.load(gr, g);
        let key = gr.gkey[g] as usize;
        let off = gr.gstart[g] as usize - base;
        let (sum, cnt) = (&mut sum[off..off + u.n], &mut cnt[off..off + u.n]);
        for (j, m) in blk.meta.iter().enumerate() {
            let v0 = blk.nfh[j * NRS + key];
            let pt = &blk.pt[j * nv..(j + 1) * nv];
            let p0 = pt[v0 as usize];
            let (xl, xh) = (m.exlo, m.exhi);
            let masks = u.mlo[..u.n].iter().zip(&u.mhi[..u.n]);
            if m.fs < 0 {
                for ((s, c), (&a, &b)) in sum.iter_mut().zip(cnt.iter_mut()).zip(masks) {
                    let ok = (a & xl) | (b & xh) == 0;
                    *s += if ok { p0 } else { 0.0 };
                    *c += u16::from(ok);
                }
            } else {
                for ((x, c), (&a, &b)) in u.tmp[..u.n].iter_mut().zip(cnt.iter_mut()).zip(masks) {
                    let ok = (a & xl) | (b & xh) == 0;
                    *x = if ok { p0 } else { 0.0 };
                    *c += u16::from(ok);
                }
                let s = m.fs as usize;
                let flh = &blk.flh[j * 8192..(j + 1) * 8192];
                for &i in &u.sub[s][..u.nsub[s]] {
                    let i = i as usize & (GMAX - 1);
                    if u.conflict(i, m) {
                        continue;
                    }
                    let f = flh[u.sm[s][i] as usize & 8191];
                    if f > v0 {
                        u.tmp[i] = pt[f as usize];
                    }
                }
                for (s, &x) in sum.iter_mut().zip(&u.tmp[..u.n]) {
                    *s += x;
                }
            }
        }
    }
}

/// River: no runouts, so a holding's score is the percentile of its made
/// hand, which strictly increases with the hand ordinal; ordering by
/// (score, enumeration index) is a stable counting sort by ordinal.
fn river_ranking(board: &[usize], hold: &[[u8; 5]], alive: Option<&[bool]>, nt: usize) -> Result<RankList> {
    let t = tables();
    let nv = t.vals.len();
    let mut nfh = vec![0u16; NRS];
    let mut flh = vec![0u16; 8192];
    let bc: [usize; 5] = board.try_into().map_err(|_| Error::Board)?;
    let fs = t.runout_tables(&bc, &mut nfh, &mut flh);
    let mut ord = vec![0u16; hold.len()];
    par_each(&mut ord, nt, &|h, o: &mut u16| {
        if alive.is_some_and(|a| !a[h]) {
            *o = nv as u16;
            return;
        }
        let cd = &hold[h];
        let mut v = nfh[t.rs_index_of(cd)];
        if fs >= 0 {
            let m = cd.iter().filter(|&&c| (c & 3) as i8 == fs).fold(0usize, |m, &c| m | t.c_rbit[c as usize] as usize);
            v = v.max(flh[m]);
        }
        *o = v;
    });
    let mut start = vec![0u32; nv + 2];
    for &o in &ord {
        start[o as usize + 1] += 1;
    }
    for i in 0..=nv {
        start[i + 1] += start[i];
    }
    let n = start[nv] as usize; // holdings below the "excluded" slot
    if n == 0 {
        return Err(Error::Range);
    }
    let mut cards = vec![[0u8; 5]; n];
    let mut of_colex = vec![INVALID; NCOMBO];
    for (h, &o) in ord.iter().enumerate() {
        if o as usize == nv {
            continue;
        }
        let p = start[o as usize] as usize;
        start[o as usize] += 1;
        cards[p] = hold[h];
        of_colex[t.colex5(hold[h].map(|x| x as usize)) as usize] = p as u32;
    }
    Ok(RankList { cards, of_colex })
}

/// Sort (score, holding) ascending, for input already in ascending holding
/// order. The scores are non-negative floats, whose bit patterns order like
/// the values, so a stable LSD radix sort on them gives exactly that order.
fn radix_sort_scores(bs: &mut Vec<(f32, u32)>, nt: usize) {
    let n = bs.len();
    if n < 2 {
        return;
    }
    let nt = nt.clamp(1, 64).min(n / 65536 + 1);
    let mut tmp = vec![(0f32, 0u32); n];
    let mut keys = vec![0u16; n];
    for pass in 0..3 {
        let sh = 11 * pass;
        {
            let src = &*bs;
            par_each(&mut keys, nt, &|i, k: &mut u16| *k = (src[i].0.to_bits() >> sh & 2047) as u16);
        }
        let (src, dp) = (&*bs, SyncPtr(tmp.as_mut_ptr()));
        // SAFETY: the counting sort hands every element a distinct position < n
        par_counting_sort(&keys, 2048, nt, &|i, p| unsafe { dp.write(p, src[i]) });
        std::mem::swap(bs, &mut tmp);
    }
}

/// sort (score, holding) weakest first and build the lookup tables;
/// `bs` must be in ascending holding order
fn finish_ranking(hold: &[[u8; 5]], mut bs: Vec<(f32, u32)>, nt: usize) -> RankList {
    let t = tables();
    radix_sort_scores(&mut bs, nt);
    let mut cards = vec![[0u8; 5]; bs.len()];
    par_each(&mut cards, nt, &|pos, c: &mut [u8; 5]| *c = hold[bs[pos].1 as usize]);
    let mut of_colex = vec![INVALID; NCOMBO];
    let op = SyncPtr(of_colex.as_mut_ptr());
    let cards_ref = &cards;
    par_ranges(cards.len(), nt, &|_, lo, hi| {
        for pos in lo..hi {
            // SAFETY: distinct holdings have distinct colex indices < NCOMBO
            unsafe { op.write(t.colex5(cards_ref[pos].map(|x| x as usize)) as usize, pos as u32) };
        }
    });
    RankList { cards, of_colex }
}

/// every 5-card holding in ascending card order (the C loop order)
fn for_each_combo(mut f: impl FnMut([usize; 5])) {
    for a in 0..48 {
        for b in a + 1..49 {
            for c in b + 1..50 {
                for d in c + 1..51 {
                    for e in d + 1..52 {
                        f([a, b, c, d, e]);
                    }
                }
            }
        }
    }
}

/// every 5-subset of `deck` (ascending deck), in lexicographic order
fn for_each_combo_of(deck: &[usize], mut f: impl FnMut([usize; 5])) {
    let nd = deck.len();
    if nd < 5 {
        return;
    }
    for a in 0..nd - 4 {
        for b in a + 1..nd - 3 {
            for c in b + 1..nd - 2 {
                for d in c + 1..nd - 1 {
                    for e in d + 1..nd {
                        f([deck[a], deck[b], deck[c], deck[d], deck[e]]);
                    }
                }
            }
        }
    }
}

/// heads-up equity of hand vs one random hand, random board
fn gen_eq_vs_random(hand: &[u8; 5], trials: u32, rng: &mut Rng) -> f64 {
    let t = tables();
    let hh = t.ohand(hand);
    let pt = (trials >= 20_000).then(|| t.ptab(&hh));
    let used = hand.iter().fold(0u64, |m, &c| m | 1u64 << c);
    let mut deck = [0usize; 47];
    let mut nd = 0;
    for c in 0..52 {
        if used >> c & 1 == 0 {
            deck[nd] = c;
            nd += 1;
        }
    }
    let mut sum = 0f64;
    for _ in 0..trials {
        for i in 0..10 {
            let j = i + rng.below((47 - i) as u32) as usize;
            deck.swap(i, j);
        }
        let oh: OHand = t.ohand::<usize>(deck[..5].try_into().unwrap());
        let bv = t.bview(deck[5..10].try_into().unwrap());
        let a = match &pt {
            Some(p) => p.eval(&bv),
            None => t.ohand_eval(&hh, &bv),
        };
        let b = t.ohand_eval(&oh, &bv);
        sum += if a > b { 1.0 } else if a == b { 0.5 } else { 0.0 };
    }
    sum / trials as f64
}
