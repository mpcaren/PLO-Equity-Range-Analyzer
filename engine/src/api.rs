//! The engine's JSON API — the same endpoints, parameters and response
//! shapes as the C API (src/api.c), so any client of plo5web works with it.
//! A request is an endpoint plus a URL-encoded query string:
//!
//! ```text
//! /api/equity   players=SPEC,SPEC[,..]&board=..&board2=..&double=0/1
//!               &dead=..&trials=N&maxenum=N&seed=N&buildranks=0/1
//! /api/lookup   pct=30&board=..&board2=..        -> hand at that pct
//! /api/rankof   hand=..&board=..&board2=..       -> pct of a hand
//! /api/findeq   target=55&board=..&board2=..&double=0/1
//! /api/random   street=3..5&count=1/2&used=..    -> random board(s)
//! /api/sprquiz  board=..&spr=..&opp=N&offset=PP&pot=..&trials=..
//! /api/status
//! ```
//!
//! A player SPEC is five cards (`AhAdKcKd7c`), `random`, or a percentile
//! band `lo-hi`, optionally chained street by street: `0-50>0-60>40-100`.
//!
//! The Rust engine adds, on top of the C API:
//!
//! ```text
//! /api/nextcard      players=..&board=..&dead=..&trials=N&seed=N
//!                    -> each player's equity for every next card
//! /api/distribution  players=..&board=..&board2=..&double=0/1&dead=..
//!                    &hands=N&trials=N&seed=N
//!                    -> how each player's equity spreads over their hands
//! /api/runouts       players=..&board=FLOP&dead=..&trials=N&seed=N
//!                    -> equities by the ranks of the turn and river
//! /api/rangegrid     range=SPEC&board=..&board2=..&dead=..&street=0|3|4|5
//!                    &types=T;T;..&hands=N&seed=N
//!                    -> hands of the range in each hundredth of all hands
//!                       on that street, how many have each type there, and
//!                       some of the hands
//! ```
//!
//! - Filters around a band: `[60-100;AA:ds]40-100{set,nfd}` is a range
//!   dealt from the top 40% preflop that are double-suited aces, then the
//!   top 60% of those on this board, then only sets and nut flush draws.
//!   Either half of the bracket may be left out: `[60-100]..`, `[;AA:ds]..`.
//!   See [`crate::handtypes`] for the hand types.
//! - Filters of a street that stay whatever comes later, at the end:
//!   `0-100{set}/pre 0-10+60-100/flop 40-100 {fd,wrap}` keeps the hands
//!   that were in the bottom 10% or top 40% of all hands preflop and in the
//!   top 60% on the flop with a flush draw or a wrap, and have a set now.
//!   Bands here are of all hands, not of those left in the range.
//! - `/api/rangegrid` says how a range is spread over all hands of a street.
//! - `runouts=N` ranks flops over N runouts (1176 = all of them, exact).
//! - `/api/sprquiz` takes `pre=lo-hi`, the preflop band everyone plays.

use std::fmt::Write as _;

use crate::cards::{card_str, cards_str, hand_str_sorted, CATEGORY_NAMES};
use crate::handtypes::{HandExpr, Scope};
use crate::rng::splitmix64;
use crate::{spr, Engine, Error, Player, RangeSpec, StreetFilter, ALL_CELLS, CHAIN_MAX, FLOP_RUNOUTS, MAX_PLAYERS};

/// progress for slow steps: (what, done, total)
pub type ApiProgress<'a> = &'a mut dyn FnMut(&str, u32, u32);

/// Fast / Balanced / Precise trial presets reported by /api/status
#[derive(Clone, Copy, Debug)]
pub struct Presets(pub [u64; 3]);

impl Default for Presets {
    fn default() -> Self {
        Presets([200_000, 1_000_000, 10_000_000])
    }
}

/// Run one request. Returns an HTTP-style status (200, 400 with
/// `{"error":..}`, or 404) and the JSON body. A cancelled request returns
/// `Err(Error::Cancelled)`.
pub fn call(engine: &mut Engine, presets: &Presets, endpoint: &str, query: &str, progress: ApiProgress) -> Result<(u16, String), Error> {
    let runouts = qnum(query, "runouts", 100.0) as usize;
    engine.flop_runouts = runouts.clamp(1, FLOP_RUNOUTS);
    let r = match endpoint {
        "/api/equity" => api_equity(engine, query, progress),
        "/api/lookup" => api_lookup(engine, query, progress),
        "/api/rankof" => api_rankof(engine, query, progress),
        "/api/findeq" => api_findeq(engine, query, progress),
        "/api/random" => api_random(query),
        "/api/sprquiz" => api_sprquiz(engine, query, progress),
        "/api/nextcard" => api_nextcard(engine, query, progress),
        "/api/distribution" => api_distribution(engine, query, progress),
        "/api/runouts" => api_runouts(engine, query, progress),
        "/api/rangegrid" => api_rangegrid(engine, query, progress),
        "/api/status" => Ok(api_status(engine, presets)),
        _ => return Ok((404, r#"{"error":"no such api"}"#.into())),
    };
    match r {
        Ok(body) => Ok((200, body)),
        Err(ApiErr::Engine(Error::Cancelled)) => Err(Error::Cancelled),
        Err(e) => Ok((400, format!("{{\"error\":{}}}", json_str(&e.message())))),
    }
}

enum ApiErr {
    Engine(Error),
    Msg(&'static str),
    Text(String),
}

impl From<Error> for ApiErr {
    fn from(e: Error) -> Self {
        ApiErr::Engine(e)
    }
}

impl ApiErr {
    fn message(&self) -> String {
        match self {
            ApiErr::Engine(e) => e.message().to_string(),
            ApiErr::Msg(m) => m.to_string(),
            ApiErr::Text(m) => m.clone(),
        }
    }
}

type R = Result<String, ApiErr>;

/* ---------------- query parsing ---------------- */

/// url-decoded value of `key` in a query string
pub fn qget(query: &str, key: &str) -> Option<String> {
    for seg in query.split('&') {
        let Some((k, v)) = seg.split_once('=') else { continue };
        if k != key {
            continue;
        }
        let b = v.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'+' => out.push(b' '),
                b'%' if i + 2 < b.len() => {
                    match (hex(b[i + 1]), hex(b[i + 2])) {
                        (Some(h), Some(l)) => {
                            out.push(h * 16 + l);
                            i += 2;
                        }
                        _ => out.push(b'%'),
                    }
                }
                c => out.push(c),
            }
            i += 1;
        }
        return Some(String::from_utf8_lossy(&out).into_owned());
    }
    None
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

fn qnum(query: &str, key: &str, dflt: f64) -> f64 {
    match qget(query, key) {
        Some(v) if !v.is_empty() => atof(&v),
        _ => dflt,
    }
}

/// C atof: the longest numeric prefix, 0 if there is none
fn atof(s: &str) -> f64 {
    let s = s.trim_start();
    let mut end = s.find(|c: char| !(c.is_ascii_digit() || "+-.eE".contains(c))).unwrap_or(s.len());
    while end > 0 {
        if let Ok(v) = s[..end].parse::<f64>() {
            return v;
        }
        end -= 1;
    }
    0.0
}

fn cards_param(query: &str, key: &str, max: usize) -> Result<Vec<usize>, ApiErr> {
    let v = qget(query, key).unwrap_or_default();
    crate::cards::parse_cards(&v, max).ok_or(ApiErr::Msg("bad card list"))
}

fn parse_band(s: &str) -> Option<(f64, f64)> {
    if !s.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    let (a, b) = s.split_once('-')?;
    let b = b.strip_suffix('%').unwrap_or(b);
    let (lo, hi): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
    if lo < 0.0 || hi > 100.0 || hi <= lo {
        return None;
    }
    Some((lo, hi))
}

/// `0-10+60-100` as hundredths of all hands; ends must be whole percents
pub fn parse_cells(s: &str) -> Option<u128> {
    let mut m = 0u128;
    for part in s.split('+') {
        let (lo, hi) = parse_band(part.trim())?;
        if lo.fract() != 0.0 || hi.fract() != 0.0 {
            return None;
        }
        m |= ALL_CELLS >> (100 - (hi - lo) as u32) << lo as u32;
    }
    Some(m)
}

/// the text [`parse_cells`] reads; `none` if nothing is left
pub fn cells_str(m: u128) -> String {
    let on = |i: u32| i < 100 && m >> i & 1 == 1;
    let mut v = Vec::new();
    let mut i = 0;
    while i < 100 {
        if on(i) {
            let from = i;
            while on(i) {
                i += 1;
            }
            v.push(format!("{from}-{i}"));
        }
        i += 1;
    }
    if v.is_empty() { "none".into() } else { v.join("+") }
}

fn parse_street(s: &str) -> Result<StreetFilter, String> {
    let bad = || format!("“/{}” is not a street filter; write for example “/flop 40-100 {{set}}”", s.trim());
    let s = s.trim();
    let name = s.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(s.len());
    let cards = match s[..name].to_ascii_lowercase().as_str() {
        "pre" | "preflop" => 0,
        "flop" => 3,
        "turn" => 4,
        "river" => 5,
        _ => return Err(bad()),
    };
    let rest = s[name..].trim();
    let (cells, made) = match rest.split_once('{') {
        Some((c, m)) => (c.trim(), HandExpr::parse(m.trim_end().strip_suffix('}').ok_or_else(bad)?, Scope::Board)?),
        None => (rest, None),
    };
    if cards == 0 && made.is_some() {
        return Err("hand types on a board cannot filter hands before the flop".into());
    }
    let cells = match cells {
        "" => None,
        "none" => Some(0),
        c => Some(parse_cells(c).ok_or_else(bad)?),
    };
    if cells.is_none() && made.is_none() {
        return Err(bad());
    }
    Ok(StreetFilter { cards, cells, made })
}

/// player spec: five cards, `random` / `*`, or a range
/// `[pre;start]lo-hi[>lo-hi..]{made}/street cells {made}..` (see the module
/// docs)
pub fn parse_player(s: &str) -> Option<Player> {
    parse_player_spec(s).ok()
}

/// [`parse_player`] with a reason when the text is not a player
pub fn parse_player_spec(s: &str) -> Result<Player, String> {
    let bad = || "cannot parse a player spec".to_string();
    let s = s.trim();
    if s.eq_ignore_ascii_case("random") || s == "*" {
        return Ok(Player::Random);
    }
    if !(s.starts_with('[') || s.starts_with(|c: char| c.is_ascii_digit()) && s.contains('-')) {
        let c = crate::cards::parse_cards(s, 5).ok_or_else(bad)?;
        return Ok(Player::Fixed(c.try_into().map_err(|_| bad())?));
    }
    let (mut pre, mut start) = (None, None);
    let mut parts = s.split('/');
    let mut rest = parts.next().unwrap_or("").trim();
    let streets = parts.map(parse_street).collect::<Result<Vec<_>, _>>()?;
    if let Some(r) = rest.strip_prefix('[') {
        let (inner, tail) = r.split_once(']').ok_or_else(bad)?;
        let (band, expr) = inner.split_once(';').unwrap_or((inner, ""));
        if !band.trim().is_empty() {
            pre = Some(parse_band(band.trim()).ok_or_else(bad)?);
        }
        start = HandExpr::parse(expr, Scope::Start)?;
        rest = tail.trim();
    }
    let mut made = None;
    if let Some((head, tail)) = rest.split_once('{') {
        made = HandExpr::parse(tail.strip_suffix('}').ok_or_else(bad)?, Scope::Board)?;
        rest = head.trim();
    }
    let bands: Vec<(f64, f64)> = rest.split('>').map(parse_band).collect::<Option<_>>().ok_or_else(bad)?;
    if bands.len() > CHAIN_MAX + 1 {
        return Err(bad());
    }
    let (&(lo, hi), chain) = bands.split_last().ok_or_else(bad)?;
    Ok(Player::Range(RangeSpec { lo, hi, chain: chain.to_vec(), pre, start, made, streets }))
}

/// split a list of player specs at commas outside brackets and braces
fn split_players(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut from) = (Vec::new(), 0i32, 0);
    for (i, c) in s.char_indices() {
        match c {
            '[' | '{' => depth += 1,
            ']' | '}' => depth -= 1,
            ',' if depth <= 0 => {
                out.push(&s[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[from..]);
    out.retain(|t| !t.trim().is_empty());
    out
}

fn players_param(q: &str) -> Result<Vec<Player>, ApiErr> {
    let spec = qget(q, "players").unwrap_or_default();
    if spec.is_empty() {
        return Err(ApiErr::Msg("players parameter required"));
    }
    let toks = split_players(&spec);
    if toks.len() > MAX_PLAYERS {
        return Err(ApiErr::Msg("too many players"));
    }
    toks.iter()
        .enumerate()
        .map(|(i, t)| {
            parse_player_spec(t).map_err(|e| match &e[..] {
                "cannot parse a player spec" => ApiErr::Text(e),
                _ => ApiErr::Text(format!("player {}: {e}", i + 1)),
            })
        })
        .collect()
}

/* ---------------- JSON helpers ---------------- */

pub fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn arr(v: &[f64], scale: f64) -> String {
    let parts: Vec<String> = v.iter().map(|x| format!("{:.6}", x * scale)).collect();
    format!("[{}]", parts.join(","))
}

fn hand5(c: &[usize; 5]) -> String {
    hand_str_sorted(c)
}

/// a fresh nonzero seed from the clock
pub fn fresh_seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut s = nanos ^ ((std::process::id() as u64) << 32);
    let v = splitmix64(&mut s);
    if v == 0 { 0x9E37_79B9_7F4A_7C15 } else { v }
}

fn street_label(n: usize) -> &'static str {
    match n {
        3 => "flop ranking",
        4 => "turn ranking",
        _ => "river ranking",
    }
}

fn build_single(e: &mut Engine, board: &[usize], progress: ApiProgress) -> Result<(), Error> {
    let what = street_label(board.len());
    e.board_ranks_build(board, 0, &mut |d, t| progress(what, d, t))
}

fn build_double(e: &mut Engine, b1: &[usize], b2: &[usize], progress: ApiProgress) -> Result<(), Error> {
    e.board_ranks_build2(b1, b2, 0, &mut |d, t| progress("two-board ranking", d, t))
}

/* ---------------- handlers ---------------- */

fn api_equity(e: &mut Engine, q: &str, progress: ApiProgress) -> R {
    let players = players_param(q)?;
    let board = cards_param(q, "board", 5)?;
    let board2 = cards_param(q, "board2", 5)?;
    let dead = cards_param(q, "dead", 40)?;
    let dbl = qnum(q, "double", 0.0) as i64 != 0 || !board2.is_empty();
    let trials = qnum(q, "trials", 1_000_000.0) as u64;
    let maxen = qnum(q, "maxenum", 1_000_000.0) as u64;
    let mut seed = qnum(q, "seed", 0.0) as u64;
    if seed == 0 {
        seed = fresh_seed();
    }

    // optionally (re)build board rankings so percentiles come back filled
    if qnum(q, "buildranks", 0.0) as i64 != 0 {
        let r = if dbl && board.len() >= 3 && board2.len() >= 3 {
            build_double(e, &board, &board2, progress)
        } else if !dbl && board.len() >= 3 {
            build_single(e, &board, progress)
        } else {
            Ok(())
        };
        if r == Err(Error::Cancelled) {
            return Err(Error::Cancelled.into());
        }
    }

    let prep = e.prepare(&players, &board, dbl.then_some(&board2[..]), &dead, &mut |d, t| progress("ranking the range", d, t))?;
    let t0 = std::time::Instant::now();
    let r = e.simulate(&prep.setup()?, trials, maxen, seed)?;
    let ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut s = format!(
        "{{\"samples\":{},\"exact\":{},\"ms\":{:.1},\"double\":{},",
        r.samples, r.exact, ms, dbl
    );
    let _ = write!(
        s,
        "\"equity\":{},\"win\":{},\"tie\":{},\"ci95\":{}",
        arr(&r.equity, 100.0),
        arr(&r.win, 100.0),
        arr(&r.tie, 100.0),
        arr(&r.ci95, 100.0)
    );
    let ht: Vec<String> = r.hand_type.iter().map(|h| arr(h, 100.0)).collect();
    let _ = write!(s, ",\"handType\":[{}]", ht.join(","));
    if dbl {
        let hb: Vec<String> = r.hand_type_b.iter().map(|h| arr(h, 100.0)).collect();
        let _ = write!(s, ",\"handTypeB\":[{}]", hb.join(","));
    }
    // percentile of each fixed hand, when the matching table is available
    let pct: Vec<String> = players
        .iter()
        .map(|p| {
            let pc = match p {
                Player::Fixed(c) => {
                    if dbl {
                        if board.len() >= 3 && board2.len() >= 3 {
                            e.hand_percentile_2b(c, &board, &board2)
                        } else if board.is_empty() && board2.is_empty() {
                            e.hand_percentile(c)
                        } else {
                            None
                        }
                    } else {
                        e.hand_percentile_on(c, &board)
                    }
                }
                _ => None,
            };
            pc.map(|v| format!("{v:.1}")).unwrap_or_else(|| "null".into())
        })
        .collect();
    let _ = write!(s, ",\"pct\":[{}]", pct.join(","));
    // hands left in each range
    let combos: Vec<String> = r.combos.iter().map(|c| c.map_or("null".into(), |n| n.to_string())).collect();
    let _ = write!(s, ",\"combos\":[{}]}}", combos.join(","));
    Ok(s)
}

fn seed_param(q: &str) -> u64 {
    match qnum(q, "seed", 0.0) as u64 {
        0 => fresh_seed(),
        s => s,
    }
}

fn api_nextcard(e: &mut Engine, q: &str, progress: ApiProgress) -> R {
    let players = players_param(q)?;
    let board = cards_param(q, "board", 5)?;
    let dead = cards_param(q, "dead", 40)?;
    if !matches!(board.len(), 3 | 4) {
        return Err(ApiErr::Msg("the next card needs a flop or a turn"));
    }
    let trials = qnum(q, "trials", 2_000_000.0) as u64;
    let v = e.next_cards(&players, &board, &dead, trials, seed_param(q), &mut |d, t| progress("next cards", d, t))?;
    let exact = v.iter().flat_map(|c| &c.result).all(|r| r.exact);
    let cards: Vec<String> = v
        .iter()
        .map(|c| {
            let eq = c.result.as_ref().map_or("null".into(), |r| arr(&r.equity, 100.0));
            format!("{{\"card\":\"{}\",\"equity\":{eq}}}", card_str(c.card))
        })
        .collect();
    Ok(format!("{{\"exact\":{exact},\"cards\":[{}]}}", cards.join(",")))
}

/// 13 x 13 cells, deuces first; see [`Engine::runouts`]
fn api_runouts(e: &mut Engine, q: &str, progress: ApiProgress) -> R {
    let players = players_param(q)?;
    let board = cards_param(q, "board", 5)?;
    let dead = cards_param(q, "dead", 40)?;
    if board.len() != 3 {
        return Err(ApiErr::Msg("runouts need a flop"));
    }
    let trials = qnum(q, "trials", 2_000_000.0) as u64;
    let v = e.runouts(&players, &board, &dead, trials, seed_param(q), &mut |d, t| progress("turns and rivers", d, t))?;
    let cells: Vec<String> = v.iter().map(|c| c.as_ref().map_or("null".into(), |c| arr(c, 100.0))).collect();
    Ok(format!("{{\"cells\":[{}]}}", cells.join(",")))
}

/// curves have 101 points: equity at 0%, 1%, .. 100% of the way down from
/// the best hand; `shares` is the part of the hands with at least 80%,
/// 60-80%, 40-60%, 20-40% and under 20% equity
fn api_distribution(e: &mut Engine, q: &str, progress: ApiProgress) -> R {
    let players = players_param(q)?;
    let board = cards_param(q, "board", 5)?;
    let board2 = cards_param(q, "board2", 5)?;
    let dead = cards_param(q, "dead", 40)?;
    let dbl = qnum(q, "double", 0.0) as i64 != 0 || !board2.is_empty();
    let hands = (qnum(q, "hands", 500.0) as usize).clamp(1, 20_000);
    let trials = qnum(q, "trials", 3000.0) as u64;
    let v = e.equity_distribution(&players, &board, dbl.then_some(&board2[..]), &dead, hands, trials, seed_param(q), &mut |d, t| {
        progress("equity graph", d, t)
    })?;
    let rows: Vec<String> = v
        .iter()
        .map(|d| {
            let curve: Vec<f64> = (0..=100).map(|i| d.at(i as f64 / 100.0)).collect();
            let shares = [d.share(0.8, 2.0), d.share(0.6, 0.8), d.share(0.4, 0.6), d.share(0.2, 0.4), d.share(-1.0, 0.2)];
            format!(
                "{{\"hands\":{},\"mean\":{:.3},\"curve\":{},\"shares\":{}}}",
                d.equities.len(),
                d.mean() * 100.0,
                arr(&curve, 100.0),
                arr(&shares, 100.0)
            )
        })
        .collect();
    Ok(format!("{{\"players\":[{}]}}", rows.join(",")))
}

/// `all` and `in` have 100 numbers, weakest hands first. `types` counts the
/// range's hands with each of the types asked about, on that street, and
/// `several` those with more than one. `dealt` is the range before the
/// flop: what its preflop filters let in.
fn api_rangegrid(e: &mut Engine, q: &str, progress: ApiProgress) -> R {
    let spec = qget(q, "range").unwrap_or_default();
    let Player::Range(r) = parse_player_spec(&spec).map_err(ApiErr::Text)? else { return Err(ApiErr::Msg("a range is needed")) };
    let board = cards_param(q, "board", 5)?;
    let board2 = cards_param(q, "board2", 5)?;
    let dead = cards_param(q, "dead", 40)?;
    let dbl = qnum(q, "double", 0.0) as i64 != 0 || !board2.is_empty();
    let street = qnum(q, "street", board.len() as f64) as usize;
    let types = qget(q, "types").unwrap_or_default();
    let types: Vec<HandExpr> = types
        .split(';')
        .filter_map(|t| HandExpr::parse(t, if street == 0 { Scope::Start } else { Scope::Board }).transpose())
        .collect::<Result<_, _>>()
        .map_err(ApiErr::Text)?;
    let hands = (qnum(q, "hands", 6.0) as usize).min(100);
    let g = e.range_grid(&r, &board, dbl.then_some(&board2[..]), &dead, street, &types, hands, seed_param(q), &mut |d, t| progress(street_label(street), d, t))?;
    let ints = |v: &[u32]| v.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let sample: Vec<String> = g.sample.iter().map(|h| format!("\"{}\"", hand5(&h.map(|c| c as usize)))).collect();
    Ok(format!(
        "{{\"all\":[{}],\"in\":[{}],\"dealt\":{},\"types\":[{}],\"several\":{},\"sample\":[{}]}}",
        ints(&g.all),
        ints(&g.inside),
        g.dealt,
        ints(&g.types),
        g.several,
        sample.join(",")
    ))
}

fn api_lookup(e: &mut Engine, q: &str, progress: ApiProgress) -> R {
    let board = cards_param(q, "board", 5)?;
    let board2 = cards_param(q, "board2", 5)?;
    let pct = qnum(q, "pct", 50.0);
    let (hand, street) = if board2.len() >= 3 && board.len() >= 3 {
        build_double(e, &board, &board2, progress)?;
        (e.percentile_hand_2b(pct, &board, &board2)?, "both boards")
    } else if board.len() >= 3 {
        build_single(e, &board, progress)?;
        let st = match board.len() {
            3 => "flop",
            4 => "turn",
            _ => "river",
        };
        (e.percentile_hand_on(pct, &board)?, st)
    } else {
        (e.percentile_hand(pct)?, "preflop")
    };
    Ok(format!("{{\"hand\":\"{}\",\"street\":\"{}\"}}", hand5(&hand), street))
}

fn api_rankof(e: &mut Engine, q: &str, progress: ApiProgress) -> R {
    let h = qget(q, "hand").ok_or(ApiErr::Msg("hand required"))?;
    let hand: [usize; 5] = crate::cards::parse_cards(&h, 5)
        .and_then(|v| v.try_into().ok())
        .ok_or(ApiErr::Msg("bad hand"))?;
    let board = cards_param(q, "board", 5)?;
    let board2 = cards_param(q, "board2", 5)?;
    let pc = if board.len() >= 3 && board2.len() >= 3 {
        let r = build_double(e, &board, &board2, progress);
        if r == Err(Error::Cancelled) {
            return Err(Error::Cancelled.into());
        }
        e.hand_percentile_2b(&hand, &board, &board2)
    } else if board.len() >= 3 {
        let r = build_single(e, &board, progress);
        if r == Err(Error::Cancelled) {
            return Err(Error::Cancelled.into());
        }
        e.hand_percentile_on(&hand, &board)
    } else {
        e.hand_percentile(&hand)
    };
    let pc = pc.ok_or(ApiErr::Msg("percentile unavailable (table missing or card conflict)"))?;
    Ok(format!("{{\"pct\":{pc:.2}}}"))
}

/// binary-search the strength distribution for a hand with the target
/// equity vs one random opponent
fn api_findeq(e: &mut Engine, q: &str, progress: ApiProgress) -> R {
    let board = cards_param(q, "board", 5)?;
    let board2 = cards_param(q, "board2", 5)?;
    let target = qnum(q, "target", 55.0) / 100.0;
    let dbl = qnum(q, "double", 0.0) as i64 != 0 || !board2.is_empty();

    if dbl && board.len() >= 3 && board2.len() >= 3 {
        build_double(e, &board, &board2, progress)?;
    } else if !dbl && board.len() >= 3 {
        build_single(e, &board, progress)?;
    } else if !e.ranks_loaded() {
        return Err(Error::Ranks.into());
    }

    let mut hand = [0usize; 5];
    let (mut eq, mut lo, mut hi) = (-1.0, 0.0, 100.0);
    for it in 0..12u64 {
        let mid = (lo + hi) * 0.5;
        hand = if dbl && board.len() >= 3 {
            e.percentile_hand_2b(mid, &board, &board2)?
        } else {
            e.percentile_hand_on(mid, if board.len() >= 3 { &board } else { &[] })?
        };
        let players = [Player::Fixed(hand), Player::Random];
        let r = e.equity(&players, &board, dbl.then_some(&board2[..]), &[], 200_000, 0, 777 + it)?;
        eq = r.equity[0];
        progress("searching", it as u32 + 1, 12);
        if (eq - target).abs() < 0.004 {
            break;
        }
        if eq < target { lo = mid } else { hi = mid }
    }
    Ok(format!("{{\"hand\":\"{}\",\"equity\":{:.2}}}", hand5(&hand), eq * 100.0))
}

fn api_random(q: &str) -> R {
    let street = qnum(q, "street", 3.0) as i64;
    let count = qnum(q, "count", 1.0) as i64;
    if !(3..=5).contains(&street) || !(1..=2).contains(&count) {
        return Err(ApiErr::Msg("bad street/count"));
    }
    let used = crate::cards::parse_cards(&qget(q, "used").unwrap_or_default(), 52).ok_or(ApiErr::Msg("bad used list"))?;
    let mask = used.iter().fold(0u64, |m, &c| m | 1u64 << c);
    let mut pool: Vec<usize> = (0..52).filter(|&c| mask >> c & 1 == 0).collect();
    let (street, count) = (street as usize, count as usize);
    let need = street * count;
    if pool.len() < need {
        return Err(ApiErr::Msg("not enough cards"));
    }
    let mut s = fresh_seed();
    let n = pool.len();
    for i in 0..need {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17; // xorshift64
        let j = i + (s % (n - i) as u64) as usize;
        pool.swap(i, j);
    }
    let b1 = cards_str(&pool[..street]);
    let b2 = if count == 2 { cards_str(&pool[street..2 * street]) } else { String::new() };
    Ok(format!("{{\"board\":\"{b1}\",\"board2\":\"{b2}\"}}"))
}

/// deal a hero hand whose equity vs `opp` MDF-trimmed stack-off ranges
/// sits `offset` points from the no-fold-equity threshold
fn api_sprquiz(e: &mut Engine, q: &str, progress: ApiProgress) -> R {
    let board = cards_param(q, "board", 5)?;
    if board.len() < 3 {
        return Err(ApiErr::Msg("board (3-5 cards) required"));
    }
    let sprv = qnum(q, "spr", 5.0);
    let nopp = qnum(q, "opp", 1.0) as i64;
    let offset = qnum(q, "offset", 5.0) / 100.0;
    let pot = qnum(q, "pot", 10.0);
    let trials = qnum(q, "trials", 60_000.0) as u64;
    if sprv <= 0.0 || nopp < 1 || nopp > MAX_PLAYERS as i64 - 1 || pot <= 0.0 {
        return Err(ApiErr::Msg("bad spr/opp/pot"));
    }
    let nopp = nopp as usize;
    // everyone's hands come from this preflop band
    let pre = match qget(q, "pre").filter(|s| !s.is_empty()) {
        Some(s) => Some(parse_band(&s).ok_or(ApiErr::Msg("bad preflop band"))?),
        None => None,
    };
    let what = street_label(board.len());
    let mut villain = RangeSpec { pre: pre.filter(|&b| b != (0.0, 100.0)), ..RangeSpec::band(0.0, 100.0) };
    let ranking = e.range_ranking(&villain, &board, &mut |d, t| progress(what, d, t))?;

    let eqn = spr::eq_needed(sprv, nopp + 1);
    let mdf = spr::mdf(sprv);
    let (mut tlo, thi) = spr::mdf_trim_band(0.0, 100.0, mdf);
    let target = (eqn + offset).clamp(0.03, 0.95);

    // keep the best hand seen; widen the band floor when nopp disjoint
    // tight-band hands cannot be dealt
    let mut widened = false;
    let (mut lo, mut hi, mut best_gap) = (0.0, 100.0, 1e9);
    let mut best = [0usize; 5];
    let mut eval = |e: &mut Engine, hand: [usize; 5], tlo: &mut f64, widened: &mut bool, trials: u64, seed: u64| loop {
        (villain.lo, villain.hi) = (*tlo, thi);
        match e.spr_row_vs(hand, &board, &villain, nopp, pot, sprv, trials, seed) {
            Err(Error::Range) if *tlo > 1e-9 => {
                *tlo = (*tlo - 5.0).max(0.0);
                *widened = true;
            }
            r => return r,
        }
    };
    for it in 0..12u64 {
        let mid = (lo + hi) * 0.5;
        let hand = ranking.hand_at(mid);
        let row = eval(e, hand, &mut tlo, &mut widened, trials, 777 + it)?;
        let gap = (row.hero_eq - target).abs();
        if gap < best_gap {
            best_gap = gap;
            best = hand;
        }
        progress("searching", it as u32 + 1, 12);
        if gap < 0.004 {
            break;
        }
        if row.hero_eq < target { lo = mid } else { hi = mid }
    }
    // confirm the final hand with more trials
    let row = eval(e, best, &mut tlo, &mut widened, 250_000, 424_242)?;

    let mut s = format!(
        "{{\"hand\":\"{}\",\"board\":\"{}\",\"spr\":{:.2},\"opp\":{},\"pot\":{:.2},\"stack\":{:.2},\"potFinal\":{:.2},\
         \"equity\":{:.2},\"eqNeeded\":{:.2},\"mdf\":{:.2},\"bandLo\":{:.1},\"bandHi\":{:.1},\"bandWidened\":{},",
        hand5(&best),
        cards_str(&board),
        sprv,
        nopp,
        pot,
        row.stack,
        row.pot_final,
        row.hero_eq * 100.0,
        row.eq_needed * 100.0,
        mdf * 100.0,
        tlo,
        thi,
        widened
    );
    if row.profitable_no_fold {
        s.push_str("\"breakevenFold\":null}");
    } else {
        let _ = write!(s, "\"breakevenFold\":{:.1}}}", row.breakeven_fold * 100.0);
    }
    Ok(s)
}

fn api_status(e: &Engine, presets: &Presets) -> String {
    const NAMES: [&str; 3] = ["Fast", "Balanced", "Precise"];
    let cats: Vec<String> = CATEGORY_NAMES.iter().map(|c| json_str(c)).collect();
    let ps: Vec<String> = (0..3)
        .map(|i| format!("{{\"name\":\"{}\",\"trials\":{},\"maxenum\":{}}}", NAMES[i], presets.0[i], presets.0[i] / 5))
        .collect();
    format!(
        "{{\"ranks\":{},\"ncpu\":{},\"categories\":[{}],\"presets\":[{}]}}",
        e.ranks_loaded(),
        e.threads,
        cats.join(","),
        ps.join(",")
    )
}
