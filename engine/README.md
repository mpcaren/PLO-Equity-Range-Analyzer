# plo5 — the PLO5 engine in Rust

A port of the C engine in `../src` (`plo5.c`, `spr.c`, `api.c`): the
5-card evaluator, Monte Carlo and exact equity (single and double board,
fixed / random / range players, street-narrowing chained ranges), the
preflop rank table, board-conditional rankings, stack-off (SPR) analysis,
and the JSON API the web and desktop UIs speak. On top of that, and only
here: ranges filtered by their preflop strength and by hand type
(`handtypes`), equity after every next card and equity distributions
(`analysis`).

It keeps the C engine's algorithms, random streams and floating-point
accumulation order, so **results are bit-identical**: the same seed gives
the same equities, rankings give the same hands, and `plo5rank.bin` files
are interchangeable (a table generated here matches the C tools' file byte
for byte). On top of the C version it adds cooperative cancellation
(`Engine::cancel_flag`) and keeps its caches in an `Engine` value instead
of globals.

```rust
use plo5::{Engine, Player, RangeSpec};
use plo5::cards::parse_cards;

let mut e = Engine::new(0); // 0 = all cores
let hand = |s| parse_cards(s, 5).unwrap().try_into().unwrap();
let board = parse_cards("Kh7d2s", 5).unwrap();
let r = e.equity(
    &[Player::Fixed(hand("AhAdKcKd7c")), Player::Range(RangeSpec::band(70.0, 100.0))],
    &board, None, &[], 1_000_000, 1_000_000, 42,
).unwrap();
println!("{:.2}%", r.equity[0] * 100.0);
```

## Tests

```bash
cargo test -p plo5 --release                                   # engine + API tests
cargo test -p plo5 --release --features c-reference            # + compare against the C engine
cargo test -p plo5 --release --features c-reference -- --include-ignored   # + rank-table generation
cargo run  -p plo5 --release --example bench [threads]         # timings
```

`c-reference` compiles `../src/plo5.c` and `../src/spr.c` with the `cc`
crate and checks the evaluator, exact and seeded Monte Carlo equity, board,
two-board and chained rankings, preflop percentiles, SPR rows, error codes
and rank-table generation against the C engine, requiring exact equality.
Tests that need `plo5rank.bin` use the one in the repository root when
present.

Speed matches the C engine. Both evaluate Omaha hands through
rank-multiset tables rather than the 100 two-plus-three card combinations:
the best non-flush hand depends only on ranks, so init tabulates the best
value per board rank multiset for every hole rank pair, plus a flush table
per board suit pattern; a hand costs 10 lookups, and a hand fixed over
many boards gets its own tables and costs one. Board rankings group the
holdings by rank multiset and run the runouts in blocks; exact enumeration
is multithreaded. Pot shares are summed as integers (sixtieths of a pot),
so results do not depend on the thread count.
