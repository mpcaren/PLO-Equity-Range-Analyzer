//! The trainers: guess your equity, and stack off or fold.

use serde_json::Value;
use slint::{ComponentHandle, SharedString};

use crate::analysis::{best_and_worst, by_card, put, sheet};
use crate::calc::{self, enc, Boards, Mode};
use crate::engine_host::Reply;
use crate::range::{Band, Range};
use crate::{cards_of, f64s, fmt_int, made_name, on_ui, rgb, rows_of, seed, App, Data, StatRow, TypeCell, TypeRow};

/// the choices for the hands played before the flop
pub const TRAINER_PRE: [u32; 4] = [100, 70, 50, 30];
/// points of equity either side that count as right
const CLOSE: f64 = 5.0;

#[derive(Default)]
pub struct EqQuiz {
    token: u64,
    hero: Vec<u8>,
    board: Vec<u8>,
    board2: Vec<u8>,
    /// what everyone else may hold; None = any hand
    range: Option<Range>,
    nopp: usize,
    pub answered: Option<f64>,
    result: Option<Value>,
    next: Option<Value>,
    scored: bool,
    pub started: bool,
    /// this session by street: hands, right, points missed by
    session: [(u32, u32, f64); 3],
}

impl EqQuiz {
    fn boards(&self) -> Boards {
        let n = self.board.len();
        Boards { street: n.max(2) - 2, single: if self.board2.is_empty() { n } else { 0 } }
    }
}

#[derive(Default)]
pub struct SprQuiz {
    token: u64,
    pub q: Option<Value>,
    next: Option<Value>,
    pub choice: Option<bool>,
    /// everyone plays the top this-many percent preflop
    pre: u32,
    pub started: bool,
}

fn text_of(cards: &[u8]) -> String {
    cards.iter().map(|&c| plo5::cards::card_str(c as usize)).collect()
}

/// "Ace-high" and such, on the board if it is a single one
pub fn hand_name(hand: &[u8], board: &[u8], single: bool) -> String {
    let Ok(h) = <[u8; 5]>::try_from(hand) else { return String::new() };
    let b: Vec<usize> = board.iter().map(|&c| c as usize).collect();
    let ctx = (single && b.len() >= 3).then(|| plo5::handtypes::BoardCtx::new(&b));
    plo5::handtypes::describe(&h, ctx.as_ref())
}

/// a hand's place among all hands: "Top 12%"
pub fn place(pct: f64) -> String {
    if pct >= 50.0 { format!("Top {:.0}%", (100.0 - pct).ceil().max(1.0)) } else { format!("Bottom {:.0}%", pct.ceil().max(1.0)) }
}

fn grade(miss: f64) -> (&'static str, i32) {
    match miss {
        m if m <= 1.5 => ("Spot on", 0),
        m if m <= CLOSE => ("Good", 0),
        m if m <= 10.0 => ("Close", 1),
        _ => ("Off", 2),
    }
}

/// "ten of spades"
fn card_name(c: usize) -> String {
    let rank = ["two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "jack", "queen", "king", "ace"][c / 4];
    format!("{rank} of {}", ["clubs", "diamonds", "hearts", "spades"][c % 4])
}

fn number(n: usize) -> String {
    ["no", "one", "two", "three", "four", "five", "six"].get(n).map_or(n.to_string(), |s| s.to_string())
}

impl App {
    /// a new question must not wait for what the last one still computes
    fn make_way(&mut self) {
        if self.rank_job.is_none() {
            self.host.cancel_all();
        }
    }

    /* ---------------- guess your equity ---------------- */

    pub fn q_deal(&mut self) {
        self.make_way();
        let ui = self.ui();
        let d = ui.global::<Data>();
        let mut rng = plo5::rng::Rng::new(seed());
        let mut deck: Vec<u8> = (0..52).collect();
        for i in 0..13 {
            let j = i + rng.below((52 - i) as u32) as usize;
            deck.swap(i, j);
        }
        let mut hero = deck[..5].to_vec();
        hero.sort_unstable_by(|a, b| b.cmp(a));
        let street = match d.get_q_street_sel() {
            0 => rng.below(3) as usize,
            s => s as usize - 1,
        };
        let n = [0, 3, 4][street];
        let nopp = match d.get_q_opp_sel() {
            0 => 1 + rng.below(5) as usize,
            n => n as usize,
        };
        // ranges before the flop need the table
        let range = match d.get_q_range_sel() {
            0 => None,
            _ if street == 0 && !self.ranks_loaded => None,
            sel => {
                let mut r = if self.ranks_loaded { Range::top(50.0) } else { Range::default() };
                if sel == 2 && street > 0 {
                    r.streets[street - 1].band = Band::new(60, 100);
                }
                (r != Range::default()).then_some(r)
            }
        };
        let session = self.eq.session;
        self.eq = EqQuiz {
            token: self.eq.token + 1,
            hero,
            board: deck[5..5 + n].to_vec(),
            board2: if d.get_q_dbl() { deck[9..9 + n].to_vec() } else { vec![] },
            range,
            nopp,
            started: true,
            session,
            ..EqQuiz::default()
        };
        let tok = self.eq.token;
        let table = self.q_table();
        d.set_q_num(d.get_q_num() + 1);
        d.set_q_warn(SharedString::new());
        self.host.call(
            "/api/equity",
            format!("{table}&trials=500000&maxenum=0&buildranks=1"),
            None,
            Box::new(move |reply| {
                on_ui(move |app| {
                    if app.eq.token != tok {
                        return;
                    }
                    match reply {
                        Reply::Ok(v) => app.eq.result = Some(v),
                        Reply::Failed(e) => app.ui().global::<Data>().set_q_err_text(e.into()),
                        Reply::Cancelled => {}
                    }
                    app.q_score();
                    app.sync_quiz();
                })
            }),
        );
        if self.eq.boards().single >= 3 {
            self.host.call(
                "/api/nextcard",
                format!("{table}&trials=1000000&seed=1"),
                None,
                Box::new(move |reply| {
                    on_ui(move |app| {
                        if let (true, Reply::Ok(v)) = (app.eq.token == tok, reply) {
                            app.eq.next = Some(v);
                            app.sync_quiz();
                        }
                    })
                }),
            );
        }
        self.sync_quiz();
    }

    /// the question's table, as request parameters
    fn q_table(&self) -> String {
        let q = &self.eq;
        let other = q.range.as_ref().map_or("random".into(), |r| r.spec(q.boards()));
        let players: Vec<String> = std::iter::once(text_of(&q.hero)).chain(std::iter::repeat_n(other, q.nopp)).collect();
        let double = u8::from(!q.board2.is_empty());
        format!("runouts={}&players={}&board={}&board2={}&double={double}", self.runouts(), enc(&players.join(",")), text_of(&q.board), text_of(&q.board2))
    }

    pub fn q_submit(&mut self, text: &str) {
        if self.eq.answered.is_some() {
            return;
        }
        let ui = self.ui();
        let d = ui.global::<Data>();
        match text.trim().trim_end_matches('%').trim().replace(',', ".").parse::<f64>() {
            Ok(v) if (0.0..=100.0).contains(&v) => {
                d.set_q_warn(SharedString::new());
                self.eq.answered = Some(v);
                self.q_score();
                self.sync_quiz();
                ui.invoke_refocus();
            }
            _ => d.set_q_warn("Type a number from 0 to 100.".into()),
        }
    }

    fn q_score(&mut self) {
        let (Some(g), Some(r)) = (self.eq.answered, &self.eq.result) else { return };
        if self.eq.scored {
            return;
        }
        self.eq.scored = true;
        let miss = (g - f64s(r, "equity").first().copied().unwrap_or(0.0)).abs();
        let s = &mut self.eq.session[self.eq.board.len().max(2) - 2];
        *s = (s.0 + 1, s.1 + u32::from(miss <= CLOSE), s.2 + miss);
        let st = &mut self.state.stats;
        st.eq_n += 1;
        st.eq_sum += miss;
        st.eq_best = Some(st.eq_best.map_or(miss, |b| b.min(miss)));
        self.persist();
    }

    pub fn q_reset(&mut self) {
        self.eq.session = Default::default();
        let st = &mut self.state.stats;
        (st.eq_n, st.eq_sum, st.eq_best) = (0, 0.0, None);
        self.persist();
        self.sync_quiz();
    }

    pub fn sync_quiz(&self) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let ints = |v: &[u8]| rows_of(v.iter().map(|&c| c as i32));
        let q = &self.eq;
        let b = q.boards();
        d.set_q_hero(ints(&q.hero));
        d.set_q_board(ints(&q.board));
        d.set_q_board2(ints(&q.board2));
        d.set_q_hero_name(hand_name(&q.hero, &q.board, b.single > 0).into());
        let street = ["Before the flop", "Flop", "Turn"][b.street.min(2)];
        d.set_q_where(format!("{}{street}, {} players", if q.board2.is_empty() { "" } else { "Two boards. " }, number(q.nopp + 1)).into());
        let holds = q.range.as_ref().map_or("Any hand".to_string(), |r| match r.words(b, true) {
            (a, s) if s.is_empty() => a,
            (a, s) => format!("{a}, {s}"),
        });
        d.set_q_opps(rows_of((0..q.nopp).map(|_| SharedString::from(&holds))));
        d.set_q_answered(q.answered.is_some());
        d.set_q_guess(q.answered.unwrap_or(0.0) as f32);
        if q.result.is_none() && q.answered.is_none() {
            d.set_q_err_text(SharedString::new());
        }
        d.set_q_ready(q.result.is_some());
        if let Some(r) = &q.result {
            let eqs = f64s(r, "equity");
            let eq = eqs.first().copied().unwrap_or(0.0);
            d.set_q_eq(eq as f32);
            d.set_q_opp_eq(rows_of(eqs.iter().skip(1).map(|e| SharedString::from(format!("{e:.1}%")))));
            if let Some(g) = q.answered {
                let (word, kind) = grade((g - eq).abs());
                d.set_q_grade(word.into());
                d.set_q_grade_kind(kind);
                let miss = (g - eq).abs();
                d.set_q_verdict(
                    if miss < 0.05 { "Exactly right.".to_string() } else { format!("{miss:.1} points too {}. Within {CLOSE:.0} counts as right.", if g < eq { "low" } else { "high" }) }.into(),
                );
            }
            d.set_q_why(self.q_why(r).into());
            d.set_q_types(self.q_types(r));
        }
        let rows = [("Before the flop", 0), ("Flop", 1), ("Turn", 2)].map(|(n, i)| (n, q.session[i]));
        let all = rows.iter().fold((0, 0, 0.0), |a, (_, s)| (a.0 + s.0, a.1 + s.1, a.2 + s.2));
        d.set_q_stats(rows_of(rows.into_iter().chain([("All", all)]).map(|(name, (n, right, sum))| StatRow {
            name: name.into(),
            n: n.to_string().into(),
            right: if n > 0 { format!("{:.0}%", 100.0 * right as f64 / n as f64) } else { "–".into() }.into(),
            miss: if n > 0 { format!("{:.1} points", sum / n as f64) } else { "–".into() }.into(),
            strong: name == "All",
        })));
        let st = &self.state.stats;
        d.set_q_all_time(if st.eq_n > 0 { format!("All time: {} hand{}, {:.1} points off", fmt_int(st.eq_n as u64), if st.eq_n == 1 { "" } else { "s" }, st.eq_sum / st.eq_n as f64) } else { String::new() }.into());
        if self.state.settings.view == 1 {
            self.sync_next(q.next.as_ref().filter(|_| b.single > 0), b.single, q.result.as_ref().and_then(|r| f64s(r, "equity").first().copied()));
        }
    }

    /// a sentence on where the equity comes from
    fn q_why(&self, r: &Value) -> String {
        let q = &self.eq;
        let mut v = Vec::new();
        if let Some(p) = r["pct"][0].as_f64() {
            let on = if !q.board2.is_empty() && !q.board.is_empty() { "on these boards" } else { ["before the flop", "on this flop", "on this turn"][q.boards().street.min(2)] };
            v.push(format!("{} of all hands {on}.", place(p)));
        }
        if let Some([best, worst]) = q.next.as_ref().and_then(|n| best_and_worst(&by_card(n, 0))) {
            v.push(format!("The {} is the best card for you, {:.0}%, the {} the worst, {:.0}%.", card_name(best.0), best.1, card_name(worst.0), worst.1));
        } else if q.next.is_none() {
            let g = |k: &str| r[k][0].as_f64().unwrap_or(0.0);
            v.push(format!("You {} {:.0}% and tie {:.0}%.", if q.board2.is_empty() { "win" } else { "win both boards" }, g("win"), g("tie")));
        }
        v.join(" ")
    }

    /// what you and the others make by the river
    fn q_types(&self, r: &Value) -> slint::ModelRc<TypeRow> {
        let of = |p: usize, c: usize| r["handType"][p][c].as_f64().unwrap_or(0.0);
        let n = self.eq.nopp.max(1);
        rows_of((0..9).rev().map(|c| {
            let vals = [of(0, c), (1..=n).map(|p| of(p, c)).sum::<f64>() / n as f64];
            TypeRow {
                name: made_name(c).into(),
                cells: rows_of(vals.into_iter().enumerate().map(|(p, v)| TypeCell {
                    text: format!("{v:.1}%").into(),
                    dim: v < 0.5,
                    fill: rgb(0).with_alpha(0.0),
                    strong: v > vals[1 - p] + 1.0,
                })),
            }
        }))
    }

    /// the sheet beside a question
    fn sync_next(&self, next: Option<&Value>, cards: usize, now: Option<f64>) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        d.set_t_title(
            match cards {
                3 => "Where your equity goes on the turn",
                4 => "Where your equity goes on the river",
                _ => "What everyone makes by the river",
            }
            .into(),
        );
        d.set_t_map(cards == 3 || cards == 4);
        put(&self.m_t, sheet(&next.map_or([None; 52], |v| by_card(v, 0)), None));
        d.set_t_now(now.map_or(String::new(), |n| format!("Now {n:.1}%")).into());
        d.set_t_caption(if cards < 3 { "Opponents: the average of all of them." } else if next.is_none() { "Playing out every card…" } else { "Height and colour: your equity if this card comes." }.into());
    }

    /// put a question's table into the calculator
    fn open_table(&mut self, hero: &[u8], others: Vec<Option<Range>>, board: &[u8], board2: &[u8]) {
        let mut c = calc::Calc::default();
        while c.players.len() < others.len() + 1 {
            c.add_player();
        }
        c.deal_hand(0, hero);
        for (i, r) in others.into_iter().enumerate() {
            match r {
                Some(r) => {
                    c.set_mode(i + 1, Mode::Range);
                    c.players[i + 1].range = r;
                }
                None => c.set_mode(i + 1, Mode::Random),
            }
        }
        c.set_double(!board2.is_empty());
        c.set_boards(board, board2);
        c.sel_p = 0;
        self.calc = c;
        self.go(0);
        self.changed();
    }

    pub fn q_open(&mut self) {
        let q = &self.eq;
        let (hero, a, b) = (q.hero.clone(), q.board.clone(), q.board2.clone());
        self.open_table(&hero, vec![q.range.clone(); q.nopp], &a, &b);
    }

    /* ---------------- stack off or fold ---------------- */

    pub fn s_deal(&mut self) {
        self.make_way();
        let ui = self.ui();
        let d = ui.global::<Data>();
        self.spr = SprQuiz { token: self.spr.token + 1, pre: 100, started: true, ..SprQuiz::default() };
        let tok = self.spr.token;
        let mut rng = plo5::rng::Rng::new(seed());
        let spr_sel = [0.0, 3.0, 5.0, 7.0, 10.0][d.get_s_spr_sel().clamp(0, 4) as usize];
        let spr = if spr_sel > 0.0 { spr_sel } else { ((3.0 + rng.below(1000) as f64 / 1000.0 * 7.0) * 2.0).round() / 2.0 };
        let sel = d.get_s_opp_sel();
        let nopp = if sel > 0 { sel as u32 } else { 1 + rng.below(5) };
        let off = if rng.below(2) == 0 { 1.0 } else { -1.0 } * d.get_s_margin() as f64;
        d.set_s_num(d.get_s_num() + 1);
        d.set_s_err(SharedString::new());
        self.host.call(
            "/api/random",
            "street=3&count=1".into(),
            None,
            Box::new(move |reply| {
                on_ui(move |app| {
                    if app.spr.token != tok {
                        return;
                    }
                    let board = match reply {
                        Reply::Ok(v) => v["board"].as_str().unwrap_or("").to_string(),
                        Reply::Failed(e) => {
                            app.ui().global::<Data>().set_s_err(e.into());
                            return app.sync_spr();
                        }
                        Reply::Cancelled => return,
                    };
                    let pre = app.trainer_pre();
                    let band = if pre < 100 { format!("&pre={}-100", 100 - pre) } else { String::new() };
                    let q = format!("board={board}&spr={spr}&opp={nopp}&offset={off}&pot=10&runouts={}{band}", app.runouts());
                    app.host.call(
                        "/api/sprquiz",
                        q,
                        None,
                        Box::new(move |reply| {
                            on_ui(move |app| {
                                if app.spr.token != tok {
                                    return;
                                }
                                match reply {
                                    Reply::Ok(v) => {
                                        app.spr.q = Some(v);
                                        app.spr.pre = pre;
                                        app.s_next();
                                    }
                                    Reply::Failed(e) => app.ui().global::<Data>().set_s_err(e.into()),
                                    Reply::Cancelled => {}
                                }
                                app.sync_spr();
                            })
                        }),
                    );
                })
            }),
        );
        self.sync_spr();
    }

    /// what each opponent puts the stack in with
    fn s_range(&self, q: &Value) -> Range {
        let mut r = if self.spr.pre < 100 { Range::top(self.spr.pre as f64) } else { Range::default() };
        r.streets[0].band = Band { lo: q["bandLo"].as_f64().unwrap_or(0.0), hi: q["bandHi"].as_f64().unwrap_or(100.0) };
        r
    }

    fn s_next(&mut self) {
        let Some(q) = &self.spr.q else { return };
        let tok = self.spr.token;
        let board = q["board"].as_str().unwrap_or("");
        let other = self.s_range(q).spec(Boards { street: 1, single: 3 });
        let players: Vec<String> = std::iter::once(q["hand"].as_str().unwrap_or("").to_string()).chain(std::iter::repeat_n(other, q["opp"].as_u64().unwrap_or(1) as usize)).collect();
        self.host.call(
            "/api/nextcard",
            format!("runouts={}&players={}&board={board}&trials=1000000&seed=1", self.runouts(), enc(&players.join(","))),
            None,
            Box::new(move |reply| {
                on_ui(move |app| {
                    if let (true, Reply::Ok(v)) = (app.spr.token == tok, reply) {
                        app.spr.next = Some(v);
                        app.sync_spr();
                    }
                })
            }),
        );
    }

    /// the preflop choice in effect: it needs the rank table
    fn trainer_pre(&self) -> u32 {
        if self.ranks_loaded { TRAINER_PRE[self.state.settings.trainer_pre.min(TRAINER_PRE.len() - 1)] } else { 100 }
    }

    pub fn s_answer(&mut self, shove: bool) {
        let Some(q) = &self.spr.q else { return };
        if self.spr.choice.is_some() {
            return;
        }
        let good = q["equity"].as_f64().unwrap_or(0.0) >= q["eqNeeded"].as_f64().unwrap_or(0.0);
        self.spr.choice = Some(shove);
        let st = &mut self.state.stats;
        st.spr_n += 1;
        if shove == good {
            st.spr_right += 1;
            st.spr_streak += 1;
            st.spr_best = st.spr_best.max(st.spr_streak);
        } else {
            st.spr_streak = 0;
        }
        self.persist();
        self.sync_spr();
        self.ui().invoke_refocus();
    }

    pub fn s_reset(&mut self) {
        let st = &mut self.state.stats;
        (st.spr_n, st.spr_right, st.spr_streak, st.spr_best) = (0, 0, 0, 0);
        self.persist();
        self.sync_spr();
    }

    pub fn s_open(&mut self) {
        let Some(q) = &self.spr.q else { return };
        let (hero, board) = (cards_of(&q["hand"]), cards_of(&q["board"]));
        let others = vec![Some(self.s_range(q)); q["opp"].as_u64().unwrap_or(1) as usize];
        self.open_table(&hero, others, &board, &[]);
    }

    pub fn sync_spr(&self) {
        let ui = self.ui();
        let d = ui.global::<Data>();
        let ints = |v: &[u8]| rows_of(v.iter().map(|&c| c as i32));
        d.set_s_loading(self.spr.q.is_none());
        if let Some(q) = &self.spr.q {
            let f = |k: &str| q[k].as_f64().unwrap_or(0.0);
            let (hand, board) = (cards_of(&q["hand"]), cards_of(&q["board"]));
            d.set_s_hero_name(hand_name(&hand, &board, true).into());
            d.set_s_hand(ints(&hand));
            d.set_s_board(ints(&board));
            d.set_s_nopp(f("opp") as i32);
            d.set_s_where(format!("Flop, pot {}, stacks {}", calc::fmt_num(f("pot")), calc::fmt_num((f("stack") * 10.0).round() / 10.0)).into());
            d.set_s_opp(
                format!(
                    "{}, all in with the best {:.0}% on this flop",
                    if self.spr.pre < 100 { format!("Top {}% of hands", self.spr.pre) } else { "Any hand".into() },
                    f("mdf"),
                )
                .into(),
            );
            let good = f("equity") >= f("eqNeeded");
            d.set_s_good(good);
            d.set_s_equity(f("equity") as f32);
            d.set_s_needed(f("eqNeeded") as f32);
            d.set_s_choice(self.spr.choice.map_or(-1, i32::from));
            d.set_s_correct(self.spr.choice == Some(good));
            let mut sub = format!("{:.1} points {} what the pot asks for.", (f("equity") - f("eqNeeded")).abs(), if good { "more than" } else { "short of" });
            if let (false, Some(bf)) = (good, q["breakevenFold"].as_f64()) {
                sub += &format!(" Betting it all still breaks even if they fold {bf:.0}% of the time.");
            }
            if q["bandWidened"].as_bool().unwrap_or(false) {
                sub += " Their range is a little wider here, so that there are enough hands to deal.";
            }
            d.set_s_sub(sub.into());
        } else {
            d.set_s_choice(-1);
        }
        let st = &self.state.stats;
        d.set_s_stat_n(st.spr_n.to_string().into());
        d.set_s_stat_pct(if st.spr_n > 0 { format!("{:.0}%", 100.0 * st.spr_right as f64 / st.spr_n as f64) } else { "–".into() }.into());
        d.set_s_stat_streak(st.spr_streak.to_string().into());
        d.set_s_stat_best(st.spr_best.to_string().into());
        if self.state.settings.view == 2 {
            self.sync_next(self.spr.next.as_ref(), 3, self.spr.q.as_ref().and_then(|q| q["equity"].as_f64()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!((place(99.7), place(88.2), place(50.0), place(12.4)), ("Top 1%".into(), "Top 12%".into(), "Top 50%".into(), "Bottom 13%".into()));
        assert_eq!((grade(0.4).0, grade(5.0).1, grade(5.1).1, grade(30.0).1), ("Spot on", 0, 1, 2));
        let ids = |s: &str| cards_of(&Value::String(s.into()));
        assert_eq!(hand_name(&ids("AhAdKcKd7c"), &[], true), "Aces and kings, double-suited");
        assert_eq!(hand_name(&ids("AhAd"), &[], true), "");
    }
}
