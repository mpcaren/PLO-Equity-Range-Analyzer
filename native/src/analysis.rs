//! What the next card does to everyone's equity (on the sheet of cards),
//! both cards to come, and how each player's equity is spread over the
//! hands they can hold.

use std::rc::Rc;

use serde_json::Value;
use slint::{ComponentHandle, Model, SharedString, VecModel};

use crate::calc::{self, Mode};
use crate::engine_host::Reply;
use crate::{cards_of, f64s, mix, on_ui, rgb, rows_of, App, Curve, Data, GroupRow, RunCell, Seg, SheetCell, PLAYER_COLORS};

/// size of the graph; the same as Data.plot-w / plot-h
const PLOT: (f64, f64) = (560.0, 260.0);
const RANKS: &str = "23456789TJQKA";

/// one of the slower questions, asked once a result is there
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    Next,
    Runouts,
    Graph,
}

#[derive(Default)]
pub struct Analysis {
    busy: Option<(Ask, String)>,
    progress: f32,
    /// last answers, with the request that gave them
    done: [Option<(String, Result<Value, String>)>; 3],
}

/// Poker Solver's colours: none of the pot, half, all of it
fn heat(eq: f64) -> u32 {
    if eq < 50.0 { mix(0xf08a7c, 0xf4d06f, eq / 50.0) } else { mix(0xf4d06f, 0x6fcb9a, (eq - 50.0) / 50.0) }
}

/// worse, no change, better: orange to blue, which most people can tell
/// apart
fn lean(t: f64) -> u32 {
    mix(0xc9d6d0, if t < 0.0 { 0xef9a5a } else { 0x7fb2f2 }, t.abs())
}

/// a scale that covers `max` in steps of 5 points
fn scale_for(max: f64) -> f64 {
    (max / 5.0).ceil().max(1.0) * 5.0
}

/// player p's equity by card, from an answer of /api/nextcard
pub fn by_card(v: &Value, p: usize) -> [Option<f64>; 52] {
    let mut eq = [None; 52];
    for c in v["cards"].as_array().into_iter().flatten() {
        if let (Some(&id), Some(e)) = (cards_of(&c["card"]).first(), f64s(c, "equity").get(p)) {
            eq[id as usize] = Some(*e);
        }
    }
    eq
}

/// the squares of the sheet, spades first and aces left. With `now` they
/// show the change from it.
pub fn sheet(eq: &[Option<f64>; 52], now: Option<f64>) -> Vec<SheetCell> {
    let scale = now.map(|n| scale_for(eq.iter().flatten().map(|e| (e - n).abs()).fold(0.0, f64::max)));
    (0..52)
        .map(|i| {
            let card = (12 - i % 13) * 4 + (3 - i / 13);
            let blank = SheetCell { card: card as i32, out: true, ..Default::default() };
            let Some(e) = eq[card] else { return blank };
            let (at, h, num, fill) = match (now, scale) {
                (Some(n), Some(s)) => {
                    let t = (e - n) / s;
                    // up from the middle, or down
                    let h = t.abs() / 2.0;
                    (if t < 0.0 { 0.5 - h } else { 0.5 }, h, format!("{:+.0}", e - n).replace('-', "−"), lean(t))
                }
                _ => (0.0, e / 100.0, format!("{e:.0}"), heat(e)),
            };
            let num = if num == "+0" || num == "−0" { "0".into() } else { num };
            SheetCell { out: false, has: true, at: at as f32, h: h as f32, num: num.into(), fill: rgb(fill), ..blank }
        })
        .collect()
}

pub struct Group {
    pub name: String,
    pub cards: Vec<usize>,
}

/// The cards that can come, by what they do: pair the board, make a flush
/// possible, and the rest by rank.
pub fn groups(open: &[usize], board: &[u8]) -> Vec<Group> {
    let on = |f: &dyn Fn(u8) -> bool| board.iter().filter(|&&c| f(c)).count();
    let suited = |c: usize| on(&|b| b as usize % 4 == c % 4);
    let mut left = open.to_vec();
    let mut take = |f: &dyn Fn(usize) -> bool| -> Vec<usize> {
        let (a, b) = left.iter().partition(|&&c| f(c));
        left = b;
        a
    };
    let pairs = take(&|c| on(&|b| b as usize / 4 == c / 4) > 0);
    let more = take(&|c| suited(c) >= 3);
    let flush = take(&|c| suited(c) == 2);
    let mut v = vec![
        Group { name: "All cards".into(), cards: open.to_vec() },
        Group { name: "Makes a flush possible".into(), cards: flush },
        Group { name: "One more of the flush suit".into(), cards: more },
    ];
    for (lo, hi) in [(11, 12), (8, 10), (5, 7), (0, 4)] {
        let cards = take(&|c| (lo..=hi).contains(&(c / 4)));
        let ranks: Vec<&str> = (lo..=hi).rev().filter(|r| cards.iter().any(|c| c / 4 == *r)).map(|r| &RANKS[r..r + 1]).collect();
        let name = match &ranks[..] {
            ["A", "K"] => "Ace or king".into(),
            [] => String::new(),
            [r] => format!("Another {r}"),
            [a @ .., z] => format!("{} or {z}", a.join(", ")),
        };
        v.push(Group { name, cards });
    }
    v.push(Group { name: "Pairs the board".into(), cards: pairs });
    v.retain(|g| !g.cards.is_empty());
    v
}

fn average(eq: &[Option<f64>; 52], cards: &[usize]) -> f64 {
    let v: Vec<f64> = cards.iter().filter_map(|&c| eq[c]).collect();
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

/// the best and the worst card for a player, with the equity after it
pub fn best_and_worst(eq: &[Option<f64>; 52]) -> Option<[(usize, f64); 2]> {
    let mut v: Vec<(usize, f64)> = eq.iter().enumerate().filter_map(|(c, e)| e.map(|e| (c, e))).collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    Some([*v.first()?, *v.last()?])
}

/// y positions for labels that want to sit at `want`, at least `gap` apart
fn spread(want: &[f64], gap: f64, height: f64) -> Vec<f64> {
    let mut ix: Vec<usize> = (0..want.len()).collect();
    ix.sort_by(|&a, &b| want[a].total_cmp(&want[b]));
    let mut y = want.to_vec();
    for w in 1..ix.len() {
        y[ix[w]] = y[ix[w]].max(y[ix[w - 1]] + gap);
    }
    // push back up from the bottom edge
    let mut limit = height;
    for &i in ix.iter().rev() {
        y[i] = y[i].min(limit);
        limit = y[i] - gap;
    }
    y
}

fn curve_path(vals: &[f64]) -> String {
    let n = vals.len().max(2) - 1;
    vals.iter()
        .enumerate()
        .map(|(i, v)| format!("{}{:.1} {:.1}", if i == 0 { "M" } else { "L" }, i as f64 / n as f64 * PLOT.0, (100.0 - v) / 100.0 * PLOT.1))
        .collect::<Vec<_>>()
        .join(" ")
}

impl App {
    /// is the result about the table as it is?
    fn current(&self) -> Option<&Value> {
        self.run.result.as_ref().filter(|_| self.run.key.is_some() && self.run.key == self.run_key())
    }

    /// what to ask the engine for, or None if it does not apply
    fn question(&self, ask: Ask) -> Option<(&'static str, String)> {
        self.current()?;
        let nb = self.calc.boards().single;
        let table = format!("{}&runouts={}&seed=2718281", self.calc.table_query(), self.runouts());
        match ask {
            Ask::Next if matches!(nb, 3 | 4) => Some(("/api/nextcard", format!("{table}&trials={}", self.preset().0.max(2_000_000)))),
            Ask::Runouts if nb == 3 => Some(("/api/runouts", format!("{table}&trials={}", self.preset().0.max(2_000_000)))),
            Ask::Graph => Some(("/api/distribution", format!("{table}&hands=500&trials=3000"))),
            _ => None,
        }
    }

    fn answer(&self, ask: Ask) -> Option<&Result<Value, String>> {
        let (_, q) = self.question(ask)?;
        self.analysis.done[ask as usize].as_ref().filter(|(k, _)| *k == q).map(|(_, v)| v)
    }

    /// a new calculation must not wait for answers about the old table
    pub fn drop_analysis(&mut self) {
        if self.analysis.busy.take().is_some() && self.rank_job.is_none() {
            self.host.cancel_all();
        }
    }

    /// ask the next open question that shows on screen
    pub fn pump_analysis(&mut self) {
        if self.analysis.busy.is_some() || self.run.calculating || self.rank_job.is_some() || self.state.settings.view != 0 {
            return;
        }
        let ui = self.ui();
        let d = ui.global::<Data>();
        let shown = [(Ask::Runouts, d.get_map_mode() == 2), (Ask::Graph, d.get_tab() == 1), (Ask::Next, true)];
        let Some((ask, (endpoint, query))) =
            shown.iter().filter(|s| s.1 && self.answer(s.0).is_none()).find_map(|s| Some((s.0, self.question(s.0)?)))
        else {
            return;
        };
        self.analysis.busy = Some((ask, query.clone()));
        self.analysis.progress = 0.0;
        let (key, key2) = (query.clone(), query.clone());
        self.host.call(
            endpoint,
            query,
            Some(Box::new(move |_, a, b| {
                let key = key.clone();
                on_ui(move |app| {
                    if app.analysis.busy.as_ref().is_some_and(|x| x.1 == key) {
                        app.analysis.progress = a as f32 / b.max(1) as f32;
                        app.sync_analysis();
                    }
                })
            })),
            Box::new(move |reply| {
                on_ui(move |app| {
                    if app.analysis.busy.as_ref().is_some_and(|x| x.1 == key2) {
                        app.analysis.busy = None;
                    }
                    match reply {
                        Reply::Ok(v) => app.analysis.done[ask as usize] = Some((key2, Ok(v))),
                        Reply::Failed(e) => app.analysis.done[ask as usize] = Some((key2, Err(e))),
                        Reply::Cancelled => {}
                    }
                    app.sync_analysis();
                    app.pump_analysis();
                })
            }),
        );
        self.sync_analysis();
    }

    pub fn sync_analysis(&self) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let boards = self.calc.boards();
        let p = self.calc.sel_p;
        let busy = self.analysis.busy.as_ref().map(|b| b.0);
        d.set_map_rivers(boards.single == 3);
        if d.get_map_mode() == 2 && boards.single != 3 {
            d.set_map_mode(0);
        }
        d.set_map_busy(matches!(busy, Some(Ask::Next | Ask::Runouts)));

        // ---- the sheet
        let next = self.answer(Ask::Next).and_then(|a| a.as_ref().ok());
        let mode = d.get_map_mode();
        match next {
            Some(v) => {
                let eq = by_card(v, p);
                let open: Vec<usize> = (0..52).filter(|&c| eq[c].is_some()).collect();
                let now = self.current().and_then(|r| f64s(r, "equity").get(p).copied()).unwrap_or_else(|| average(&eq, &open));
                put(&self.m_cells, sheet(&eq, (mode == 1).then_some(now)));
                let caption = match mode {
                    1 => format!("Up and blue: P{0} gains if this card comes. Down and orange: P{0} loses. It is {now:.1}% now.", p + 1),
                    2 if self.answer(Ask::Runouts).is_none() => format!("Playing out every turn and river, {:.0}%", self.analysis.progress * 100.0),
                    2 => format!("P{}'s equity if these two ranks come: in one suit above the diagonal, in two below.", p + 1),
                    _ => format!("Height and colour: P{}'s equity if this card comes. It is {now:.1}% now. Click a card to deal it.", p + 1),
                };
                d.set_map_caption(caption.into());
                self.show_groups(v, &open);
            }
            None => put(&self.m_cells, (0..52).map(|i| SheetCell { card: (12 - i % 13) * 4 + (3 - i / 13), ..Default::default() }).collect()),
        }
        d.set_map_on(next.is_some());
        if mode == 2 {
            self.show_runouts();
        }

        // ---- the graph
        let graph = self.answer(Ask::Graph);
        d.set_graph_busy(graph.is_none() && self.question(Ask::Graph).is_some());
        d.set_graph_progress(if busy == Some(Ask::Graph) { self.analysis.progress } else { 0.0 });
        d.set_graph_msg(
            match graph {
                Some(Err(e)) => e.clone(),
                None if self.current().is_none() => "Shows after a calculation: how much of each player's range is strong here, and how much is weak.".into(),
                _ => String::new(),
            }
            .into(),
        );
        if let Some(Ok(v)) = graph {
            self.show_graph(v);
        }
    }

    fn show_groups(&self, v: &Value, open: &[usize]) {
        let board: Vec<u8> = self.calc.board.iter().flatten().copied().collect();
        let eqs: Vec<_> = (0..self.calc.players.len()).map(|p| by_card(v, p)).collect();
        let rows = groups(open, &board).into_iter().map(|g| {
            let avg: Vec<f64> = eqs.iter().map(|e| average(e, &g.cards)).collect();
            let mut x = 0.0;
            let segs = avg.iter().enumerate().map(|(i, &e)| {
                x += e;
                Seg { x: (x - e) as f32, w: e as f32, color: rgb(PLAYER_COLORS[i % 6]) }
            });
            GroupRow {
                name: g.name.into(),
                n: g.cards.len() as i32,
                segs: rows_of(segs),
                vals: rows_of(avg.iter().map(|e| SharedString::from(format!("{e:.0}%")))),
            }
        });
        self.ui().global::<Data>().set_groups(rows_of(rows));
    }

    fn show_runouts(&self) {
        let p = self.calc.sel_p;
        let v = self.answer(Ask::Runouts).and_then(|a| a.as_ref().ok());
        let cells = (0..169).map(|i| {
            // aces first; the engine's table starts at the deuces
            let (a, b) = (12 - i / 13, 12 - i % 13);
            let (hi, lo) = (a.max(b), a.min(b));
            let label = format!("{}{}{}", &RANKS[hi..hi + 1], &RANKS[lo..lo + 1], if a > b { "s" } else { "" });
            let e = v.and_then(|v| v["cells"][13 * a + b][p].as_f64());
            RunCell {
                label: label.into(),
                has: e.is_some(),
                h: e.unwrap_or(0.0) as f32 / 100.0,
                num: e.map_or(String::new(), |e| format!("{e:.0}")).into(),
                fill: rgb(heat(e.unwrap_or(0.0))),
            }
        });
        self.ui().global::<Data>().set_run_cells(rows_of(cells));
    }

    fn show_graph(&self, v: &Value) {
        let rows: Vec<(Vec<f64>, Vec<f64>, f64)> =
            v["players"].as_array().into_iter().flatten().map(|r| (f64s(r, "curve"), f64s(r, "shares"), r["mean"].as_f64().unwrap_or(0.0))).collect();
        let ends: Vec<f64> = rows.iter().map(|r| (100.0 - r.0.last().copied().unwrap_or(0.0)) / 100.0 * PLOT.1).collect();
        let labels = spread(&ends, 18.0, PLOT.1);
        let b = self.calc.boards();
        let curves = rows.iter().zip(&self.calc.players).enumerate().map(|(i, ((vals, shares, mean), p))| Curve {
            who: format!("P{}", i + 1).into(),
            what: calc::player_label(p, b).into(),
            color: rgb(PLAYER_COLORS[i % 6]),
            path: curve_path(vals).into(),
            label_y: (labels[i] / PLOT.1) as f32,
            mean: *mean as f32,
            vals: rows_of(vals.iter().map(|&x| x as f32)),
            // one known hand has one equity, not a spread
            shares: rows_of(shares.iter().map(|&x| SharedString::from(if p.mode == Mode::Hand && x < 50.0 { "–".to_string() } else { format!("{x:.0}%") }))),
        });
        self.ui().global::<Data>().set_curves(rows_of(curves));
    }
}

/// change the rows of a model in place, so that what they show can move
pub fn put<T: Clone + PartialEq + 'static>(m: &Rc<VecModel<T>>, v: Vec<T>) {
    if m.row_count() != v.len() {
        return m.set_vec(v);
    }
    for (i, x) in v.into_iter().enumerate() {
        if m.row_data(i).as_ref() != Some(&x) {
            m.set_row_data(i, x);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_stay_apart_and_inside() {
        for want in [vec![100.0, 100.0, 101.0], vec![255.0, 258.0, 260.0], vec![0.0, 0.0], vec![10.0, 200.0]] {
            let y = spread(&want, 14.0, 260.0);
            let mut s = y.clone();
            s.sort_by(f64::total_cmp);
            assert!(s.windows(2).all(|w| w[1] - w[0] >= 14.0 - 1e-9), "{want:?} -> {y:?}");
            assert!(s[0] >= 0.0 && *s.last().unwrap() <= 260.0, "{want:?} -> {y:?}");
        }
        assert_eq!(spread(&[10.0, 200.0], 14.0, 260.0), [10.0, 200.0]);
    }

    #[test]
    fn scales_and_paths() {
        assert_eq!((scale_for(0.0), scale_for(4.0), scale_for(5.1), scale_for(31.0)), (5.0, 5.0, 10.0, 35.0));
        assert_eq!(curve_path(&[100.0, 50.0, 0.0]), "M0.0 0.0 L280.0 130.0 L560.0 260.0");
        assert_eq!((heat(0.0), heat(50.0), heat(100.0)), (0xf08a7c, 0xf4d06f, 0x6fcb9a));
        assert_eq!((lean(-1.0), lean(0.0), lean(1.0)), (0xef9a5a, 0xc9d6d0, 0x7fb2f2));
    }

    #[test]
    fn squares() {
        let mut eq = [None; 52];
        eq[51] = Some(80.0); // ace of spades: the first square
        eq[0] = Some(40.0); // two of clubs: the last
        let s = sheet(&eq, None);
        assert_eq!((s[0].card, s[0].out, s[0].h, s[0].num.as_str()), (51, false, 0.8, "80"));
        assert_eq!((s[51].card, s[51].num.as_str(), s[1].out), (0, "40", true));
        let s = sheet(&eq, Some(60.0));
        assert_eq!((s[0].at, s[0].h, s[0].num.as_str()), (0.5, 0.5, "+20"));
        assert_eq!((s[51].at, s[51].h, s[51].num.as_str()), (0.0, 0.5, "−20"));
    }

    #[test]
    fn every_card_is_in_one_group() {
        let ids = |s: &str| plo5::cards::parse_cards(s, 52).unwrap();
        let board: Vec<u8> = ids("QhJh4s").iter().map(|&c| c as u8).collect();
        let open: Vec<usize> = (0..52).filter(|c| !ids("QhJh4sAhAdKhTc9c").contains(c)).collect();
        let g = groups(&open, &board);
        let names: Vec<&str> = g.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["All cards", "Makes a flush possible", "Ace or king", "Another T", "9, 8 or 7", "6, 5, 3 or 2", "Pairs the board"]);
        assert_eq!(g[1..].iter().map(|g| g.cards.len()).sum::<usize>(), open.len());
        assert_eq!(g[6].cards.len(), 9);
        let eq: [Option<f64>; 52] = std::array::from_fn(|c| open.contains(&c).then_some(c as f64));
        assert_eq!(best_and_worst(&eq), Some([(51, 51.0), (0, 0.0)]));
        assert_eq!(best_and_worst(&[None; 52]), None);
    }
}
