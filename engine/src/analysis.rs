//! What a single equity number hides: how it moves with the next card, and
//! how it is spread over the hands of a range.
//!
//! Ranges are fixed on the board as it stands. A player who continues with
//! "the top 30% on this flop" keeps those hands when the turn is dealt.

use crate::equity::{mask_of, EquityResult, PType, Setup};
use crate::rng::{splitmix64, Rng};
use crate::{par_each, Engine, Error, Player, Progress, Result};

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

impl Engine {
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
