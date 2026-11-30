//! 5-card evaluator and the Omaha combination machinery.
//!
//! Cactus-Kev-style keys: each card is a 32-bit key
//!   bit 16+rank : rank bit   (OR of 5 keys >> 16 = rank mask)
//!   bit 12+suit : suit bit   (AND of 5 keys & 0xF000 != 0 = flush)
//!   bits 0..5   : rank prime (product identifies the rank multiset)
//! Flushes and 5-distinct-rank hands are looked up by the 13-bit rank mask;
//! paired hands by the prime product through a small open-addressing hash.
//! All tables are generated once, on first use. Values are bit-identical to
//! the C engine's (src/plo5.c), so results compare exactly.
//!
//! Omaha hands are not evaluated combination by combination. The best of
//! the 100 (2 hole + 3 board) hands is max(best non-flush, best flush); the
//! non-flush part depends only on ranks, so the tables hold, per board rank
//! multiset, the best value for every hole rank pair (`nf`), and per board
//! flush-suit rank mask, the best flush for every suited hole pair (`fl`).
//! A hand costs 10 lookups ([`OHand`]); a hand that stays fixed over many
//! boards gets its own tables ([`PTab`]) and costs one. Values are ordinals
//! 0..7461 (index into `vals`) so they fit in 16 bits.

use std::sync::OnceLock;

pub const CAT_HIGH: u32 = 0;
pub const CAT_PAIR: u32 = 1;
pub const CAT_TWOPAIR: u32 = 2;
pub const CAT_TRIPS: u32 = 3;
pub const CAT_STRAIGHT: u32 = 4;
pub const CAT_FLUSH: u32 = 5;
pub const CAT_FULL: u32 = 6;
pub const CAT_QUADS: u32 = 7;
pub const CAT_STFLUSH: u32 = 8;
/// number of made-hand categories
pub const NCAT: usize = 9;

const HASH_SIZE: usize = 16384; // 4888 keys -> ~30% load
const HASH_MASK: usize = HASH_SIZE - 1;
const RANK_PRIME: [u32; 13] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41];

pub struct Tables {
    // fixed-size arrays + masked indices: no bounds checks in the hot loop
    flush: Box<[u32; 8192]>,
    uniq5: Box<[u32; 8192]>,
    hkeys: Box<[u32; HASH_SIZE]>,
    hvals: Box<[u32; HASH_SIZE]>,
    pub card_key: [u32; 52],
    pub binom: [[u32; 6]; 53],
    /// all distinct 5-card hand values, ascending (for ordinal lookups)
    pub vals: Vec<u32>,
    /// ordinal -> made-hand category
    pub ord_cat: Vec<u8>,
    rp_ix: [[u8; 13]; 13],
    sp_ix: [[u8; 13]; 13],
    rsh_key: Box<[u32; RSH_SIZE]>,
    rsh_val: Box<[u16; RSH_SIZE]>,
    /// sorted ranks r0 <= .. <= r4 -> sum of rs_colex[i][r_i]
    pub rs_colex: [[u16; 13]; 5],
    pub rs_pair: Vec<[u8; 10]>,
    nf: Vec<u16>,
    pub fm_idx: Box<[u16; 8192]>,
    fl: Vec<u16>,
    pub c_prime: [u32; 52],
    pub c_snib: [u32; 52],
    pub c_rbit: [u16; 52],
}

/// multisets of 5 ranks, colex-indexed (13 five-of-a-rank slots unused)
pub const NRS: usize = 6188;
/// unordered rank pairs, pocket pairs included
const NRP: usize = 91;
/// unordered pairs of distinct ranks
const NSP: usize = 78;
/// 13-bit masks with 3..5 bits set
pub const NFM: usize = 2288;
const RSH_SIZE: usize = 16384;
const RSH_MASK: usize = RSH_SIZE - 1;

static TABLES: OnceLock<Tables> = OnceLock::new();

/// the shared lookup tables (built on first call)
#[inline]
pub fn tables() -> &'static Tables {
    TABLES.get_or_init(Tables::build)
}

impl Tables {
    fn build() -> Tables {
        let mut binom = [[0u32; 6]; 53];
        for n in 0..53 {
            binom[n][0] = 1;
            for k in 1..6 {
                binom[n][k] = if n == 0 { 0 } else { binom[n - 1][k - 1] + binom[n - 1][k] };
            }
        }

        let mut card_key = [0u32; 52];
        for r in 0..13 {
            for s in 0..4 {
                card_key[r * 4 + s] = (1u32 << (16 + r)) | (1u32 << (12 + s)) | RANK_PRIME[r];
            }
        }

        let mut flush: Box<[u32; 8192]> = vec![0u32; 8192].into_boxed_slice().try_into().unwrap();
        let mut uniq5: Box<[u32; 8192]> = vec![0u32; 8192].into_boxed_slice().try_into().unwrap();
        for a in 0..13 {
            for b in a + 1..13 {
                for c in b + 1..13 {
                    for d in c + 1..13 {
                        for e in d + 1..13 {
                            let m = (1u32 << a) | (1 << b) | (1 << c) | (1 << d) | (1 << e);
                            let hi: i32 = if m == 0x100F {
                                3 // wheel: A2345, 5-high
                            } else if e - a == 4 {
                                e
                            } else {
                                -1
                            };
                            let m = m as usize;
                            if hi >= 0 {
                                uniq5[m] = (CAT_STRAIGHT << 24) | hi as u32;
                                flush[m] = (CAT_STFLUSH << 24) | hi as u32;
                            } else {
                                uniq5[m] = (CAT_HIGH << 24) | m as u32;
                                flush[m] = (CAT_FLUSH << 24) | m as u32;
                            }
                        }
                    }
                }
            }
        }

        let mut hkeys: Box<[u32; HASH_SIZE]> = vec![0u32; HASH_SIZE].into_boxed_slice().try_into().unwrap();
        let mut hvals: Box<[u32; HASH_SIZE]> = vec![0u32; HASH_SIZE].into_boxed_slice().try_into().unwrap();
        let mut put = |key: u32, val: u32| {
            let mut i = (key.wrapping_mul(0x9E37_79B1) >> 18) as usize;
            while hkeys[i] != 0 {
                i = (i + 1) & HASH_MASK;
            }
            hkeys[i] = key;
            hvals[i] = val;
        };
        for a in 0..13usize {
            for b in a..13 {
                for c in b..13 {
                    for d in c..13 {
                        for e in d..13 {
                            let mut cnt = [0u32; 13];
                            for x in [a, b, c, d, e] {
                                cnt[x] += 1;
                            }
                            let maxc = *cnt.iter().max().unwrap();
                            if maxc > 4 || maxc == 1 {
                                continue; // impossible, or handled above
                            }
                            let (mut quad, mut trip, mut phi, mut plo) = (-1i32, -1i32, -1i32, -1i32);
                            let mut kick = 0u32; // mask of singleton ranks
                            for r in (0..13).rev() {
                                match cnt[r] {
                                    4 => quad = r as i32,
                                    3 => trip = r as i32,
                                    2 => {
                                        if phi < 0 { phi = r as i32 } else { plo = r as i32 }
                                    }
                                    1 => kick |= 1 << r,
                                    _ => {}
                                }
                            }
                            let low_kick = || kick.trailing_zeros();
                            let val = if quad >= 0 {
                                (CAT_QUADS << 24) | ((quad as u32) << 4) | low_kick()
                            } else if trip >= 0 && phi >= 0 {
                                (CAT_FULL << 24) | ((trip as u32) << 4) | phi as u32
                            } else if trip >= 0 {
                                (CAT_TRIPS << 24) | ((trip as u32) << 13) | kick
                            } else if plo >= 0 {
                                (CAT_TWOPAIR << 24) | ((phi as u32) << 8) | ((plo as u32) << 4) | low_kick()
                            } else {
                                (CAT_PAIR << 24) | ((phi as u32) << 13) | kick
                            };
                            let key = RANK_PRIME[a] * RANK_PRIME[b] * RANK_PRIME[c] * RANK_PRIME[d] * RANK_PRIME[e];
                            put(key, val);
                        }
                    }
                }
            }
        }

        let mut vals: Vec<u32> = Vec::with_capacity(7680);
        for i in 0..8192 {
            if uniq5[i] != 0 {
                vals.push(uniq5[i]);
            }
            if flush[i] != 0 {
                vals.push(flush[i]);
            }
        }
        for i in 0..HASH_SIZE {
            if hkeys[i] != 0 {
                vals.push(hvals[i]);
            }
        }
        vals.sort_unstable();
        vals.dedup();

        let ord_of = |v: u32| vals.partition_point(|&x| x < v) as u16;
        let ord_cat: Vec<u8> = vals.iter().map(|&v| (v >> 24) as u8).collect();
        let mut flush_ord = vec![0u16; 8192];
        let mut uniq_ord = vec![0u16; 8192];
        for i in 0..8192 {
            if flush[i] != 0 {
                flush_ord[i] = ord_of(flush[i]);
            }
            if uniq5[i] != 0 {
                uniq_ord[i] = ord_of(uniq5[i]);
            }
        }
        let mut hord = vec![0u16; HASH_SIZE];
        for i in 0..HASH_SIZE {
            if hkeys[i] != 0 {
                hord[i] = ord_of(hvals[i]);
            }
        }
        let hash_slot = |key: u32| {
            let mut i = (key.wrapping_mul(0x9E37_79B1) >> 18) as usize & HASH_MASK;
            while hkeys[i] != key {
                i = (i + 1) & HASH_MASK;
            }
            i
        };

        let mut c_prime = [0u32; 52];
        let mut c_snib = [0u32; 52];
        let mut c_rbit = [0u16; 52];
        for c in 0..52 {
            c_prime[c] = RANK_PRIME[c >> 2];
            c_snib[c] = 1 << (4 * (c & 3));
            c_rbit[c] = 1 << (c >> 2);
        }
        let mut rp_ix = [[0u8; 13]; 13];
        let mut sp_ix = [[0xFFu8; 13]; 13];
        let (mut k, mut ks) = (0u8, 0u8);
        for a in 0..13 {
            for b in a..13 {
                rp_ix[a][b] = k;
                rp_ix[b][a] = k;
                k += 1;
                if b > a {
                    sp_ix[a][b] = ks;
                    sp_ix[b][a] = ks;
                    ks += 1;
                }
            }
        }

        // rank multisets, indexed by the colex rank of (r0, r1+1, .., r4+4)
        let mut rs_colex = [[0u16; 13]; 5];
        for i in 0..5 {
            for r in 0..13 {
                rs_colex[i][r] = binom[r + i][i + 1] as u16;
            }
        }
        let mut rs_rank = vec![[0u8; 5]; NRS];
        let mut rs_pair = vec![[0u8; 10]; NRS];
        let mut rsh_key: Box<[u32; RSH_SIZE]> = vec![0u32; RSH_SIZE].into_boxed_slice().try_into().unwrap();
        let mut rsh_val: Box<[u16; RSH_SIZE]> = vec![0u16; RSH_SIZE].into_boxed_slice().try_into().unwrap();
        for a in 0..13usize {
            for b in a..13 {
                for c in b..13 {
                    for d in c..13 {
                        for e in d..13 {
                            if a == e {
                                continue; // five of a rank
                            }
                            let r = [a, b, c, d, e];
                            let k = (0..5).map(|i| rs_colex[i][r[i]] as usize).sum::<usize>();
                            rs_rank[k] = r.map(|x| x as u8);
                            for (i, &[x, y]) in PAIR_IX.iter().enumerate() {
                                rs_pair[k][i] = rp_ix[r[x]][r[y]];
                            }
                            let prod: u32 = r.iter().map(|&x| RANK_PRIME[x]).product();
                            let mut h = (prod.wrapping_mul(0x9E37_79B1) >> 18) as usize;
                            while rsh_key[h] != 0 {
                                h = (h + 1) & RSH_MASK;
                            }
                            rsh_key[h] = prod;
                            rsh_val[h] = k as u16;
                        }
                    }
                }
            }
        }

        // non-flush table: board multiset x hole rank pair, via the best
        // (rank triple + pair) values; 0 marks five of a rank (impossible)
        let mut tix = vec![0u16; 13 * 13 * 13];
        let mut tp_val = vec![[0u16; NRP]; 455];
        let mut t = 0usize;
        for x in 0..13usize {
            for y in x..13 {
                for z in y..13 {
                    tix[(x * 13 + y) * 13 + z] = t as u16;
                    for a in 0..13usize {
                        for b in a..13 {
                            let v = if a == b && x == a && z == a {
                                0
                            } else {
                                let tm = (1u32 << x) | (1 << y) | (1 << z);
                                let pm = (1u32 << a) | (1 << b);
                                if a != b && tm.count_ones() == 3 && tm & pm == 0 {
                                    uniq_ord[(tm | pm) as usize]
                                } else {
                                    hord[hash_slot(RANK_PRIME[x] * RANK_PRIME[y] * RANK_PRIME[z] * RANK_PRIME[a] * RANK_PRIME[b])]
                                }
                            };
                            tp_val[t][rp_ix[a][b] as usize] = v;
                        }
                    }
                    t += 1;
                }
            }
        }
        let mut nf = vec![0u16; NRS * NRP];
        for bi in 0..NRS {
            let br = rs_rank[bi];
            if br[0] == br[4] {
                continue; // unused slot
            }
            let tr: [&[u16; NRP]; 10] = TRIP_IX.map(|[i, j, l]| {
                &tp_val[tix[(br[i] as usize * 13 + br[j] as usize) * 13 + br[l] as usize] as usize]
            });
            let row = &mut nf[bi * NRP..(bi + 1) * NRP];
            for q in 0..NRP {
                row[q] = tr.iter().map(|r| r[q]).max().unwrap();
            }
        }

        // flush table: board suited mask (3..5 ranks) x hole suited pair
        let mut fm_idx: Box<[u16; 8192]> = vec![0xFFFFu16; 8192].into_boxed_slice().try_into().unwrap();
        let mut fl = vec![0u16; NFM * NSP];
        let mut fi = 0usize;
        for msk in 0..8192u32 {
            let pc = msk.count_ones();
            if !(3..=5).contains(&pc) {
                continue;
            }
            fm_idx[msk as usize] = fi as u16;
            let bits: Vec<u32> = (0..13).filter(|r| msk >> r & 1 != 0).collect();
            let mut trm = Vec::new();
            for x in 0..bits.len() {
                for y in x + 1..bits.len() {
                    for z in y + 1..bits.len() {
                        trm.push((1u32 << bits[x]) | (1 << bits[y]) | (1 << bits[z]));
                    }
                }
            }
            let row = &mut fl[fi * NSP..(fi + 1) * NSP];
            for a in 0..13 {
                for b in a + 1..13 {
                    let pm = (1u32 << a) | (1 << b);
                    let best = if pm & msk != 0 { 0 } else { trm.iter().map(|&t| flush_ord[(t | pm) as usize]).max().unwrap() };
                    row[sp_ix[a][b] as usize] = best;
                }
            }
            fi += 1;
        }

        Tables {
            flush, uniq5, hkeys, hvals, card_key, binom, vals, ord_cat, rp_ix, sp_ix, rsh_key, rsh_val,
            rs_colex, rs_pair, nf, fm_idx, fl, c_prime, c_snib, c_rbit,
        }
    }

    /// rank multiset index of 5 cards from their rank-prime product
    #[inline(always)]
    pub fn rs_index(&self, prod: u32) -> usize {
        let mut i = (prod.wrapping_mul(0x9E37_79B1) >> 18) as usize & RSH_MASK;
        while self.rsh_key[i] != prod {
            i = (i + 1) & RSH_MASK;
        }
        self.rsh_val[i] as usize
    }

    #[inline(always)]
    pub fn rs_index_of(&self, c: &[u8; 5]) -> usize {
        let p = &self.c_prime;
        self.rs_index(p[c[0] as usize] * p[c[1] as usize] * p[c[2] as usize] * p[c[3] as usize] * p[c[4] as usize])
    }

    /// a 5-card holding prepared for table evaluation
    #[inline(always)]
    pub fn ohand<T: Copy + Into<usize>>(&self, c: &[T; 5]) -> OHand {
        let c = c.map(|x| x.into());
        let r = c.map(|x| x >> 2);
        let mut pr = [0u8; 10];
        for (o, &[i, j]) in pr.iter_mut().zip(PAIR_IX.iter()) {
            *o = self.rp_ix[r[i]][r[j]];
        }
        let mut sm = [0u16; 4];
        for i in 0..5 {
            sm[c[i] & 3] |= 1 << r[i];
        }
        OHand { pr, sm }
    }

    /// a complete 5-card board prepared for table evaluation
    #[inline(always)]
    pub fn bview(&self, c: &[usize; 5]) -> BView {
        let p = &self.c_prime;
        let bi = self.rs_index(p[c[0]] * p[c[1]] * p[c[2]] * p[c[3]] * p[c[4]]);
        let sn: u32 = c.iter().map(|&x| self.c_snib[x]).sum();
        let f = (sn + 0x5555) & 0x8888; // a nibble >= 3
        if f == 0 {
            return BView { bi, fs: -1, fi: 0 };
        }
        let s = (f.trailing_zeros() / 4) as usize;
        let mut msk = 0usize;
        for &x in c {
            if x & 3 == s {
                msk |= self.c_rbit[x] as usize;
            }
        }
        BView { bi, fs: s as i8, fi: self.fm_idx[msk] as usize }
    }

    /// row of the non-flush table for a board rank multiset
    #[inline(always)]
    pub fn nf_row(&self, bi: usize) -> &[u16; NRP] {
        self.nf[bi * NRP..bi * NRP + NRP].try_into().unwrap()
    }

    /// row of the flush table for a flush mask index
    #[inline(always)]
    pub fn fl_row(&self, fi: usize) -> &[u16; NSP] {
        self.fl[fi * NSP..fi * NSP + NSP].try_into().unwrap()
    }

    /// best flush from a flush row for hole ranks `m` of the flush suit
    #[inline(always)]
    pub fn flush_best(&self, fl: &[u16; NSP], mut m: u32) -> u16 {
        let mut b = 0u16;
        while m & (m - 1) != 0 {
            let hi = m.trailing_zeros() as usize;
            m &= m - 1;
            let mut r = m;
            while r != 0 {
                let lo = r.trailing_zeros() as usize;
                r &= r - 1;
                b = b.max(fl[self.sp_ix[hi][lo] as usize]);
            }
        }
        b
    }

    /// best Omaha ordinal of a prepared hand on a prepared board
    #[inline(always)]
    pub fn ohand_eval(&self, h: &OHand, v: &BView) -> u16 {
        let r = self.nf_row(v.bi);
        let mut b = 0u16;
        for &q in &h.pr {
            b = b.max(r[q as usize]);
        }
        if v.fs >= 0 {
            let m = h.sm[v.fs as usize] as u32;
            if m & (m.wrapping_sub(1)) != 0 {
                b = b.max(self.flush_best(self.fl_row(v.fi), m));
            }
        }
        b
    }

    /// per-hand tables for a hand scored against many boards
    pub fn ptab(&self, h: &OHand) -> PTab {
        let mut nf = vec![0u16; NRS];
        for (bi, x) in nf.iter_mut().enumerate() {
            let r = self.nf_row(bi);
            *x = h.pr.iter().map(|&q| r[q as usize]).max().unwrap();
        }
        let mut fl = vec![0u16; 4 * NFM];
        for s in 0..4 {
            let m = h.sm[s] as u32;
            if m & (m.wrapping_sub(1)) == 0 {
                continue;
            }
            let mut sp = Vec::new();
            for hi in 0..13 {
                for lo in 0..hi {
                    if m >> hi & 1 != 0 && m >> lo & 1 != 0 {
                        sp.push(self.sp_ix[hi][lo] as usize);
                    }
                }
            }
            for fi in 0..NFM {
                let r = self.fl_row(fi);
                fl[s * NFM + fi] = sp.iter().map(|&q| r[q]).max().unwrap();
            }
        }
        PTab { nf, fl }
    }

    /// per-runout tables for ranking holdings: rank multiset -> best
    /// non-flush ordinal (`nfh`), and, on a flush board, suited hole-rank
    /// mask -> best flush ordinal (`flh`); returns the flush suit or -1
    pub fn runout_tables(&self, bc: &[usize; 5], nfh: &mut [u16], flh: &mut [u16]) -> i8 {
        let v = self.bview(bc);
        let r = self.nf_row(v.bi);
        for k in 0..NRS {
            nfh[k] = self.rs_pair[k].iter().map(|&q| r[q as usize]).max().unwrap();
        }
        if v.fs < 0 {
            return -1;
        }
        let fl = self.fl_row(v.fi);
        flh[0] = 0;
        for m in 1..8192usize {
            let hi = 31 - (m as u32).leading_zeros() as usize;
            let rest = m & !(1 << hi);
            let mut b = flh[rest];
            if m.count_ones() <= 5 {
                let mut r = rest;
                while r != 0 {
                    let lo = r.trailing_zeros() as usize;
                    r &= r - 1;
                    b = b.max(fl[self.sp_ix[hi][lo] as usize]);
                }
            }
            flh[m] = b;
        }
        v.fs
    }

    #[inline(always)]
    fn hash_get(&self, key: u32) -> u32 {
        let mut i = (key.wrapping_mul(0x9E37_79B1) >> 18) as usize & HASH_MASK;
        while self.hkeys[i] != key {
            i = (i + 1) & HASH_MASK;
        }
        self.hvals[i]
    }

    /// value of a 5-card poker hand; higher = stronger, category = value >> 24
    pub fn eval5(&self, c: [usize; 5]) -> u32 {
        let k = c.map(|x| self.card_key[x]);
        let orv = k[0] | k[1] | k[2] | k[3] | k[4];
        let andv = k[0] & k[1] & k[2] & k[3] & k[4];
        let q = (orv >> 16) as usize & 8191;
        if andv & 0xF000 != 0 {
            return self.flush[q];
        }
        let u = self.uniq5[q];
        if u != 0 {
            return u;
        }
        self.hash_get((k[0] & 0xFF) * (k[1] & 0xFF) * (k[2] & 0xFF) * (k[3] & 0xFF) * (k[4] & 0xFF))
    }

    /// ordinal of a hand value among all distinct values (lower bound)
    #[inline]
    pub fn val_ord(&self, v: u32) -> u16 {
        self.vals.partition_point(|&x| x < v) as u16
    }

    /// colex index of a strictly ascending 5-card set
    #[inline]
    pub fn colex5(&self, c: [usize; 5]) -> u32 {
        self.binom[c[0]][1] + self.binom[c[1]][2] + self.binom[c[2]][3] + self.binom[c[3]][4] + self.binom[c[4]][5]
    }

}

/// a holding prepared for table evaluation
#[derive(Clone, Copy, Default)]
pub struct OHand {
    /// rank-pair index of each 2-card subset
    pr: [u8; 10],
    /// ranks held in each suit
    pub sm: [u16; 4],
}

/// a complete board prepared for table evaluation
#[derive(Clone, Copy)]
pub struct BView {
    /// rank multiset index
    pub bi: usize,
    /// flush-capable suit, or -1
    pub fs: i8,
    /// flush mask row (when fs >= 0)
    pub fi: usize,
}

/// a fixed hand's own tables: one lookup per board
pub struct PTab {
    nf: Vec<u16>,
    fl: Vec<u16>,
}

impl PTab {
    #[inline(always)]
    pub fn eval(&self, v: &BView) -> u16 {
        let b = self.nf[v.bi];
        if v.fs >= 0 { b.max(self.fl[v.fs as usize * NFM + v.fi]) } else { b }
    }

    /// non-flush ordinal for a rank multiset, flush ordinal for (suit, mask row)
    #[inline(always)]
    pub fn nf_at(&self, bi: usize) -> u16 {
        self.nf[bi]
    }

    #[inline(always)]
    pub fn fl_at(&self, s: usize, fi: usize) -> u16 {
        self.fl[s * NFM + fi]
    }
}

const PAIR_IX: [[usize; 2]; 10] = [[0, 1], [0, 2], [0, 3], [0, 4], [1, 2], [1, 3], [1, 4], [2, 3], [2, 4], [3, 4]];
const TRIP_IX: [[usize; 3]; 10] = [
    [0, 1, 2], [0, 1, 3], [0, 1, 4], [0, 2, 3], [0, 2, 4],
    [0, 3, 4], [1, 2, 3], [1, 2, 4], [1, 3, 4], [2, 3, 4],
];

/// sort up to 5 small ints ascending (insertion sort, like the C helper)
#[inline]
pub fn sort_small<T: Copy + PartialOrd>(c: &mut [T]) {
    for i in 1..c.len() {
        let v = c[i];
        let mut j = i;
        while j > 0 && c[j - 1] > v {
            c[j] = c[j - 1];
            j -= 1;
        }
        c[j] = v;
    }
}

pub fn choose64(n: i64, k: i64) -> u64 {
    if k < 0 || k > n {
        return 0;
    }
    let mut r: u64 = 1;
    for i in 1..=k {
        r = r * (n - k + i) as u64 / i as u64;
    }
    r
}
