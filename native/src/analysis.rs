//! The analysis window: what the next card does to a player's equity, and
//! how each player's equity is spread over the hands they can hold.

use serde_json::Value;
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};

use crate::calc::{self, Mode};
use crate::engine_host::Reply;
use crate::{cards_of, f64s, on_ui, rgb, App, Curve, Data, NextCell, PLAYER_COLORS};

/// size of the graph; the same as Data.plot-w / plot-h
const PLOT: (f64, f64) = (560.0, 260.0);
/// colours of the next-card map: worse, no change, better. Not red and
/// green, which many people cannot tell apart.
const POLES: [u32; 3] = [0xd9534f, 0x2a3530, 0x338ced];

#[derive(Default)]
pub struct Analysis {
    /// newest request; older replies are dropped
    token: u64,
    busy: bool,
    progress: f32,
    error: String,
    /// last answers with the request that gave them
    next: Option<(String, Value)>,
    graph: Option<(String, Value)>,
}

/// colour for a change of `t` (-1..1 of the scale), and a readable ink
fn shade(t: f64) -> (Color, Color) {
    let to = if t < 0.0 { POLES[0] } else { POLES[2] };
    let k = t.abs().min(1.0).powf(0.8);
    let ch = |c: u32, s: u32| ((c >> s) & 0xFF) as f64;
    let mix = |s: u32| ch(POLES[1], s) + (ch(to, s) - ch(POLES[1], s)) * k;
    let (r, g, b) = (mix(16), mix(8), mix(0));
    let lin = |v: f64| if v <= 10.0 { v / 255.0 / 12.92 } else { ((v / 255.0 + 0.055) / 1.055).powf(2.4) };
    let y = 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
    // the ink with the higher contrast: near-white or near-black
    let ink = if 1.0 / (y + 0.05) > (y + 0.05) / 0.055 { 0xf2f6f3 } else { 0x050d09 };
    (Color::from_rgb_u8(r as u8, g as u8, b as u8), rgb(ink))
}

/// a scale that covers `max` in steps of 5 points
fn scale_for(max: f64) -> f64 {
    (max / 5.0).ceil().max(1.0) * 5.0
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
    /// open the window on a tab and get what it needs
    pub fn analyse(&mut self, tab: i32) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        d.set_an_tab(tab.clamp(0, 2));
        d.set_an_open(true);
        d.set_an_player(d.get_an_player().clamp(0, self.calc.players.len() as i32 - 1));
        self.analysis.error.clear();
        if let Some((endpoint, query)) = self.analysis_request(tab) {
            let have = if tab == 1 { &self.analysis.next } else { &self.analysis.graph };
            if have.as_ref().is_none_or(|(k, _)| *k != query) {
                self.request_analysis(tab, endpoint, query);
            }
        }
        self.sync_analysis();
    }

    /// what to ask the engine for on this tab, or None if nothing
    fn analysis_request(&self, tab: i32) -> Option<(&'static str, String)> {
        if self.calc.validate(self.ranks_loaded).is_some() {
            return None;
        }
        let table = format!("{}&runouts={}&seed=2718281", self.calc.table_query(), self.runouts());
        match tab {
            1 if matches!(self.calc.boards().single, 3 | 4) => {
                Some(("/api/nextcard", format!("{table}&trials={}", self.preset().0.max(2_000_000))))
            }
            2 => Some(("/api/distribution", format!("{table}&hands=500&trials=3000"))),
            _ => None,
        }
    }

    fn request_analysis(&mut self, tab: i32, endpoint: &str, query: String) {
        self.analysis.token += 1;
        self.analysis.busy = true;
        self.analysis.progress = 0.0;
        let tok = self.analysis.token;
        let key = query.clone();
        self.host.call(
            endpoint,
            query,
            Some(Box::new(move |_, a, b| {
                on_ui(move |app| {
                    if app.analysis.token == tok && app.analysis.busy {
                        app.analysis.progress = a as f32 / b.max(1) as f32;
                        app.sync_analysis();
                    }
                })
            })),
            Box::new(move |reply| {
                on_ui(move |app| {
                    if app.analysis.token != tok {
                        return;
                    }
                    let a = &mut app.analysis;
                    a.busy = false;
                    match reply {
                        Reply::Ok(v) if tab == 1 => a.next = Some((key, v)),
                        Reply::Ok(v) => a.graph = Some((key, v)),
                        Reply::Failed(e) => a.error = e,
                        Reply::Cancelled => a.error = "Cancelled.".into(),
                    }
                    app.sync_analysis();
                })
            }),
        );
    }

    pub fn sync_analysis(&self) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let tab = d.get_an_tab();
        let a = &self.analysis;
        let want = self.analysis_request(tab);
        let have = if tab == 1 { &a.next } else { &a.graph };
        let data = have.as_ref().filter(|(k, _)| want.as_ref().is_some_and(|w| w.1 == *k)).map(|(_, v)| v);
        let (nb, dbl) = (self.calc.boards().single, self.calc.dbl);
        let msg = match tab {
            _ if !a.error.is_empty() => a.error.clone(),
            0 if d.get_has_result() => String::new(),
            0 if self.run.calculating => "Calculating…".into(),
            0 => "Run a calculation first.".into(),
            1 if dbl => "The next-card map works on a single board.".into(),
            1 if nb == 5 => "The board is complete: there is no next card.".into(),
            1 if nb < 3 => "Deal a flop or a turn to see what the next card does.".into(),
            _ => String::new(),
        };
        let waiting = a.busy && data.is_none() && msg.is_empty() && tab != 0;
        d.set_an_busy(waiting);
        d.set_an_progress(a.progress);
        // while a new answer is on its way, do not show an old one
        d.set_an_msg(if waiting { " ".into() } else { msg.into() });
        match (tab, data) {
            (1, Some(v)) => self.show_next(v),
            (2, Some(v)) => self.show_graph(v),
            _ => {}
        }
    }

    fn show_next(&self, v: &Value) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let p = d.get_an_player().max(0) as usize;
        let mut eq = [None::<f64>; 52];
        for c in v["cards"].as_array().into_iter().flatten() {
            if let (Some(&id), Some(e)) = (cards_of(&c["card"]).first(), f64s(c, "equity").get(p)) {
                eq[id as usize] = Some(*e);
            }
        }
        let known: Vec<f64> = eq.iter().flatten().copied().collect();
        if known.is_empty() {
            return;
        }
        // equity now: the calculator's answer if it is current
        let current = self.run.result.as_ref().filter(|_| self.run.key.is_some() && self.run.key == self.run_key());
        let now = current.and_then(|r| f64s(r, "equity").get(p).copied()).unwrap_or(known.iter().sum::<f64>() / known.len() as f64);
        let scale = scale_for(known.iter().map(|e| (e - now).abs()).fold(0.0, f64::max));
        let cells: Vec<NextCell> = (0..52)
            .map(|i| {
                // laid out like the deck: spades first, aces left
                let card = (12 - i % 13) * 4 + (3 - i / 13);
                let e = eq[card];
                let (fill, ink) = shade((e.unwrap_or(now) - now) / scale);
                NextCell { card: card as i32, out: e.is_none(), eq: e.unwrap_or(0.0) as f32, delta: (e.unwrap_or(now) - now) as f32, fill, ink }
            })
            .collect();
        d.set_next_cells(ModelRc::new(VecModel::from(cells)));
        d.set_next_now(now as f32);
        d.set_next_scale(format!("{scale:.0}").into());
        let by = |f: fn(&f64, &f64) -> std::cmp::Ordering| {
            (0..52).filter_map(|c| eq[c].map(|e| (c, e))).max_by(|a, b| f(&a.1, &b.1)).unwrap_or((0, 0.0))
        };
        let (best, worst) = (by(|a, b| a.total_cmp(b)), by(|a, b| b.total_cmp(a)));
        let better = known.iter().filter(|&&e| e > now + 0.5).count();
        let worse = known.iter().filter(|&&e| e < now - 0.5).count();
        let name = |c: usize| {
            let s = plo5::cards::card_str(c);
            format!("{}{}", s[..1].replace('T', "10"), ["♣", "♦", "♥", "♠"][c & 3])
        };
        d.set_next_summary(
            format!(
                "Best {} ({:.1}%), worst {} ({:.1}%). Of {} cards, {better} help P{} and {worse} hurt.",
                name(best.0),
                best.1,
                name(worst.0),
                worst.1,
                known.len(),
                p + 1
            )
            .into(),
        );
    }

    fn show_graph(&self, v: &Value) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let rows: Vec<(Vec<f64>, Vec<f64>, f64)> =
            v["players"].as_array().into_iter().flatten().map(|r| (f64s(r, "curve"), f64s(r, "shares"), r["mean"].as_f64().unwrap_or(0.0))).collect();
        let ends: Vec<f64> = rows.iter().map(|r| (100.0 - r.0.last().copied().unwrap_or(0.0)) / 100.0 * PLOT.1).collect();
        let labels = spread(&ends, 14.0, PLOT.1);
        let b = self.calc.boards();
        let curves: Vec<Curve> = rows
            .iter()
            .zip(&self.calc.players)
            .enumerate()
            .map(|(i, ((vals, shares, mean), p))| Curve {
                who: format!("P{}", i + 1).into(),
                what: calc::player_label(p, b).into(),
                color: rgb(PLAYER_COLORS[i % 6]),
                path: curve_path(vals).into(),
                label_y: labels[i] as f32,
                mean: *mean as f32,
                vals: ModelRc::new(VecModel::from(vals.iter().map(|&x| x as f32).collect::<Vec<_>>())),
                shares: ModelRc::new(VecModel::from(
                    shares
                        .iter()
                        // one known hand has one equity, not a spread
                        .map(|&x| SharedString::from(if p.mode == Mode::Hand && x < 50.0 { "–".to_string() } else { format!("{x:.0}%") }))
                        .collect::<Vec<_>>(),
                )),
            })
            .collect();
        d.set_curves(ModelRc::new(VecModel::from(curves)));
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
        // better is blue, worse is red, no change is neutral
        assert_eq!(shade(1.0).0, rgb(POLES[2]));
        assert_eq!(shade(-1.0).0, rgb(POLES[0]));
        assert_eq!(shade(0.0).0, rgb(POLES[1]));
    }
}
