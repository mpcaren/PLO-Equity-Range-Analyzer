//! What a single equity number hides: how it moves with the next card, and
//! how it is spread over the hands of a range.
//!
//! Ranges are fixed on the board as it stands. A player who continues with
//! "the top 30% on this flop" keeps those hands when the turn is dealt.

use crate::equity::{cell_of, mask_of, EquityResult, PType, Setup};
use crate::eval::tables;
use crate::handtypes::{BoardCtx, HandExpr};
use crate::rng::{splitmix64, Rng};
use crate::{par_each, take_card, Engine, Error, Player, Progress, RangeSpec, Result, ALL_CELLS, INVALID, NCOMBO};

/// equities after one possible next card
#[derive(Clone, Debug)]
pub struct NextCard {
    pub card: usize,
    /// None if some range has no hand left once this card is out
    pub result: Option<EquityResult>,
}

/// one player's equity spread over the hands they can hold
#[derive(Clone, Debug, Default)]
pub struct Distribution {
    /// equity (0..1) of evenly spread hands of the range, best first;
    /// a single value for a known hand
    pub equities: Vec<f64>,
}

impl Distribution {
    pub fn mean(&self) -> f64 {
        self.equities.iter().sum::<f64>() / self.equities.len().max(1) as f64
    }

    /// equity of the hand `x` (0..1) of the way down from the best
    pub fn at(&self, x: f64) -> f64 {
        let e = &self.equities;
        if e.is_empty() {
            return 0.0;
        }
        // samples sit at the middle of equal slices
        let i = (x * e.len() as f64 - 0.5).clamp(0.0, (e.len() - 1) as f64);
        let k = i as usize;
        let next = e[(k + 1).min(e.len() - 1)];
        e[k] + (next - e[k]) * (i - k as f64)
    }

    /// share of the range with equity in [lo, hi)
    pub fn share(&self, lo: f64, hi: f64) -> f64 {
        let n = self.equities.iter().filter(|&&e| e >= lo && e < hi).count();
        n as f64 / self.equities.len().max(1) as f64
    }
}

/// How a range is spread over all hands of a street. Every count leaves out
/// hands that hold a known card.
#[derive(Clone, Debug, Default)]
pub struct RangeGrid {
    /// possible hands in each hundredth, weakest first; about equal
    pub all: Vec<u32>,
    /// those of the range
    pub inside: Vec<u32>,
    /// the range before the flop
    pub dealt: u32,
    /// hands of the range with each type asked about
    pub types: Vec<u32>,
    /// and with more than one of them
    pub several: u32,
    /// some of the range's hands, picked at random
    pub sample: Vec<[u8; 5]>,
}

impl Engine {
    /// Spread a range over all hands as ranked on a street: `street` cards
    /// of the board, 0 for the preflop table. A range that keeps no hand
    /// gives an empty grid rather than an error.
    #[allow(clippy::too_many_arguments)]
    pub fn range_grid(
        &mut self,
        range: &RangeSpec,
        board: &[usize],
        board2: Option<&[usize]>,
        dead: &[usize],
        street: usize,
        types: &[HandExpr],
        samples: usize,
        seed: u64,
        progress: Progress,
    ) -> Result<RangeGrid> {
        let mut used = 0u64;
        for &c in board.iter().chain(board2.unwrap_or(&[])).chain(dead) {
            take_card(c, &mut used)?;
        }
        let list = self.street_ranking(street, board, board2, progress)?;
        let hands = match self.range_hands(range, board, board2, progress) {
            Ok(h) => Some(h),
            Err(Error::NoHands) => None,
            Err(e) => return Err(e),
        };
        let hands = hands.as_ref().map_or(&[][..], |h| h.cards());
        let ctx: Vec<BoardCtx> = if street == 0 {
            vec![]
        } else {
            std::iter::once(board).chain(board2).map(|b| BoardCtx::new(&b[..street])).collect()
        };
        let pre = if range.pre.is_some() || range.streets.iter().any(|s| s.cards == 0) { Some(self.preflop.clone().ok_or(Error::Ranks)?) } else { None };
        let t = tables();
        let place = |l: &crate::RankList, h: &[u8; 5]| l.of_colex[t.colex5(h.map(|x| x as usize)) as usize];

        #[derive(Clone)]
        struct Part {
            all: [u32; 100],
            inside: [u32; 100],
            types: Vec<u32>,
            dealt: u32,
            several: u32,
        }
        let nt = self.threads.clamp(1, 64);
        let mut parts = vec![Part { all: [0; 100], inside: [0; 100], types: vec![0; types.len()], dealt: 0, several: 0 }; nt];
        let n = list.len();
        par_each(&mut parts, nt, &|k, p: &mut Part| {
            for i in list.cards.len() * k / nt..list.cards.len() * (k + 1) / nt {
                let h = &list.cards[i];
                if mask_of(h) & used != 0 {
                    continue;
                }
                p.all[cell_of(i as u32, n)] += 1;
                p.dealt += u32::from(
                    range.start.as_ref().is_none_or(|x| x.matches_hole(h))
                        && pre.as_ref().is_none_or(|l| {
                            let r = place(l, h);
                            let pct = (r as f64 + 0.5) * 100.0 / NCOMBO as f64;
                            range.pre.is_none_or(|(a, b)| pct >= a && pct < b)
                                && range.streets.iter().filter(|s| s.cards == 0).all(|s| s.cells.unwrap_or(ALL_CELLS) >> cell_of(r, NCOMBO as u32) & 1 == 1)
                        }),
                );
            }
            for h in &hands[hands.len() * k / nt..hands.len() * (k + 1) / nt] {
                let r = place(&list, h);
                if mask_of(h) & used != 0 || r == INVALID {
                    continue;
                }
                p.inside[cell_of(r, n)] += 1;
                let mut has = 0;
                for (x, n) in types.iter().zip(&mut p.types) {
                    if if street == 0 { x.matches_hole(h) } else { ctx.iter().any(|b| x.matches_on(h, b)) } {
                        *n += 1;
                        has += 1;
                    }
                }
                p.several += u32::from(has > 1);
            }
        });
        if self.cancelled() {
            return Err(Error::Cancelled);
        }
        let mut g = RangeGrid { all: vec![0; 100], inside: vec![0; 100], types: vec![0; types.len()], ..Default::default() };
        for p in &parts {
            let add = |a: &mut [u32], b: &[u32]| a.iter_mut().zip(b).for_each(|(a, b)| *a += b);
            add(&mut g.all, &p.all);
            add(&mut g.inside, &p.inside);
            add(&mut g.types, &p.types);
            g.dealt += p.dealt;
            g.several += p.several;
        }
        let left: u32 = g.inside.iter().sum();
        let mut rng = Rng::new(seed);
        while g.sample.len() < samples.min(left as usize) {
            // a hand holding a known card, or one already picked, is drawn again
            let h = hands[rng.below(hands.len() as u32) as usize];
            if mask_of(&h) & used == 0 && !g.sample.contains(&h) {
                g.sample.push(h);
            }
        }
        Ok(g)
    }

    /// Every player's equity for each card that can come next on a flop or
    /// turn. `trials` is the total for all cards together; when every hand
    /// is known the equities are exact.
    pub fn next_cards(&mut self, players: &[Player], board: &[usize], dead: &[usize], trials: u64, seed: u64, progress: Progress) -> Result<Vec<NextCard>> {
        if !matches!(board.len(), 3 | 4) {
            return Err(Error::Board);
        }
        let prep = self.prepare(players, board, None, dead, progress)?;
        let st = prep.setup()?;
        let deck: Vec<usize> = (0..52).filter(|&c| prep.used >> c & 1 == 0).collect();
        let each = (trials / deck.len() as u64).max(1);
        let mut out = Vec::with_capacity(deck.len());
        for (i, &card) in deck.iter().enumerate() {
            let result = match st.with_card(card).and_then(|s| self.simulate(&s, each, u64::MAX, seed)) {
                Ok(r) => Some(r),
                Err(Error::Range) => None,
                Err(e) => return Err(e),
            };
            out.push(NextCard { card, result });
            progress(i as u32 + 1, deck.len() as u32);
        }
        Ok(out)
    }

    /// Everyone's equity by the two cards to come on a flop, as a 13 x 13
    /// table of ranks with deuces first: `[13 * a + b]` is the average over
    /// turns and rivers of ranks `a` and `b`, of one suit if `a > b`, of two
    /// suits if `a < b`. None if no such cards are left. `trials` is the
    /// total for all runouts; known hands give exact equities.
    pub fn runouts(&mut self, players: &[Player], flop: &[usize], dead: &[usize], trials: u64, seed: u64, progress: Progress) -> Result<Vec<Option<Vec<f64>>>> {
        if flop.len() != 3 {
            return Err(Error::Board);
        }
        let prep = self.prepare(players, flop, None, dead, progress)?;
        let st = prep.setup()?;
        let deck: Vec<usize> = (0..52).filter(|&c| prep.used >> c & 1 == 0).collect();
        let pairs: Vec<(usize, usize)> = deck.iter().enumerate().flat_map(|(i, &a)| deck[i + 1..].iter().map(move |&b| (a, b))).collect();
        let each = (trials / pairs.len().max(1) as u64).max(1);
        let mut sum = vec![(0u32, [0.0; crate::MAX_PLAYERS]); 169];
        let total = pairs.len() as u32;
        let mut done = 0;
        for (b, block) in pairs.chunks(128).enumerate() {
            let mut res = vec![Ok([0.0; crate::MAX_PLAYERS]); block.len()];
            par_each(&mut res, self.threads, &|i, r: &mut Result<[f64; crate::MAX_PLAYERS]>| {
                let mut s = seed.wrapping_add((b * 128 + i) as u64);
                *r = st.with_card(block[i].0).and_then(|t| t.with_card(block[i].1)).and_then(|t| t.equities(each, splitmix64(&mut s), &self.cancel));
            });
            for (r, &(x, y)) in res.into_iter().zip(block) {
                let e = match r {
                    Ok(e) => e,
                    Err(Error::Range) => continue, // some range has no hand left
                    Err(e) => return Err(e),
                };
                let (lo, hi) = (x.min(y) >> 2, x.max(y) >> 2);
                let cell = &mut sum[if x & 3 == y & 3 { 13 * hi + lo } else { 13 * lo + hi }];
                cell.0 += 1;
                cell.1.iter_mut().zip(e).for_each(|(a, b)| *a += b);
            }
            done += block.len() as u32;
            progress(done, total);
        }
        Ok(sum.into_iter().map(|(n, s)| (n > 0).then(|| s[..prep.np].iter().map(|x| x / n as f64).collect())).collect())
    }

    /// Each player's equity distribution: up to `samples` hands spread
    /// evenly over their range, each simulated for `trials` trials (exact
    /// when that takes no more).
    #[allow(clippy::too_many_arguments)]
    pub fn equity_distribution(
        &mut self,
        players: &[Player],
        board: &[usize],
        board2: Option<&[usize]>,
        dead: &[usize],
        samples: usize,
        trials: u64,
        seed: u64,
        progress: Progress,
    ) -> Result<Vec<Distribution>> {
        let prep = self.prepare(players, board, board2, dead, progress)?;
        let st = prep.setup()?;
        let samples = samples.max(1);
        let trials = trials.max(1);
        const BLOCK: usize = 64;
        let mut hands: Vec<Vec<[u8; 5]>> = Vec::new();
        for p in 0..prep.np {
            hands.push(match prep.ptype[p] {
                PType::Fixed => vec![],
                PType::Random => random_hands(prep.used, samples, seed ^ p as u64),
                PType::Range => {
                    let free: Vec<[u8; 5]> = prep.list(p).iter().filter(|h| mask_of(h) & prep.used == 0).copied().collect();
                    if free.is_empty() {
                        return Err(Error::Range);
                    }
                    let k = samples.min(free.len());
                    (0..k).map(|i| free[(2 * i + 1) * free.len() / (2 * k)]).collect()
                }
            });
        }
        let total: usize = hands.iter().map(Vec::len).sum::<usize>().max(1);
        let mut done = 0;
        let mut out = Vec::new();
        for (p, hands) in hands.iter().enumerate() {
            let mut eq: Vec<f64> = Vec::with_capacity(hands.len());
            for (b, block) in hands.chunks(BLOCK).enumerate() {
                let mut res: Vec<Result<f64>> = vec![Ok(0.0); block.len()];
                par_each(&mut res, self.threads, &|i, r: &mut Result<f64>| {
                    let mut s = seed.wrapping_add((p << 32 | (b * BLOCK + i)) as u64);
                    *r = sample(&st, p, &block[i], trials, splitmix64(&mut s), self);
                });
                for r in res {
                    match r {
                        Ok(e) => eq.push(e),
                        Err(Error::Range) => {} // leaves an opponent no hand
                        Err(e) => return Err(e),
                    }
                }
                done += block.len();
                progress(done as u32, total as u32);
            }
            if prep.ptype[p] == PType::Fixed {
                eq.push(self.simulate(&st, trials * samples as u64, trials * samples as u64, seed)?.equity[p]);
            }
            if eq.is_empty() {
                return Err(Error::Range);
            }
            eq.sort_by(|a, b| b.total_cmp(a));
            out.push(Distribution { equities: eq });
        }
        Ok(out)
    }
}

fn sample(st: &Setup, p: usize, hand: &[u8; 5], trials: u64, seed: u64, e: &Engine) -> Result<f64> {
    st.with_hand(p, hand)?.equity_of(p, trials, seed, &e.cancel)
}

fn random_hands(used: u64, n: usize, seed: u64) -> Vec<[u8; 5]> {
    let mut rng = Rng::new(seed);
    let mut deck: Vec<u8> = (0..52).filter(|&c| used >> c & 1 == 0).collect();
    (0..n)
        .map(|_| {
            for i in 0..5 {
                let j = i + rng.below((deck.len() - i) as u32) as usize;
                deck.swap(i, j);
            }
            [deck[0], deck[1], deck[2], deck[3], deck[4]]
        })
        .collect()
}
