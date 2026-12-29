# PLO5 Equity Lab

An equity calculator and trainer for 5-card Pot Limit Omaha (PLO5): a
native program for Windows and Linux, written in Rust.

- **Equity** for 2-6 players, each with a hand, a range or random cards, on
  one board or two ("bomb pot"). Exact when few cards are left to come,
  otherwise simulated; a million deals usually take a fraction of a second.
- **Ranges** by strength ("the top 30%") on the current board, narrowed by
  how the hands were played before the flop and on each street, and by type:
  `AA:ds, rundown` or, on the board, `set, nfd:wrap`. Paint them on a grid,
  and save the ones you use.
- **Analysis**: what every next card and every river does to your equity,
  how equity is spread over a range, and what hands everyone ends up with.
- **Trainers**: guess your equity, or decide whether to stack off.
- **Looks like Poker Solver**, and opens it with one click.

## Get it

**Windows:** the newest build is attached to each run on the
[Actions page](https://github.com/mpcaren/PLO-Equity-Range-Analyzer/actions)
(open a run with a green tick, then *Artifacts*; you need to be signed in
to GitHub). It is a single `.exe`: put it anywhere and double-click it. It
is not signed, so Windows may ask before it runs it the first time.

To build it yourself, install [Rust](https://rustup.rs) and run
`build-native.bat`, which makes `dist\PLO5 Equity Lab.exe`.

**Linux:** with Rust installed,

```
cargo run --release -p plo5-native
```

That should work on macOS too, but nobody has tried it yet.

On the first start, open **Settings → Build now**. It ranks every starting
hand, once, in about a minute; percentiles and ranges before the flop need
it. [native/README.md](native/README.md) has the rest: ranges, analysis,
files, graphics problems.

## How hands are ranked

Percentile 0 is the weakest holding, 100 the strongest.

- **Before the flop:** all 2,598,960 starting hands by their equity against
  a random hand.
- **On a board:** every holding that board allows. On the river by the made
  hand; on the turn and the flop by the average result over all the cards
  to come (1,176 turns and rivers on a flop).

A range is a band of that ranking: "70-100" with a flop out means the best
30% of hands *on that flop*, which are not the best 30% before it. The
filters narrow it to hands that would have got there.

## What is in here

```
native/   the app (Rust + Slint)
engine/   the engine it runs on (Rust): evaluator, equity, rankings,
          ranges and hand types, stack-off analysis, JSON API
```

`cargo test -p plo5-native` and `cargo test -p plo5 --release` run their
tests; every push runs them on Linux and Windows, builds the Windows
program and starts it.

### Frozen

Older versions of the same thing. They still work and are still built and
tested, but they get bug fixes only: new features go into the app above.

```
src/      the original C engine, the command line tools (plo5calc,
          plo5spr, plo5setup), the Win32 programs and the web server
web/      the web page that server shows
desktop/  the app as a web page in a desktop window (Tauri + React)
rplo5/    the C engine as an R package
tests/    tests of the C engine
```

The C engine is also the reference for the Rust one: the tests compile it
and require the same numbers, to the last bit. See
[src/README.md](src/README.md), [desktop/README.md](desktop/README.md) and
[rplo5/README.md](rplo5/README.md).

## Licence

MIT. The app's interface uses [Slint](https://slint.dev) under its
royalty-free licence; see the note in [native/README.md](native/README.md).
