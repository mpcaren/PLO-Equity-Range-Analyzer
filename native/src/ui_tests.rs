//! The interface without a window: every control on every screen must be
//! usable from the keyboard and by a screen reader. (Debug builds only:
//! they keep the element names.)

use std::cell::RefCell;
use std::rc::Rc;

use i_slint_backend_testing::{AccessibleRole as Role, ElementHandle, ElementQuery};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{AppWindow, Curve, Data, PlayerData, Preset, RangeCell, RangeItem, RunCell, SheetCell, Total, TypeBar, TypeHelp};

fn list<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// the app's window with a table, results and dialogs' contents in it
fn window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    let d = ui.global::<Data>();
    let player = |mode: i32| PlayerData { mode, cards: list(vec![-1; 5]), name: "Any hand".into(), ..Default::default() };
    d.set_players(list(vec![player(0), player(1), player(2)]));
    d.set_nplayers(3);
    d.set_player_tabs(list(vec!["P1".into(), "P2".into(), "P3".into()]));
    d.set_nboard(3);
    d.set_sel_p(1);
    d.set_sel_mode(1);
    d.set_totals(list((1..=3).map(|n| Total { n, has: true, equity: 33.3, ..Default::default() }).collect()));
    let cells = |_| list((0..52).map(|card| SheetCell { card, has: true, h: 0.5, num: "50".into(), ..Default::default() }).collect());
    d.set_cells(cells(0));
    d.set_t_cells(cells(1));
    d.set_t_map(true);
    d.set_run_cells(list((0..169).map(|i| RunCell { label: format!("{i}").into(), ..Default::default() }).collect()));
    d.set_map_on(true);
    d.set_map_rivers(true);
    // both sliders of the ranges screen
    d.set_rg_streets(2);
    d.set_rg_street(1);
    d.set_rg_board_street(1);
    d.set_rg_pre_own(true);
    d.set_rg_pre_hi(100);
    d.set_rg_own(true);
    d.set_rg_hi(100);
    d.set_rg_cells(list((0..100).map(|i| RangeCell { label: format!("{}", 100 - i).into(), on: true, h: 1.0, pct: "100%".into() }).collect()));
    d.set_rg_bars(list(vec![TypeBar { name: "Set".into(), ..Default::default() }]));
    d.set_presets(list(["Fast", "Balanced", "Precise"].map(|n| Preset { name: n.into(), sub: "1M trials".into() }).to_vec()));
    d.set_can_calc(true);
    d.set_has_result(true);
    d.set_ranges(list(vec![
        RangeItem { name: "Mine".into(), what: "AA".into(), example: false, current: false },
        RangeItem { name: "Aces".into(), what: "AA".into(), example: true, current: false },
    ]));
    d.set_curves(list(vec![Curve { who: "P1".into(), vals: list(vec![50.0; 101]), shares: list(vec!["0%".into(); 5]), ..Default::default() }]));
    d.set_types_hole(list(vec![TypeHelp { term: "AA".into(), meaning: "aces".into() }]));
    // tall enough that nothing is scrolled out of sight
    ui.window().set_size(slint::LogicalSize::new(1440.0, 2600.0));
    ui.show().unwrap();
    ui
}

/// every screen and dialog, one after the other
fn each_screen(ui: &AppWindow, mut check: impl FnMut(&str)) {
    let d = ui.global::<Data>();
    for (view, name) in ["calculator", "equity trainer", "stack-off trainer", "settings", "ranges"].iter().enumerate() {
        d.set_view(view as i32);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(1));
        check(name);
    }
    d.set_view(0);
    for tab in 1..4 {
        d.set_tab(tab);
        check(&format!("tab {tab}"));
    }
    d.set_tab(0);
    d.set_map_mode(2);
    check("every river");
    d.set_map_mode(0);
    d.set_ranges_open(true);
    check("saved ranges");
    d.set_ranges_open(false);
    d.set_types_open(true);
    check("hand types");
}

/// every element that shows (not what is clipped away)
fn elements(ui: &AppWindow) -> Vec<ElementHandle> {
    ElementQuery::from_root(ui).find_all()
}

fn rect(e: &ElementHandle) -> (f32, f32, f32, f32) {
    let (p, s) = (e.absolute_position(), e.size());
    (p.x, p.y, p.x + s.width, p.y + s.height)
}

#[test]
fn every_control_has_a_name() {
    let ui = window();
    let mut seen = 0;
    each_screen(&ui, |screen| {
        for e in elements(&ui) {
            let Some(role) = e.accessible_role() else { continue };
            if matches!(role, Role::None | Role::Text | Role::ListItem | Role::Groupbox) {
                continue;
            }
            seen += 1;
            let label = e.accessible_label().unwrap_or_default();
            assert!(!label.trim().is_empty(), "{screen}: a {role:?} without a label at {:?} ({:?})", rect(&e), e.id());
        }
    });
    assert!(seen > 300, "only {seen} controls found");
}

/// a place that reacts to the mouse belongs to something with a role, so it
/// can be reached without one
#[test]
fn nothing_needs_the_mouse() {
    let ui = window();
    let mut bad = Vec::new();
    let mut touched = 0;
    each_screen(&ui, |screen| {
        let all = elements(&ui);
        let roles: Vec<_> = all
            .iter()
            .filter(|e| !matches!(e.accessible_role(), None | Some(Role::None | Role::Text | Role::Region)))
            .map(rect)
            .collect();
        let about: Vec<_> = all.iter().filter(|e| e.type_name().as_deref() == Some("AboutSlint")).map(rect).collect();
        let knobs: Vec<_> = all.iter().filter(|e| e.accessible_role() == Some(Role::Slider)).map(rect).collect();
        for e in all.iter().filter(|e| e.type_name().as_deref() == Some("TouchArea")) {
            let t = rect(e);
            // scroll bars, a shortcut beside a number box, and Slint's own
            // logo, which opens its web site
            if e.id().is_some_and(|id| id.starts_with("ScrollBar::") || id == "Scale::pick-ta") || about.contains(&t) {
                continue;
            }
            let (w, h) = (t.2 - t.0, t.3 - t.1);
            // hidden, or a dialog and its backdrop, which Escape closes
            if w <= 0.0 || h <= 0.0 || (w > 500.0 && h > 100.0) {
                continue;
            }
            touched += 1;
            let near = |r: &(f32, f32, f32, f32)| r.0 <= t.0 + 1.0 && r.1 <= t.1 + 1.0 && r.2 >= t.2 - 1.0 && r.3 >= t.3 - 1.0;
            // the track of a range slider; its knobs are the controls
            let track = |k: &(f32, f32, f32, f32)| k.1 >= t.1 - 1.0 && k.3 <= t.3 + 1.0 && k.2 >= t.0 && k.0 <= t.2;
            if !roles.iter().any(near) && !knobs.iter().any(track) {
                bad.push(format!("{screen}: {:?} at {t:?}", e.id()));
            }
        }
    });
    assert!(touched > 200, "only {touched} mouse areas found");
    assert!(bad.is_empty(), "mouse-only places:\n{}", bad.join("\n"));
}

/// a screen reader can work the controls, not just read them
#[test]
fn controls_work_without_a_mouse() {
    let ui = window();
    let d = ui.global::<Data>();
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let note = |l: &Rc<RefCell<Vec<String>>>| {
        let l = l.clone();
        move |s: String| l.borrow_mut().push(s)
    };
    let n = note(&log);
    d.on_calculate(move || n("calculate".into()));
    let n = note(&log);
    d.on_rg_band(move |which, lo, hi| n(format!("band {which} {lo} {hi}")));
    let n = note(&log);
    d.on_rg_toggle(move |board, t| n(format!("term {board} {t}")));
    let n = note(&log);
    d.on_rg_paint(move |from, to, on| n(format!("paint {from} {to} {on}")));
    let n = note(&log);
    d.on_pick(move |card| n(format!("pick {card}")));

    let find = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label).next().unwrap_or_else(|| {
            let names: Vec<_> = elements(&ui).iter().filter_map(|e| e.accessible_label()).collect();
            panic!("no element called “{label}”; there are {names:?}")
        })
    };
    find("Calculate").invoke_accessible_default_action();
    let card = elements(&ui).into_iter().find(|e| e.accessible_label().is_some_and(|l| l.starts_with("Deal two of clubs"))).unwrap();
    card.invoke_accessible_default_action();
    d.set_view(4);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(1));
    find("Rundowns").invoke_accessible_default_action();
    let square = elements(&ui).into_iter().find(|e| e.accessible_label().is_some_and(|l| l.starts_with("Percent 100,"))).unwrap();
    square.invoke_accessible_default_action();
    let knob = |label: &'static str| {
        ElementQuery::from_root(&ui)
            .match_accessible_role(Role::Slider)
            .match_predicate(move |e| e.accessible_label().as_deref() == Some(label))
            .find_first()
            .unwrap()
    };
    knob("Before the flop, from percentile").invoke_accessible_increment_action();
    knob("Before the flop, to percentile").invoke_accessible_decrement_action();
    knob("On this flop, from percentile").invoke_accessible_increment_action();
    let want = ["calculate", "pick 0", "term false rundown", "paint 0 0 false", "band 0 1 100", "band 0 0 99", "band 1 1 100"];
    assert_eq!(*log.borrow(), want);
}
