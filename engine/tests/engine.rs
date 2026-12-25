//! Engine tests that need no C compiler (ports of tests/tests.c plus the
//! API and cancellation behaviour the desktop app relies on).

use std::sync::atomic::Ordering;

use plo5::api::{self, Presets};
use plo5::cards::parse_cards;
use plo5::eval::tables;
use plo5::handtypes::{BoardCtx, HandExpr, Scope};
use plo5::{Engine, Error, Player, RangeSpec};

fn hand(s: &str) -> [usize; 5] {
    parse_cards(s, 5).unwrap().try_into().unwrap()
}
fn ids(s: &str) -> Vec<usize> {
    parse_cards(s, 52).unwrap()
}

#[test]
fn category_counts_over_all_hands() {
    let t = tables();
    let mut cnt = [0u64; 9];
    for a in 0..48 {
        for b in a + 1..49 {
            for c in b + 1..50 {
                for d in c + 1..51 {
                    for e in d + 1..52 {
                        cnt[(t.eval5([a, b, c, d, e]) >> 24) as usize] += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cnt, [1_302_540, 1_098_240, 123_552, 54_912, 10_200, 5_108, 3_744, 624, 40]);
}

#[test]
fn hand_ranking_order() {
    let t = tables();
    let v = |s: &str| t.eval5(hand(s));
    assert!(v("AsKsQsJsTs") > v("9h9d9c9s2d"));
    assert!(v("9h9d9c9s2d") > v("KhKdKc2s2d"));
    assert!(v("2h3h4h5h7h") > v("AsKdQcJhTs"));
    assert!(v("5d4c3h2sAs") < v("6d5c4h3s2s")); // wheel is the lowest straight
    assert_eq!(v("AhKdQc9s7h"), v("AdKcQh9h7s"));
}

#[test]
fn exact_equity_and_omaha_rules() {
    let mut e = Engine::new(2);
    // must use exactly two hole cards: four aces in hand don't make quads
    let r = e
        .equity(&[Player::Fixed(hand("AhAdAcAs2c")), Player::Fixed(hand("KhKd3c4d5h"))], &ids("Kc7h2d9s8c"), None, &[], 0, 1_000_000, 1)
        .unwrap();
    assert!(r.exact);
    assert_eq!(r.equity, vec![0.0, 1.0]); // KK makes trips; AA only a pair
    let r = e
        .equity(&[Player::Fixed(hand("AhAdKcKd7c")), Player::Fixed(hand("9s8s7d6h5c"))], &ids("QhJc2s"), None, &[], 0, 1_000_000, 1)
        .unwrap();
    assert_eq!(r.samples, 741);
    assert!((r.equity[0] + r.equity[1] - 1.0).abs() < 1e-12);
    assert!((r.equity[0] - 0.812416).abs() < 1e-6);
}

#[test]
fn double_board_scoring() {
    let mut e = Engine::new(2);
    // nuts on both boards = whole pot
    let r = e
        .equity(&[Player::Fixed(hand("AhKhQd2c3c")), Player::Fixed(hand("4s4d7c8c9d"))], &ids("JhTh2h5s6d"), Some(&ids("QhJsTd5d6s")), &[], 0, 1000, 1)
        .unwrap();
    assert_eq!(r.equity[0], 1.0);
    assert_eq!(r.win[0], 1.0);
    // turn/turn enumerates every ordered pair of rivers
    let r = e
        .equity(&[Player::Fixed(hand("AhAdKcKd7c")), Player::Fixed(hand("9s8s7d6h5c"))], &ids("QhJc2s3d"), Some(&ids("Tc9d4h5s")), &[], 0, 1_000_000, 1)
        .unwrap();
    assert!(r.exact);
    assert_eq!(r.samples, 34 * 33);
}

#[test]
fn errors() {
    let mut e = Engine::new(1);
    let two = [Player::Fixed(hand("AhAdKcKd7c")), Player::Random];
    assert_eq!(e.equity(&two[..1], &[], None, &[], 10, 0, 1).unwrap_err(), Error::Players);
    assert_eq!(e.equity(&two, &ids("QhJc"), None, &[], 10, 0, 1).unwrap_err(), Error::Board);
    assert_eq!(e.equity(&two, &ids("AhJc2s"), None, &[], 10, 0, 1).unwrap_err(), Error::Dup);
    assert_eq!(e.equity(&two, &[], None, &[], 0, 0, 1).unwrap_err(), Error::Trials);
    let range = [Player::Fixed(hand("AhAdKcKd7c")), Player::Range(RangeSpec::band(10.0, 60.0))];
    assert_eq!(e.equity(&range, &[], None, &[], 10, 0, 1).unwrap_err(), Error::Ranks);
}

#[test]
fn board_ranking_orders_river_hands() {
    let mut e = Engine::new(2);
    let b = ids("Kh7d2s9c3h");
    e.board_ranks_build(&b, 100, &mut |_, _| {}).unwrap();
    let nuts = e.hand_percentile_on(&hand("KcKd7c7s2c"), &b).unwrap(); // top set (ties with every other KK hand)
    let air = e.hand_percentile_on(&hand("4c5c6d8dQs"), &b).unwrap();
    assert!(nuts > 95.0 && air < 30.0, "{nuts} {air}");
    let h50 = e.percentile_hand_on(50.0, &b).unwrap();
    let back = e.hand_percentile_on(&h50, &b).unwrap();
    assert!((back - 50.0).abs() < 1.0);
    assert!(e.hand_percentile_on(&hand("KhKd7c7s2c"), &b).is_none(), "uses a board card");
}

#[test]
fn cancellation_stops_long_runs() {
    let mut e = Engine::new(2);
    let flag = e.cancel_flag();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        flag.store(true, Ordering::Relaxed);
    });
    let start = std::time::Instant::now();
    let r = e.equity(&[Player::Random, Player::Random, Player::Random], &[], None, &[], 4_000_000_000, 0, 1);
    t.join().unwrap();
    assert_eq!(r.unwrap_err(), Error::Cancelled);
    assert!(start.elapsed().as_secs_f64() < 3.0);
    e.cancel_flag().store(false, Ordering::Relaxed);
    assert!(e.equity(&[Player::Random, Player::Random], &[], None, &[], 1000, 0, 1).is_ok());
}

#[test]
fn api_shapes() {
    let mut e = Engine::new(2);
    let p = Presets::default();
    let mut none = |_: &str, _: u32, _: u32| {};
    let (st, body) = api::call(&mut e, &p, "/api/status", "", &mut none).unwrap();
    assert_eq!(st, 200);
    assert!(body.starts_with("{\"ranks\":false,\"ncpu\":2,\"categories\":[\"High Card\""), "{body}");

    let mut seen = Vec::new();
    let mut prog = |w: &str, d: u32, t: u32| seen.push((w.to_string(), d, t));
    let (st, body) = api::call(&mut e, &p, "/api/equity", "players=AhAdKcKd7c,9s8s7d6h5c&board=Qh+Jc+2s&buildranks=1", &mut prog).unwrap();
    assert_eq!(st, 200);
    assert!(body.contains("\"samples\":741,\"exact\":true"), "{body}");
    assert!(body.contains("\"equity\":[81.241565,18.758435]"), "{body}");
    assert!(body.contains("\"pct\":["), "{body}");
    assert_eq!(seen.last().map(|s| (s.0.as_str(), s.1, s.2)), Some(("flop ranking", 100, 100)));

    let (st, body) = api::call(&mut e, &p, "/api/equity", "players=%22bad", &mut none).unwrap();
    assert_eq!((st, body.as_str()), (400, "{\"error\":\"cannot parse a player spec\"}"));
    let (st, _) = api::call(&mut e, &p, "/api/nope", "", &mut none).unwrap();
    assert_eq!(st, 404);
    let (st, body) = api::call(&mut e, &p, "/api/random", "street=3&count=2&used=AhAd", &mut none).unwrap();
    assert_eq!(st, 200);
    assert!(!body.contains("Ah") && !body.contains("Ad") && body.len() == "{\"board\":\"xxxxxx\",\"board2\":\"xxxxxx\"}".len());
    let (st, body) = api::call(&mut e, &p, "/api/lookup", "pct=99.9&board=Kh7d2s", &mut none).unwrap();
    assert_eq!(st, 200);
    assert!(body.ends_with("\"street\":\"flop\"}"), "{body}");
}

#[test]
fn player_specs() {
    assert_eq!(api::parse_player("random"), Some(Player::Random));
    assert_eq!(api::parse_player("AhAdKcKd7c"), Some(Player::Fixed(hand("AhAdKcKd7c"))));
    assert_eq!(api::parse_player("0-50>0-60>40-100"), Some(Player::Range(RangeSpec { chain: vec![(0.0, 50.0), (0.0, 60.0)], ..RangeSpec::band(40.0, 100.0) })));
    assert_eq!(api::parse_player("10-60%"), Some(Player::Range(RangeSpec::band(10.0, 60.0))));
    assert_eq!(api::parse_player("60-10"), None);
    assert_eq!(api::parse_player("0-1>0-2>0-3>4-5"), None);
    assert_eq!(api::parse_player("AhAdKc"), None);
}

/* ---------------- ranges beyond a percentile band ---------------- */

fn range(s: &str) -> Player {
    api::parse_player_spec(s).unwrap_or_else(|e| panic!("{s}: {e}"))
}

/// every holding the known cards leave, in ascending card order
fn all_holdings(known: &[usize]) -> Vec<[u8; 5]> {
    let d: Vec<u8> = (0..52u8).filter(|c| !known.contains(&(*c as usize))).collect();
    let mut v = Vec::new();
    for a in 0..d.len() {
        for b in a + 1..d.len() {
            for c in b + 1..d.len() {
                for e in c + 1..d.len() {
                    for f in e + 1..d.len() {
                        v.push([d[a], d[b], d[c], d[e], d[f]]);
                    }
                }
            }
        }
    }
    v
}

fn matching(expr: &str, scope: Scope, board: &str, known: &[usize]) -> Vec<[u8; 5]> {
    let x = HandExpr::parse(expr, scope).unwrap().unwrap();
    let ctx = BoardCtx::new(&ids(board));
    all_holdings(known).into_iter().filter(|h| x.matches_on(h, &ctx)).collect()
}

/// best Omaha hand on a full board, the slow and obvious way
fn slow_value(h: &[usize; 5], b: &[usize]) -> u32 {
    let t = tables();
    let mut best = 0;
    for i in 0..5 {
        for j in i + 1..5 {
            for x in 0..5 {
                for y in x + 1..5 {
                    for z in y + 1..5 {
                        best = best.max(t.eval5([h[i], h[j], b[x], b[y], b[z]]));
                    }
                }
            }
        }
    }
    best
}

#[test]
fn starting_hand_filter_picks_the_right_hands() {
    let mut e = Engine::new(4);
    let hero = hand("AhQdJc9s8s");
    let board = ids("Kh7d2s");
    let run = |e: &mut Engine, s: &str| e.equity(&[Player::Fixed(hero), range(s)], &board, None, &[], 50_000, 0, 1).unwrap();
    // 3 aces and 41 other cards are left: C(3,2)C(41,3) + C(41,2)
    let all = run(&mut e, "[;AA]0-100").combos;
    assert_eq!(all, vec![None, Some(3 * 10660 + 820)]);
    // the band is of the aces themselves, not of every hand
    let n = |r: plo5::EquityResult| r.combos[1].unwrap() as f64;
    let (top, bottom) = (n(run(&mut e, "[;AA]50-100")), n(run(&mut e, "[;AA]0-50")));
    assert_eq!(top + bottom, all[1].unwrap() as f64);
    // (hands holding the hero's cards are ranked too, so not exactly half)
    assert!((top / bottom - 1.0).abs() < 0.2, "{top} {bottom}");
    // stronger aces do better against us than weaker ones
    let (strong, weak) = (run(&mut e, "[;AA]80-100").equity[1], run(&mut e, "[;AA]0-20").equity[1]);
    assert!(strong > weak + 0.01, "{strong} {weak}");
}

#[test]
fn board_filter_picks_the_right_hands() {
    let mut e = Engine::new(4);
    let hero = hand("AhQdJc9s8s");
    for (board, expr) in [("Kh7d2s", "set"), ("Kh7d2s9c", "wrap,nfd"), ("Kh7d2s9c4d", "nuts"), ("Kh7d2s", "AA:!set")] {
        let known: Vec<usize> = hero.iter().copied().chain(ids(board)).collect();
        let want = matching(expr, Scope::Board, board, &known).len() as u32;
        let r = e.equity(&[Player::Fixed(hero), range(&format!("0-100{{{expr}}}"))], &ids(board), None, &[], 20_000, 0, 1).unwrap();
        assert_eq!(r.combos[1], Some(want), "{expr} on {board}");
        assert!(want > 0, "{expr} on {board}");
    }
    let none = e.equity(&[Player::Fixed(hero), range("0-100{sf}")], &ids("Kh7d2s"), None, &[], 1000, 0, 1);
    assert_eq!(none.unwrap_err(), Error::NoHands);
}

#[test]
fn filtered_range_equity_matches_enumeration() {
    let mut e = Engine::new(4);
    let hero = hand("AhQdJc9s8s");
    let board = ids("Kh7d2s9c4d");
    let known: Vec<usize> = hero.iter().copied().chain(board.iter().copied()).collect();
    let mine = slow_value(&hero, &board);
    let hands = matching("KK,99:ds", Scope::Board, "Kh7d2s9c4d", &known);
    let won: f64 = hands
        .iter()
        .map(|h| match mine.cmp(&slow_value(&h.map(|c| c as usize), &board)) {
            std::cmp::Ordering::Greater => 1.0,
            std::cmp::Ordering::Equal => 0.5,
            std::cmp::Ordering::Less => 0.0,
        })
        .sum();
    let want = won / hands.len() as f64;
    let r = e.equity(&[Player::Fixed(hero), range("[;KK,99:ds]0-100")], &board, None, &[], 2_000_000, 0, 5).unwrap();
    assert!((r.equity[0] - want).abs() < 2.5 * r.ci95[0] + 1e-9, "{} vs {want}", r.equity[0]);
}

/// Two copies of a range must split the pot evenly, and unequal ranges must
/// match a count over every pair of hands: collisions between two hands may
/// not favour either player.
#[test]
fn colliding_ranges_are_dealt_fairly() {
    let mut e = Engine::new(4);
    let board = ids("Jh8d2s9c4d");
    let mut run = |s: &[&str], n: u64| {
        let p: Vec<Player> = s.iter().map(|s| range(s)).collect();
        e.equity(&p, &board, None, &[], n, 0, 7).unwrap()
    };
    for s in [&["[;QQ+]0-100"; 2][..], &["98-100"; 2], &["95-100"; 3], &["[;TT+]60-100"; 4]] {
        let r = run(s, 2_000_000);
        for eq in &r.equity {
            assert!((eq - 1.0 / s.len() as f64).abs() < 0.0025, "{s:?}: {:?}", r.equity);
        }
    }

    // TTT.. against QJT..: few enough hands to count every pair
    let list = |x: &str| -> Vec<(u64, u32)> {
        matching(x, Scope::Board, "Jh8d2s9c4d", &board)
            .iter()
            .map(|h| (h.iter().fold(0, |m, &c| m | 1 << c), slow_value(&h.map(|c| c as usize), &board)))
            .collect()
    };
    let (a, b) = (list("TTT"), list("QJT:22"));
    let (mut won, mut n) = (0.0, 0.0);
    for (m1, v1) in &a {
        for (m2, v2) in &b {
            if m1 & m2 == 0 {
                n += 1.0;
                won += if v1 > v2 { 1.0 } else if v1 == v2 { 0.5 } else { 0.0 };
            }
        }
    }
    let r = run(&["[;TTT]0-100", "[;QJT:22]0-100"], 2_000_000);
    assert!((r.equity[0] - won / n).abs() < 0.002, "{} vs {}", r.equity[0], won / n);
}

/// The same four cards are a different chained range when the flop differs.
#[test]
fn chained_ranges_remember_the_flop() {
    let spec = [Player::Fixed(hand("AsAd5c4c3d")), range("80-100>0-100")];
    let run = |e: &mut Engine, b: &str| e.equity(&spec, &ids(b), None, &[], 100_000, 0, 1).unwrap().equity[0];
    let mut e = Engine::new(4);
    let first = run(&mut e, "Kh7d2s9c");
    let other = run(&mut e, "9c7d2sKh");
    assert_ne!(first, other);
    assert_eq!(other, run(&mut Engine::new(4), "9c7d2sKh"));
    // flop order alone changes nothing, and going back is still right
    assert_eq!(first, run(&mut e, "2sKh7d9c"));
}

#[test]
fn flop_ranking_over_every_runout() {
    let b = ids("Js9h8h");
    let (mut rough, mut exact) = (Engine::new(4), Engine::new(4));
    exact.flop_runouts = plo5::FLOP_RUNOUTS;
    for e in [&mut rough, &mut exact] {
        e.board_ranks_build(&b, 0, &mut |_, _| {}).unwrap();
    }
    // an exact ranking cannot tell the two unseen suits apart (the sampled
    // one can, by which runouts it happened to draw)
    let gap = |e: &Engine| {
        [("AcKcQd7d3s", "AdKdQc7c3s"), ("Tc7cTd4s2s", "Td7dTc4s2s"), ("QcTcKs5d4s", "QdTdKs5c4s")]
            .iter()
            .map(|(x, y)| (e.hand_percentile_on(&hand(x), &b).unwrap() - e.hand_percentile_on(&hand(y), &b).unwrap()).abs())
            .fold(0.0, f64::max)
    };
    assert!(gap(&exact) < 0.05, "{}", gap(&exact));
    assert!(gap(&rough) > gap(&exact), "{} {}", gap(&rough), gap(&exact));
    // asking for a different accuracy is not answered from the cache
    let before = rough.hand_percentile_on(&hand("AcKcQd7d3s"), &b);
    rough.board_ranks_build(&b, plo5::FLOP_RUNOUTS, &mut |_, _| {}).unwrap();
    assert_ne!(before, rough.hand_percentile_on(&hand("AcKcQd7d3s"), &b));
}

/// Preflop bands need the rank table; a coarse one is enough here.
#[test]
fn preflop_bands_and_trainer() {
    let mut e = Engine::new(4);
    let hero = Player::Fixed(hand("9s8s7d6h5c"));
    let flop = ids("Kh7c2s");
    let missing = e.equity(&[hero.clone(), range("[60-100]0-100")], &flop, None, &[], 1000, 0, 1);
    assert_eq!(missing.unwrap_err(), Error::Ranks);
    e.ranks_generate(1000, 3, &mut |_, _| {}).unwrap();

    let run = |e: &mut Engine, s: &str, b: &[usize]| e.equity(&[hero.clone(), range(s)], b, None, &[], 200_000, 0, 1).unwrap();
    // about 40% of hands survive a top-40% preflop band
    let (all, tight) = (run(&mut e, "0-100", &flop), run(&mut e, "[60-100]0-100", &flop));
    let kept = tight.combos[1].unwrap() as f64 / all.combos[1].unwrap() as f64;
    assert!((kept - 0.4).abs() < 0.05, "{kept}");
    // and they are better hands
    assert!(tight.equity[0] < all.equity[0] - 0.01, "{} {}", tight.equity[0], all.equity[0]);
    // with no board, the two ways to say it agree
    assert_eq!(run(&mut e, "[60-100]0-100", &[]).combos, run(&mut e, "60-100", &[]).combos);
    // preflop, then flop, then turn, then a hand type, all at once
    let r = run(&mut e, "[50-100;ds]40-100>50-100>20-100{2p+}", &ids("Kh7c2sQd9h"));
    assert!(r.combos[1].unwrap() > 1000, "{:?}", r.combos);
    // both boards of a double board are ranked among the same hands
    let b2 = ids("Qd9h4c");
    let dbl = e.equity(&[hero.clone(), range("[60-100;AA]50-100")], &flop, Some(&b2), &[], 20_000, 0, 1).unwrap();
    assert!(dbl.combos[1].unwrap() > 1000, "{:?}", dbl.combos);

    // the stack-off trainer deals villains from the preflop band
    let p = Presets::default();
    let mut none = |_: &str, _: u32, _: u32| {};
    let q = "board=Kh7c2s&spr=5&opp=2&offset=5&pot=10&trials=20000";
    let (st, wide) = api::call(&mut e, &p, "/api/sprquiz", q, &mut none).unwrap();
    assert_eq!(st, 200, "{wide}");
    let (st, tight) = api::call(&mut e, &p, "/api/sprquiz", &format!("{q}&pre=50-100"), &mut none).unwrap();
    assert_eq!(st, 200, "{tight}");
    assert_ne!(wide, tight);
}

/* ---------------- analysis ---------------- */

#[test]
fn next_cards_average_to_the_equity_now() {
    let mut e = Engine::new(4);
    let players = [Player::Fixed(hand("AhAdKcKd7c")), Player::Fixed(hand("9s8s7d6h5c"))];
    for board in ["QhJc2s", "QhJc2s9c"] {
        let b = ids(board);
        let now = e.equity(&players, &b, None, &[], 0, u64::MAX, 1).unwrap().equity[0];
        let next = e.next_cards(&players, &b, &[], 1000, 1, &mut |_, _| {}).unwrap();
        assert_eq!(next.len(), 42 - b.len());
        let mean = next.iter().map(|c| c.result.as_ref().unwrap().equity[0]).sum::<f64>() / next.len() as f64;
        assert!((mean - now).abs() < 1e-12, "{board}: {mean} {now}");
        assert!(next.iter().all(|c| c.result.as_ref().unwrap().exact));
    }
    assert_eq!(e.next_cards(&players, &[], &[], 1000, 1, &mut |_, _| {}).unwrap_err(), Error::Board);
}

/// A range keeps the hands it had before the card fell.
#[test]
fn next_cards_do_not_rerank_the_range() {
    let mut e = Engine::new(4);
    let players = [Player::Fixed(hand("AhAdKcKd7c")), range("80-100")];
    let b = ids("QhJc2s");
    let now = e.equity(&players, &b, None, &[], 1_000_000, 0, 1).unwrap().equity[0];
    let next = e.next_cards(&players, &b, &[], 2_000_000, 1, &mut |_, _| {}).unwrap();
    // weighted by how often each card can still come
    let (mut sum, mut n) = (0.0, 0.0);
    for c in &next {
        let r = c.result.as_ref().unwrap();
        let w = r.combos[1].unwrap() as f64;
        sum += w * r.equity[0];
        n += w;
    }
    assert!((sum / n - now).abs() < 0.004, "{} {now}", sum / n);
}

#[test]
fn distributions_average_to_the_equity() {
    let mut e = Engine::new(4);
    let hero = Player::Fixed(hand("AhAdKcKd7c"));
    let flop = ids("QhJc2s");
    for players in [vec![hero.clone(), range("60-100")], vec![range("[;AA]0-100"), range("60-100{2p+,fd}"), Player::Random]] {
        let r = e.equity(&players, &flop, None, &[], 1_000_000, 0, 1).unwrap();
        let d = e.equity_distribution(&players, &flop, None, &[], 600, 2000, 1, &mut |_, _| {}).unwrap();
        assert_eq!(d.len(), players.len());
        for (d, eq) in d.iter().zip(&r.equity) {
            assert!((d.mean() - eq).abs() < 0.025, "{} {eq}", d.mean());
            assert!(d.equities.windows(2).all(|w| w[0] >= w[1]));
            assert!(d.at(0.0) >= d.at(0.5) && d.at(0.5) >= d.at(1.0));
        }
    }
    // on the river a hand either wins, ties or loses to one known hand
    let d = e.equity_distribution(&[hero, range("0-100")], &ids("QhJc2s9d4c"), None, &[], 300, 2000, 1, &mut |_, _| {}).unwrap();
    assert!(d[1].equities.iter().all(|&x| x == 0.0 || x == 0.5 || x == 1.0));
    let all: f64 = [(0.8, 2.0), (0.6, 0.8), (0.4, 0.6), (0.2, 0.4), (-1.0, 0.2)].iter().map(|&(a, b)| d[1].share(a, b)).sum();
    assert!((all - 1.0).abs() < 1e-12);
}

#[test]
fn new_specs_and_endpoints() {
    let Player::Range(r) = range("[60-100;AA:ds, KK]0-50>40-100{set,nfd}") else { panic!() };
    assert_eq!((r.lo, r.hi, r.pre, r.chain.len()), (40.0, 100.0, Some((60.0, 100.0)), 1));
    assert_eq!(r.start.unwrap().text(), "AA:ds, KK");
    assert_eq!(r.made.unwrap().text(), "set,nfd");
    let Player::Range(r) = range("[;ds]0-100") else { panic!() };
    assert!(r.pre.is_none() && r.start.is_some());
    assert!(api::parse_player_spec("[60-100;zz]0-100").unwrap_err().contains("“zz”"));
    for bad in ["[60-100", "[100-60]0-100", "0-100{set", "[]", "{set}"] {
        assert!(api::parse_player_spec(bad).is_err(), "{bad}");
    }

    let mut e = Engine::new(2);
    let p = Presets::default();
    let mut none = |_: &str, _: u32, _: u32| {};
    let mut call = |ep: &str, q: &str| api::call(&mut e, &p, ep, q, &mut none).unwrap();
    // commas inside a filter do not split players
    let (st, b) = call("/api/equity", "players=AhQdJc9s8s,[;AA,KK]0-100{set,2p}&board=Kh7d2s&trials=20000&seed=1");
    assert_eq!(st, 200, "{b}");
    assert!(b.contains("\"combos\":[null,"), "{b}");
    let (st, b) = call("/api/equity", "players=random,0-100{zz}&board=Kh7d2s");
    assert_eq!((st, &b[..]), (400, "{\"error\":\"player 2: “zz” is not a hand type\"}"));
    let (st, b) = call("/api/nextcard", "players=AhAdKcKd7c,9s8s7d6h5c&board=QhJc2s");
    assert_eq!(st, 200, "{b}");
    assert!(b.starts_with("{\"exact\":true,\"cards\":[{\"card\":\"2c\",\"equity\":["), "{b}");
    assert_eq!(call("/api/nextcard", "players=random,random").0, 400);
    let (st, b) = call("/api/distribution", "players=AhAdKcKd7c,60-100&board=QhJc2s&hands=50&trials=500&seed=1");
    assert_eq!(st, 200, "{b}");
    assert!(b.contains("\"shares\":["), "{b}");
}
