//! The Ranges screen: how the chosen player's range covers all hands of a
//! street, and the ways to change it.

use serde_json::Value;
use slint::{ComponentHandle, SharedString};

use crate::analysis::put;
use crate::calc::{self, enc, Boards, Mode, SavedRange};
use crate::engine_host::Reply;
use crate::range::{capital, Range};
use crate::{cards_of, fmt_int, on_ui, rows_of, App, Data, RangeCell, RangeItem, Sample, TypeBar};

/// hand types on a board that have a button, and their names
const TYPES: [(&str, &str); 7] =
    [("2p+", "Two pair+"), ("set", "Set"), ("wrap", "Wrap"), ("oe", "Open-ended"), ("fd", "Flush draw"), ("nfd", "Nut flush draw"), ("overpair", "Overpair")];

/// and on the river, where nothing is drawing any more
const RIVER_TYPES: [(&str, &str); 7] =
    [("2p+", "Two pair+"), ("set", "Set"), ("trips", "Trips"), ("straight", "Straight"), ("flush", "Flush"), ("full+", "Full house+"), ("overpair", "Overpair")];

type Answer = Option<(String, Result<Value, String>)>;

#[derive(Default)]
pub struct RangeView {
    busy: Option<String>,
    /// the street on the grid
    street: usize,
    /// for the grid, and for the board's street if that is another one
    grid: Answer,
    board: Answer,
    /// picks the sample hands
    seed: u64,
    /// the text typed cannot be read
    pub error: String,
}

/// ranges to start from, shown after the user's own
fn examples() -> Vec<SavedRange> {
    let r = |name: &str, pre: f64, start: &str, made: &str| {
        let mut range = Range::top(pre);
        range.start = start.into();
        range.streets[0].made = made.into();
        SavedRange { name: name.into(), range }
    };
    vec![
        r("Aces", 100.0, "AA", ""),
        r("Double-suited rundowns", 100.0, "rundown:ds", ""),
        r("Plays 30%, hits the flop", 30.0, "", "2p+, nfd, wrap"),
        r("Big draws, nothing made", 100.0, "", "(nfd, bigwrap):!2p+"),
    ]
}

/// the squares on the straight line from one to another, ten in a row
fn between(from: usize, to: usize) -> impl Iterator<Item = usize> {
    let at = |s: usize| ((s.min(99) % 10) as f64, (s.min(99) / 10) as f64);
    let ((x, y), (x2, y2)) = (at(from), at(to));
    let n = (x2 - x).abs().max((y2 - y).abs());
    (0..=n as usize).map(move |i| {
        let t = i as f64 / n.max(1.0);
        (y + (y2 - y) * t).round() as usize * 10 + (x + (x2 - x) * t).round() as usize
    })
}

fn sum(v: &Value, k: &str) -> u64 {
    v[k].as_array().into_iter().flatten().filter_map(Value::as_u64).sum()
}

fn percent(a: u64, b: u64) -> String {
    let p = 100.0 * a as f64 / b.max(1) as f64;
    if p > 0.0 && p < 0.95 || p > 99.05 && p < 100.0 { format!("{:.1}%", p.clamp(0.1, 99.9)) } else { format!("{p:.0}%") }
}

impl App {
    /// change the chosen player's range
    pub fn edit_range(&mut self, f: impl FnOnce(&mut Range, Boards)) {
        let b = self.calc.boards();
        let p = &mut self.calc.players[self.calc.sel_p];
        if p.mode == Mode::Range {
            f(&mut p.range, b);
            self.rg.error.clear();
            self.changed();
        }
    }

    /// a stroke over the grid
    pub fn paint(&mut self, from: usize, to: usize, on: bool) {
        // the best hands come first on screen
        let bit = between(from, to).fold(0, |m, s| m | 1u128 << (99 - s));
        let street = self.rg.street;
        self.edit_range(|r, _| {
            let m = r.painted(street);
            r.paint(street, if on { m | bit } else { m & !bit });
        });
    }

    pub fn paint_all(&mut self, on: bool) {
        let street = self.rg.street;
        self.edit_range(|r, _| r.paint(street, if on { plo5::ALL_CELLS } else { 0 }));
    }

    pub fn type_range(&mut self, text: &str) {
        let b = self.calc.boards();
        let p = &mut self.calc.players[self.calc.sel_p];
        if p.mode != Mode::Range {
            return;
        }
        match p.range.parse(text, b) {
            Ok(r) => {
                p.range = r;
                self.rg.error.clear();
                self.changed();
            }
            Err(e) => {
                self.rg.error = e;
                self.sync_range_view();
            }
        }
    }

    pub fn show_street(&mut self, street: usize) {
        self.rg.street = street;
        self.sync_range_view();
        self.pump_range();
    }

    pub fn deal_samples(&mut self) {
        self.rg.seed += 1;
        self.pump_range();
        self.sync_range_view();
    }

    /// the grid of a street; the one of the board's street also counts hand
    /// types and deals some hands
    fn grid_question(&self, street: usize) -> Option<String> {
        let b = self.calc.boards();
        let me = self.calc.sel_p;
        let p = &self.calc.players[me];
        if p.mode != Mode::Range || p.range.problem(b).is_some_and(|_| self.reads_wrong()) || p.range.needs_table(street.min(b.street)) && !self.ranks_loaded {
            return None;
        }
        let others = self.calc.players.iter().enumerate().filter(|&(i, x)| i != me && x.mode == Mode::Hand).map(|(_, x)| calc::cards_str(&x.cards)).collect::<String>();
        let mut q = format!(
            "range={}&board={}&board2={}&double={}&dead={}{others}&street={}&runouts={}",
            enc(&p.range.spec(b)),
            if b.street > 0 { self.calc.board_str() } else { String::new() },
            if b.street > 0 { self.calc.board2_str() } else { String::new() },
            u8::from(self.calc.dbl && b.street > 0),
            calc::cards_str(&self.calc.dead),
            self.street_cards(street),
            self.runouts(),
        );
        if street == b.street {
            let types: Vec<&str> = if street == 0 { vec![] } else { self.shown_types().into_iter().map(|t| t.0).collect() };
            q += &format!("&types={}&hands=6&seed={}", enc(&types.join(";")), 1 + self.rg.seed);
        } else {
            q += "&hands=0&seed=1";
        }
        Some(q)
    }

    /// two boards may be on different streets: count the cards both have
    fn street_cards(&self, street: usize) -> usize {
        if street == 0 {
            return 0;
        }
        let n = self.calc.board_str().len() / 2;
        let n = if self.calc.dbl { n.min(self.calc.board2_str().len() / 2) } else { n };
        (street + 2).min(n)
    }

    /// is there a hand type that cannot be read? An empty range can still
    /// be shown.
    fn reads_wrong(&self) -> bool {
        use plo5::handtypes::{HandExpr, Scope};
        let r = &self.calc.players[self.calc.sel_p].range;
        HandExpr::parse(&r.start, Scope::Start).is_err() || r.streets.iter().take(self.calc.boards().street).any(|s| HandExpr::parse(&s.made, Scope::Board).is_err())
    }

    /// the types with a bar: those chosen, or all
    fn shown_types(&self) -> Vec<(&'static str, &'static str)> {
        let b = self.calc.boards();
        let made = b.street.checked_sub(1).map_or("", |k| self.calc.players[self.calc.sel_p].range.streets[k].made.as_str());
        let all = if b.street == 3 { RIVER_TYPES } else { TYPES };
        let chosen: Vec<_> = all.into_iter().filter(|t| calc::has_term(made, t.0)).collect();
        if chosen.is_empty() { all.to_vec() } else { chosen }
    }

    /// ask for what the screen shows and has not got; one at a time, so
    /// painting never leaves a queue behind
    pub fn pump_range(&mut self) {
        if self.rg.busy.is_some() || self.state.settings.view != 4 || self.rank_job.is_some() {
            return;
        }
        let now = self.calc.boards().street;
        let have = |a: &Answer, q: &str| a.as_ref().is_some_and(|(k, _)| k == q);
        let grid = self.grid_question(self.rg.street).filter(|q| !have(&self.rg.grid, q)).map(|q| (true, q));
        let board = || self.grid_question(now).filter(|q| self.rg.street != now && !have(&self.rg.board, q)).map(|q| (false, q));
        let Some((is_grid, query)) = grid.or_else(board) else { return };
        self.rg.busy = Some(query.clone());
        let key = query.clone();
        self.host.call(
            "/api/rangegrid",
            query,
            None,
            Box::new(move |reply| {
                on_ui(move |app| {
                    app.rg.busy = None;
                    let slot = if is_grid { &mut app.rg.grid } else { &mut app.rg.board };
                    match reply {
                        Reply::Ok(v) => *slot = Some((key, Ok(v))),
                        Reply::Failed(e) => *slot = Some((key, Err(e))),
                        // something more urgent came up
                        Reply::Cancelled => {}
                    }
                    app.pump_range();
                    app.sync_range_view();
                })
            }),
        );
    }

    pub fn sync_range_view(&mut self) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let b = self.calc.boards();
        self.rg.street = self.rg.street.min(b.street);
        let (now, shown) = (b.street, self.rg.street);
        let me = self.calc.sel_p;
        let p = &self.calc.players[me];
        let r = &p.range;
        let is_range = p.mode == Mode::Range;
        d.set_rg_streets(now as i32 + 1);
        d.set_rg_street(shown as i32);
        d.set_rg_board_street(now as i32);
        d.set_rg_text(if is_range { r.spec(b).into() } else { SharedString::new() });
        d.set_rg_busy(self.rg.busy.is_some());

        // ---- the squares: the paint at once, the counts when they are in
        let paint = if is_range { r.painted(shown) } else { plo5::ALL_CELLS };
        let grid = self.rg.grid.as_ref().filter(|_| is_range).and_then(|(_, a)| a.as_ref().ok());
        let of = |v: Option<&Value>, k: &str, i: usize| v.and_then(|v| v[k][i].as_f64()).unwrap_or(0.0);
        let parts: Vec<f64> = (0..100).map(|i| of(grid, "in", 99 - i) / of(grid, "all", 99 - i).max(1.0)).collect();
        let cells = parts.iter().enumerate().map(|(i, &x)| RangeCell {
            label: format!("{}", 100 - i).into(),
            on: paint >> (99 - i) & 1 == 1,
            h: x as f32,
            pct: if grid.is_none() { "".into() } else if x > 0.0 && x < 0.005 { "<1%".into() } else { format!("{:.0}%", x * 100.0).into() },
        });
        put(&self.m_rg, cells.collect());
        let street = ["before the flop", "on this flop", "on this turn", "on this river"][shown];
        d.set_rg_caption(format!("Each square is 1% of hands, ranked {street}. Filled: the part in the range.").into());

        // ---- counts
        let err = if !self.rg.error.is_empty() {
            self.rg.error.clone()
        } else if !is_range {
            String::new()
        } else if r.needs_table(shown) && !self.ranks_loaded {
            "Hands before the flop are ranked by a table. Build it once in Settings, in about a minute.".into()
        } else if let Some(e) = r.problem(b) {
            format!("{}.", capital(e.trim_end_matches('.')))
        } else {
            self.rg.grid.as_ref().and_then(|(_, a)| a.as_ref().err().cloned()).unwrap_or_default()
        };
        d.set_rg_err(err.into());
        let v = if shown == now { grid } else { self.rg.board.as_ref().filter(|_| is_range).and_then(|(_, a)| a.as_ref().ok()) };
        let (inside, all, dealt) = v.map_or((0, 0, 0), |v| (sum(v, "in"), sum(v, "all"), v["dealt"].as_u64().unwrap_or(0)));
        d.set_rg_foot(if v.is_some() { format!("{} combos, {} of hands. Click or drag to paint, or type above.", fmt_int(inside), percent(inside, all)) } else { String::new() }.into());
        d.set_rg_pre_combos(if v.is_some() { format!("{} combos", fmt_int(dealt)) } else { String::new() }.into());
        d.set_rg_combos(if v.is_some() { format!("{} of them, {} combos", percent(inside, dealt), fmt_int(inside)) } else { String::new() }.into());

        // ---- what the buttons say
        d.set_rg_pre_lo(r.pre.lo as i32);
        d.set_rg_pre_hi(r.pre.hi as i32);
        d.set_rg_pre_own(!r.pre_cells.all() || !r.pre.is_top(&[100, 50, 40, 30, 20, 10]));
        d.set_rg_start(r.start.clone().into());
        let s = &r.streets[now.max(1) - 1];
        d.set_rg_lo(s.band.lo as i32);
        d.set_rg_hi(s.band.hi as i32);
        d.set_rg_own(!s.band.is_top(&[100, 80, 60, 40, 20]));
        d.set_rg_made(s.made.clone().into());

        // ---- hand types and samples
        let shown_types = self.shown_types();
        let counts: Vec<u64> = v.and_then(|v| v["types"].as_array()).into_iter().flatten().filter_map(Value::as_u64).collect();
        let mut bars: Vec<TypeBar> = Vec::new();
        if counts.len() == shown_types.len() {
            let bar = |name: &str, n: u64| TypeBar { name: name.into(), h: n as f32 / inside.max(1) as f32, count: fmt_int(n).into(), pct: percent(n, inside).into() };
            bars.extend(shown_types.iter().zip(&counts).map(|(t, &n)| bar(t.1, n)));
            if (2..TYPES.len()).contains(&bars.len()) {
                bars.push(bar(if bars.len() == 2 { "Both" } else { "More than one" }, v.map_or(0, |v| v["several"].as_u64().unwrap_or(0))));
            }
        }
        d.set_rg_bars(rows_of(bars.into_iter()));
        let ctx = (b.single > 0 && now > 0).then(|| plo5::handtypes::BoardCtx::new(&self.board_ids()));
        let samples = v.and_then(|v| v["sample"].as_array()).into_iter().flatten().filter_map(|h| {
            let mut h: [u8; 5] = cards_of(h).try_into().ok()?;
            h.sort_unstable_by(|a, b| b.cmp(a));
            Some(Sample { cards: rows_of(h.iter().map(|&c| c as i32)), name: plo5::handtypes::describe(&h, ctx.as_ref()).into() })
        });
        d.set_rg_samples(rows_of(samples));
        self.sync_ranges();
    }

    pub fn board_ids(&self) -> Vec<usize> {
        self.calc.board.iter().flatten().map(|&c| c as usize).collect()
    }

    /* ---------------- saved ranges ---------------- */

    fn all_ranges(&self) -> Vec<SavedRange> {
        self.state.ranges.iter().cloned().chain(examples()).collect()
    }

    pub fn sync_ranges(&self) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let mine = self.state.ranges.len();
        let p = &self.calc.players[self.calc.sel_p];
        let items = self.all_ranges().into_iter().enumerate().map(|(i, r)| RangeItem {
            name: r.name.into(),
            what: r.range.label(Boards::ALL).into(),
            example: i >= mine,
            current: p.mode == Mode::Range && p.range == r.range,
        });
        d.set_ranges(rows_of(items));
        d.set_ranges_player(self.calc.sel_p as i32);
        d.set_ranges_current(if p.mode == Mode::Range { p.range.label(Boards::ALL) } else { "no range yet; use one of these".into() }.into());
    }

    pub fn save_range(&mut self, name: &str) {
        let name: String = name.trim().chars().filter(|c| !c.is_control()).take(60).collect();
        let p = &self.calc.players[self.calc.sel_p];
        if name.is_empty() || p.mode != Mode::Range {
            return;
        }
        let r = SavedRange { name: name.clone(), range: p.range.clone() };
        let same = self.state.ranges.iter().position(|x| x.name.to_lowercase() == name.to_lowercase());
        match same {
            Some(i) => self.state.ranges[i] = r,
            None => self.state.ranges.push(r),
        }
        self.state.ranges.sort_by_key(|r| r.name.to_lowercase());
        self.persist();
        self.sync_ranges();
        self.toast(format!("{} “{name}”", if same.is_some() { "Updated" } else { "Saved" }), 1);
    }

    pub fn use_range(&mut self, i: usize) {
        let Some(r) = self.all_ranges().into_iter().nth(i) else { return };
        let p = self.calc.sel_p;
        if self.calc.players[p].mode != Mode::Range {
            self.calc.set_mode(p, Mode::Range);
        }
        self.calc.players[p].range = r.range;
        self.rg.error.clear();
        let ui = self.ui();
        ui.global::<Data>().set_ranges_open(false);
        ui.invoke_refocus();
        self.changed();
    }

    pub fn delete_range(&mut self, i: usize) {
        if i < self.state.ranges.len() {
            let r = self.state.ranges.remove(i);
            self.persist();
            self.sync_ranges();
            self.toast(format!("Deleted “{}”", r.name), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plo5::handtypes::{HandExpr, Scope};

    #[test]
    fn examples_and_buttons_are_readable() {
        for r in examples() {
            assert_eq!(r.range.problem(Boards::ALL), None, "{}", r.name);
        }
        for t in TYPES.into_iter().chain(RIVER_TYPES) {
            assert!(HandExpr::parse(t.0, Scope::Board).unwrap().is_some());
        }
    }

    #[test]
    fn strokes_have_no_gaps() {
        assert_eq!(between(3, 7).collect::<Vec<_>>(), [3, 4, 5, 6, 7]);
        assert_eq!(between(20, 0).collect::<Vec<_>>(), [20, 10, 0]);
        assert_eq!(between(0, 23).collect::<Vec<_>>(), [0, 11, 12, 23]);
        assert_eq!(between(99, 99).collect::<Vec<_>>(), [99]);
    }

    #[test]
    fn small_parts_do_not_round_away() {
        assert_eq!((percent(0, 10), percent(1, 1000), percent(37, 100), percent(9999, 10000), percent(5, 5)), ("0%".into(), "0.1%".into(), "37%".into(), "99.9%".into(), "100%".into()));
    }
}
