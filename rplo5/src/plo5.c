/* plo5.c — PLO5 equity core: 5-card evaluator + Monte Carlo / exact enumeration.
 *
 * Evaluator: Cactus-Kev-style. Each card is a 32-bit key
 *     bit 16+rank : rank bit          (OR of 5 keys >> 16 = rank mask)
 *     bit 12+suit : suit bit          (AND of 5 keys & 0xF000 != 0 = flush)
 *     bits 0..5   : prime for rank    (product identifies the rank multiset)
 * Flushes and 5-distinct-rank hands are looked up by the 13-bit rank mask;
 * paired hands by the prime product through a small open-addressing hash.
 * All tables (~100 KB) are generated at init — no baked-in data files.
 *
 * Omaha: the best of the 100 (2 hole + 3 board) hands is not evaluated
 * combination by combination. It is max(best non-flush, best flush), and the
 * non-flush part depends only on ranks, so init tabulates, per board rank
 * multiset, the best value for every hole rank pair (nf_tbl), and per
 * board flush-suit rank mask, the best flush for every suited hole pair
 * (fl_tbl). A hand then costs 10 lookups; a hand that stays fixed over
 * many boards gets its own tables (ptab_t) and costs one. Values are
 * ordinals 0..7461 so they fit in 16 bits.
 */
#include "plo5.h"

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#else
#include <pthread.h>
#endif

#if defined(__GNUC__) || defined(__clang__)
#define PREFETCH(p) __builtin_prefetch(p)
#elif defined(_MSC_VER) && (defined(_M_X64) || defined(_M_IX86))
#include <xmmintrin.h>
#define PREFETCH(p) _mm_prefetch((const char *)(p), _MM_HINT_T0)
#else
#define PREFETCH(p) ((void)0)
#endif

/* ------------------------------------------------------------------ */
/* Evaluator tables                                                    */
/* ------------------------------------------------------------------ */

enum {
    CAT_HIGH = 0, CAT_PAIR, CAT_TWOPAIR, CAT_TRIPS, CAT_STRAIGHT,
    CAT_FLUSH, CAT_FULL, CAT_QUADS, CAT_STFLUSH
};

#define HASH_SIZE 16384          /* 4888 keys -> ~30% load */
#define HASH_MASK (HASH_SIZE - 1)

static uint32_t flush_tbl[8192]; /* rank mask -> value, all 5 same suit  */
static uint32_t uniq5_tbl[8192]; /* rank mask -> value, 5 distinct ranks */
static uint32_t hkeys[HASH_SIZE];
static uint32_t hvals[HASH_SIZE];
static uint32_t card_key[52];
static int      initialized = 0;

static const uint32_t rank_prime[13] =
    { 2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41 };

static void hash_put(uint32_t key, uint32_t val)
{
    uint32_t i = (key * 0x9E3779B1u) >> 18;
    while (hkeys[i]) i = (i + 1) & HASH_MASK;
    hkeys[i] = key;
    hvals[i] = val;
}

static inline uint32_t hash_get(uint32_t key)
{
    uint32_t i = (key * 0x9E3779B1u) >> 18;
    while (hkeys[i] != key) i = (i + 1) & HASH_MASK;
    return hvals[i];
}

static uint32_t binom_t[53][6];
static void omaha_init(void);

void plo5_init(void)
{
    if (initialized) return;

    for (int n = 0; n < 53; n++) {
        binom_t[n][0] = 1;
        for (int k = 1; k < 6; k++)
            binom_t[n][k] = (n == 0) ? 0 : binom_t[n - 1][k - 1] + binom_t[n - 1][k];
    }

    for (int r = 0; r < 13; r++)
        for (int s = 0; s < 4; s++)
            card_key[r * 4 + s] =
                (1u << (16 + r)) | (1u << (12 + s)) | rank_prime[r];

    /* 5 distinct ranks: straight / high card, and the flush variants */
    for (int a = 0; a < 13; a++)
    for (int b = a + 1; b < 13; b++)
    for (int c = b + 1; c < 13; c++)
    for (int d = c + 1; d < 13; d++)
    for (int e = d + 1; e < 13; e++) {
        uint32_t m = (1u << a) | (1u << b) | (1u << c) | (1u << d) | (1u << e);
        int hi = -1;
        if (m == 0x100Fu)          hi = 3;  /* wheel: A2345, 5-high */
        else if (e - a == 4)       hi = e;  /* 5 consecutive ranks  */
        uniq5_tbl[m] = (hi >= 0) ? (((uint32_t)CAT_STRAIGHT << 24) | (uint32_t)hi)
                                 : (((uint32_t)CAT_HIGH     << 24) | m);
        flush_tbl[m] = (hi >= 0) ? (((uint32_t)CAT_STFLUSH  << 24) | (uint32_t)hi)
                                 : (((uint32_t)CAT_FLUSH    << 24) | m);
    }

    /* rank multisets with at least one repeat -> prime-product hash */
    for (int a = 0; a < 13; a++)
    for (int b = a; b < 13; b++)
    for (int c = b; c < 13; c++)
    for (int d = c; d < 13; d++)
    for (int e = d; e < 13; e++) {
        int cnt[13] = {0};
        cnt[a]++; cnt[b]++; cnt[c]++; cnt[d]++; cnt[e]++;
        int maxc = 0, over = 0, distinct = 0;
        for (int r = 0; r < 13; r++) {
            if (cnt[r] > 4) over = 1;
            if (cnt[r] > maxc) maxc = cnt[r];
            if (cnt[r]) distinct++;
        }
        if (over || maxc == 1) continue;    /* impossible, or handled above */

        int quad = -1, trip = -1, phi = -1, plo = -1;
        uint32_t kick = 0;                  /* mask of singleton ranks */
        for (int r = 12; r >= 0; r--) {
            if (cnt[r] == 4) quad = r;
            else if (cnt[r] == 3) trip = r;
            else if (cnt[r] == 2) { if (phi < 0) phi = r; else plo = r; }
            else if (cnt[r] == 1) kick |= 1u << r;
        }

        uint32_t val;
        if (quad >= 0) {
            int k = 0; while (!(kick >> k & 1)) k++;
            val = ((uint32_t)CAT_QUADS << 24) | ((uint32_t)quad << 4) | (uint32_t)k;
        } else if (trip >= 0 && phi >= 0) {
            val = ((uint32_t)CAT_FULL << 24) | ((uint32_t)trip << 4) | (uint32_t)phi;
        } else if (trip >= 0) {
            val = ((uint32_t)CAT_TRIPS << 24) | ((uint32_t)trip << 13) | kick;
        } else if (plo >= 0) {
            int k = 0; while (!(kick >> k & 1)) k++;
            val = ((uint32_t)CAT_TWOPAIR << 24) |
                  ((uint32_t)phi << 8) | ((uint32_t)plo << 4) | (uint32_t)k;
        } else {
            val = ((uint32_t)CAT_PAIR << 24) | ((uint32_t)phi << 13) | kick;
        }

        uint32_t key = rank_prime[a] * rank_prime[b] * rank_prime[c] *
                       rank_prime[d] * rank_prime[e];
        hash_put(key, val);
    }

    omaha_init();
    initialized = 1;
}

uint32_t plo5_eval5(const int c[5])
{
    uint32_t k0 = card_key[c[0]], k1 = card_key[c[1]], k2 = card_key[c[2]],
             k3 = card_key[c[3]], k4 = card_key[c[4]];
    uint32_t orv  = k0 | k1 | k2 | k3 | k4;
    uint32_t andv = k0 & k1 & k2 & k3 & k4;
    uint32_t q = orv >> 16;
    if (andv & 0xF000u) return flush_tbl[q];
    uint32_t u = uniq5_tbl[q];
    if (u) return u;
    return hash_get((k0 & 0xFFu) * (k1 & 0xFFu) * (k2 & 0xFFu) *
                    (k3 & 0xFFu) * (k4 & 0xFFu));
}

/* ------------------------------------------------------------------ */
/* Omaha evaluation via rank-multiset tables                           */
/*                                                                     */
/* Hand values are handled as ordinals 0..7461 (index into the sorted  */
/* list of distinct 5-card values), so they fit in 16 bits and compare */
/* exactly like the raw values.                                        */
/*                                                                     */
/* The best Omaha hand is max(best non-flush, best flush). The non-    */
/* flush part only depends on ranks: nf_tbl[board rank multiset][hole  */
/* rank pair] holds the best of the 10 board triples for that pair, so */
/* a hand costs 10 lookups instead of 100 evaluations. A flush needs a */
/* suit with >= 3 board cards (at most one on a 5-card board):         */
/* fl_tbl[board suited rank mask][hole suited rank pair] covers it.    */
/* For a hand that stays fixed over many boards, ptab_t folds its 10   */
/* pairs into a single lookup per board rank multiset / flush mask.    */
/* ------------------------------------------------------------------ */

#define NRS      6188     /* multisets of 5 ranks, colex-indexed     */
#define NRP      91       /* unordered rank pairs, pocket pairs incl. */
#define NSP      78       /* unordered pairs of distinct ranks        */
#define NFM      2288     /* 13-bit masks with 3..5 bits set          */
#define RSH_SIZE 16384
#define RSH_MASK (RSH_SIZE - 1)

/* all 7462 distinct 5-card hand values, sorted, for ordinal lookups */
static uint32_t g_vals[7680];
static int      g_nvals = 0;

static uint16_t flush_ord[8192], uniq_ord[8192], hord[HASH_SIZE];
static uint8_t  ord_cat[7680];          /* ordinal -> made-hand category */
static uint8_t  rp_ix[13][13], sp_ix[13][13];
static uint32_t rsh_key[RSH_SIZE];      /* rank-prime product -> multiset */
static uint16_t rsh_val[RSH_SIZE];
static uint8_t  rs_pair[NRS][10];       /* rank-pair index of each 2-subset */
static uint16_t rs_colex[5][13];        /* sorted ranks r0<=..<=r4 -> sum of rs_colex[i][r_i] */
static uint16_t nf_tbl[NRS * NRP];
static uint16_t fm_idx[8192];           /* mask -> row of fl_tbl, or 0xFFFF */
static uint16_t fl_tbl[NFM * NSP];
static uint32_t c_prime[52], c_snib[52];
static uint16_t c_rbit[52];

static const uint8_t PAIR_IX[10][2] = {
    {0,1},{0,2},{0,3},{0,4},{1,2},{1,3},{1,4},{2,3},{2,4},{3,4}
};
static const uint8_t TRIP_IX[10][3] = {
    {0,1,2},{0,1,3},{0,1,4},{0,2,3},{0,2,4},
    {0,3,4},{1,2,3},{1,2,4},{1,3,4},{2,3,4}
};

static int u32_cmp(const void *a, const void *b)
{
    uint32_t x = *(const uint32_t *)a, y = *(const uint32_t *)b;
    return x < y ? -1 : x > y ? 1 : 0;
}

static uint16_t val_ord(uint32_t v)
{
    int lo = 0, hi = g_nvals - 1;
    while (lo < hi) {
        int mid = (lo + hi) >> 1;
        if (g_vals[mid] < v) lo = mid + 1; else hi = mid;
    }
    return (uint16_t)lo;
}

static inline uint32_t hash_slot(uint32_t key)
{
    uint32_t i = (key * 0x9E3779B1u) >> 18;
    while (hkeys[i] != key) i = (i + 1) & HASH_MASK;
    return i;
}

static inline uint32_t rs_index(uint32_t prod)
{
    uint32_t i = (prod * 0x9E3779B1u) >> 18;
    while (rsh_key[i] != prod) i = (i + 1) & RSH_MASK;
    return rsh_val[i];
}

static int popc13(uint32_t m)
{
    int n = 0;
    while (m) { m &= m - 1; n++; }
    return n;
}

static void omaha_init(void)
{
    /* sorted distinct values -> ordinals */
    int n = 0;
    for (int i = 0; i < 8192; i++) {
        if (uniq5_tbl[i]) g_vals[n++] = uniq5_tbl[i];
        if (flush_tbl[i]) g_vals[n++] = flush_tbl[i];
    }
    for (int i = 0; i < HASH_SIZE; i++)
        if (hkeys[i]) g_vals[n++] = hvals[i];
    qsort(g_vals, (size_t)n, 4, u32_cmp);
    int m = 0;
    for (int i = 0; i < n; i++)
        if (i == 0 || g_vals[i] != g_vals[i - 1]) g_vals[m++] = g_vals[i];
    g_nvals = m;
    for (int i = 0; i < g_nvals; i++) ord_cat[i] = (uint8_t)(g_vals[i] >> 24);
    for (int i = 0; i < 8192; i++) {
        flush_ord[i] = flush_tbl[i] ? val_ord(flush_tbl[i]) : 0;
        uniq_ord[i]  = uniq5_tbl[i] ? val_ord(uniq5_tbl[i]) : 0;
    }
    for (int i = 0; i < HASH_SIZE; i++)
        hord[i] = hkeys[i] ? val_ord(hvals[i]) : 0;

    for (int c = 0; c < 52; c++) {
        c_prime[c] = rank_prime[c >> 2];
        c_snib[c]  = 1u << (4 * (c & 3));
        c_rbit[c]  = (uint16_t)(1u << (c >> 2));
    }

    int k = 0, ks = 0;
    for (int a = 0; a < 13; a++)
        for (int b = a; b < 13; b++) {
            rp_ix[a][b] = rp_ix[b][a] = (uint8_t)k++;
            if (b > a) sp_ix[a][b] = sp_ix[b][a] = (uint8_t)ks++;
            else       sp_ix[a][a] = 0xFF;
        }

    /* rank multisets, indexed by the colex rank of (r0, r1+1, .., r4+4)
     * for sorted ranks; the 13 five-of-a-rank slots stay unused */
    for (int i = 0; i < 5; i++)
        for (int r = 0; r < 13; r++)
            rs_colex[i][r] = (uint16_t)binom_t[r + i][i + 1];
    static uint8_t rs_rank[NRS][5];
    for (int a = 0; a < 13; a++)
    for (int b = a; b < 13; b++)
    for (int c = b; c < 13; c++)
    for (int d = c; d < 13; d++)
    for (int e = d; e < 13; e++) {
        if (a == e) continue;                  /* five of a rank */
        int r[5] = { a, b, c, d, e };
        k = rs_colex[0][a] + rs_colex[1][b] + rs_colex[2][c] +
            rs_colex[3][d] + rs_colex[4][e];
        uint32_t prod = 1;
        for (int i = 0; i < 5; i++) { rs_rank[k][i] = (uint8_t)r[i]; prod *= rank_prime[r[i]]; }
        for (int i = 0; i < 10; i++)
            rs_pair[k][i] = rp_ix[r[PAIR_IX[i][0]]][r[PAIR_IX[i][1]]];
        uint32_t h = (prod * 0x9E3779B1u) >> 18;
        while (rsh_key[h]) h = (h + 1) & RSH_MASK;
        rsh_key[h] = prod;
        rsh_val[h] = (uint16_t)k;
    }

    /* non-flush table: board multiset x hole rank pair. Every hand is a
     * rank triple from the board plus the hole pair, so first tabulate
     * tp_val[triple multiset][pair] (455 x 91), then each board entry is
     * the best of its 10 triples. 0 marks five of a rank (impossible). */
    {
        static uint16_t tp_val[455][NRP];
        static uint16_t tix[13][13][13];
        int t = 0;
        for (int x = 0; x < 13; x++)
        for (int y = x; y < 13; y++)
        for (int z = y; z < 13; z++, t++) {
            tix[x][y][z] = (uint16_t)t;
            for (int a = 0; a < 13; a++)
                for (int b = a; b < 13; b++) {
                    uint16_t v;
                    if (a == b && x == a && z == a) v = 0;
                    else {
                        uint32_t tm = (1u << x) | (1u << y) | (1u << z);
                        uint32_t pm = (1u << a) | (1u << b);
                        if (a != b && popc13(tm) == 3 && !(tm & pm))
                            v = uniq_ord[tm | pm];
                        else
                            v = hord[hash_slot(rank_prime[x] * rank_prime[y] *
                                               rank_prime[z] * rank_prime[a] *
                                               rank_prime[b])];
                    }
                    tp_val[t][rp_ix[a][b]] = v;
                }
        }
        for (int bi = 0; bi < NRS; bi++) {
            const uint8_t *br = rs_rank[bi];          /* ascending */
            if (br[0] == br[4]) continue;             /* unused slot */
            const uint16_t *tr[10];
            for (int u = 0; u < 10; u++)
                tr[u] = tp_val[tix[br[TRIP_IX[u][0]]][br[TRIP_IX[u][1]]][br[TRIP_IX[u][2]]]];
            uint16_t *row = nf_tbl + (size_t)bi * NRP;
            for (int q = 0; q < NRP; q++) {
                uint16_t best = 0;
                for (int u = 0; u < 10; u++) if (tr[u][q] > best) best = tr[u][q];
                row[q] = best;
            }
        }
    }

    /* flush table: board suited mask (3..5 ranks) x hole suited pair */
    int fi = 0;
    for (int msk = 0; msk < 8192; msk++) {
        int pc = popc13((uint32_t)msk);
        if (pc < 3 || pc > 5) { fm_idx[msk] = 0xFFFF; continue; }
        fm_idx[msk] = (uint16_t)fi;
        int bits[5], nb = 0;
        for (int r = 0; r < 13; r++) if (msk >> r & 1) bits[nb++] = r;
        uint32_t trm[10];
        int nt = 0;
        for (int x = 0; x < nb; x++)
            for (int y = x + 1; y < nb; y++)
                for (int z = y + 1; z < nb; z++)
                    trm[nt++] = (1u << bits[x]) | (1u << bits[y]) | (1u << bits[z]);
        uint16_t *row = fl_tbl + (size_t)fi * NSP;
        for (int a = 0; a < 13; a++)
            for (int b = a + 1; b < 13; b++) {
                uint32_t pm = (1u << a) | (1u << b);
                uint16_t best = 0;
                if (!(pm & (uint32_t)msk))
                    for (int t = 0; t < nt; t++) {
                        uint16_t v = flush_ord[trm[t] | pm];
                        if (v > best) best = v;
                    }
                row[sp_ix[a][b]] = best;
            }
        fi++;
    }
}

/* a 5-card holding, prepared for table evaluation */
typedef struct {
    uint8_t  pr[10];       /* rank-pair index of each 2-card subset */
    uint16_t sm[4];        /* ranks held in each suit */
} ohand_t;

#define OHAND_MAKE(h, c) do {                                          \
    int r0_ = (c)[0] >> 2, r1_ = (c)[1] >> 2, r2_ = (c)[2] >> 2,       \
        r3_ = (c)[3] >> 2, r4_ = (c)[4] >> 2;                          \
    (h)->pr[0] = rp_ix[r0_][r1_]; (h)->pr[1] = rp_ix[r0_][r2_];        \
    (h)->pr[2] = rp_ix[r0_][r3_]; (h)->pr[3] = rp_ix[r0_][r4_];        \
    (h)->pr[4] = rp_ix[r1_][r2_]; (h)->pr[5] = rp_ix[r1_][r3_];        \
    (h)->pr[6] = rp_ix[r1_][r4_]; (h)->pr[7] = rp_ix[r2_][r3_];        \
    (h)->pr[8] = rp_ix[r2_][r4_]; (h)->pr[9] = rp_ix[r3_][r4_];        \
    (h)->sm[0] = (h)->sm[1] = (h)->sm[2] = (h)->sm[3] = 0;             \
    (h)->sm[(c)[0] & 3] |= (uint16_t)(1u << r0_);                      \
    (h)->sm[(c)[1] & 3] |= (uint16_t)(1u << r1_);                      \
    (h)->sm[(c)[2] & 3] |= (uint16_t)(1u << r2_);                      \
    (h)->sm[(c)[3] & 3] |= (uint16_t)(1u << r3_);                      \
    (h)->sm[(c)[4] & 3] |= (uint16_t)(1u << r4_);                      \
} while (0)

static inline void ohand_make(const int c[5], ohand_t *h)     { OHAND_MAKE(h, c); }
static inline void ohand_make8(const uint8_t c[5], ohand_t *h) { OHAND_MAKE(h, c); }

/* best flush from a fl_tbl row for hole ranks m of the flush suit */
static inline uint16_t flush_best(const uint16_t *fl, uint32_t m)
{
    uint16_t b = 0;
    while (m & (m - 1)) {                   /* >= 2 bits left */
        int hi = 0;
        while (!(m >> hi & 1)) hi++;
        m &= m - 1;                          /* drop lowest bit 'hi' */
        for (uint32_t r = m; r; r &= r - 1) {
            int lo = 0;
            while (!(r >> lo & 1)) lo++;
            uint16_t x = fl[sp_ix[hi][lo]];
            if (x > b) b = x;
        }
    }
    return b;
}

/* a complete 5-card board, prepared for table evaluation */
typedef struct {
    const uint16_t *nf;    /* nf_tbl row of the board's rank multiset */
    const uint16_t *fl;    /* fl_tbl row, if fs >= 0 */
    uint32_t bi, fi;       /* rank multiset index, flush mask row */
    int      fs;           /* flush-capable suit, or -1 */
} bview_t;

static inline void bview_make(const int c[5], bview_t *v)
{
    uint32_t prod = c_prime[c[0]] * c_prime[c[1]] * c_prime[c[2]] *
                    c_prime[c[3]] * c_prime[c[4]];
    v->bi = rs_index(prod);
    v->nf = nf_tbl + (size_t)v->bi * NRP;
    uint32_t sn = c_snib[c[0]] + c_snib[c[1]] + c_snib[c[2]] +
                  c_snib[c[3]] + c_snib[c[4]];
    uint32_t f = (sn + 0x5555u) & 0x8888u;      /* nibble >= 3 */
    if (!f) { v->fs = -1; v->fl = NULL; v->fi = 0; return; }
    int s = f == 0x8u ? 0 : f == 0x80u ? 1 : f == 0x800u ? 2 : 3;
    uint32_t msk = 0;
    for (int i = 0; i < 5; i++)
        if ((c[i] & 3) == s) msk |= c_rbit[c[i]];
    v->fs = s;
    v->fi = fm_idx[msk];
    v->fl = fl_tbl + (size_t)v->fi * NSP;
}

static inline uint16_t ohand_eval(const ohand_t *h, const bview_t *v)
{
    const uint16_t *r = v->nf;
    uint16_t b = r[h->pr[0]], x;
    x = r[h->pr[1]]; if (x > b) b = x;
    x = r[h->pr[2]]; if (x > b) b = x;
    x = r[h->pr[3]]; if (x > b) b = x;
    x = r[h->pr[4]]; if (x > b) b = x;
    x = r[h->pr[5]]; if (x > b) b = x;
    x = r[h->pr[6]]; if (x > b) b = x;
    x = r[h->pr[7]]; if (x > b) b = x;
    x = r[h->pr[8]]; if (x > b) b = x;
    x = r[h->pr[9]]; if (x > b) b = x;
    if (v->fs >= 0) {
        uint32_t m = h->sm[v->fs];
        if (m & (m - 1)) {
            x = flush_best(v->fl, m);
            if (x > b) b = x;
        }
    }
    return b;
}

/* per-hand tables for a hand evaluated against many boards */
typedef struct {
    uint16_t nf[NRS];
    uint16_t fl[4][NFM];
} ptab_t;

static void ptab_make(const ohand_t *h, ptab_t *t)
{
    for (int bi = 0; bi < NRS; bi++) {
        const uint16_t *r = nf_tbl + (size_t)bi * NRP;
        uint16_t b = 0;
        for (int i = 0; i < 10; i++) if (r[h->pr[i]] > b) b = r[h->pr[i]];
        t->nf[bi] = b;
    }
    for (int s = 0; s < 4; s++) {
        uint32_t m = h->sm[s];
        if (!(m & (m - 1))) { memset(t->fl[s], 0, sizeof t->fl[s]); continue; }
        uint8_t sp[10];
        int ns = 0;
        for (int hi = 0; hi < 13; hi++)
            for (int lo = 0; lo < hi; lo++)
                if ((m >> hi & 1) && (m >> lo & 1)) sp[ns++] = sp_ix[hi][lo];
        for (int fi = 0; fi < NFM; fi++) {
            const uint16_t *r = fl_tbl + (size_t)fi * NSP;
            uint16_t b = 0;
            for (int j = 0; j < ns; j++) if (r[sp[j]] > b) b = r[sp[j]];
            t->fl[s][fi] = b;
        }
    }
}

static inline uint16_t ptab_eval(const ptab_t *t, const bview_t *v)
{
    uint16_t b = t->nf[v->bi];
    if (v->fs >= 0) {
        uint16_t x = t->fl[v->fs][v->fi];
        if (x > b) b = x;
    }
    return b;
}

/* ------------------------------------------------------------------ */
/* PRNG: xoshiro256** seeded via splitmix64                            */
/* ------------------------------------------------------------------ */

typedef struct { uint64_t s[4]; } rng_t;

static uint64_t splitmix64(uint64_t *x)
{
    uint64_t z = (*x += 0x9E3779B97F4A7C15ull);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}

static void rng_seed(rng_t *r, uint64_t seed)
{
    for (int i = 0; i < 4; i++) r->s[i] = splitmix64(&seed);
}

static inline uint64_t rotl64(uint64_t x, int k)
{
    return (x << k) | (x >> (64 - k));
}

static inline uint64_t rng_next(rng_t *r)
{
    uint64_t *s = r->s;
    uint64_t result = rotl64(s[1] * 5, 7) * 9;
    uint64_t t = s[1] << 17;
    s[2] ^= s[0]; s[3] ^= s[1]; s[1] ^= s[2]; s[0] ^= s[3];
    s[2] ^= t;
    s[3] = rotl64(s[3], 45);
    return result;
}

/* uniform in [0, n) using the high 32 bits (Lemire multiply-shift) */
static inline uint32_t rng_below(rng_t *r, uint32_t n)
{
    return (uint32_t)(((rng_next(r) >> 32) * (uint64_t)n) >> 32);
}

/* ------------------------------------------------------------------ */
/* Hand-strength percentile ranks                                      */
/*                                                                     */
/* File layout ("plo5rank.bin"):                                       */
/*   8  bytes magic "PLO5RNK1"                                         */
/*   u32 combo count (2,598,960), u32 trials per class                 */
/*   NCOMBO x 5 bytes  card ids of each combo, weakest first           */
/*   NCOMBO x u32      rank position indexed by colex index            */
/* ------------------------------------------------------------------ */

#define NCOMBO 2598960u
#define RANK_MAGIC "PLO5RNK1"

static uint8_t  (*g_rk_cards)[5] = NULL;  /* [NCOMBO][5], weakest first */
static uint32_t *g_rk_of_colex   = NULL;  /* [NCOMBO]                   */

static void sort5(int *c)
{
    for (int i = 1; i < 5; i++) {
        int v = c[i], j = i - 1;
        while (j >= 0 && c[j] > v) { c[j + 1] = c[j]; j--; }
        c[j + 1] = v;
    }
}

/* colex index of a strictly ascending 5-card set */
static uint32_t colex5(const int *c)
{
    return binom_t[c[0]][1] + binom_t[c[1]][2] + binom_t[c[2]][3] +
           binom_t[c[3]][4] + binom_t[c[4]][5];
}

int plo5_ranks_loaded(void) { return g_rk_cards != NULL; }

int plo5_ranks_load(const char *path)
{
    if (!initialized) plo5_init();
    FILE *f = fopen(path, "rb");
    if (!f) return PLO5_ERR_IO;
    char magic[8];
    uint32_t n = 0, tpc = 0;
    if (fread(magic, 1, 8, f) != 8 || memcmp(magic, RANK_MAGIC, 8) != 0 ||
        fread(&n, 4, 1, f) != 1 || fread(&tpc, 4, 1, f) != 1 || n != NCOMBO) {
        fclose(f);
        return PLO5_ERR_IO;
    }
    uint8_t  (*rc)[5] = malloc((size_t)NCOMBO * 5);
    uint32_t *rr      = malloc((size_t)NCOMBO * 4);
    if (!rc || !rr) { free(rc); free(rr); fclose(f); return PLO5_ERR_ARG; }
    if (fread(rc, 5, NCOMBO, f) != NCOMBO ||
        fread(rr, 4, NCOMBO, f) != NCOMBO) {
        free(rc); free(rr); fclose(f);
        return PLO5_ERR_IO;
    }
    fclose(f);
    free(g_rk_cards); free(g_rk_of_colex);
    g_rk_cards = rc;
    g_rk_of_colex = rr;
    return PLO5_OK;
}

double plo5_hand_percentile(const int cards[5])
{
    if (!g_rk_cards) return -1.0;
    int c[5];
    memcpy(c, cards, sizeof c);
    for (int i = 0; i < 5; i++) if (c[i] < 0 || c[i] > 51) return -1.0;
    sort5(c);
    uint32_t r = g_rk_of_colex[colex5(c)];
    return (r + 0.5) * 100.0 / (double)NCOMBO;
}

int plo5_percentile_hand(double pct, int out[5])
{
    if (!g_rk_cards) return PLO5_ERR_RANKS;
    if (pct < 0) pct = 0;
    if (pct > 100) pct = 100;
    uint32_t i = (uint32_t)(pct / 100.0 * (double)NCOMBO);
    if (i >= NCOMBO) i = NCOMBO - 1;
    for (int k = 0; k < 5; k++) out[k] = g_rk_cards[i][k];
    return PLO5_OK;
}

/* ---- generation ---- */

#ifdef _WIN32
static long atomic_inc(volatile long *p) { return InterlockedIncrement(p); }
#else
static long atomic_inc(volatile long *p) { return __sync_add_and_fetch(p, 1); }
#endif

/* heads-up equity of hand vs one random hand, random board; pt (optional)
 * is scratch for the hand's own tables, worth building for long runs */
static double gen_eq_vs_random(const uint8_t hand[5], uint32_t trials, rng_t *rng,
                               ptab_t *pt)
{
    ohand_t hh, oh;
    uint64_t used = 0;
    for (int i = 0; i < 5; i++) used |= 1ull << hand[i];
    ohand_make8(hand, &hh);
    if (pt && trials >= 20000) ptab_make(&hh, pt); else pt = NULL;
    int deck[47], nd = 0;
    for (int c = 0; c < 52; c++)
        if (!(used >> c & 1)) deck[nd++] = c;

    double sum = 0;
    for (uint32_t t = 0; t < trials; t++) {
        for (int i = 0; i < 10; i++) {
            int j = i + (int)rng_below(rng, (uint32_t)(47 - i));
            int tmp = deck[i]; deck[i] = deck[j]; deck[j] = tmp;
        }
        bview_t bv;
        ohand_make(deck, &oh);
        bview_make(deck + 5, &bv);
        uint16_t a = pt ? ptab_eval(pt, &bv) : ohand_eval(&hh, &bv);
        uint16_t b = ohand_eval(&oh, &bv);
        sum += a > b ? 1.0 : (a == b ? 0.5 : 0.0);
    }
    return sum / (double)trials;
}

typedef struct {
    int i0, i1;
    uint64_t seed;
    uint32_t trials;
    const uint8_t (*rep)[5];
    double *eq;
    volatile long *done;
} genw_t;

#ifdef _WIN32
static DWORD WINAPI gen_thread(LPVOID vp)
#else
static void *gen_thread(void *vp)
#endif
{
    genw_t *w = (genw_t *)vp;
    rng_t rng;
    rng_seed(&rng, w->seed);
    ptab_t *pt = malloc(sizeof *pt);           /* NULL: just slower */
    for (int i = w->i0; i < w->i1; i++) {
        w->eq[i] = gen_eq_vs_random(w->rep[i], w->trials, &rng, pt);
        atomic_inc(w->done);
    }
    free(pt);
#ifdef _WIN32
    return 0;
#else
    return NULL;
#endif
}

typedef struct { double eq; uint32_t id; } clsord_t;

static int clsord_cmp(const void *a, const void *b)
{
    const clsord_t *x = a, *y = b;
    if (x->eq < y->eq) return -1;
    if (x->eq > y->eq) return 1;
    return x->id < y->id ? -1 : x->id > y->id ? 1 : 0;
}

#define CLS_CAP   262144
#define CHASH_BITS 19
#define CHASH_SIZE (1u << CHASH_BITS)

int plo5_ranks_generate(const char *path, uint32_t trials_per_class,
                        int nthreads, uint64_t seed,
                        void (*progress)(int done, int total, void *ud),
                        void *ud)
{
    if (!initialized) plo5_init();
    if (trials_per_class < 1000) trials_per_class = 1000;

    uint32_t *cls_of = malloc((size_t)NCOMBO * 4);
    uint64_t *chk    = calloc(CHASH_SIZE, 8);
    uint32_t *chv    = malloc((size_t)CHASH_SIZE * 4);
    uint8_t (*rep)[5] = malloc((size_t)CLS_CAP * 5);
    double  *eq      = malloc((size_t)CLS_CAP * 8);
    if (!cls_of || !chk || !chv || !rep || !eq) goto oom;

    /* the 24 suit permutations */
    int perm[24][4], npm = 0;
    for (int a = 0; a < 4; a++)
    for (int b = 0; b < 4; b++) {
        if (b == a) continue;
        for (int c = 0; c < 4; c++) {
            if (c == a || c == b) continue;
            int d = 0 + 1 + 2 + 3 - a - b - c;
            perm[npm][0] = a; perm[npm][1] = b;
            perm[npm][2] = c; perm[npm][3] = d;
            npm++;
        }
    }

    /* pass 1: canonicalize every combo into suit-isomorphism classes */
    int nc = 0;
    {
        int c[5];
        for (c[0] = 0; c[0] < 48; c[0]++)
        for (c[1] = c[0] + 1; c[1] < 49; c[1]++)
        for (c[2] = c[1] + 1; c[2] < 50; c[2]++)
        for (c[3] = c[2] + 1; c[3] < 51; c[3]++)
        for (c[4] = c[3] + 1; c[4] < 52; c[4]++) {
            uint64_t best = ~0ull;
            for (int p = 0; p < 24; p++) {
                int m[5];
                for (int i = 0; i < 5; i++)
                    m[i] = (c[i] & ~3) | perm[p][c[i] & 3];
                sort5(m);
                uint64_t key = (uint64_t)m[0] | (uint64_t)m[1] << 6 |
                               (uint64_t)m[2] << 12 | (uint64_t)m[3] << 18 |
                               (uint64_t)m[4] << 24;
                if (key < best) best = key;
            }
            uint32_t h = (uint32_t)((best * 0x9E3779B97F4A7C15ull) >> (64 - CHASH_BITS));
            while (chk[h] && chk[h] != best) h = (h + 1) & (CHASH_SIZE - 1);
            if (!chk[h]) {
                if (nc >= CLS_CAP) goto oom;
                chk[h] = best;
                chv[h] = (uint32_t)nc;
                for (int i = 0; i < 5; i++) rep[nc][i] = (uint8_t)c[i];
                nc++;
            }
            cls_of[colex5(c)] = chv[h];
        }
    }

    /* pass 2: MC equity vs random per class, threaded */
    {
        int nt = nthreads < 1 ? 1 : (nthreads > 64 ? 64 : nthreads);
        if (nt > nc) nt = nc;
        volatile long done = 0;
        genw_t w[64];
        int per = nc / nt, remn = nc % nt, at = 0;
        for (int i = 0; i < nt; i++) {
            w[i].i0 = at;
            at += per + (i < remn ? 1 : 0);
            w[i].i1 = at;
            uint64_t s = seed + 0x1234u + (uint64_t)i;
            w[i].seed = splitmix64(&s);
            w[i].trials = trials_per_class;
            w[i].rep = (const uint8_t (*)[5])rep;
            w[i].eq = eq;
            w[i].done = &done;
        }
#ifdef _WIN32
        HANDLE th[64];
        for (int i = 0; i < nt; i++)
            th[i] = CreateThread(NULL, 0, gen_thread, &w[i], 0, NULL);
        while (done < nc) {
            Sleep(200);
            if (progress) progress((int)done, nc, ud);
        }
        for (int i = 0; i < nt; i++)
            if (th[i]) { WaitForSingleObject(th[i], INFINITE); CloseHandle(th[i]); }
#else
        pthread_t th[64];
        for (int i = 0; i < nt; i++)
            pthread_create(&th[i], NULL, gen_thread, &w[i]);
        while (done < nc) {
            struct timespec ts = { 0, 200000000 };
            nanosleep(&ts, NULL);
            if (progress) progress((int)done, nc, ud);
        }
        for (int i = 0; i < nt; i++) pthread_join(th[i], NULL);
#endif
    }

    /* pass 3: order classes by equity, lay out combos weakest first */
    {
        clsord_t *ord = malloc((size_t)nc * sizeof *ord);
        uint32_t *off = malloc((size_t)nc * 4);
        uint32_t *csize = calloc((size_t)nc, 4);
        uint8_t (*rc)[5] = malloc((size_t)NCOMBO * 5);
        uint32_t *rr = malloc((size_t)NCOMBO * 4);
        if (!ord || !off || !csize || !rc || !rr) {
            free(ord); free(off); free(csize); free(rc); free(rr);
            goto oom;
        }
        for (uint32_t i = 0; i < NCOMBO; i++) csize[cls_of[i]]++;
        for (int i = 0; i < nc; i++) { ord[i].eq = eq[i]; ord[i].id = (uint32_t)i; }
        qsort(ord, (size_t)nc, sizeof *ord, clsord_cmp);
        uint32_t cum = 0;
        for (int k = 0; k < nc; k++) {
            off[ord[k].id] = cum;
            cum += csize[ord[k].id];
        }
        int c[5];
        for (c[0] = 0; c[0] < 48; c[0]++)
        for (c[1] = c[0] + 1; c[1] < 49; c[1]++)
        for (c[2] = c[1] + 1; c[2] < 50; c[2]++)
        for (c[3] = c[2] + 1; c[3] < 51; c[3]++)
        for (c[4] = c[3] + 1; c[4] < 52; c[4]++) {
            uint32_t cx = colex5(c);
            uint32_t pos = off[cls_of[cx]]++;
            for (int i = 0; i < 5; i++) rc[pos][i] = (uint8_t)c[i];
            rr[cx] = pos;
        }
        free(ord); free(off); free(csize);
        free(g_rk_cards); free(g_rk_of_colex);
        g_rk_cards = rc;
        g_rk_of_colex = rr;
    }

    free(cls_of); free(chk); free(chv); free(rep); free(eq);
    if (progress) progress(nc, nc, ud);

    /* write to disk (table stays loaded even if this fails) */
    {
        FILE *f = fopen(path, "wb");
        if (!f) return PLO5_ERR_IO;
        uint32_t n = NCOMBO;
        int ok = fwrite(RANK_MAGIC, 1, 8, f) == 8 &&
                 fwrite(&n, 4, 1, f) == 1 &&
                 fwrite(&trials_per_class, 4, 1, f) == 1 &&
                 fwrite(g_rk_cards, 5, NCOMBO, f) == NCOMBO &&
                 fwrite(g_rk_of_colex, 4, NCOMBO, f) == NCOMBO;
        fclose(f);
        if (!ok) return PLO5_ERR_IO;
    }
    return PLO5_OK;

oom:
    free(cls_of); free(chk); free(chv); free(rep); free(eq);
    return PLO5_ERR_ARG;
}

/* ------------------------------------------------------------------ */
/* Board-conditional rankings                                          */
/*                                                                     */
/* Given a flop/turn/river, rank every possible 5-card holding:        */
/*   river: made-hand strength                                         */
/*   turn : mean showdown percentile over all rivers (exact)           */
/*   flop : mean showdown percentile over sampled runouts              */
/* ------------------------------------------------------------------ */

static int take_card(int c, uint64_t *used);
static uint64_t choose64(int n, int k);

/* generic parallel-for over [0, n) */
typedef struct { void (*fn)(int, int, void *); void *ctx; int i0, i1; } pfj_t;

#ifdef _WIN32
static DWORD WINAPI pf_thread(LPVOID vp)
{
    pfj_t *j = (pfj_t *)vp;
    j->fn(j->i0, j->i1, j->ctx);
    return 0;
}
#else
static void *pf_thread(void *vp)
{
    pfj_t *j = (pfj_t *)vp;
    j->fn(j->i0, j->i1, j->ctx);
    return NULL;
}
#endif

static void parallel_for(int n, int nt, void (*fn)(int, int, void *), void *ctx)
{
    if (nt < 1) nt = 1;
    if (nt > 64) nt = 64;
    if (nt > n) nt = n > 0 ? n : 1;
    if (nt == 1) { fn(0, n, ctx); return; }
    pfj_t j[64];
    int per = n / nt, rem = n % nt, at = 0;
    for (int i = 0; i < nt; i++) {
        j[i].fn = fn; j[i].ctx = ctx;
        j[i].i0 = at;
        at += per + (i < rem ? 1 : 0);
        j[i].i1 = at;
    }
#ifdef _WIN32
    HANDLE th[64];
    for (int i = 0; i < nt; i++)
        th[i] = CreateThread(NULL, 0, pf_thread, &j[i], 0, NULL);
    for (int i = 0; i < nt; i++)
        if (th[i]) { WaitForSingleObject(th[i], INFINITE); CloseHandle(th[i]); }
        else pf_thread(&j[i]);
#else
    pthread_t th[64];
    for (int i = 0; i < nt; i++)
        if (pthread_create(&th[i], NULL, pf_thread, &j[i]) != 0)
            pf_thread(&j[i]);
    for (int i = 0; i < nt; i++) pthread_join(th[i], NULL);
#endif
}

/* the one cached board table */
static int      g_bt_nboard = 0;          /* 0 = none */
static int      g_bt_board[5];            /* sorted */
static uint32_t g_bt_n = 0;
static uint8_t (*g_bt_cards)[5] = NULL;   /* [g_bt_n][5], weakest first */
static uint32_t *g_bt_of_colex  = NULL;   /* [NCOMBO], ~0u = invalid */

static int board_match(const int *board, int nboard)
{
    if (nboard == 0 || g_bt_nboard != nboard) return 0;
    int b[5];
    memcpy(b, board, (size_t)nboard * sizeof(int));
    for (int i = 1; i < nboard; i++) {          /* tiny insertion sort */
        int v = b[i], j = i - 1;
        while (j >= 0 && b[j] > v) { b[j + 1] = b[j]; j--; }
        b[j + 1] = v;
    }
    return memcmp(b, g_bt_board, (size_t)nboard * sizeof(int)) == 0;
}

/* an ancestor ranking used to restrict a later street's ranking to that
 * ancestor's survivors (see chain_build_core) */
typedef struct {
    const uint32_t *colex;   /* [NCOMBO], ancestor's colex -> rank */
    uint32_t n;              /* ancestor's total ranked (survivor) count */
    double   lo, hi;         /* percentile band that must be satisfied */
} anc_filter_t;

typedef struct {
    const uint8_t (*hold)[5];
    const anc_filter_t *anc;
    uint8_t  *alive;            /* NULL = no ancestor filter, else [nh] */
} alivectx_t;

static void bphase_alive(int i0, int i1, void *vp)
{
    alivectx_t *c = (alivectx_t *)vp;
    for (int h = i0; h < i1; h++) {
        const uint8_t *cd = c->hold[h];
        int c5[5] = { cd[0], cd[1], cd[2], cd[3], cd[4] };
        uint32_t r = c->anc->colex[colex5(c5)];
        if (r == 0xFFFFFFFFu) { c->alive[h] = 0; continue; }
        double pct = ((double)r + 0.5) * 100.0 / (double)c->anc->n;
        c->alive[h] = (pct >= c->anc->lo && pct < c->anc->hi) ? 1 : 0;
    }
}

/* Board-conditional ranking engine.
 *
 * Holdings are grouped by rank multiset (counting sort, stable), so that
 * on any runout every holding of a group shares the same non-flush value
 * v0; per holding only card conflicts with the runout and flushes remain.
 * Runouts are processed in blocks of up to BT_RB, in two passes:
 *   A: histogram of hand ordinals per runout. A group adds its plain
 *      holdings (no conflict, no flush improvement) to v0 in one go.
 *   B: each holding adds its percentile on each runout of the block to
 *      its running sum, in runout order — so the float sums are exactly
 *      those of a straight runout-by-runout loop, whatever the threading.
 * Flush runouts only need per-holding work for the holdings with two or
 * more cards of the flush suit, listed per group and suit. */
#define BT_RB   64
#define BT_GMAX 1024            /* max holdings per rank multiset (4^5) */
#define BT_DEAD 0x80000000u     /* high mask word: filtered by an ancestor */

typedef struct {
    const uint8_t (*shold)[5];  /* holdings, grouped */
    const uint8_t *alive;       /* NULL, or [nh] in grouped order */
    const uint32_t *gstart;     /* [ngroups+1] */
    const uint16_t *gkey;       /* [ngroups] rank multiset of each group */
    const uint32_t *slice_g;    /* [nslices+1] group range per slice */
    float    *sum;
    uint16_t *cnt;
    int       nslices;
    uint32_t *hist;             /* [nslices][BT_RB][g_nvals] */
    int       nr;               /* runouts in this block */
    const uint16_t *nfh[BT_RB];
    const uint16_t *flh[BT_RB];
    int       fs[BT_RB];
    uint32_t  exlo[BT_RB], exhi[BT_RB];   /* runout cards (| BT_DEAD) */
    const float *pt[BT_RB];     /* pass B: percentile per ordinal */
    /* runout table construction */
    const int *board; int nboard;
    const int *runA, *runB; int r0;
} btpass_t;

/* one group's holdings, unpacked for the passes */
typedef struct {
    uint32_t n;
    uint32_t mlo[BT_GMAX], mhi[BT_GMAX];  /* card mask (| BT_DEAD in mhi) */
    uint16_t sm[4][BT_GMAX];              /* suited rank masks */
    uint16_t sub[4][BT_GMAX];             /* holdings with >= 2 of a suit */
    uint32_t nsub[4];
    float    tmp[BT_GMAX];
} btgrp_t;

static void bt_unpack(const btpass_t *c, uint32_t g0, uint32_t n, btgrp_t *G)
{
    G->n = n;
    G->nsub[0] = G->nsub[1] = G->nsub[2] = G->nsub[3] = 0;
    for (uint32_t i = 0; i < n; i++) {
        const uint8_t *cd = c->shold[g0 + i];
        uint64_t mm = 0;
        uint16_t s4[4] = { 0, 0, 0, 0 };
        for (int k = 0; k < 5; k++) {
            mm |= 1ull << cd[k];
            s4[cd[k] & 3] |= c_rbit[cd[k]];
        }
        G->mlo[i] = (uint32_t)mm;
        G->mhi[i] = (uint32_t)(mm >> 32) |
                    ((c->alive && !c->alive[g0 + i]) ? BT_DEAD : 0u);
        for (int s = 0; s < 4; s++) {
            G->sm[s][i] = s4[s];
            if (s4[s] & (s4[s] - 1)) G->sub[s][G->nsub[s]++] = (uint16_t)i;
        }
    }
}

static void bphase_hist(int s0, int s1, void *vp)
{
    btpass_t *c = (btpass_t *)vp;
    const int nv = g_nvals, nr = c->nr;
    btgrp_t grp, *G = &grp;                 /* ~28 KB of stack */
    for (int s = s0; s < s1; s++) {
        uint32_t *hist = c->hist + (size_t)s * BT_RB * (size_t)nv;
        memset(hist, 0, (size_t)nr * (size_t)nv * 4);
        for (uint32_t g = c->slice_g[s]; g < c->slice_g[s + 1]; g++) {
            uint32_t g0 = c->gstart[g], n = c->gstart[g + 1] - g0;
            bt_unpack(c, g0, n, G);
            uint32_t key = c->gkey[g];
            for (int j = 0; j < nr; j++) {
                uint16_t v0 = c->nfh[j][key];
                uint32_t xl = c->exlo[j], xh = c->exhi[j];
                uint32_t *hj = hist + (size_t)j * (size_t)nv;
                uint32_t nconf = 0;
                for (uint32_t i = 0; i < n; i++)
                    nconf += ((G->mlo[i] & xl) | (G->mhi[i] & xh)) != 0;
                uint32_t plain = n - nconf;
                int fs = c->fs[j];
                if (fs >= 0) {
                    const uint16_t *flh = c->flh[j], *sf = G->sm[fs];
                    for (uint32_t t = 0; t < G->nsub[fs]; t++) {
                        uint32_t i = G->sub[fs][t];
                        if ((G->mlo[i] & xl) | (G->mhi[i] & xh)) continue;
                        uint16_t f = flh[sf[i]];
                        if (f > v0) { hj[f]++; plain--; }
                    }
                }
                hj[v0] += plain;
            }
        }
    }
}

static void bphase_acc(int s0, int s1, void *vp)
{
    btpass_t *c = (btpass_t *)vp;
    const int nr = c->nr;
    btgrp_t grp, *G = &grp;                 /* ~28 KB of stack */
    for (int s = s0; s < s1; s++) {
        for (uint32_t g = c->slice_g[s]; g < c->slice_g[s + 1]; g++) {
            uint32_t g0 = c->gstart[g], n = c->gstart[g + 1] - g0;
            bt_unpack(c, g0, n, G);
            uint32_t key = c->gkey[g];
            float *sum = c->sum + g0;
            uint16_t *cnt = c->cnt + g0;
            for (int j = 0; j < nr; j++) {
                uint16_t v0 = c->nfh[j][key];
                uint32_t xl = c->exlo[j], xh = c->exhi[j];
                const float *pt = c->pt[j];
                float p0 = pt[v0];
                int fs = c->fs[j];
                if (fs < 0) {
                    for (uint32_t i = 0; i < n; i++) {
                        int conf = ((G->mlo[i] & xl) | (G->mhi[i] & xh)) != 0;
                        sum[i] += conf ? 0.0f : p0;   /* +0.0f: sum unchanged */
                        cnt[i] = (uint16_t)(cnt[i] + !conf);
                    }
                } else {
                    float *tmp = G->tmp;
                    for (uint32_t i = 0; i < n; i++) {
                        int conf = ((G->mlo[i] & xl) | (G->mhi[i] & xh)) != 0;
                        tmp[i] = conf ? 0.0f : p0;
                        cnt[i] = (uint16_t)(cnt[i] + !conf);
                    }
                    const uint16_t *flh = c->flh[j], *sf = G->sm[fs];
                    for (uint32_t t = 0; t < G->nsub[fs]; t++) {
                        uint32_t i = G->sub[fs][t];
                        if ((G->mlo[i] & xl) | (G->mhi[i] & xh)) continue;
                        uint16_t f = flh[sf[i]];
                        if (f > v0) tmp[i] = pt[f];
                    }
                    for (uint32_t i = 0; i < n; i++) sum[i] += tmp[i];
                }
            }
        }
    }
}

typedef struct {
    const uint8_t (*hold)[5];
    uint16_t *hrk;
} rkctx_t;

static void bphase_rk(int i0, int i1, void *vp)
{
    rkctx_t *c = (rkctx_t *)vp;
    for (int h = i0; h < i1; h++) {
        const uint8_t *cd = c->hold[h];
        c->hrk[h] = (uint16_t)rs_index(c_prime[cd[0]] * c_prime[cd[1]] *
                                       c_prime[cd[2]] * c_prime[cd[3]] *
                                       c_prime[cd[4]]);
    }
}

/* per-runout lookup tables: holding rank multiset -> best non-flush
 * ordinal, and (flush boards) suited hole-rank mask -> best flush ordinal */
static void runout_tables(const int bc[5], uint16_t *nfh, uint16_t *flh, int *fs)
{
    bview_t bv;
    bview_make(bc, &bv);
    const uint16_t *r = bv.nf;
    for (int k = 0; k < NRS; k++) {
        const uint8_t *pr = rs_pair[k];
        uint16_t b = 0;
        for (int i = 0; i < 10; i++) if (r[pr[i]] > b) b = r[pr[i]];
        nfh[k] = b;
    }
    *fs = bv.fs;
    if (bv.fs < 0) return;
    /* holdings have at most 5 cards of a suit; build up by highest bit */
    flh[0] = 0;
    for (uint32_t m = 1; m < 8192; m++) {
        int hi = 12;
        while (!(m >> hi & 1)) hi--;
        uint32_t rest = m & ~(1u << hi);
        uint16_t b = flh[rest];
        if (popc13(m) <= 5)
            for (int lo = 0; lo < hi; lo++)
                if (rest >> lo & 1) {
                    uint16_t x = bv.fl[sp_ix[hi][lo]];
                    if (x > b) b = x;
                }
        flh[m] = b;
    }
}

static void bphase_tables(int j0, int j1, void *vp)
{
    btpass_t *c = (btpass_t *)vp;
    for (int j = j0; j < j1; j++) {
        int r = c->r0 + j, bc[5], nb2 = c->nboard;
        uint64_t ex = 0;
        for (int i = 0; i < c->nboard; i++) bc[i] = c->board[i];
        if (c->runA[r] >= 0) { bc[nb2++] = c->runA[r]; ex |= 1ull << c->runA[r]; }
        if (c->runB[r] >= 0) { bc[nb2++] = c->runB[r]; ex |= 1ull << c->runB[r]; }
        c->exlo[j] = (uint32_t)ex;
        c->exhi[j] = (uint32_t)(ex >> 32) | BT_DEAD;
        runout_tables(bc, (uint16_t *)c->nfh[j], (uint16_t *)c->flh[j], &c->fs[j]);
    }
}

typedef struct { float sc; uint32_t h; } bscore_t;

/* sort by (sc, h) ascending; input must already be in ascending h order.
 * Scores are non-negative floats, whose bit patterns order like the
 * values, so a stable LSD radix sort on them gives exactly that order
 * (negative scores, used to mark unscored holdings, sort after all of
 * them). Threads count and scatter their own contiguous chunk. */
typedef struct {
    const bscore_t *src;
    bscore_t *dst;
    uint32_t n;
    int      nt, shift;
    uint32_t *cnt;              /* [nt][2048] */
} rsort_t;

static void rsort_count(int t0, int t1, void *vp)
{
    rsort_t *c = (rsort_t *)vp;
    for (int t = t0; t < t1; t++) {
        uint32_t *cn = c->cnt + (size_t)t * 2048;
        memset(cn, 0, 2048 * sizeof *cn);
        uint32_t i0 = (uint32_t)((uint64_t)c->n * (uint64_t)t / (uint64_t)c->nt);
        uint32_t i1 = (uint32_t)((uint64_t)c->n * (uint64_t)(t + 1) / (uint64_t)c->nt);
        for (uint32_t i = i0; i < i1; i++) {
            uint32_t k;
            memcpy(&k, &c->src[i].sc, 4);
            cn[k >> c->shift & 2047]++;
        }
    }
}

static void rsort_scatter(int t0, int t1, void *vp)
{
    rsort_t *c = (rsort_t *)vp;
    for (int t = t0; t < t1; t++) {
        uint32_t *off = c->cnt + (size_t)t * 2048;
        uint32_t i0 = (uint32_t)((uint64_t)c->n * (uint64_t)t / (uint64_t)c->nt);
        uint32_t i1 = (uint32_t)((uint64_t)c->n * (uint64_t)(t + 1) / (uint64_t)c->nt);
        for (uint32_t i = i0; i < i1; i++) {
            uint32_t k;
            memcpy(&k, &c->src[i].sc, 4);
            c->dst[off[k >> c->shift & 2047]++] = c->src[i];
        }
    }
}

static int bscore_sort(bscore_t *a, uint32_t n, int nt)
{
    if (n < 2) return PLO5_OK;
    if (nt < 1) nt = 1;
    if (nt > 64) nt = 64;
    if ((uint32_t)nt > n / 65536u + 1) nt = (int)(n / 65536u + 1);
    bscore_t *tmp = malloc((size_t)n * sizeof *tmp);
    uint32_t *cnt = malloc((size_t)nt * 2048 * sizeof *cnt);
    if (!tmp || !cnt) { free(tmp); free(cnt); return PLO5_ERR_ARG; }
    rsort_t c;
    c.n = n; c.nt = nt; c.cnt = cnt;
    bscore_t *src = a, *dst = tmp;
    for (int p = 0; p < 3; p++) {
        c.src = src; c.dst = dst; c.shift = 11 * p;
        parallel_for(nt, nt, rsort_count, &c);
        uint32_t sum = 0;                 /* bucket-major, then thread */
        for (int d = 0; d < 2048; d++)
            for (int t = 0; t < nt; t++) {
                uint32_t x = cnt[(size_t)t * 2048 + d];
                cnt[(size_t)t * 2048 + d] = sum;
                sum += x;
            }
        parallel_for(nt, nt, rsort_scatter, &c);
        bscore_t *t = src; src = dst; dst = t;
    }
    if (src != a) memcpy(a, src, (size_t)n * sizeof *a);
    free(tmp); free(cnt);
    return PLO5_OK;
}

/* parallel stable grouping: holdings by rank multiset */
typedef struct {
    const uint8_t (*hold)[5];
    const uint16_t *hrk;
    uint8_t (*shold)[5];
    uint32_t *sorig;
    uint32_t n;
    int      nt;
    uint32_t *cnt;              /* [nt][NRS] */
} gsort_t;

static void gsort_count(int t0, int t1, void *vp)
{
    gsort_t *c = (gsort_t *)vp;
    for (int t = t0; t < t1; t++) {
        uint32_t *cn = c->cnt + (size_t)t * NRS;
        memset(cn, 0, NRS * sizeof *cn);
        uint32_t i0 = (uint32_t)((uint64_t)c->n * (uint64_t)t / (uint64_t)c->nt);
        uint32_t i1 = (uint32_t)((uint64_t)c->n * (uint64_t)(t + 1) / (uint64_t)c->nt);
        for (uint32_t i = i0; i < i1; i++) cn[c->hrk[i]]++;
    }
}

static void gsort_scatter(int t0, int t1, void *vp)
{
    gsort_t *c = (gsort_t *)vp;
    for (int t = t0; t < t1; t++) {
        uint32_t *off = c->cnt + (size_t)t * NRS;
        uint32_t i0 = (uint32_t)((uint64_t)c->n * (uint64_t)t / (uint64_t)c->nt);
        uint32_t i1 = (uint32_t)((uint64_t)c->n * (uint64_t)(t + 1) / (uint64_t)c->nt);
        for (uint32_t i = i0; i < i1; i++) {
            uint32_t p = off[c->hrk[i]]++;
            memcpy(c->shold[p], c->hold[i], 5);
            c->sorig[p] = i;
        }
    }
}

/* scores back to enumeration order; unscored holdings get -1 */
typedef struct {
    const float *sum;
    const uint16_t *cnt;
    const uint32_t *sorig;
    bscore_t *bs;
} scctx_t;

static void bphase_scores(int i0, int i1, void *vp)
{
    scctx_t *c = (scctx_t *)vp;
    for (int p = i0; p < i1; p++) {
        uint32_t h = c->sorig[p];
        c->bs[h].sc = c->cnt[p] ? c->sum[p] / (float)c->cnt[p] : -1.0f;
        c->bs[h].h = h;
    }
}

/* final tables: cards in rank order and colex -> rank */
typedef struct {
    const bscore_t *bs;
    const uint8_t (*hold)[5];
    uint8_t (*btc)[5];
    uint32_t *btx;
} outctx_t;

static void bphase_clear(int i0, int i1, void *vp)
{
    outctx_t *c = (outctx_t *)vp;
    memset(c->btx + i0, 0xFF, (size_t)(i1 - i0) * 4);
}

static void bphase_out(int i0, int i1, void *vp)
{
    outctx_t *c = (outctx_t *)vp;
    for (int pos = i0; pos < i1; pos++) {
        const uint8_t *cd = c->hold[c->bs[pos].h];
        int c5[5];
        for (int i = 0; i < 5; i++) {
            c->btc[pos][i] = cd[i];
            c5[i] = cd[i];
        }
        c->btx[colex5(c5)] = (uint32_t)pos;   /* holdings are stored ascending */
    }
}

/* river: no runouts, so a holding's score is the percentile of its made
 * hand, which strictly increases with the hand ordinal. Ordering by
 * (score, enumeration index) is then a stable counting sort by ordinal. */
typedef struct {
    const uint8_t (*hold)[5];
    const uint8_t *alive;       /* NULL, or [nh] in enumeration order */
    const uint16_t *nfh, *flh;  /* runout tables for the river board */
    int       fs;
    uint16_t *ord;              /* [nh], g_nvals = excluded */
    uint32_t  n;
    int       nt;
    uint32_t *cnt;              /* [nt][g_nvals + 1] */
} rvctx_t;

static void river_eval(int t0, int t1, void *vp)
{
    rvctx_t *c = (rvctx_t *)vp;
    const uint32_t nb = (uint32_t)g_nvals + 1;
    for (int t = t0; t < t1; t++) {
        uint32_t *cn = c->cnt + (size_t)t * nb;
        memset(cn, 0, nb * sizeof *cn);
        uint32_t i0 = (uint32_t)((uint64_t)c->n * (uint64_t)t / (uint64_t)c->nt);
        uint32_t i1 = (uint32_t)((uint64_t)c->n * (uint64_t)(t + 1) / (uint64_t)c->nt);
        for (uint32_t h = i0; h < i1; h++) {
            uint16_t v;
            if (c->alive && !c->alive[h]) v = (uint16_t)g_nvals;
            else {
                const uint8_t *cd = c->hold[h];
                v = c->nfh[rs_index(c_prime[cd[0]] * c_prime[cd[1]] *
                                    c_prime[cd[2]] * c_prime[cd[3]] *
                                    c_prime[cd[4]])];
                if (c->fs >= 0) {
                    uint32_t m = 0;
                    for (int k = 0; k < 5; k++)
                        if ((cd[k] & 3) == c->fs) m |= c_rbit[cd[k]];
                    if (c->flh[m] > v) v = c->flh[m];
                }
            }
            c->ord[h] = v;
            cn[v]++;
        }
    }
}

typedef struct {
    rvctx_t *rv;
    uint8_t (*btc)[5];
    uint32_t *btx;
} rvout_t;

static void river_scatter(int t0, int t1, void *vp)
{
    rvout_t *o = (rvout_t *)vp;
    rvctx_t *c = o->rv;
    const uint32_t nb = (uint32_t)g_nvals + 1;
    for (int t = t0; t < t1; t++) {
        uint32_t *off = c->cnt + (size_t)t * nb;
        uint32_t i0 = (uint32_t)((uint64_t)c->n * (uint64_t)t / (uint64_t)c->nt);
        uint32_t i1 = (uint32_t)((uint64_t)c->n * (uint64_t)(t + 1) / (uint64_t)c->nt);
        for (uint32_t h = i0; h < i1; h++) {
            uint16_t v = c->ord[h];
            if (v == (uint16_t)g_nvals) continue;
            uint32_t pos = off[v]++;
            const uint8_t *cd = c->hold[h];
            int c5[5] = { cd[0], cd[1], cd[2], cd[3], cd[4] };
            memcpy(o->btc[pos], cd, 5);
            o->btx[colex5(c5)] = pos;
        }
    }
}

static int bt_build_river(const int *board, uint8_t (*hold)[5], uint32_t nh,
                          const uint8_t *alive, int nt,
                          uint8_t (**out_cards)[5], uint32_t **out_colex,
                          uint32_t *out_n)
{
    const uint32_t nb = (uint32_t)g_nvals + 1;
    uint16_t *nfh = malloc((size_t)NRS * 2);
    uint16_t *flh = malloc(8192 * 2);
    uint16_t *ord = malloc((size_t)nh * 2);
    uint32_t *cnt = malloc((size_t)nt * nb * 4);
    uint8_t (*btc)[5] = NULL;
    uint32_t *btx = NULL;
    int rc = PLO5_ERR_ARG;
    if (!nfh || !flh || !ord || !cnt) goto done;

    rvctx_t c;
    c.hold = (const uint8_t (*)[5])hold;
    c.alive = alive;
    runout_tables(board, nfh, flh, &c.fs);
    c.nfh = nfh; c.flh = flh;
    c.ord = ord; c.n = nh; c.nt = nt; c.cnt = cnt;
    parallel_for(nt, nt, river_eval, &c);

    uint32_t sum = 0;                       /* ordinal-major, then thread */
    for (uint32_t v = 0; v < (uint32_t)g_nvals; v++)
        for (int t = 0; t < nt; t++) {
            uint32_t x = cnt[(size_t)t * nb + v];
            cnt[(size_t)t * nb + v] = sum;
            sum += x;
        }
    if (!sum) { rc = PLO5_ERR_RANGE; goto done; }
    btc = malloc((size_t)sum * 5);
    btx = malloc((size_t)NCOMBO * 4);
    if (!btc || !btx) { free(btc); free(btx); btc = NULL; btx = NULL; goto done; }
    {
        outctx_t oc = { NULL, NULL, btc, btx };
        parallel_for((int)NCOMBO, nt, bphase_clear, &oc);
        rvout_t o = { &c, btc, btx };
        parallel_for(nt, nt, river_scatter, &o);
    }
    *out_cards = btc;
    *out_colex = btx;
    *out_n = sum;
    rc = PLO5_OK;
done:
    free(nfh); free(flh); free(ord); free(cnt);
    return rc;
}

/* core builder: ranks holdings for one board, writes fresh arrays to the
 * out params (no global state, no caching). If anc is non-NULL, the
 * universe is restricted to holdings alive under that ancestor filter
 * (see anc_filter_t) — holdings failing it are excluded from the output
 * entirely, not merely deprioritized. */
static int bt_build_core(const int *board, int nboard, int flop_runouts,
                         int nthreads,
                         void (*progress)(int done, int total, void *ud),
                         void *ud, const anc_filter_t *anc,
                         uint8_t (**out_cards)[5], uint32_t **out_colex,
                         uint32_t *out_n)
{
    uint64_t used = 0;
    for (int i = 0; i < nboard; i++) {
        int rc = take_card(board[i], &used);
        if (rc != PLO5_OK) return rc;
    }
    if (flop_runouts <= 0) flop_runouts = 100;
    int nt = nthreads < 1 ? 1 : (nthreads > 64 ? 64 : nthreads);

    int deck[52], nd = 0;
    for (int c = 0; c < 52; c++)
        if (!(used >> c & 1)) deck[nd++] = c;

    /* runout list: pairs of extra board cards (flop), single river (turn),
     * or none (river) */
    int runA[1332], runB[1332], nrun;
    if (nboard == 5) {
        nrun = 1; runA[0] = -1; runB[0] = -1;
    } else if (nboard == 4) {
        nrun = nd;
        for (int i = 0; i < nd; i++) { runA[i] = deck[i]; runB[i] = -1; }
    } else {
        int np2 = 0;
        int pa[1332], pb[1332];
        for (int i = 0; i < nd; i++)
            for (int j = i + 1; j < nd; j++) { pa[np2] = deck[i]; pb[np2] = deck[j]; np2++; }
        rng_t rng;
        rng_seed(&rng, 0xB0A2D5EEDull);
        for (int i = 0; i < np2 - 1; i++) {       /* Fisher-Yates */
            int j = i + (int)rng_below(&rng, (uint32_t)(np2 - i));
            int t = pa[i]; pa[i] = pa[j]; pa[j] = t;
            t = pb[i]; pb[i] = pb[j]; pb[j] = t;
        }
        nrun = flop_runouts < np2 ? flop_runouts : np2;
        for (int i = 0; i < nrun; i++) { runA[i] = pa[i]; runB[i] = pb[i]; }
    }

    uint32_t nh = (uint32_t)choose64(nd, 5);
    int rc = PLO5_ERR_ARG;
    uint8_t (*hold)[5]  = malloc((size_t)nh * 5);
    uint8_t (*shold)[5] = malloc((size_t)nh * 5);
    uint32_t *sorig  = malloc((size_t)nh * 4);
    uint16_t *hrk    = malloc((size_t)nh * 2);
    uint32_t *gstart = malloc(((size_t)NRS + 1) * 4);
    uint16_t *gkey   = malloc((size_t)NRS * 2);
    float    *sum    = calloc(nh, 4);
    uint16_t *cnt    = calloc(nh, 2);
    uint32_t *hists  = malloc((size_t)nt * BT_RB * (size_t)g_nvals * 4);
    uint16_t *nfhb   = malloc((size_t)BT_RB * NRS * 2);
    uint16_t *flhb   = malloc((size_t)BT_RB * 8192 * 2);
    float    *ptb    = malloc((size_t)BT_RB * (size_t)g_nvals * sizeof(float));
    uint32_t *hist   = malloc((size_t)g_nvals * 4);
    uint8_t  *alive  = anc ? malloc(nh) : NULL;
    bscore_t *bs     = NULL;
    uint8_t (*btc)[5] = NULL;
    uint32_t *btx    = NULL;
    uint32_t nh_out  = 0;
    if (!hold || !shold || !sorig || !hrk || !gstart || !gkey || !sum ||
        !cnt || !hists || !nfhb || !flhb || !ptb || !hist ||
        (anc && !alive)) goto done;

    {
        uint32_t k = 0;
        for (int a = 0; a < nd - 4; a++)
        for (int b = a + 1; b < nd - 3; b++)
        for (int c = b + 1; c < nd - 2; c++)
        for (int d = c + 1; d < nd - 1; d++)
        for (int e = d + 1; e < nd; e++) {
            hold[k][0] = (uint8_t)deck[a]; hold[k][1] = (uint8_t)deck[b];
            hold[k][2] = (uint8_t)deck[c]; hold[k][3] = (uint8_t)deck[d];
            hold[k][4] = (uint8_t)deck[e];
            k++;
        }
    }

    if (nboard == 5) {
        if (anc) {
            alivectx_t ac;
            ac.hold = (const uint8_t (*)[5])hold;
            ac.anc = anc;
            ac.alive = alive;
            parallel_for((int)nh, nt, bphase_alive, &ac);
        }
        rc = bt_build_river(board, hold, nh, alive, nt, out_cards, out_colex, out_n);
        goto done;
    }

    /* group holdings by rank multiset (stable counting sort) */
    {
        rkctx_t rk = { (const uint8_t (*)[5])hold, hrk };
        parallel_for((int)nh, nt, bphase_rk, &rk);
        gsort_t gs;
        gs.hold = (const uint8_t (*)[5])hold;
        gs.hrk = hrk;
        gs.shold = shold;
        gs.sorig = sorig;
        gs.n = nh;
        gs.nt = nt;
        gs.cnt = hists;                         /* scratch: nt*NRS fits */
        parallel_for(nt, nt, gsort_count, &gs);
        uint32_t *pos = gstart;                 /* bucket ends */
        {
            uint32_t acc = 0;
            for (int k = 0; k < NRS; k++) {
                for (int t = 0; t < nt; t++) {
                    uint32_t x = gs.cnt[(size_t)t * NRS + k];
                    gs.cnt[(size_t)t * NRS + k] = acc;
                    acc += x;
                }
                pos[k] = acc;
            }
        }
        parallel_for(nt, nt, gsort_scatter, &gs);
        /* compact non-empty buckets */
        uint32_t prev = 0, ng = 0;
        uint32_t *ends = hists;                 /* scratch, big enough */
        for (int k = 0; k < NRS; k++) ends[k] = pos[k];
        for (int k = 0; k < NRS; k++) {
            if (ends[k] == prev) continue;
            gstart[ng] = prev;
            gkey[ng] = (uint16_t)k;
            ng++;
            prev = ends[k];
        }
        gstart[ng] = nh;

        if (anc) {
            alivectx_t ac;
            ac.hold = (const uint8_t (*)[5])shold;
            ac.anc = anc;
            ac.alive = alive;
            parallel_for((int)nh, nt, bphase_alive, &ac);
        }

        /* slices of whole groups with about nh/nt holdings each */
        uint32_t slice_g[65];
        slice_g[0] = 0;
        uint32_t g = 0;
        for (int s = 1; s < nt; s++) {
            uint64_t target = (uint64_t)nh * (uint64_t)s / (uint64_t)nt;
            while (g < ng && gstart[g] < target) g++;
            slice_g[s] = g;
        }
        slice_g[nt] = ng;

        btpass_t ctx;
        memset(&ctx, 0, sizeof ctx);
        ctx.shold = (const uint8_t (*)[5])shold;
        ctx.alive = alive;
        ctx.gstart = gstart;
        ctx.gkey = gkey;
        ctx.slice_g = slice_g;
        ctx.sum = sum; ctx.cnt = cnt;
        ctx.nslices = nt;
        ctx.hist = hists;
        ctx.board = board; ctx.nboard = nboard;
        ctx.runA = runA; ctx.runB = runB;
        for (int j = 0; j < BT_RB; j++) {
            ctx.nfh[j] = nfhb + (size_t)j * NRS;
            ctx.flh[j] = flhb + (size_t)j * 8192;
            ctx.pt[j]  = ptb + (size_t)j * (size_t)g_nvals;
        }

        for (int r0 = 0; r0 < nrun; r0 += BT_RB) {
            int nr = nrun - r0 < BT_RB ? nrun - r0 : BT_RB;
            ctx.r0 = r0;
            ctx.nr = nr;
            parallel_for(nr, nt, bphase_tables, &ctx);
            parallel_for(nt, nt, bphase_hist, &ctx);

            /* percentile tables for this block */
            for (int j = 0; j < nr; j++) {
                memset(hist, 0, (size_t)g_nvals * 4);
                for (int t = 0; t < nt; t++) {
                    const uint32_t *ht = hists + ((size_t)t * BT_RB + (size_t)j) * (size_t)g_nvals;
                    for (int i = 0; i < g_nvals; i++) hist[i] += ht[i];
                }
                uint64_t total = 0;
                for (int i = 0; i < g_nvals; i++) total += hist[i];
                double scale = total ? 100.0 / (double)total : 0.0;
                float *pt = (float *)ctx.pt[j];
                uint32_t below = 0;
                for (int i = 0; i < g_nvals; i++) {
                    pt[i] = (float)(((double)below + 0.5 * (double)hist[i]) * scale);
                    below += hist[i];
                }
            }
            parallel_for(nt, nt, bphase_acc, &ctx);
            if (progress) progress(r0 + nr, nrun, ud);
        }
    }

    /* holdings that never scored are excluded entirely: under an ancestor
     * filter that means "did not survive"; without one it never happens
     * in practice (a 5-card hand can't conflict with every runout).
     * Scores go back to enumeration order (ties break by it). */
    free(hists); hists = NULL;
    bs = malloc((size_t)nh * sizeof(bscore_t));
    if (!bs) goto done;
    {
        scctx_t sc = { sum, cnt, sorig, bs };
        parallel_for((int)nh, nt, bphase_scores, &sc);
    }
    if (bscore_sort(bs, nh, nt) != PLO5_OK) goto done;
    while (nh_out < nh && bs[nh_out].sc >= 0.0f) nh_out++;   /* unscored sort last */

    if (!nh_out) { rc = PLO5_ERR_RANGE; goto done; }
    btc = malloc((size_t)nh_out * 5);
    btx = malloc((size_t)NCOMBO * 4);
    if (!btc || !btx) { free(btc); free(btx); goto done; }
    {
        outctx_t oc = { bs, (const uint8_t (*)[5])hold, btc, btx };
        parallel_for((int)NCOMBO, nt, bphase_clear, &oc);
        parallel_for((int)nh_out, nt, bphase_out, &oc);
    }
    *out_cards = btc;
    *out_colex = btx;
    *out_n = nh_out;
    rc = PLO5_OK;

done:
    free(hold); free(shold); free(sorig); free(hrk); free(gstart);
    free(gkey); free(sum); free(cnt); free(hists);
    free(nfhb); free(flhb); free(ptb); free(hist); free(alive); free(bs);
    return rc;
}

static void sort_board(int *b, int n)
{
    for (int i = 1; i < n; i++) {
        int v = b[i], j = i - 1;
        while (j >= 0 && b[j] > v) { b[j + 1] = b[j]; j--; }
        b[j + 1] = v;
    }
}

int plo5_board_ranks_build(const int *board, int nboard, int flop_runouts,
                           int nthreads,
                           void (*progress)(int done, int total, void *ud),
                           void *ud)
{
    if (!initialized) plo5_init();
    if (!board || (nboard != 3 && nboard != 4 && nboard != 5))
        return PLO5_ERR_BOARD;
    uint64_t used = 0;
    for (int i = 0; i < nboard; i++) {
        int rc = take_card(board[i], &used);
        if (rc != PLO5_OK) return rc;
    }
    if (board_match(board, nboard)) return PLO5_OK;    /* cached */

    uint8_t (*c)[5];
    uint32_t *x, n;
    int rc = bt_build_core(board, nboard, flop_runouts, nthreads,
                           progress, ud, NULL, &c, &x, &n);
    if (rc != PLO5_OK) return rc;
    free(g_bt_cards); free(g_bt_of_colex);
    g_bt_cards = c;
    g_bt_of_colex = x;
    g_bt_n = n;
    g_bt_nboard = nboard;
    memcpy(g_bt_board, board, (size_t)nboard * sizeof(int));
    sort_board(g_bt_board, nboard);
    return PLO5_OK;
}

/* ---- combined two-board distribution -------------------------------- */

static int      g_bt2_nb1 = 0, g_bt2_nb2 = 0;
static int      g_bt2_b1[5], g_bt2_b2[5];         /* each sorted */
static uint32_t g_bt2_n = 0;
static uint8_t (*g_bt2_cards)[5] = NULL;
static uint32_t *g_bt2_of_colex  = NULL;

static int bt2_match(const int *b1, int nb1, const int *b2, int nb2)
{
    if (!g_bt2_nb1) return 0;
    int s1[5], s2[5];
    memcpy(s1, b1, (size_t)nb1 * sizeof(int));
    memcpy(s2, b2, (size_t)nb2 * sizeof(int));
    sort_board(s1, nb1);
    sort_board(s2, nb2);
    if (nb1 == g_bt2_nb1 && nb2 == g_bt2_nb2 &&
        !memcmp(s1, g_bt2_b1, (size_t)nb1 * sizeof(int)) &&
        !memcmp(s2, g_bt2_b2, (size_t)nb2 * sizeof(int))) return 1;
    if (nb1 == g_bt2_nb2 && nb2 == g_bt2_nb1 &&
        !memcmp(s1, g_bt2_b2, (size_t)nb1 * sizeof(int)) &&
        !memcmp(s2, g_bt2_b1, (size_t)nb2 * sizeof(int))) return 1;
    return 0;
}

int plo5_board_ranks_build2(const int *b1, int nb1, const int *b2, int nb2,
                            int flop_runouts, int nthreads,
                            void (*progress)(int done, int total, void *ud),
                            void *ud)
{
    if (!initialized) plo5_init();
    if (!b1 || !b2 ||
        (nb1 != 3 && nb1 != 4 && nb1 != 5) ||
        (nb2 != 3 && nb2 != 4 && nb2 != 5)) return PLO5_ERR_BOARD;
    uint64_t used = 0;
    for (int i = 0; i < nb1; i++) {
        int rc = take_card(b1[i], &used);
        if (rc != PLO5_OK) return rc;
    }
    for (int i = 0; i < nb2; i++) {
        int rc = take_card(b2[i], &used);
        if (rc != PLO5_OK) return rc;
    }
    if (bt2_match(b1, nb1, b2, nb2)) return PLO5_OK;

    uint8_t (*cA)[5], (*cB)[5];
    uint32_t *xA, *xB, nA, nB;
    int rc = bt_build_core(b1, nb1, flop_runouts, nthreads, progress, ud,
                           NULL, &cA, &xA, &nA);
    if (rc != PLO5_OK) return rc;
    free(cA);
    rc = bt_build_core(b2, nb2, flop_runouts, nthreads, progress, ud,
                       NULL, &cB, &xB, &nB);
    if (rc != PLO5_OK) { free(xA); return rc; }
    free(cB);

    int deck[52], nd = 0;
    for (int c = 0; c < 52; c++)
        if (!(used >> c & 1)) deck[nd++] = c;
    uint32_t nh = (uint32_t)choose64(nd, 5);

    uint8_t (*hold)[5] = malloc((size_t)nh * 5);
    bscore_t *bs = malloc((size_t)nh * sizeof(bscore_t));
    uint8_t (*btc)[5] = malloc((size_t)nh * 5);
    uint32_t *btx = malloc((size_t)NCOMBO * 4);
    if (!hold || !bs || !btc || !btx) {
        free(hold); free(bs); free(btc); free(btx);
        free(xA); free(xB);
        return PLO5_ERR_ARG;
    }
    {
        uint32_t k = 0;
        int c5[5];
        for (int a = 0; a < nd - 4; a++)
        for (int b = a + 1; b < nd - 3; b++)
        for (int c = b + 1; c < nd - 2; c++)
        for (int d = c + 1; d < nd - 1; d++)
        for (int e = d + 1; e < nd; e++) {
            c5[0] = deck[a]; c5[1] = deck[b]; c5[2] = deck[c];
            c5[3] = deck[d]; c5[4] = deck[e];
            uint32_t cx = colex5(c5);
            double pA = ((double)xA[cx] + 0.5) / (double)nA;
            double pB = ((double)xB[cx] + 0.5) / (double)nB;
            for (int i = 0; i < 5; i++) hold[k][i] = (uint8_t)c5[i];
            bs[k].sc = (float)(pA + pB);
            bs[k].h = k;
            k++;
        }
    }
    free(xA); free(xB);
    if (bscore_sort(bs, nh, nthreads) != PLO5_OK) {
        free(hold); free(bs); free(btc); free(btx);
        return PLO5_ERR_ARG;
    }
    memset(btx, 0xFF, (size_t)NCOMBO * 4);
    for (uint32_t pos = 0; pos < nh; pos++) {
        const uint8_t *cd = hold[bs[pos].h];
        int c5[5];
        for (int i = 0; i < 5; i++) { btc[pos][i] = cd[i]; c5[i] = cd[i]; }
        btx[colex5(c5)] = pos;
    }
    free(hold); free(bs);

    free(g_bt2_cards); free(g_bt2_of_colex);
    g_bt2_cards = btc;
    g_bt2_of_colex = btx;
    g_bt2_n = nh;
    g_bt2_nb1 = nb1;
    g_bt2_nb2 = nb2;
    memcpy(g_bt2_b1, b1, (size_t)nb1 * sizeof(int));
    memcpy(g_bt2_b2, b2, (size_t)nb2 * sizeof(int));
    sort_board(g_bt2_b1, nb1);
    sort_board(g_bt2_b2, nb2);
    return PLO5_OK;
}

int plo5_board_ranks_state2(int b1_out[5], int *nb1_out,
                            int b2_out[5], int *nb2_out)
{
    if (!g_bt2_nb1) return 0;
    if (b1_out) memcpy(b1_out, g_bt2_b1, (size_t)g_bt2_nb1 * sizeof(int));
    if (nb1_out) *nb1_out = g_bt2_nb1;
    if (b2_out) memcpy(b2_out, g_bt2_b2, (size_t)g_bt2_nb2 * sizeof(int));
    if (nb2_out) *nb2_out = g_bt2_nb2;
    return 1;
}

double plo5_hand_percentile_2b(const int cards[5], const int *b1, int nb1,
                               const int *b2, int nb2)
{
    if (!bt2_match(b1, nb1, b2, nb2)) return -1.0;
    int c[5];
    memcpy(c, cards, sizeof c);
    for (int i = 0; i < 5; i++) if (c[i] < 0 || c[i] > 51) return -1.0;
    sort5(c);
    uint32_t r = g_bt2_of_colex[colex5(c)];
    if (r == 0xFFFFFFFFu) return -1.0;
    return (r + 0.5) * 100.0 / (double)g_bt2_n;
}

int plo5_percentile_hand_2b(double pct, const int *b1, int nb1,
                            const int *b2, int nb2, int out[5])
{
    if (!bt2_match(b1, nb1, b2, nb2)) return PLO5_ERR_RANKS;
    if (pct < 0) pct = 0;
    if (pct > 100) pct = 100;
    uint32_t i = (uint32_t)(pct / 100.0 * (double)g_bt2_n);
    if (i >= g_bt2_n) i = g_bt2_n - 1;
    for (int k = 0; k < 5; k++) out[k] = g_bt2_cards[i][k];
    return PLO5_OK;
}

int plo5_board_ranks_state(int board_out[5], int *nboard_out)
{
    if (!g_bt_nboard) return 0;
    if (board_out) memcpy(board_out, g_bt_board, (size_t)g_bt_nboard * sizeof(int));
    if (nboard_out) *nboard_out = g_bt_nboard;
    return 1;
}

double plo5_hand_percentile_on(const int cards[5], const int *board, int nboard)
{
    if (nboard == 0) return plo5_hand_percentile(cards);
    if (!board_match(board, nboard)) return -1.0;
    int c[5];
    memcpy(c, cards, sizeof c);
    for (int i = 0; i < 5; i++) if (c[i] < 0 || c[i] > 51) return -1.0;
    sort5(c);
    uint32_t r = g_bt_of_colex[colex5(c)];
    if (r == 0xFFFFFFFFu) return -1.0;      /* holding uses a board card */
    return (r + 0.5) * 100.0 / (double)g_bt_n;
}

int plo5_percentile_hand_on(double pct, const int *board, int nboard, int out[5])
{
    if (nboard == 0) return plo5_percentile_hand(pct, out);
    if (!board_match(board, nboard)) return PLO5_ERR_RANKS;
    if (pct < 0) pct = 0;
    if (pct > 100) pct = 100;
    uint32_t i = (uint32_t)(pct / 100.0 * (double)g_bt_n);
    if (i >= g_bt_n) i = g_bt_n - 1;
    for (int k = 0; k < 5; k++) out[k] = g_bt_cards[i][k];
    return PLO5_OK;
}

/* ------------------------------------------------------------------ */
/* Chained (street-narrowing) rankings                                 */
/*                                                                     */
/* Ancestor 0 is always the flop (board[0..2]), ancestor 1 is always   */
/* the turn (board[0..3]). To build the ranking at the CURRENT board   */
/* restricted to "the top x% of the top y% of..." we recurse: build    */
/* the previous ancestor's (possibly itself restricted) ranking first, */
/* then rank the next board using it as an alive-filter.               */
/* ------------------------------------------------------------------ */

typedef struct { int nboard; double lo, hi; } chain_stage_t;

static int chain_build_core(const int *board, int nboard,
                            const chain_stage_t *stages, int nstages,
                            int flop_runouts, int nthreads,
                            void (*progress)(int done, int total, void *ud),
                            void *ud,
                            uint8_t (**out_cards)[5], uint32_t **out_colex,
                            uint32_t *out_n)
{
    if (nstages == 0)
        return bt_build_core(board, nboard, flop_runouts, nthreads,
                             progress, ud, NULL, out_cards, out_colex, out_n);

    uint8_t (*pcards)[5];
    uint32_t *pcolex, pn;
    int rc = chain_build_core(board, stages[nstages - 1].nboard,
                              stages, nstages - 1, flop_runouts, nthreads,
                              progress, ud, &pcards, &pcolex, &pn);
    if (rc != PLO5_OK) return rc;
    free(pcards);

    anc_filter_t af;
    af.colex = pcolex;
    af.n = pn;
    af.lo = stages[nstages - 1].lo;
    af.hi = stages[nstages - 1].hi;
    rc = bt_build_core(board, nboard, flop_runouts, nthreads, progress, ud,
                       &af, out_cards, out_colex, out_n);
    free(pcolex);
    return rc;
}

typedef struct {
    int      valid;
    int      nboard;
    int      board[5];               /* flop sorted, then turn, river */
    int      chain_n;
    double   chain_lo[PLO5_CHAIN_MAX], chain_hi[PLO5_CHAIN_MAX];
    uint32_t n;
    uint8_t  (*cards)[5];
    uint32_t *colex;
} chain_slot_t;

static chain_slot_t g_chain[PLO5_MAX_PLAYERS];

/* a chained ranking depends on which cards were the flop and which came
 * later, so only the flop's own order is irrelevant */
static void chain_board(int *b)
{
    sort_board(b, 3);
}

static int chain_match(int slot, const int *board, int nboard, int chain_n,
                       const double *lo, const double *hi)
{
    chain_slot_t *s = &g_chain[slot];
    if (!s->valid || s->nboard != nboard || s->chain_n != chain_n) return 0;
    int b[5];
    memcpy(b, board, (size_t)nboard * sizeof(int));
    chain_board(b);
    if (memcmp(b, s->board, (size_t)nboard * sizeof(int)) != 0) return 0;
    for (int i = 0; i < chain_n; i++)
        if (fabs(s->chain_lo[i] - lo[i]) > 1e-9 ||
            fabs(s->chain_hi[i] - hi[i]) > 1e-9) return 0;
    return 1;
}

int plo5_chain_rank_build(int slot, const int *board, int nboard,
                          int chain_n, const double chain_lo[PLO5_CHAIN_MAX],
                          const double chain_hi[PLO5_CHAIN_MAX],
                          int flop_runouts, int nthreads,
                          void (*progress)(int done, int total, void *ud),
                          void *ud)
{
    if (!initialized) plo5_init();
    if (slot < 0 || slot >= PLO5_MAX_PLAYERS) return PLO5_ERR_ARG;
    if (!board || (nboard != 3 && nboard != 4 && nboard != 5))
        return PLO5_ERR_BOARD;
    if (chain_n < 0 || chain_n > PLO5_CHAIN_MAX) return PLO5_ERR_ARG;
    uint64_t used = 0;
    for (int i = 0; i < nboard; i++) {
        int rc = take_card(board[i], &used);
        if (rc != PLO5_OK) return rc;
    }
    if (chain_match(slot, board, nboard, chain_n, chain_lo, chain_hi))
        return PLO5_OK;

    static const int ANC_LEN[PLO5_CHAIN_MAX] = { 3, 4 };
    chain_stage_t stages[PLO5_CHAIN_MAX];
    int ns = 0;
    for (int i = 0; i < chain_n; i++) {
        if (ANC_LEN[i] >= nboard) break;   /* not an earlier street here */
        stages[ns].nboard = ANC_LEN[i];
        stages[ns].lo = chain_lo[i];
        stages[ns].hi = chain_hi[i];
        ns++;
    }

    uint8_t (*c)[5];
    uint32_t *x, n;
    int rc = chain_build_core(board, nboard, stages, ns, flop_runouts,
                              nthreads, progress, ud, &c, &x, &n);
    if (rc != PLO5_OK) return rc;

    chain_slot_t *s = &g_chain[slot];
    free(s->cards);
    free(s->colex);
    s->cards = c;
    s->colex = x;
    s->n = n;
    s->nboard = nboard;
    memcpy(s->board, board, (size_t)nboard * sizeof(int));
    chain_board(s->board);
    s->chain_n = chain_n;
    for (int i = 0; i < chain_n; i++) {
        s->chain_lo[i] = chain_lo[i];
        s->chain_hi[i] = chain_hi[i];
    }
    s->valid = 1;
    return PLO5_OK;
}

int plo5_chain_state(int slot, int *survivors_out)
{
    if (slot < 0 || slot >= PLO5_MAX_PLAYERS || !g_chain[slot].valid) return 0;
    if (survivors_out) *survivors_out = (int)g_chain[slot].n;
    return 1;
}

double plo5_chain_hand_percentile(int slot, const int cards[5])
{
    if (slot < 0 || slot >= PLO5_MAX_PLAYERS || !g_chain[slot].valid)
        return -1.0;
    chain_slot_t *s = &g_chain[slot];
    int c[5];
    memcpy(c, cards, sizeof c);
    for (int i = 0; i < 5; i++) if (c[i] < 0 || c[i] > 51) return -1.0;
    sort5(c);
    uint32_t r = s->colex[colex5(c)];
    if (r == 0xFFFFFFFFu) return -1.0;
    return (r + 0.5) * 100.0 / (double)s->n;
}

int plo5_chain_percentile_hand(int slot, double pct, int out[5])
{
    if (slot < 0 || slot >= PLO5_MAX_PLAYERS || !g_chain[slot].valid)
        return PLO5_ERR_RANKS;
    chain_slot_t *s = &g_chain[slot];
    if (pct < 0) pct = 0;
    if (pct > 100) pct = 100;
    uint32_t i = (uint32_t)(pct / 100.0 * (double)s->n);
    if (i >= s->n) i = s->n - 1;
    for (int k = 0; k < 5; k++) out[k] = s->cards[i][k];
    return PLO5_OK;
}

/* ------------------------------------------------------------------ */
/* Simulation                                                          */
/*                                                                     */
/* Pot shares are accumulated as integers: single board in units of    */
/* 1/60 pot (1/cnt for cnt <= 6 is a whole number of units), double    */
/* board in units of 1/120 (each board pays 60/cnt of them). Sums are  */
/* then exact and independent of how the work is split over threads.   */
/* ------------------------------------------------------------------ */

#define SHARE_U1 60u
#define SHARE_U2 120u

static const uint32_t SHARE_OF[PLO5_MAX_PLAYERS + 1] = { 0, 60, 30, 20, 15, 12, 10 };

/* evaluate this many boards or more before a fixed hand gets ptab_t */
#define PTAB_MIN_BOARDS 20000

typedef struct {
    int      nplayers;
    int      nboard;                 /* known board cards */
    int      bcard[5];               /* known board cards */
    int      db;                     /* double-board split pot */
    int      nboard2;
    int      bcard2[5];
    ohand_t  oh[PLO5_MAX_PLAYERS];   /* fixed hands */
    const ptab_t *pt[PLO5_MAX_PLAYERS]; /* fixed hands' tables, or NULL */
    int      ptype[PLO5_MAX_PLAYERS];
    double   plo_[PLO5_MAX_PLAYERS], phi_[PLO5_MAX_PLAYERS];
    uint32_t rlo[PLO5_MAX_PLAYERS], rhi[PLO5_MAX_PLAYERS]; /* range slice */
    int      psrc[PLO5_MAX_PLAYERS]; /* per-player: 0 preflop, 1 board,
                                         2 two-board, 3 this player's chain */
    int      nrand, nrange;
    int      avail[52];
    int      navail;
    uint64_t base_used;
} setup_t;

typedef struct {
    const setup_t *st;
    int      mode;                   /* 0 MC, 1 exact, 2 exact double board */
    uint64_t trials;                 /* MC: trials to run; out: boards scored */
    uint64_t seed;
    uint64_t e0, e1;                 /* exact: range of runout ranks */
    uint64_t sum[PLO5_MAX_PLAYERS], sum2[PLO5_MAX_PLAYERS];
    uint64_t nwin[PLO5_MAX_PLAYERS], ntie[PLO5_MAX_PLAYERS];
    uint64_t htcount[PLO5_MAX_PLAYERS][PLO5_NCAT];   /* board A / single board */
    uint64_t htcount_b[PLO5_MAX_PLAYERS][PLO5_NCAT]; /* board B, db mode only */
    int      failed;                 /* range sampling gave up */
    int      deck[52];
} worker_t;

static inline uint16_t player_eval(const setup_t *st, int p, const ohand_t *rh,
                                   const bview_t *bv)
{
    if (st->pt[p]) return ptab_eval(st->pt[p], bv);
    return ohand_eval(st->ptype[p] == PLO5_P_FIXED ? &st->oh[p] : &rh[p], bv);
}

static inline void score_board(const setup_t *st, const int bc[5],
                               const ohand_t *rh, worker_t *w)
{
    bview_t bv;
    bview_make(bc, &bv);

    uint16_t v[PLO5_MAX_PLAYERS], best = 0;
    int cnt = 0, np = st->nplayers;
    for (int p = 0; p < np; p++) {
        uint16_t x = player_eval(st, p, rh, &bv);
        v[p] = x;
        w->htcount[p][ord_cat[x]]++;
        if (p == 0 || x > best) { best = x; cnt = 1; }
        else if (x == best) cnt++;
    }
    uint64_t share = SHARE_OF[cnt];
    for (int p = 0; p < np; p++)
        if (v[p] == best) {
            w->sum[p]  += share;
            w->sum2[p] += share * share;
            if (cnt == 1) w->nwin[p]++; else w->ntie[p]++;
        }
}

/* double-board scoring: each board pays half the pot to its best hand(s) */
static inline void score_board_db(const setup_t *st, const int bA[5],
                                  const int bB[5], const ohand_t *rh,
                                  worker_t *w)
{
    bview_t vA, vB;
    bview_make(bA, &vA);
    bview_make(bB, &vB);

    uint16_t xA[PLO5_MAX_PLAYERS], xB[PLO5_MAX_PLAYERS];
    uint16_t bestA = 0, bestB = 0;
    int cA = 0, cB = 0, np = st->nplayers;
    for (int p = 0; p < np; p++) {
        uint16_t a = player_eval(st, p, rh, &vA);
        uint16_t b = player_eval(st, p, rh, &vB);
        xA[p] = a; xB[p] = b;
        w->htcount[p][ord_cat[a]]++;
        w->htcount_b[p][ord_cat[b]]++;
        if (p == 0 || a > bestA) { bestA = a; cA = 1; }
        else if (a == bestA) cA++;
        if (p == 0 || b > bestB) { bestB = b; cB = 1; }
        else if (b == bestB) cB++;
    }
    for (int p = 0; p < np; p++) {
        int inA = xA[p] == bestA, inB = xB[p] == bestB;
        if (!inA && !inB) continue;
        uint64_t share = (inA ? SHARE_OF[cA] : 0) + (inB ? SHARE_OF[cB] : 0);
        w->sum[p]  += share;
        w->sum2[p] += share * share;
        if (inA && inB && cA == 1 && cB == 1) w->nwin[p]++;  /* clean scoop */
        else w->ntie[p]++;
    }
}

#define MAX_TRIES 100000   /* clashing draws in a row before giving up */
/* with three or more ranges: trials between fresh deals, clashing draws
 * allowed per hand, and fresh deals tried before giving up */
#define RESTART   32
#define REDRAWS   1000
#define MAX_DEALS 200

/* a hand of p's range clear of `avoid`, or NULL */
static inline const uint8_t *draw_range(const setup_t *st, const uint8_t (*tab)[5],
                                        int p, uint64_t avoid, rng_t *rng,
                                        int *tries, int max, uint64_t *mask)
{
    uint32_t span = st->rhi[p] - st->rlo[p];
    for (;;) {
        const uint8_t *cd = tab[st->rlo[p] + rng_below(rng, span)];
        uint64_t m = (1ull << cd[0]) | (1ull << cd[1]) | (1ull << cd[2]) |
                     (1ull << cd[3]) | (1ull << cd[4]);
        if (!(m & avoid)) { *mask = m; return cd; }
        if (++*tries >= max) return NULL;
    }
}

/* Deal every range player a hand, so that each legal combination of hands
 * is equally likely. Redrawing only the later player when two hands share
 * a card would favour the earlier player's hands.
 *
 * With one or two ranges, all are redrawn on a clash. With more that takes
 * too long, so the hands `held` from the last trial are redrawn one player
 * at a time around the others, which has the same long-run distribution;
 * every RESTART trials they are dealt afresh. Returns 0 if no legal deal
 * was found. */
static int deal_ranges(const setup_t *st, const uint8_t (*tab[])[5],
                       const int *rp, int nrp, rng_t *rng, uint64_t trial,
                       uint64_t *held, ohand_t *rh, uint64_t *used_out)
{
    const uint8_t *c1, *c2;
    uint64_t m1, m2, used = st->base_used;
    int tries = 0;
    if (nrp == 1) {
        c1 = draw_range(st, tab[rp[0]], rp[0], used, rng, &tries, MAX_TRIES, &m1);
        if (!c1) return 0;
        ohand_make8(c1, &rh[rp[0]]);
        *used_out = used | m1;
        return 1;
    }
    if (nrp == 2) {
        for (;;) {
            c1 = draw_range(st, tab[rp[0]], rp[0], used, rng, &tries, MAX_TRIES, &m1);
            if (!c1) return 0;
            c2 = draw_range(st, tab[rp[1]], rp[1], used, rng, &tries, MAX_TRIES, &m2);
            if (!c2) return 0;
            if (!(m1 & m2)) break;
            if (++tries >= MAX_TRIES) return 0;
        }
        ohand_make8(c1, &rh[rp[0]]);
        ohand_make8(c2, &rh[rp[1]]);
        *used_out = used | m1 | m2;
        return 1;
    }
    int sweeps = 1;
    if (trial % RESTART == 0) {
        /* hands already dealt may leave a later player none: start over */
        for (int deals = 0, q = 0; q < nrp; q++) {
            if (q == 0) used = st->base_used;
            tries = 0;
            c1 = draw_range(st, tab[rp[q]], rp[q], used, rng, &tries, REDRAWS, &m1);
            if (!c1) {
                if (++deals >= MAX_DEALS) return 0;
                q = -1;
                continue;
            }
            ohand_make8(c1, &rh[rp[q]]);
            held[q] = m1;
            used |= m1;
        }
        sweeps = 2;
    }
    used = st->base_used;
    for (int q = 0; q < nrp; q++) used |= held[q];
    for (int s = 0; s < sweeps; s++)
        for (int q = 0; q < nrp; q++) {
            /* the hand held now is always possible, so keep it if nothing
             * else turns up */
            tries = 0;
            c1 = draw_range(st, tab[rp[q]], rp[q], used & ~held[q], rng,
                            &tries, REDRAWS, &m1);
            if (!c1) continue;
            ohand_make8(c1, &rh[rp[q]]);
            used = (used & ~held[q]) | m1;
            held[q] = m1;
        }
    *used_out = used;
    return 1;
}

static void run_mc(worker_t *w)
{
    const setup_t *st = w->st;
    rng_t rng;
    rng_seed(&rng, w->seed);

    memcpy(w->deck, st->avail, (size_t)st->navail * sizeof(int));
    int n = st->navail;
    int need = 5 - st->nboard;
    int need2 = st->db ? 5 - st->nboard2 : 0;
    int ndraw = need + need2 + 5 * st->nrand;

    int bc[5], bc2[5];
    memcpy(bc, st->bcard, sizeof bc);
    memcpy(bc2, st->bcard2, sizeof bc2);
    ohand_t rh[PLO5_MAX_PLAYERS];

    if (st->nrange == 0) {
        /* no range players: partial Fisher-Yates draw */
        for (uint64_t t = 0; t < w->trials; t++) {
            for (int i = 0; i < ndraw; i++) {
                int j = i + (int)rng_below(&rng, (uint32_t)(n - i));
                int tmp = w->deck[i]; w->deck[i] = w->deck[j]; w->deck[j] = tmp;
            }
            for (int i = 0; i < need; i++)
                bc[st->nboard + i] = w->deck[i];
            for (int i = 0; i < need2; i++)
                bc2[st->nboard2 + i] = w->deck[need + i];
            int di = need + need2;
            for (int p = 0; p < st->nplayers; p++)
                if (st->ptype[p] == PLO5_P_RANDOM) {
                    ohand_make(w->deck + di, &rh[p]);
                    di += 5;
                }
            if (st->db) score_board_db(st, bc, bc2, rh, w);
            else        score_board(st, bc, rh, w);
        }
        return;
    }

    /* range players' hands from their rank-table slices, then boards and
     * random hands from the remaining deck (by rejection) */
    const uint8_t (*tab[PLO5_MAX_PLAYERS])[5];
    int rp_list[PLO5_MAX_PLAYERS], nrp = 0;
    for (int p = 0; p < st->nplayers; p++) {
        if (st->ptype[p] != PLO5_P_RANGE) { tab[p] = NULL; continue; }
        tab[p] = st->psrc[p] == 3 ? (const uint8_t (*)[5])g_chain[p].cards :
                 st->psrc[p] == 2 ? (const uint8_t (*)[5])g_bt2_cards :
                 st->psrc[p] == 1 ? (const uint8_t (*)[5])g_bt_cards :
                                    (const uint8_t (*)[5])g_rk_cards;
        rp_list[nrp++] = p;
    }
    uint64_t held[PLO5_MAX_PLAYERS] = {0};
    for (uint64_t t = 0; t < w->trials; t++) {
        uint64_t used;
        if (!deal_ranges(st, tab, rp_list, nrp, &rng, t, held, rh, &used)) {
            w->failed = 1;
            return;
        }
        for (int i = 0; i < need; i++) {
            for (;;) {
                int cx = w->deck[rng_below(&rng, (uint32_t)n)];
                uint64_t m = 1ull << cx;
                if (!(m & used)) {
                    used |= m;
                    bc[st->nboard + i] = cx;
                    break;
                }
            }
        }
        for (int i = 0; i < need2; i++) {
            for (;;) {
                int cx = w->deck[rng_below(&rng, (uint32_t)n)];
                uint64_t m = 1ull << cx;
                if (!(m & used)) {
                    used |= m;
                    bc2[st->nboard2 + i] = cx;
                    break;
                }
            }
        }
        for (int p = 0; p < st->nplayers; p++) {
            if (st->ptype[p] != PLO5_P_RANDOM) continue;
            int hc[5];
            for (int i = 0; i < 5; i++) {
                for (;;) {
                    int cx = w->deck[rng_below(&rng, (uint32_t)n)];
                    uint64_t m = 1ull << cx;
                    if (!(m & used)) { used |= m; hc[i] = cx; break; }
                }
            }
            ohand_make(hc, &rh[p]);
        }
        /* the rank tables are large and sampled at random: guess the next
         * trial's picks (each player's first draw, assuming no rejection)
         * from a copy of the generator and start fetching them now */
        {
            rng_t pk = rng;
            for (int q = 0; q < nrp; q++) {
                int p = rp_list[q];
                PREFETCH(tab[p][st->rlo[p] + rng_below(&pk, st->rhi[p] - st->rlo[p])]);
            }
        }
        if (st->db) score_board_db(st, bc, bc2, rh, w);
        else        score_board(st, bc, rh, w);
    }
}

static uint64_t choose64(int n, int k);

/* idx <- the rank-th (0-based) k-combination of [0,n) in lexicographic order */
static void comb_unrank(uint64_t rank, int k, int n, int *idx)
{
    int x = 0;
    for (int i = 0; i < k; i++) {
        for (;;) {
            uint64_t c = choose64(n - 1 - x, k - 1 - i);
            if (rank < c) break;
            rank -= c;
            x++;
        }
        idx[i] = x++;
    }
}

/* advance a k-combination over [0,n); returns 0 when exhausted */
static int comb_next(int *idx, int k, int n)
{
    int i = k - 1;
    while (i >= 0 && idx[i] == n - k + i) i--;
    if (i < 0) return 0;
    idx[i]++;
    for (int j = i + 1; j < k; j++) idx[j] = idx[j - 1] + 1;
    return 1;
}

/* exact, no known board cards, every hand fixed with ptab_t: the deck is
 * in card order, so each board's ranks come out sorted and its rank
 * multiset index, suit counts and suit masks are kept as prefix sums
 * over the 5 positions, updated only from the position that changed */
static void run_exact_preflop(worker_t *w)
{
    const setup_t *st = w->st;
    const int n = st->navail, np = st->nplayers;
    int idx[5];
    uint32_t P[6], S[6];
    uint64_t M[6];
    P[0] = 0; S[0] = 0; M[0] = 0;
    comb_unrank(w->e0, 5, n, idx);
    int from = 0;
    for (uint64_t e = w->e0; e < w->e1; e++) {
        for (int i = from; i < 5; i++) {
            int c = st->avail[idx[i]];
            P[i + 1] = P[i] + rs_colex[i][c >> 2];
            S[i + 1] = S[i] + c_snib[c];
            M[i + 1] = M[i] | (uint64_t)c_rbit[c] << (16 * (c & 3));
        }
        uint32_t bi = P[5];
        uint32_t f = (S[5] + 0x5555u) & 0x8888u;
        int fs = -1;
        uint32_t fi = 0;
        if (f) {
            fs = f == 0x8u ? 0 : f == 0x80u ? 1 : f == 0x800u ? 2 : 3;
            fi = fm_idx[(M[5] >> (16 * fs)) & 0x1FFF];
        }
        uint16_t v[PLO5_MAX_PLAYERS], best = 0;
        int cnt = 0;
        for (int p = 0; p < np; p++) {
            const ptab_t *t = st->pt[p];
            uint16_t x = t->nf[bi];
            if (fs >= 0 && t->fl[fs][fi] > x) x = t->fl[fs][fi];
            v[p] = x;
            w->htcount[p][ord_cat[x]]++;
            if (p == 0 || x > best) { best = x; cnt = 1; }
            else if (x == best) cnt++;
        }
        uint64_t share = SHARE_OF[cnt];
        for (int p = 0; p < np; p++)
            if (v[p] == best) {
                w->sum[p]  += share;
                w->sum2[p] += share * share;
                if (cnt == 1) w->nwin[p]++; else w->ntie[p]++;
            }
        /* advance; 'from' = first position that changed */
        int i = 4;
        while (i >= 0 && idx[i] == n - 5 + i) i--;
        if (i < 0) break;
        idx[i]++;
        for (int j = i + 1; j < 5; j++) idx[j] = idx[j - 1] + 1;
        from = i;
    }
    w->trials = w->e1 - w->e0;
}

/* exact: score runouts [e0, e1) in lexicographic order */
static void run_exact(worker_t *w)
{
    const setup_t *st = w->st;
    int k = 5 - st->nboard, n = st->navail;
    int bc[5];
    memcpy(bc, st->bcard, sizeof bc);
    w->trials = 0;
    if (w->e1 <= w->e0) return;
    if (st->nboard == 0) {
        int all_pt = 1;
        for (int p = 0; p < st->nplayers; p++) if (!st->pt[p]) all_pt = 0;
        if (all_pt) { run_exact_preflop(w); return; }
    }

    int idx[5];
    comb_unrank(w->e0, k, n, idx);
    for (uint64_t e = w->e0; e < w->e1; e++) {
        for (int i = 0; i < k; i++) bc[st->nboard + i] = st->avail[idx[i]];
        score_board(st, bc, NULL, w);
        comb_next(idx, k, n);
    }
    w->trials = w->e1 - w->e0;
}

/* exact double board: flat rank e = boardA_rank * nB + boardB_rank, where
 * board B is drawn from the cards board A leaves */
static void run_exact_db(worker_t *w)
{
    const setup_t *st = w->st;
    int k1 = 5 - st->nboard, k2 = 5 - st->nboard2, n = st->navail;
    int bA[5], bB[5];
    memcpy(bA, st->bcard, sizeof bA);
    memcpy(bB, st->bcard2, sizeof bB);
    w->trials = 0;
    if (w->e1 <= w->e0) return;

    uint64_t nB = choose64(n - k1, k2);
    int i1[5], i2[5], rem[52], nr = 0;
    comb_unrank(w->e0 / nB, k1, n, i1);
    comb_unrank(w->e0 % nB, k2, n - k1, i2);
    int fresh = 1;
    for (uint64_t e = w->e0; e < w->e1; e++) {
        if (fresh) {
            for (int i = 0; i < k1; i++) bA[st->nboard + i] = st->avail[i1[i]];
            nr = 0;
            for (int i = 0, s = 0; i < n; i++) {
                if (s < k1 && i1[s] == i) { s++; continue; }
                rem[nr++] = st->avail[i];
            }
            fresh = 0;
        }
        for (int i = 0; i < k2; i++) bB[st->nboard2 + i] = rem[i2[i]];
        score_board_db(st, bA, bB, NULL, w);
        if (!comb_next(i2, k2, nr)) {
            for (int i = 0; i < k2; i++) i2[i] = i;
            comb_next(i1, k1, n);
            fresh = 1;
        }
    }
    w->trials = w->e1 - w->e0;
}

/* ------------------------------------------------------------------ */
/* Threads (Win32 on Windows, pthreads elsewhere)                      */
/* ------------------------------------------------------------------ */

static void run_worker(worker_t *w)
{
    if (w->mode == 1)      run_exact(w);
    else if (w->mode == 2) run_exact_db(w);
    else                   run_mc(w);
}

#ifdef _WIN32
static DWORD WINAPI thread_main(LPVOID p) { run_worker((worker_t *)p); return 0; }
#else
static void *thread_main(void *p) { run_worker((worker_t *)p); return NULL; }
#endif

static void run_threads(worker_t *ws, int nt)
{
    if (nt <= 1) { run_worker(&ws[0]); return; }
#ifdef _WIN32
    HANDLE th[64];
    for (int i = 0; i < nt; i++) {
        th[i] = CreateThread(NULL, 0, thread_main, &ws[i], 0, NULL);
        if (!th[i]) { run_worker(&ws[i]); }    /* degrade gracefully */
    }
    for (int i = 0; i < nt; i++)
        if (th[i]) { WaitForSingleObject(th[i], INFINITE); CloseHandle(th[i]); }
#else
    pthread_t th[64];
    int ok[64];
    for (int i = 0; i < nt; i++) {
        ok[i] = pthread_create(&th[i], NULL, thread_main, &ws[i]) == 0;
        if (!ok[i]) run_worker(&ws[i]);
    }
    for (int i = 0; i < nt; i++)
        if (ok[i]) pthread_join(th[i], NULL);
#endif
}

/* ------------------------------------------------------------------ */
/* Public API                                                          */
/* ------------------------------------------------------------------ */

static uint64_t choose64(int n, int k)
{
    if (k < 0 || k > n) return 0;
    uint64_t r = 1;
    for (int i = 1; i <= k; i++) r = r * (uint64_t)(n - k + i) / (uint64_t)i;
    return r;
}

static int take_card(int c, uint64_t *used)
{
    if (c < 0 || c > 51) return PLO5_ERR_CARD;
    if (*used >> c & 1)  return PLO5_ERR_DUP;
    *used |= 1ull << c;
    return PLO5_OK;
}

static int equity_core(const plo5_player *players, int nplayers,
                       const int *board, int nboard,
                       const int *board2, int nboard2, int db,
                       const int *dead, int ndead,
                       uint64_t trials, uint64_t max_enum,
                       uint64_t seed, int nthreads,
                       plo5_result *out)
{
    if (!initialized) plo5_init();
    if (!players || !out) return PLO5_ERR_ARG;
    if (nplayers < 2 || nplayers > PLO5_MAX_PLAYERS) return PLO5_ERR_PLAYERS;
    if (nboard != 0 && nboard != 3 && nboard != 4 && nboard != 5)
        return PLO5_ERR_BOARD;
    if (db && nboard2 != 0 && nboard2 != 3 && nboard2 != 4 && nboard2 != 5)
        return PLO5_ERR_BOARD;
    if ((nboard > 0 && !board) || (ndead > 0 && !dead) ||
        (db && nboard2 > 0 && !board2)) return PLO5_ERR_ARG;

    memset(out, 0, sizeof *out);

    setup_t st;
    memset(&st, 0, sizeof st);
    st.nplayers = nplayers;
    st.nboard = nboard;
    st.db = db;
    st.nboard2 = db ? nboard2 : 0;

    uint64_t used = 0;
    int rc;

    for (int p = 0; p < nplayers; p++) {
        const plo5_player *pl = &players[p];
        st.ptype[p] = pl->type;
        switch (pl->type) {
        case PLO5_P_FIXED: {
            for (int i = 0; i < 5; i++)
                if ((rc = take_card(pl->cards[i], &used)) != PLO5_OK) return rc;
            ohand_make(pl->cards, &st.oh[p]);
            break;
        }
        case PLO5_P_RANDOM:
            st.nrand++;
            break;
        case PLO5_P_RANGE: {
            double lo = pl->lo, hi = pl->hi;
            if (lo < 0) lo = 0;
            if (hi > 100) hi = 100;
            if (hi <= lo) return PLO5_ERR_ARG;
            st.plo_[p] = lo;
            st.phi_[p] = hi;
            st.nrange++;
            break;
        }
        default:
            return PLO5_ERR_ARG;
        }
    }

    for (int i = 0; i < nboard; i++) {
        if ((rc = take_card(board[i], &used)) != PLO5_OK) return rc;
        st.bcard[i] = board[i];
    }
    for (int i = 0; i < st.nboard2; i++) {
        if ((rc = take_card(board2[i], &used)) != PLO5_OK) return rc;
        st.bcard2[i] = board2[i];
    }
    for (int i = 0; i < ndead; i++)
        if ((rc = take_card(dead[i], &used)) != PLO5_OK) return rc;

    st.base_used = used;
    for (int c = 0; c < 52; c++)
        if (!(used >> c & 1)) st.avail[st.navail++] = c;

    /* range players: pick the strength distribution — the static preflop
     * table when there is no board, else the board-conditional table
     * (built on demand and cached per board); double board needs both
     * boards ranked (or neither). A player with chain_n > 0 (single-board
     * only) instead gets its own cached, progressively-narrowed ranking
     * (see plo5_chain_rank_build): "only x% of the hands from the
     * previous streets." */
    if (st.nrange > 0) {
        /* does any range player use the ordinary (non-chained) table? */
        int need_shared = 0;
        for (int p = 0; p < nplayers; p++)
            if (st.ptype[p] == PLO5_P_RANGE &&
                !(!db && players[p].chain_n > 0 && nboard >= 3))
                need_shared = 1;

        int shared_src = 0;
        uint32_t shared_n = 0;
        if (need_shared) {
            if (db) {
                if (nboard == 0 && st.nboard2 == 0) {
                    if (!g_rk_cards) return PLO5_ERR_RANKS;
                    shared_src = 0;
                    shared_n = NCOMBO;
                } else if (nboard >= 3 && st.nboard2 >= 3) {
                    int rc2 = plo5_board_ranks_build2(board, nboard, board2,
                            st.nboard2, 0, nthreads, NULL, NULL);
                    if (rc2 != PLO5_OK) return rc2;
                    shared_src = 2;
                    shared_n = g_bt2_n;
                } else {
                    return PLO5_ERR_RANKS;
                }
            } else if (nboard > 0) {
                int rc2 = plo5_board_ranks_build(board, nboard, 0, nthreads,
                        NULL, NULL);
                if (rc2 != PLO5_OK) return rc2;
                shared_src = 1;
                shared_n = g_bt_n;
            } else {
                if (!g_rk_cards) return PLO5_ERR_RANKS;
                shared_src = 0;
                shared_n = NCOMBO;
            }
        }

        for (int p = 0; p < nplayers; p++) {
            if (st.ptype[p] != PLO5_P_RANGE) continue;
            uint32_t table_n;

            if (!db && players[p].chain_n > 0 && nboard >= 3) {
                int rc2 = plo5_chain_rank_build(p, board, nboard,
                        players[p].chain_n, players[p].chain_lo,
                        players[p].chain_hi, 0, nthreads, NULL, NULL);
                if (rc2 != PLO5_OK) return rc2;
                st.psrc[p] = 3;
                table_n = g_chain[p].n;
            } else {
                st.psrc[p] = shared_src;
                table_n = shared_n;
            }
            st.rlo[p] = (uint32_t)(st.plo_[p] / 100.0 * (double)table_n);
            st.rhi[p] = (uint32_t)(st.phi_[p] / 100.0 * (double)table_n);
            if (st.rhi[p] > table_n) st.rhi[p] = table_n;
            if (st.rhi[p] <= st.rlo[p]) st.rhi[p] = st.rlo[p] + 1;
        }
    }

    int need = 5 - nboard;
    int need2 = db ? 5 - st.nboard2 : 0;
    int ndraw = need + need2 + 5 * (st.nrand + st.nrange);
    if (st.navail < ndraw) return PLO5_ERR_DECK;

    uint64_t combos = choose64(st.navail, need) *
                      choose64(st.navail - need, need2);
    int exact = (st.nrand == 0) && (st.nrange == 0) &&
                combos > 0 && combos <= max_enum;

    if (!exact && trials == 0) return PLO5_ERR_TRIALS;

    /* fixed hands scored against many boards get their own tables */
    uint64_t nboards = (exact ? combos : trials) * (db ? 2u : 1u);
    ptab_t *ptabs = NULL;
    if (nboards >= PTAB_MIN_BOARDS) {
        int nfix = 0;
        for (int p = 0; p < nplayers; p++) nfix += st.ptype[p] == PLO5_P_FIXED;
        if (nfix) ptabs = malloc((size_t)nfix * sizeof *ptabs);
        if (ptabs) {
            int k = 0;
            for (int p = 0; p < nplayers; p++)
                if (st.ptype[p] == PLO5_P_FIXED) {
                    ptab_make(&st.oh[p], &ptabs[k]);
                    st.pt[p] = &ptabs[k++];
                }
        }
    }

    int nt = nthreads < 1 ? 1 : nthreads;
    if (nt > 64) nt = 64;
    uint64_t units = exact ? combos : trials;
    if (exact) {
        /* below ~16k runouts per thread, spawning costs more than it saves */
        uint64_t cap = combos / 16384u;
        if (cap < 1) cap = 1;
        if ((uint64_t)nt > cap) nt = (int)cap;
    }
    if ((uint64_t)nt > units) nt = (int)units;

    worker_t *ws = calloc((size_t)nt, sizeof *ws);
    if (!ws) { free(ptabs); return PLO5_ERR_ARG; }

    uint64_t per = units / (uint64_t)nt, rem = units % (uint64_t)nt;
    uint64_t at = 0;
    for (int i = 0; i < nt; i++) {
        ws[i].st = &st;
        if (exact) {
            ws[i].mode = db ? 2 : 1;
            ws[i].e0 = at;
            at += per + ((uint64_t)i < rem ? 1 : 0);
            ws[i].e1 = at;
        } else {
            ws[i].mode = 0;
            ws[i].trials = per + (i == 0 ? rem : 0);
            uint64_t s = seed + (uint64_t)i;
            ws[i].seed = splitmix64(&s);
        }
    }
    run_threads(ws, nt);
    free(ptabs);

    for (int i = 0; i < nt; i++)
        if (ws[i].failed) { free(ws); return PLO5_ERR_RANGE; }

    uint64_t sum[PLO5_MAX_PLAYERS] = {0}, sum2[PLO5_MAX_PLAYERS] = {0};
    uint64_t nwin[PLO5_MAX_PLAYERS] = {0}, ntie[PLO5_MAX_PLAYERS] = {0};
    uint64_t htcount[PLO5_MAX_PLAYERS][PLO5_NCAT] = {{0}};
    uint64_t htcount_b[PLO5_MAX_PLAYERS][PLO5_NCAT] = {{0}};
    uint64_t total = 0;
    for (int i = 0; i < nt; i++) {
        total += ws[i].trials;
        for (int p = 0; p < nplayers; p++) {
            sum[p]  += ws[i].sum[p];
            sum2[p] += ws[i].sum2[p];
            nwin[p] += ws[i].nwin[p];
            ntie[p] += ws[i].ntie[p];
            for (int c = 0; c < PLO5_NCAT; c++) {
                htcount[p][c] += ws[i].htcount[p][c];
                htcount_b[p][c] += ws[i].htcount_b[p][c];
            }
        }
    }
    free(ws);

    out->exact = exact;
    out->samples = total;
    double n = (double)total;
    double u = db ? (double)SHARE_U2 : (double)SHARE_U1;
    for (int p = 0; p < nplayers; p++) {
        double eq  = (double)sum[p] / (u * n);
        double var = (double)sum2[p] / (u * u * n) - eq * eq;
        if (var < 0) var = 0;
        out->equity[p] = eq;
        out->win[p]    = (double)nwin[p] / n;
        out->tie[p]    = (double)ntie[p] / n;
        out->ci95[p]   = exact ? 0.0 : 1.96 * sqrt(var / n);
        for (int c = 0; c < PLO5_NCAT; c++) {
            out->hand_type[p][c] = (double)htcount[p][c] / n;
            out->hand_type_b[p][c] = db ? (double)htcount_b[p][c] / n : 0.0;
        }
    }
    return PLO5_OK;
}

int plo5_equity2(const plo5_player *players, int nplayers,
                 const int *board, int nboard,
                 const int *dead, int ndead,
                 uint64_t trials, uint64_t max_enum,
                 uint64_t seed, int nthreads,
                 plo5_result *out)
{
    return equity_core(players, nplayers, board, nboard, NULL, 0, 0,
                       dead, ndead, trials, max_enum, seed, nthreads, out);
}

int plo5_equity_2b(const plo5_player *players, int nplayers,
                   const int *board1, int nboard1,
                   const int *board2, int nboard2,
                   const int *dead, int ndead,
                   uint64_t trials, uint64_t max_enum,
                   uint64_t seed, int nthreads,
                   plo5_result *out)
{
    return equity_core(players, nplayers, board1, nboard1, board2, nboard2, 1,
                       dead, ndead, trials, max_enum, seed, nthreads, out);
}

int plo5_equity(const int *hands, int nplayers,
                const int *board, int nboard,
                const int *dead, int ndead,
                uint64_t trials, uint64_t max_enum,
                uint64_t seed, int nthreads,
                plo5_result *out)
{
    if (!hands) return PLO5_ERR_ARG;
    if (nplayers < 2 || nplayers > PLO5_MAX_PLAYERS) return PLO5_ERR_PLAYERS;

    plo5_player pl[PLO5_MAX_PLAYERS];
    memset(pl, 0, sizeof pl);
    for (int p = 0; p < nplayers; p++) {
        const int *h = hands + p * 5;
        int nrandc = 0;
        for (int i = 0; i < 5; i++) if (h[i] == PLO5_RANDOM) nrandc++;
        if (nrandc == 5) {
            pl[p].type = PLO5_P_RANDOM;
        } else if (nrandc != 0) {
            return PLO5_ERR_CARD;   /* partially random not supported */
        } else {
            pl[p].type = PLO5_P_FIXED;
            for (int i = 0; i < 5; i++) pl[p].cards[i] = h[i];
        }
    }
    return plo5_equity2(pl, nplayers, board, nboard, dead, ndead,
                        trials, max_enum, seed, nthreads, out);
}

/* ------------------------------------------------------------------ */
/* Card text helpers                                                   */
/* ------------------------------------------------------------------ */

static const char RANK_CH[] = "23456789TJQKA";
static const char SUIT_CH[] = "cdhs";

int plo5_parse_card(const char *s)
{
    if (!s || !s[0] || !s[1]) return -1;
    char rc = s[0], sc = s[1];
    if (rc >= 'a' && rc <= 'z') rc = (char)(rc - 'a' + 'A');
    if (sc >= 'A' && sc <= 'Z') sc = (char)(sc - 'A' + 'a');
    int r = -1, u = -1;
    for (int i = 0; i < 13; i++) if (RANK_CH[i] == rc) { r = i; break; }
    for (int i = 0; i < 4; i++)  if (SUIT_CH[i] == sc) { u = i; break; }
    if (r < 0 || u < 0) return -1;
    return r * 4 + u;
}

void plo5_card_str(int id, char out[3])
{
    if (id < 0 || id > 51) { out[0] = '?'; out[1] = '?'; out[2] = 0; return; }
    out[0] = RANK_CH[id >> 2];
    out[1] = SUIT_CH[id & 3];
    out[2] = 0;
}

const char *plo5_category_name(int cat)
{
    static const char *names[PLO5_NCAT] = {
        "High Card", "Pair", "Two Pair", "Trips", "Straight",
        "Flush", "Full House", "Quads", "Straight Flush"
    };
    return (cat >= 0 && cat < PLO5_NCAT) ? names[cat] : "?";
}
