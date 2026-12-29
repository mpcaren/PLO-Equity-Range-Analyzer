// PLO5 Equity Lab — native desktop app: the Rust PLO5 engine with a Slint
// interface. No browser engine.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod analysis;
mod anim;
mod calc;
mod engine_host;
mod persist;
mod platform;
mod range;
mod rangeview;
mod trainer;
#[cfg(all(test, debug_assertions))]
mod ui_tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use plo5::api::Presets;
use plo5::handtypes::{Scope, HELP};
use serde_json::Value;
use slint::{Color, ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use analysis::{put, Analysis};
use anim::{Anim, Rect, SlotKey};
use calc::{Calc, Mode, Pick, Slot, Zone};
use engine_host::{EngineHost, Reply};
use persist::{Paths, State};
use range::Band;
use rangeview::RangeView;
use trainer::{EqQuiz, SprQuiz, TRAINER_PRE};

slint::include_modules!();

/// P1..P6; the same as Theme.player-colors
const PLAYER_COLORS: [u32; 6] = [0x8dbcf5, 0xffcf5c, 0xf2a08c, 0x73f5d5, 0xcf7bf5, 0x8db34a];
/// Theme.panel, which the hand-type table tints
const PANEL: u32 = 0x0a4539;
/// the event loop ran, but no window appeared
static NO_WINDOW: AtomicBool = AtomicBool::new(false);
const STREETS: [&str; 5] = ["flop", "flop", "flop", "turn", "river"];

fn rgb(c: u32) -> Color {
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// `t` of the way from one colour to another
fn mix(a: u32, b: u32, t: f64) -> u32 {
    let ch = |c: u32, s: u32| ((c >> s) & 0xFF) as f64;
    [16, 8, 0].iter().fold(0, |m, &s| m | ((ch(a, s) + (ch(b, s) - ch(a, s)) * t.clamp(0.0, 1.0)).round() as u32) << s)
}

fn luminance(c: u32) -> f64 {
    let lin = |s: u32| {
        let v = ((c >> s) & 0xFF) as f64 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(16) + 0.7152 * lin(8) + 0.0722 * lin(0)
}

/// how strongly a cell shows that a player makes this more than the others
/// do; kept dark enough for white text
fn stands_out(v: f64, others: f64, color: u32) -> Option<u32> {
    let mut t = if v - others > 1.0 { (0.55 * (v / others.max(0.1)).ln()).min(0.75) } else { 0.0 };
    while t > 0.02 && luminance(mix(PANEL, color, t)) > 0.165 {
        t -= 0.02;
    }
    (t > 0.02).then(|| mix(PANEL, color, t))
}

/// the rows of a list that is replaced whole
fn rows_of<T: Clone + 'static>(v: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v.collect::<Vec<_>>()))
}

fn fmt_int(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn fmt_trials(n: u64) -> String {
    if n >= 1_000_000 && n.is_multiple_of(1_000_000) {
        format!("{}M trials", n / 1_000_000)
    } else if n >= 1_000_000 {
        format!("{:.1}M trials", n as f64 / 1e6)
    } else {
        format!("{}k trials", n / 1000)
    }
}

fn cards_of(v: &Value) -> Vec<u8> {
    v.as_str()
        .and_then(|s| plo5::cards::parse_cards(s, 52))
        .map(|c| c.into_iter().map(|x| x as u8).collect())
        .unwrap_or_default()
}

fn f64s(v: &Value, k: &str) -> Vec<f64> {
    v.get(k).and_then(Value::as_array).map(|a| a.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect()).unwrap_or_default()
}

/// a random seed for the trainers' deals
fn seed() -> u64 {
    plo5::api::fresh_seed()
}

#[derive(Default)]
struct Run {
    result: Option<Value>,
    key: Option<String>,
    snapshot: Vec<(u32, Mode)>,
    calculating: bool,
    /// what the running calculation is of
    running: Option<String>,
    req: u64,
    error: Option<String>,
    progress: Option<(String, u32, u32)>,
}

struct App {
    ui: slint::Weak<AppWindow>,
    calc: Calc,
    host: EngineHost,
    paths: Paths,
    state: State,
    presets: Presets,
    ranks_loaded: bool,
    run: Run,
    auto_timer: Timer,
    save_timer: Timer,
    lookup_timer: Timer,
    pending_rank: Option<usize>,
    busy_board: bool,
    pct_hand: Option<(Vec<u8>, String)>,
    pct_err: String,
    pct_token: u64,
    eq_hand: Option<(Vec<u8>, f64)>,
    eq_err: String,
    eq_busy: bool,
    rank_job: Option<(Instant, u32, u32)>,
    toasts: Vec<(i32, String, i32)>,
    toast_id: i32,
    eq: EqQuiz,
    spr: SprQuiz,
    rg: RangeView,
    // models kept alive so rows update in place (animations keep running)
    m_players: Rc<VecModel<PlayerData>>,
    m_player_cards: HashMap<u32, Rc<VecModel<i32>>>,
    m_board: Rc<VecModel<i32>>,
    m_board2: Rc<VecModel<i32>>,
    m_dead: Rc<VecModel<i32>>,
    m_used: Rc<VecModel<bool>>,
    m_hidden: Rc<VecModel<bool>>,
    m_totals: Rc<VecModel<Total>>,
    /// the squares of the calculator's, the trainers' and the range sheet
    m_cells: Rc<VecModel<SheetCell>>,
    m_t: Rc<VecModel<SheetCell>>,
    m_rg: Rc<VecModel<RangeCell>>,
    analysis: Analysis,
    renderer: platform::Renderer,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static ANIM: RefCell<Anim> = RefCell::new(Anim::default());
}

/// run `f` on the app; if it is busy (re-entrant call), retry next tick
fn with_app(f: impl FnOnce(&mut App) + 'static) {
    let pending = APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut g) => {
            if let Some(app) = g.as_mut() {
                f(app);
            }
            None
        }
        Err(_) => Some(f),
    });
    if let Some(f) = pending {
        Timer::single_shot(Duration::ZERO, move || with_app(f));
    }
}

/// hop from the engine thread back to the UI thread
fn on_ui(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

impl App {
    fn ui(&self) -> AppWindow {
        self.ui.upgrade().expect("window")
    }

    fn preset(&self) -> (u64, u64) {
        let t = self.presets.0[self.state.settings.precision.min(2)];
        (t, t / 5)
    }

    /// the request the current setup would send (None = not calculable)
    fn run_key(&self) -> Option<String> {
        if self.calc.validate(self.ranks_loaded).is_some() {
            return None;
        }
        let (t, m) = self.preset();
        Some(self.calc.equity_query(t, m, self.state.settings.build_ranks, self.runouts()))
    }

    /// runouts used to rank hands on a flop
    fn runouts(&self) -> u32 {
        if self.state.settings.exact_flops { plo5::FLOP_RUNOUTS as u32 } else { 100 }
    }

    fn toast(&mut self, text: impl Into<String>, kind: i32) {
        self.toast_id += 1;
        let id = self.toast_id;
        self.toasts.push((id, text.into(), kind));
        if self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
        self.sync_toasts();
        Timer::single_shot(Duration::from_millis(2600), move || {
            with_app(move |app| {
                app.toasts.retain(|t| t.0 != id);
                app.sync_toasts();
            })
        });
    }

    fn sync_toasts(&self) {
        let ui = self.ui();
        let v: Vec<Toast> = self.toasts.iter().map(|(id, t, k)| Toast { id: *id, text: t.into(), kind: *k }).collect();
        ui.global::<Data>().set_toasts(ModelRc::new(VecModel::from(v)));
    }

    /* ---------------- calculator state -> UI ---------------- */

    /// called after every calculator change
    fn changed(&mut self) {
        self.sync();
        self.pump_range();
        self.schedule_auto();
        self.schedule_lookup();
        self.save_timer.start(TimerMode::SingleShot, Duration::from_millis(500), || with_app(|app| app.save()));
    }

    fn save(&mut self) {
        self.persist();
    }

    /// write settings, stats and the current calculator setup together
    fn persist(&mut self) {
        self.state.calc = Some(self.calc.saved());
        persist::save_state(&self.paths.state, &self.state);
    }

    /// the seats: who holds what
    fn seat(&self, i: usize, result: Option<&Value>) -> (String, String) {
        let p = &self.calc.players[i];
        let b = self.calc.boards();
        match p.mode {
            Mode::Random => ("Any hand".into(), String::new()),
            Mode::Range => p.range.words(b, true),
            Mode::Hand => {
                let hand: Vec<u8> = p.cards.iter().flatten().copied().collect();
                if hand.len() < 5 {
                    let n = 5 - hand.len();
                    return (if n == 5 { "Choose five cards".into() } else { format!("{n} more card{}", if n == 1 { "" } else { "s" }) }, String::new());
                }
                let board: Vec<u8> = self.calc.board.iter().flatten().copied().collect();
                let on = if b.street == 0 { "of all hands" } else if b.single == 0 { "on these boards" } else { ["on this flop", "on this turn", "on this river"][b.street - 1] };
                let pct = result.and_then(|r| r["pct"][i].as_f64());
                (trainer::hand_name(&hand, &board, b.single > 0), pct.map_or(String::new(), |v| format!("{} {on}", trainer::place(v))))
            }
        }
    }

    fn sync(&mut self) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let boards = self.calc.boards();
        let key = self.run_key();
        let stale = self.run.result.is_some() && key != self.run.key;
        // an older result still shows, faded, while the same players sit there
        let matches = self.run.result.is_some()
            && self.run.snapshot.len() == self.calc.players.len()
            && self.run.snapshot.iter().zip(&self.calc.players).all(|(s, p)| *s == (p.id, p.mode));
        let result = self.run.result.as_ref().filter(|_| matches);

        // ---- players
        let ids: Vec<u32> = self.calc.players.iter().map(|p| p.id).collect();
        self.m_player_cards.retain(|id, _| ids.contains(id));
        for row in (0..self.m_players.row_count()).rev() {
            if self.m_players.row_data(row).is_some_and(|p| !ids.contains(&(p.id as u32))) {
                self.m_players.remove(row);
            }
        }
        for (i, &id) in ids.iter().enumerate() {
            let cards = self.m_player_cards.entry(id).or_insert_with(|| Rc::new(VecModel::from(vec![-1; 5]))).clone();
            put(&cards, self.calc.players[i].cards.iter().map(|c| c.map_or(-1, |c| c as i32)).collect());
            let (name, sub) = self.seat(i, result.filter(|_| !stale));
            let pd = PlayerData { id: id as i32, mode: self.calc.players[i].mode as i32, cards: ModelRc::from(cards), name: name.into(), sub: sub.into() };
            match self.m_players.row_data(i) {
                None => self.m_players.push(pd),
                Some(old) if old != pd => self.m_players.set_row_data(i, pd),
                _ => {}
            }
        }
        let calc = &self.calc;
        let np = calc.players.len();
        if d.get_nplayers() != np as i32 {
            d.set_nplayers(np as i32);
            d.set_player_tabs(rows_of((1..=np).map(|i| format!("P{i}").into())));
        }
        d.set_sel_p(calc.sel_p as i32);
        d.set_sel_mode(calc.players[calc.sel_p].mode as i32);
        d.set_nboard(boards.single as i32);

        // ---- boards, dead cards, the sheet
        let ints = |cards: &[calc::Card]| cards.iter().map(|c| c.map_or(-1, |c| c as i32)).collect::<Vec<_>>();
        put(&self.m_board, ints(&calc.board));
        put(&self.m_board2, ints(&calc.board2));
        put(&self.m_dead, ints(&calc.dead));
        put(&self.m_used, calc.used().to_vec());
        d.set_dbl(calc.dbl);

        // ---- the place the next card goes to
        let (z, p, i) = match calc.active {
            Some(Slot { zone: Zone::Player(p), i }) => (0, p, i),
            Some(Slot { zone: Zone::Board, i }) => (1, 0, i),
            Some(Slot { zone: Zone::Board2, i }) => (2, 0, i),
            Some(Slot { zone: Zone::Dead, i }) => (3, 0, i),
            None => (-1, 0, 0),
        };
        d.set_active_zone(z);
        d.set_active_p(p as i32);
        d.set_active_i(i as i32);
        d.set_deal_hint(
            match calc.active {
                Some(Slot { zone: Zone::Player(p), i }) => format!("Click a card to deal it: P{}'s {} card is next.", p + 1, ["first", "second", "third", "fourth", "fifth"][i]),
                Some(Slot { zone: Zone::Board, i }) if i < 3 => "Click a card to deal it: the flop is next.".into(),
                Some(Slot { zone: Zone::Board, i }) => format!("Click a card to deal it: the {} is next.", STREETS[i]),
                Some(Slot { zone: Zone::Board2, i }) => format!("Click a card to deal it: the second board's {} is next.", STREETS[i]),
                Some(Slot { zone: Zone::Dead, .. }) => "Click a card to take it out of the deck: a dead card is next.".into(),
                None => "Every place is filled. Click a faded card to take it back.".into(),
            }
            .into(),
        );
        let names = ["Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten", "Jack", "Queen", "King", "Ace"];
        d.set_pending_rank(self.pending_rank.map_or("", |r| names[r]).into());
        d.set_busy_board(self.busy_board);

        // ---- the run and what is in its way
        let hint = calc.validate(self.ranks_loaded);
        d.set_can_calc(hint.is_none());
        d.set_calculating(self.run.calculating);
        d.set_stale(stale);
        let (notice, kind) = if let Some(e) = &self.run.error {
            (e.clone(), 2)
        } else if let Some(h) = hint {
            (h, 1)
        } else if stale && !self.state.settings.auto {
            ("The table has changed since. Press Enter to calculate.".into(), 3)
        } else {
            (String::new(), 0)
        };
        d.set_notice(notice.into());
        d.set_notice_kind(kind);
        d.set_run_meta(self.run_meta().into());
        d.set_progress(match (&self.run.progress, self.run.calculating) {
            (Some((_, a, b)), true) => *a as f32 / (*b).max(1) as f32,
            _ => -1.0,
        });

        // ---- totals and hand types
        d.set_has_result(result.is_some());
        let of = |k: &str, i: usize| result.and_then(|r| r[k][i].as_f64()).unwrap_or(0.0) as f32;
        put(
            &self.m_totals,
            (0..np)
                .map(|i| Total { n: i as i32 + 1, color: rgb(PLAYER_COLORS[i]), has: result.is_some(), equity: of("equity", i), win: of("win", i), tie: of("tie", i), ci: of("ci95", i) })
                .collect(),
        );
        if let Some(r) = result {
            d.set_ht_rows(type_rows(&r["handType"]));
            let dbl = r["double"].as_bool().unwrap_or(false);
            d.set_ht_double(dbl);
            if dbl {
                d.set_ht_rows_b(type_rows(&r["handTypeB"]));
            }
        }

        // ---- tools
        let (nb, nb2) = (calc.board.iter().flatten().count(), if calc.dbl { calc.board2.iter().flatten().count() } else { 0 });
        let board_ok = nb != 1 && nb != 2 && nb2 != 1 && nb2 != 2;
        d.set_board_ok(board_ok);
        d.set_pct_street(
            (if nb >= 3 {
                if calc.dbl && nb2 >= 3 { "both boards" } else { STREETS[nb.min(5) - 1] }
            } else {
                "preflop"
            })
            .into(),
        );
        let ints = |v: &[u8]| ModelRc::new(VecModel::from(v.iter().map(|&c| c as i32).collect::<Vec<_>>()));
        d.set_pct_hand(self.pct_hand.as_ref().map_or_else(|| ints(&[]), |(h, _)| ints(h)));
        d.set_pct_err(self.pct_err.clone().into());
        d.set_eq_hand(self.eq_hand.as_ref().map_or_else(|| ints(&[]), |(h, _)| ints(h)));
        d.set_eq_val(self.eq_hand.as_ref().map_or(String::new(), |(_, e)| format!("{e:.1}%")).into());
        d.set_eq_err(self.eq_err.clone().into());
        d.set_eq_busy(self.eq_busy);

        // ---- engine + rank table
        d.set_ranks_loaded(self.ranks_loaded);
        d.set_rank_busy(self.rank_job.is_some());
        if let Some((t0, done, total)) = self.rank_job {
            let frac = done as f32 / total.max(1) as f32;
            d.set_rank_frac(frac);
            let eta = if done > 0 {
                let el = t0.elapsed().as_secs_f64();
                let left = el / done as f64 * (total - done.min(total)) as f64;
                if left < 60.0 { format!("About {} s left.", left.max(1.0).round()) } else { format!("About {} min left.", (left / 60.0).round()) }
            } else {
                "Estimating time…".into()
            };
            d.set_rank_eta(eta.into());
        }

        self.sync_analysis();
        self.sync_range_view();
        self.pump_analysis();
    }

    fn run_meta(&self) -> String {
        if self.run.calculating {
            return match &self.run.progress {
                Some((w, a, b)) => format!("{}, {}%", range::capital(w), 100 * a / (*b).max(1)),
                None => "Calculating…".into(),
            };
        }
        let Some(r) = &self.run.result else { return format!("{} processor threads ready", self.host.threads) };
        let n = r["samples"].as_u64().unwrap_or(0);
        let ms = r["ms"].as_f64().unwrap_or(0.0);
        let t = if ms < 1000.0 { format!("{:.0} ms", ms.max(1.0)) } else { format!("{:.1} s", ms / 1000.0) };
        if r["exact"].as_bool().unwrap_or(false) {
            return format!("Exact: all {} runouts, {t}", fmt_int(n));
        }
        let ci = f64s(r, "ci95").into_iter().fold(0.0, f64::max);
        format!("{}, ±{ci:.2}, {t}", fmt_trials(n))
    }

    /// geometry key of a slot: players by id, so it survives row shifts
    fn slot_key(&self, s: Slot) -> SlotKey {
        match s.zone {
            Zone::Player(p) => SlotKey::Player(self.calc.players.get(p).map_or(0, |x| x.id), s.i),
            Zone::Board => SlotKey::Board(s.i),
            Zone::Board2 => SlotKey::Board2(s.i),
            Zone::Dead => SlotKey::Dead(s.i),
        }
    }

    /// UI (zone, player, i) -> calculator slot
    fn slot_of(&self, zone: i32, p: i32, i: i32) -> Option<Slot> {
        let zone = match zone {
            0 if (p as usize) < self.calc.players.len() => Zone::Player(p as usize),
            1 => Zone::Board,
            2 => Zone::Board2,
            3 => Zone::Dead,
            _ => return None,
        };
        Some(Slot { zone, i: i as usize })
    }

    /* ---------------- flights ---------------- */

    /// both ends of a flight must be on screen
    fn flies(&self, s: Slot) -> bool {
        let shown = s.zone != Zone::Dead || self.ui().global::<Data>().get_tab() == 2;
        shown && self.state.settings.view == 0 && !self.state.settings.reduced_motion
    }

    fn fly_in(&self, card: u8, to: Slot, delay_ms: u64) {
        if !self.flies(to) {
            return;
        }
        let key = self.slot_key(to);
        ANIM.with(|a| a.borrow_mut().fly(card, anim::End::Deck, anim::End::Slot(key), delay_ms));
        self.kick_anim();
    }

    fn fly_out(&self, card: u8, from: Slot) {
        if !self.flies(from) {
            return;
        }
        let key = self.slot_key(from);
        ANIM.with(|a| a.borrow_mut().fly(card, anim::End::Slot(key), anim::End::Deck, 0));
        self.kick_anim();
    }

    fn fly_hand_out(&self, p: usize) {
        for (i, c) in self.calc.players[p].cards.iter().enumerate() {
            if let Some(c) = c {
                self.fly_out(*c, Slot { zone: Zone::Player(p), i });
            }
        }
    }

    fn kick_anim(&self) {
        anim::start(self.m_hidden.clone());
    }

    /* ---------------- engine calls ---------------- */

    fn schedule_auto(&mut self) {
        let key = self.run_key();
        // only while the calculator is on screen: never hog the engine
        // behind a trainer (catch up happens on returning to the view)
        if !self.state.settings.auto || !matches!(self.state.settings.view, 0 | 4) || key.is_none() || key == self.run.key || (self.run.calculating && key == self.run.running) {
            self.auto_timer.stop();
            return;
        }
        self.auto_timer.start(TimerMode::SingleShot, Duration::from_millis(380), || with_app(|app| app.calculate()));
    }

    fn calculate(&mut self) {
        let Some(query) = self.run_key() else { return };
        self.drop_analysis();
        self.run.req += 1;
        let req = self.run.req;
        self.run.calculating = true;
        self.run.running = Some(query.clone());
        self.run.error = None;
        self.run.progress = None;
        let snapshot: Vec<(u32, Mode)> = self.calc.players.iter().map(|p| (p.id, p.mode)).collect();
        let key = query.clone();
        self.host.call(
            "/api/equity",
            query,
            Some(Box::new(move |what, a, b| {
                let what = what.to_string();
                on_ui(move |app| {
                    if app.run.req == req && app.run.calculating {
                        app.run.progress = Some((what, a, b));
                        app.sync();
                    }
                })
            })),
            Box::new(move |reply| {
                on_ui(move |app| {
                    if app.run.req != req {
                        return;
                    }
                    app.run.calculating = false;
                    app.run.progress = None;
                    match reply {
                        Reply::Ok(v) => {
                            app.run.result = Some(v);
                            app.run.key = Some(key);
                            app.run.snapshot = snapshot;
                        }
                        Reply::Failed(e) => app.run.error = Some(e),
                        Reply::Cancelled => {}
                    }
                    app.sync();
                })
            }),
        );
        self.sync();
    }

    fn cancel(&mut self) {
        self.run.req += 1;
        self.run.calculating = false;
        self.run.progress = None;
        self.host.cancel_all();
        // nothing more by itself until something changes
        self.auto_timer.stop();
        self.sync();
    }

    fn schedule_lookup(&mut self) {
        if self.state.settings.view != 0 {
            return;
        }
        // after the auto-calc, so the equity run builds the board ranking
        // (with progress) rather than this lookup
        self.lookup_timer.start(TimerMode::SingleShot, Duration::from_millis(700), || with_app(|app| app.lookup()));
    }

    fn lookup(&mut self) {
        let (b, b2) = (self.calc.board_str(), self.calc.board2_str());
        let (nb, nb2) = (b.len() / 2, b2.len() / 2);
        if nb == 1 || nb == 2 || nb2 == 1 || nb2 == 2 {
            self.pct_hand = None;
            self.pct_err.clear();
            self.sync();
            return;
        }
        self.pct_token += 1;
        let tok = self.pct_token;
        let q = format!(
            "runouts={}&pct={}&board={}&board2={}",
            self.runouts(),
            self.state_pct(),
            if nb >= 3 { b } else { String::new() },
            if nb >= 3 && nb2 >= 3 { b2 } else { String::new() }
        );
        self.host.call(
            "/api/lookup",
            q,
            None,
            Box::new(move |reply| {
                on_ui(move |app| {
                    if app.pct_token != tok {
                        return;
                    }
                    match reply {
                        Reply::Ok(v) => {
                            app.pct_hand = Some((cards_of(&v["hand"]), v["street"].as_str().unwrap_or("").into()));
                            app.pct_err.clear();
                        }
                        Reply::Failed(e) => {
                            app.pct_hand = None;
                            app.pct_err = e;
                        }
                        Reply::Cancelled => {}
                    }
                    app.sync();
                })
            }),
        );
    }

    fn state_pct(&self) -> i32 {
        self.ui().global::<Data>().get_pct_q()
    }

    fn find_eq(&mut self) {
        let target = self.ui().global::<Data>().get_eq_q();
        self.eq_busy = true;
        self.eq_hand = None;
        self.eq_err.clear();
        let q = format!(
            "runouts={}&target={target}&board={}&board2={}&double={}",
            self.runouts(),
            self.calc.board_str(),
            self.calc.board2_str(),
            u8::from(self.calc.dbl)
        );
        self.host.call(
            "/api/findeq",
            q,
            None,
            Box::new(move |reply| {
                on_ui(move |app| {
                    app.eq_busy = false;
                    match reply {
                        Reply::Ok(v) => app.eq_hand = Some((cards_of(&v["hand"]), v["equity"].as_f64().unwrap_or(0.0))),
                        Reply::Failed(e) => app.eq_err = e,
                        Reply::Cancelled => {}
                    }
                    app.sync();
                })
            }),
        );
        self.sync();
    }

    fn deal_board(&mut self, street: usize) {
        let mut keep = String::new();
        for p in &self.calc.players {
            if p.mode == Mode::Hand {
                keep += &calc::cards_str(&p.cards);
            }
        }
        keep += &calc::cards_str(&self.calc.dead);
        self.busy_board = true;
        let q = format!("street={street}&count={}&used={keep}", if self.calc.dbl { 2 } else { 1 });
        self.host.call(
            "/api/random",
            q,
            None,
            Box::new(move |reply| {
                on_ui(move |app| {
                    app.busy_board = false;
                    match reply {
                        Reply::Ok(v) => {
                            let (a, b) = (cards_of(&v["board"]), cards_of(&v["board2"]));
                            // previous board cards fly home, new ones fly in
                            let old: Vec<(u8, Slot)> = app
                                .calc
                                .board
                                .iter()
                                .enumerate()
                                .filter_map(|(i, c)| c.map(|c| (c, Slot { zone: Zone::Board, i })))
                                .chain(app.calc.board2.iter().enumerate().filter_map(|(i, c)| c.map(|c| (c, Slot { zone: Zone::Board2, i }))))
                                .collect();
                            for (c, s) in &old {
                                if !a.contains(c) && !b.contains(c) {
                                    app.fly_out(*c, *s);
                                }
                            }
                            app.calc.set_boards(&a, &b);
                            for (i, &c) in a.iter().enumerate() {
                                app.fly_in(c, Slot { zone: Zone::Board, i }, i as u64 * 45);
                            }
                            for (i, &c) in b.iter().enumerate() {
                                app.fly_in(c, Slot { zone: Zone::Board2, i }, 120 + i as u64 * 45);
                            }
                            app.changed();
                        }
                        Reply::Failed(e) => app.toast(e, 2),
                        Reply::Cancelled => {}
                    }
                    app.sync();
                })
            }),
        );
        self.sync();
    }

    fn copy_results(&mut self) {
        let Some(r) = &self.run.result else { return };
        let eq = f64s(r, "equity");
        let (win, tie) = (f64s(r, "win"), f64s(r, "tie"));
        let dbl = r.get("double").and_then(Value::as_bool).unwrap_or(false);
        let mut lines: Vec<String> = self
            .calc
            .players
            .iter()
            .enumerate()
            .map(|(i, p)| {
                format!(
                    "P{} {:<18} equity {:.2}%  {} {:.2}%  {} {:.2}%",
                    i + 1,
                    calc::player_spec(p, self.calc.boards()),
                    eq.get(i).copied().unwrap_or(0.0),
                    if dbl { "scoop" } else { "win" },
                    win.get(i).copied().unwrap_or(0.0),
                    if dbl { "split" } else { "tie" },
                    tie.get(i).copied().unwrap_or(0.0)
                )
            })
            .collect();
        let b = self.calc.board_str();
        if !b.is_empty() {
            lines.push(format!("board {b}"));
        }
        let b2 = self.calc.board2_str();
        if !b2.is_empty() {
            lines.push(format!("board B {b2}"));
        }
        let n = r.get("samples").and_then(Value::as_u64).unwrap_or(0);
        lines.push(if r.get("exact").and_then(Value::as_bool).unwrap_or(false) {
            format!("(exact, {} runouts)", fmt_int(n))
        } else {
            format!("(Monte Carlo, {} trials)", fmt_int(n))
        });
        match arboard::Clipboard::new().and_then(|mut c| c.set_text(lines.join("\n"))) {
            Ok(()) => self.toast("Results copied to clipboard", 1),
            Err(_) => self.toast("Could not access the clipboard", 2),
        }
    }

    /* ---------------- dealing ---------------- */

    fn pick(&mut self, card: u8) {
        match self.calc.pick(card) {
            Pick::Removed(from) => self.fly_out(card, from),
            Pick::Dealt { to, displaced } => {
                if let Some(old) = displaced {
                    self.fly_out(old, to);
                }
                self.fly_in(card, to, 0);
            }
            Pick::Nothing => {}
        }
        self.changed();
    }

    fn key(&mut self, text: &str, ctrl: bool) -> bool {
        match self.state.settings.view {
            0 => self.key_calc(text, ctrl),
            1 | 2 if text == "Escape" => {
                self.go(0);
                true
            }
            1 => {
                if (text == "Enter" || text == " ") && self.eq.answered.is_some() {
                    self.q_deal();
                    return true;
                }
                false
            }
            2 => {
                let t = text.to_ascii_lowercase();
                if self.spr.q.is_some() && self.spr.choice.is_none() && (t == "s" || t == "f") {
                    self.s_answer(t == "s");
                    return true;
                }
                if self.spr.choice.is_some() && (text == "Enter" || text == " ") {
                    self.s_deal();
                    return true;
                }
                false
            }
            4 if text == "Enter" || text == "Escape" => self.key_calc(text, ctrl),
            _ => false,
        }
    }

    /// to another screen
    fn go(&mut self, view: i32) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        d.set_view(view);
        let view = view.clamp(0, 4) as usize;
        self.state.settings.view = view;
        self.persist();
        match view {
            0 | 4 => {
                if view == 4 {
                    // a player with a range, if there is one
                    let has = |p: &calc::Player| p.mode == Mode::Range;
                    if !has(&self.calc.players[self.calc.sel_p]) {
                        self.calc.sel_p = self.calc.players.iter().position(has).unwrap_or(self.calc.sel_p);
                    }
                    self.sync();
                    self.show_street(self.calc.boards().street);
                }
                self.schedule_auto();
                self.schedule_lookup();
                self.pump_analysis();
            }
            1 if !self.eq.started => self.q_deal(),
            1 => self.sync_quiz(),
            2 if !self.spr.started => self.s_deal(),
            2 => self.sync_spr(),
            _ => {}
        }
        if view == 1 && self.eq.answered.is_none() {
            d.set_focus_guess(d.get_focus_guess() + 1);
        } else {
            ui.invoke_refocus();
        }
    }

    fn key_calc(&mut self, text: &str, ctrl: bool) -> bool {
        if ctrl {
            if text.eq_ignore_ascii_case("v") {
                let txt = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
                let ids = calc::parse_loose(&txt);
                if !ids.is_empty() {
                    for (k, (c, s)) in self.calc.paste(&ids).into_iter().enumerate() {
                        self.fly_in(c, s, k as u64 * 40);
                    }
                    self.changed();
                }
                return true;
            }
            return false;
        }
        match text {
            "Enter" => {
                if !self.run.calculating {
                    self.calculate();
                }
                return true;
            }
            "Escape" => {
                self.pending_rank = None;
                if self.run.calculating {
                    self.cancel();
                }
                self.sync();
                return true;
            }
            "Backspace" | "Delete" => {
                if let Some((c, s)) = self.calc.clear_slot(None) {
                    self.fly_out(c, s);
                }
                self.changed();
                return true;
            }
            _ => {}
        }
        let mut chars = text.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else { return false };
        if let (Some(r), Some(s)) = (self.pending_rank, "cdhs".find(ch.to_ascii_lowercase())) {
            self.pending_rank = None;
            let id = (r * 4 + s) as u8;
            if self.calc.used()[id as usize] {
                self.toast(format!("{} is already in use", plo5::cards::card_str(id as usize)), 0);
                self.sync();
            } else {
                self.pick(id);
            }
            return true;
        }
        let up = if ch == '1' { 'T' } else { ch.to_ascii_uppercase() };
        if let Some(r) = "23456789TJQKA".find(up) {
            self.pending_rank = Some(r);
            self.sync();
            return true;
        }
        false
    }

    /* ---------------- rank table ---------------- */

    fn build_ranks(&mut self) {
        self.rank_job = Some((Instant::now(), 0, 1));
        self.host.gen_ranks(
            Box::new(|_, a, b| {
                on_ui(move |app| {
                    if let Some(j) = &mut app.rank_job {
                        j.1 = a;
                        j.2 = b;
                        app.sync();
                    }
                })
            }),
            Box::new(|reply| {
                on_ui(move |app| {
                    app.rank_job = None;
                    match reply {
                        Reply::Ok(v) => {
                            app.ranks_loaded = true;
                            let s = v["seconds"].as_f64().unwrap_or(0.0);
                            if v["saved"].as_bool().unwrap_or(false) {
                                app.toast(format!("Rank table ready ({s:.0} s)"), 1);
                            } else {
                                app.toast("Rank table built, but it could not be saved", 2);
                            }
                        }
                        Reply::Failed(e) => app.toast(e, 2),
                        Reply::Cancelled => {}
                    }
                    app.changed();
                })
            }),
        );
        self.sync();
    }

    fn cancel_ranks(&mut self) {
        self.rank_job = None;
        self.run.calculating = false;
        self.host.cancel_all();
        self.toast("Rank table build cancelled", 0);
        self.sync();
    }

    fn import_ranks(&mut self) {
        let Some(src) = rfd::FileDialog::new().set_title("Locate plo5rank.bin").add_filter("PLO5 rank table", &["bin"]).pick_file() else {
            return;
        };
        let dest = self.paths.data_dir.join("plo5rank.bin");
        if std::fs::canonicalize(&src).ok() != std::fs::canonicalize(&dest).ok() {
            if let Err(e) = std::fs::copy(&src, &dest) {
                self.toast(e.to_string(), 2);
                return;
            }
        }
        self.host.load_ranks(
            dest.clone(),
            Box::new(move |reply| {
                on_ui(move |app| {
                    match reply {
                        Reply::Ok(_) => {
                            app.ranks_loaded = true;
                            app.paths.ranks = dest;
                            app.ui().global::<Data>().set_ranks_path(app.paths.ranks.display().to_string().into());
                            app.toast("Rank table imported", 1);
                        }
                        Reply::Failed(e) => app.toast(e, 2),
                        Reply::Cancelled => {}
                    }
                    app.changed();
                })
            }),
        );
    }

    fn reveal(&self, which: &str) {
        let p = match which {
            "ranks" => self.paths.ranks.clone(),
            "solver" => self.state.settings.solver.clone().into(),
            "config" => match &self.paths.config {
                Some(c) => c.clone(),
                None => return,
            },
            _ => return,
        };
        let dir = if p.is_file() { p.parent().map(|d| d.to_path_buf()).unwrap_or(p.clone()) } else { p.parent().map(|d| d.to_path_buf()).unwrap_or_default() };
        #[cfg(target_os = "windows")]
        let r = if p.is_file() {
            std::process::Command::new("explorer").arg(format!("/select,{}", p.display())).spawn()
        } else {
            std::process::Command::new("explorer").arg(&dir).spawn()
        };
        #[cfg(target_os = "macos")]
        let r = if p.is_file() { std::process::Command::new("open").arg("-R").arg(&p).spawn() } else { std::process::Command::new("open").arg(&dir).spawn() };
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let r = std::process::Command::new("xdg-open").arg(&dir).spawn();
        let _ = r;
    }

    /* ---------------- settings ---------------- */

    fn settings_changed(&mut self) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let s = &mut self.state.settings;
        s.precision = d.get_precision().clamp(0, 2) as usize;
        s.auto = d.get_auto_calc();
        s.build_ranks = d.get_build_ranks();
        s.four_color = ui.global::<Theme>().get_four_color();
        s.reduced_motion = ui.global::<Motion>().get_reduced();
        s.exact_flops = d.get_exact_flops();
        s.trainer_margin = d.get_s_margin() as u32;
        s.quiz = [d.get_q_street_sel(), d.get_q_opp_sel(), d.get_q_range_sel()];
        s.quiz_double = d.get_q_dbl();
        s.trainer_pre = d.get_s_pre_sel().clamp(0, TRAINER_PRE.len() as i32 - 1) as usize;
        self.persist();
        self.changed();
    }

    fn sync_renderer(&self) {
        use platform::{Mode, Renderer::*};
        let ui = self.ui();
        let d = ui.global::<Data>();
        let mode = Mode::from_index(self.state.settings.renderer);
        d.set_gfx_mode(self.state.settings.renderer.min(2) as i32);
        d.set_gfx_now(self.renderer.describe().into());
        d.set_gfx_restart(match self.renderer {
            Env => false,
            Gpu => mode == Mode::Software,
            NoGpu => false,
            Software => mode != Mode::Software,
            Fallback { .. } => mode == Mode::Gpu,
        });
    }

    fn restart(&mut self) {
        self.persist();
        if platform::spawn_self(false) {
            let _ = slint::quit_event_loop();
        } else {
            self.toast("Could not restart. Close and reopen the app.", 2);
        }
    }

    /* ---------------- Poker Solver ---------------- */

    fn sync_solver(&mut self) {
        let path = persist::find_solver(&self.state.settings.solver).map_or(String::new(), |p| p.display().to_string());
        self.ui().global::<Data>().set_solver_path(path.clone().into());
        if !path.is_empty() {
            self.state.settings.solver = path;
        }
    }

    fn open_solver(&mut self) {
        self.sync_solver();
        if self.ui().global::<Data>().get_solver_path().is_empty() {
            return self.find_solver();
        }
        let path = std::path::PathBuf::from(&self.state.settings.solver);
        let mut run = std::process::Command::new(&path);
        if let Some(dir) = path.parent() {
            run.current_dir(dir);
        }
        match run.spawn() {
            Ok(_) => self.toast("Opening Poker Solver", 1),
            Err(e) => self.toast(format!("Poker Solver did not start: {e}"), 2),
        }
    }

    /// let the user show where it is
    fn find_solver(&mut self) {
        let exe = format!("poker-solver{}", std::env::consts::EXE_SUFFIX);
        let mut dialog = rfd::FileDialog::new().set_title(format!("Where is Poker Solver? Choose {exe}"));
        if cfg!(windows) {
            dialog = dialog.add_filter("Programs", &["exe"]);
        }
        let Some(path) = dialog.pick_file() else { return };
        self.state.settings.solver = path.display().to_string();
        self.persist();
        self.sync_solver();
        self.toast("Poker Solver is set. The button at the top opens it.", 1);
    }
}

/// "Two pair"
fn made_name(c: usize) -> String {
    range::capital(&plo5::cards::CATEGORY_NAMES[c].to_lowercase())
}

/// one row for each hand, one cell for each player
fn type_rows(v: &Value) -> ModelRc<TypeRow> {
    let v: Vec<Vec<f64>> = v.as_array().into_iter().flatten().map(|h| h.as_array().into_iter().flatten().filter_map(Value::as_f64).collect()).collect();
    let of = |p: usize, c: usize| v[p].get(c).copied().unwrap_or(0.0);
    rows_of((0..9).rev().map(|c| TypeRow {
        name: made_name(c).into(),
        cells: rows_of((0..v.len()).map(|p| {
            let x = of(p, c);
            let others = (0..v.len()).filter(|&q| q != p).map(|q| of(q, c)).sum::<f64>() / (v.len() - 1).max(1) as f64;
            let fill = stands_out(x, others, PLAYER_COLORS[p % 6]);
            TypeCell { text: format!("{x:.1}%").into(), dim: x < 0.5, strong: fill.is_some(), fill: fill.map_or(Color::from_argb_u8(0, 0, 0, 0), rgb) }
        })),
    }))
}

fn main() {
    platform::install_panic_hook();
    let paths = persist::resolve();
    let state = persist::load_state(&paths.state);
    let dir = paths.data_dir.clone();
    let mode = platform::Mode::from_index(state.settings.renderer);
    let result = platform::select_renderer(mode, &dir).map_err(|e| e.to_string()).and_then(|renderer| {
        // graphics drivers fail in many ways; a panic while the GPU starts
        // is treated like an error
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(paths, state, renderer))) {
            Ok(r) => r.map_err(|e| e.to_string()),
            Err(p) if platform::trying_gpu() => Err(platform::panic_text(&*p)),
            Err(p) => std::panic::resume_unwind(p),
        }
    });
    let Err(e) = result else { return platform::gpu_worked(&dir) };
    if platform::trying_gpu() && platform::fall_back(&dir) {
        return; // a new copy of the app has started without the GPU
    }
    platform::error_box("PLO5 Equity Lab", &format!("The window could not be opened.\n\n{e}"));
    std::process::exit(1);
}

fn run(paths: Paths, mut state: State, mut renderer: platform::Renderer) -> Result<(), slint::PlatformError> {
    let (threads, presets) = persist::read_config(paths.config.as_deref());
    let host = EngineHost::start(threads, presets, paths.ranks.clone());

    let data_dir = paths.data_dir.clone();
    let ui = AppWindow::new()?;
    // Slint may have settled for its software renderer, which is the one
    // that cannot report its frames
    let flat = ui.window().set_rendering_notifier(|_, _| {}).is_err();
    if flat && renderer == platform::Renderer::Gpu {
        renderer = platform::Renderer::NoGpu;
        platform::gpu_worked(&data_dir);
    }
    let d = ui.global::<Data>();
    let s = state.settings.clone();
    d.set_view(s.view.min(4) as i32);
    d.set_precision(s.precision.min(2) as i32);
    d.set_auto_calc(s.auto);
    d.set_build_ranks(s.build_ranks);
    d.set_s_margin(s.trainer_margin.clamp(1, 20) as f32);
    d.set_q_street_sel(s.quiz[0].clamp(0, 3));
    d.set_q_opp_sel(s.quiz[1].clamp(0, 5));
    d.set_q_range_sel(s.quiz[2].clamp(0, 2));
    d.set_q_dbl(s.quiz_double);
    d.set_exact_flops(s.exact_flops);
    d.set_s_pre_sel(s.trainer_pre.min(TRAINER_PRE.len() - 1) as i32);
    let types = |scope: Scope| {
        let v: Vec<TypeHelp> = HELP.iter().filter(|h| h.0 == scope).map(|h| TypeHelp { term: h.1.into(), meaning: h.2.into() }).collect();
        ModelRc::new(VecModel::from(v))
    };
    d.set_types_hole(types(Scope::Start));
    d.set_types_board(types(Scope::Board));
    d.on_has_term(|text, term| calc::has_term(&text, &term));
    ui.global::<Theme>().set_four_color(s.four_color);
    ui.global::<Motion>().set_reduced(s.reduced_motion);
    d.set_presets(ModelRc::new(VecModel::from(
        ["Fast", "Balanced", "Precise"]
            .iter()
            .zip(presets.0)
            .map(|(n, t)| Preset { name: (*n).into(), sub: fmt_trials(t).into() })
            .collect::<Vec<_>>(),
    )));
    d.set_engine_ready(true);
    d.set_ncpu(host.threads as i32);
    d.set_engine_name(format!("Rust, built in ({} threads)", host.threads).into());
    d.set_version(env!("CARGO_PKG_VERSION").into());
    d.set_ranks_path(paths.ranks.display().to_string().into());
    d.set_config_path(paths.config.as_ref().map_or(String::new(), |p| p.display().to_string()).into());

    for r in &mut state.ranges {
        // an old file does not say which street these were for
        r.range.settle(1);
        r.range = std::mem::take(&mut r.range).sane();
    }
    let calc = state.calc.take().map(Calc::revive).unwrap_or_default();
    let m_players = Rc::new(VecModel::<PlayerData>::default());
    let m_board = Rc::new(VecModel::from(vec![-1; 5]));
    let m_board2 = Rc::new(VecModel::from(vec![-1; 5]));
    let m_dead = Rc::new(VecModel::from(vec![-1; calc::DEAD_SLOTS]));
    let m_used = Rc::new(VecModel::from(vec![false; 52]));
    let m_hidden = Rc::new(VecModel::from(vec![false; 52]));
    let m_totals = Rc::new(VecModel::<Total>::default());
    let m_cells = Rc::new(VecModel::<SheetCell>::default());
    let m_t = Rc::new(VecModel::<SheetCell>::default());
    let m_rg = Rc::new(VecModel::<RangeCell>::default());
    d.set_players(ModelRc::from(m_players.clone()));
    d.set_board(ModelRc::from(m_board.clone()));
    d.set_board2(ModelRc::from(m_board2.clone()));
    d.set_dead(ModelRc::from(m_dead.clone()));
    d.set_used(ModelRc::from(m_used.clone()));
    d.set_hidden(ModelRc::from(m_hidden.clone()));
    d.set_totals(ModelRc::from(m_totals.clone()));
    d.set_cells(ModelRc::from(m_cells.clone()));
    d.set_t_cells(ModelRc::from(m_t.clone()));
    d.set_rg_cells(ModelRc::from(m_rg.clone()));
    d.set_flights(ModelRc::from(ANIM.with(|a| a.borrow().model.clone())));

    let ranks_loaded = host.ranks_loaded_at_start;
    APP.with(|cell| {
        *cell.borrow_mut() = Some(App {
            ui: ui.as_weak(),
            calc,
            host,
            paths,
            state,
            presets,
            ranks_loaded,
            run: Run::default(),
            auto_timer: Timer::default(),
            save_timer: Timer::default(),
            lookup_timer: Timer::default(),
            pending_rank: None,
            busy_board: false,
            pct_hand: None,
            pct_err: String::new(),
            pct_token: 0,
            eq_hand: None,
            eq_err: String::new(),
            eq_busy: false,
            rank_job: None,
            toasts: Vec::new(),
            toast_id: 0,
            eq: EqQuiz::default(),
            spr: SprQuiz::default(),
            rg: RangeView::default(),
            m_players,
            m_player_cards: HashMap::new(),
            m_board,
            m_board2,
            m_dead,
            m_used,
            m_hidden,
            m_totals,
            m_cells,
            m_t,
            m_rg,
            analysis: Analysis::default(),
            renderer,
        })
    });

    /* ---- geometry reports (kept apart from App: they arrive mid-layout) */
    d.on_slot_geometry(|zone, p, i, x, y, w, h| {
        let rect = Rect { x, y, w, h };
        // players by id, so that places stay with them when others leave
        let key = APP.with(|cell| {
            let g = cell.try_borrow().ok()?;
            let app = g.as_ref()?;
            app.slot_of(zone, p, i).map(|s| app.slot_key(s))
        });
        if let Some(key) = key {
            ANIM.with(|a| a.borrow_mut().slots.insert(key, rect));
        }
    });
    d.on_deck_geometry(|x, y, dx, dy| ANIM.with(|a| a.borrow_mut().deck = Some((x, y, dx, dy))));

    /* ---- calculator */
    d.on_pick(|c| with_app(move |app| {
        app.pick(c as u8);
        app.ui().invoke_refocus();
    }));
    d.on_focus_slot(|z, row, i| with_app(move |app| {
        if let Some(s) = app.slot_of(z, row, i) {
            app.calc.focus(s);
            app.sync();
        }
        app.ui().invoke_refocus();
    }));
    d.on_clear_slot(|z, row, i| with_app(move |app| {
        let s = app.slot_of(z, row, i);
        if let Some((c, s)) = app.calc.clear_slot(s) {
            app.fly_out(c, s);
        }
        app.changed();
    }));
    d.on_key(|text, ctrl, _shift| {
        let text = text.to_string();
        let mut handled = false;
        APP.with(|cell| {
            if let Ok(mut g) = cell.try_borrow_mut() {
                if let Some(app) = g.as_mut() {
                    handled = app.key(&text, ctrl);
                }
            }
        });
        handled
    });
    d.on_set_mode(|p, mode| with_app(move |app| {
        let p = p as usize;
        if p < app.calc.players.len() {
            let m = match mode {
                1 => Mode::Range,
                2 => Mode::Random,
                _ => Mode::Hand,
            };
            if m != Mode::Hand {
                app.fly_hand_out(p);
            }
            app.calc.set_mode(p, m);
            app.rg.error.clear();
            app.changed();
        }
    }));
    d.on_done_typing(|| with_app(|app| app.ui().invoke_refocus()));
    d.on_go(|v| with_app(move |app| app.go(v)));
    d.on_map_changed(|| with_app(|app| {
        app.sync_analysis();
        app.pump_analysis();
        app.ui().invoke_refocus();
    }));

    /* ---- ranges */
    d.on_rg_show(|street| with_app(move |app| app.show_street(street.clamp(0, 3) as usize)));
    d.on_rg_paint(|from, to, on| with_app(move |app| app.paint(from as usize, to as usize, on)));
    d.on_rg_paint_all(|on| with_app(move |app| app.paint_all(on)));
    d.on_rg_edit(|t| with_app(move |app| app.type_range(&t)));
    d.on_rg_band(|which, lo, hi| with_app(move |app| {
        let band = Band::new(lo, hi);
        app.edit_range(|r, b| match (which, b.street) {
            (0, _) => (r.pre, r.pre_cells) = (band, Default::default()),
            (_, 0) => {}
            (_, s) => r.streets[s - 1].band = band,
        });
    }));
    d.on_rg_toggle(|board, term| with_app(move |app| {
        app.edit_range(|r, b| {
            let text = if board { &mut r.streets[b.street.max(1) - 1].made } else { &mut r.start };
            *text = calc::toggle_term(text, &term);
        });
    }));
    d.on_rg_deal(|| with_app(|app| app.deal_samples()));
    d.on_open_ranges(|| with_app(|app| {
        app.sync_ranges();
        app.ui().global::<Data>().set_ranges_open(true);
    }));
    d.on_use_range(|i| with_app(move |app| app.use_range(i as usize)));
    d.on_save_range(|name| with_app(move |app| app.save_range(&name)));
    d.on_delete_range(|i| with_app(move |app| app.delete_range(i as usize)));
    d.on_gfx_changed(|mode| with_app(move |app| {
        app.state.settings.renderer = mode.clamp(0, 2) as usize;
        app.persist();
        app.sync_renderer();
    }));
    d.on_restart(|| with_app(|app| app.restart()));
    d.on_remove_player(|p| with_app(move |app| {
        let p = p as usize;
        if p < app.calc.players.len() {
            app.fly_hand_out(p);
            app.calc.remove_player(p);
            app.changed();
        }
    }));
    d.on_clear_player(|p| with_app(move |app| {
        let p = p as usize;
        if p < app.calc.players.len() {
            app.fly_hand_out(p);
            app.calc.clear_player(p);
            app.changed();
        }
    }));
    d.on_add_player(|| with_app(|app| {
        if app.calc.add_player() {
            app.calc.sel_p = app.calc.players.len() - 1;
        }
        app.changed();
    }));
    d.on_select_player(|p| with_app(move |app| {
        if (p as usize) < app.calc.players.len() {
            app.calc.sel_p = p as usize;
            app.rg.error.clear();
            app.sync();
            app.pump_range();
        }
        app.ui().invoke_refocus();
    }));
    d.on_set_double(|v| with_app(move |app| {
        if !v {
            let old: Vec<(u8, usize)> = app.calc.board2.iter().enumerate().filter_map(|(i, c)| c.map(|c| (c, i))).collect();
            for (c, i) in old {
                app.fly_out(c, Slot { zone: Zone::Board2, i });
            }
        }
        app.calc.set_double(v);
        app.changed();
    }));
    d.on_deal_board(|n| with_app(move |app| app.deal_board(n as usize)));
    d.on_clear_boards(|| with_app(|app| {
        let old: Vec<(u8, Slot)> = app
            .calc
            .board
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.map(|c| (c, Slot { zone: Zone::Board, i })))
            .chain(app.calc.board2.iter().enumerate().filter_map(|(i, c)| c.map(|c| (c, Slot { zone: Zone::Board2, i }))))
            .collect();
        for (c, s) in old {
            app.fly_out(c, s);
        }
        app.calc.clear_boards();
        app.changed();
    }));
    d.on_clear_all(|| with_app(|app| {
        let used = app.calc.used();
        for c in 0..52u8 {
            if used[c as usize] {
                if let Some(s) = app.calc.find(c) {
                    app.fly_out(c, s);
                }
            }
        }
        app.calc.clear_all();
        app.changed();
    }));
    d.on_calculate(|| with_app(|app| app.calculate()));
    d.on_cancel(|| with_app(|app| app.cancel()));
    d.on_copy_results(|| with_app(|app| app.copy_results()));
    d.on_settings_changed(|| with_app(|app| app.settings_changed()));
    d.on_pct_changed(|| with_app(|app| app.schedule_lookup()));
    d.on_find_eq(|| with_app(|app| app.find_eq()));
    d.on_deal_tool(|which| with_app(move |app| {
        let hand = if which == 0 { app.pct_hand.as_ref().map(|h| h.0.clone()) } else { app.eq_hand.as_ref().map(|h| h.0.clone()) };
        if let Some(h) = hand {
            let p = app.calc.sel_p;
            for &c in &h {
                if let Some(s) = app.calc.find(c) {
                    app.fly_out(c, s);
                }
            }
            app.calc.deal_hand(p, &h);
            for (i, &c) in h.iter().enumerate() {
                app.fly_in(c, Slot { zone: Zone::Player(p), i }, i as u64 * 40);
            }
            app.toast(format!("Dealt to player {}", p + 1), 1);
            app.changed();
        }
    }));
    /* ---- rank table + misc */
    d.on_build_ranks_now(|| with_app(|app| app.build_ranks()));
    d.on_cancel_ranks(|| with_app(|app| app.cancel_ranks()));
    d.on_import_ranks(|| with_app(|app| app.import_ranks()));
    d.on_reveal(|w| {
        let w = w.to_string();
        with_app(move |app| app.reveal(&w))
    });

    d.on_open_solver(|| with_app(|app| app.open_solver()));
    d.on_find_solver(|| with_app(|app| app.find_solver()));

    /* ---- trainers */
    d.on_q_deal(|| with_app(|app| app.q_deal()));
    d.on_q_submit(|t| {
        let t = t.to_string();
        with_app(move |app| app.q_submit(&t))
    });
    d.on_q_reset_stats(|| with_app(|app| app.q_reset()));
    d.on_q_open(|| with_app(|app| app.q_open()));
    d.on_s_deal(|| with_app(|app| app.s_deal()));
    d.on_s_answer(|shove| with_app(move |app| app.s_answer(shove)));
    d.on_s_reset_stats(|| with_app(|app| app.s_reset()));
    d.on_s_open(|| with_app(|app| app.s_open()));

    // is the window up? The event loop runs either way: on Linux, Slint keeps
    // it going when the window cannot be created
    let dir = data_dir;
    let weak = ui.as_weak();
    Timer::single_shot(platform::SETTLED, move || {
        use raw_window_handle::HasWindowHandle;
        if weak.upgrade().is_some_and(|ui| ui.window().window_handle().window_handle().is_ok()) {
            platform::gpu_worked(&dir);
        } else {
            NO_WINDOW.store(true, Ordering::SeqCst);
            let _ = slint::quit_event_loop();
        }
    });

    // first paint
    with_app(|app| {
        app.sync_renderer();
        app.sync_solver();
        app.sync();
        app.sync_quiz();
        app.sync_spr();
        let v = app.state.settings.view as i32;
        app.go(v);
    });

    ui.run()?;
    if NO_WINDOW.load(Ordering::SeqCst) {
        return Err("the window did not appear".into());
    }
    Ok(())
}
