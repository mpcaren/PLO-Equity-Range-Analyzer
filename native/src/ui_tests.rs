//! The interface without a window: every control on every screen must be
//! usable from the keyboard and by a screen reader. (Debug builds only:
//! they keep the element names.)

use std::cell::RefCell;
use std::rc::Rc;

use i_slint_backend_testing::{AccessibleRole as Role, ElementHandle, ElementQuery};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{AppWindow, Curve, Data, NextCell, PlayerData, RangeItem, TypeHelp};

fn list<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// the app's window with a table, results and dialogs' contents in it
fn window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    let d = ui.global::<Data>();
    let player = |mode: i32| PlayerData { mode, cards: list(vec![-1; 5]), hi: 100, phi: 100, fhi: 100, thi: 100, filters_open: true, start_err: "?".into(), ..Default::default() };
    d.set_players(list(vec![player(0), player(1), player(2)]));
    d.set_nplayers(3);
    d.set_player_tabs(list(vec!["P1".into(), "P2".into(), "P3".into()]));
    d.set_nboard(5);
    d.set_ranked(true);
    d.set_can_calc(true);
    d.set_has_result(true);
    d.set_ranges(list(vec![
        RangeItem { name: "Mine".into(), what: "AA".into(), example: false },
        RangeItem { name: "Aces".into(), what: "AA".into(), example: true },
    ]));
    d.set_next_cells(list((0..52).map(|card| NextCell { card, eq: 50.0, ..Default::default() }).collect()));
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
    for (view, name) in ["calculator", "equity trainer", "stack-off trainer", "settings"].iter().enumerate() {
        d.set_view(view as i32);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(1));
        check(name);
    }
    d.set_view(0);
    for tab in 0..3 {
        d.set_an_tab(tab);
        d.set_an_open(true);
        check(&format!("analysis tab {tab}"));
    }
    d.set_an_open(false);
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
            // scroll bars, a highlight under the pointer, and Slint's own
            // logo, which opens its web site
            if e.id().is_some_and(|id| id.starts_with("ScrollBar::") || id == "RangesModal::row-ta") || about.contains(&t) {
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
    d.on_set_filter(move |row, k, lo, hi| n(format!("filter {row} {k} {lo} {hi}")));
    let n = note(&log);
    d.on_toggle_term(move |row, board, t| n(format!("term {row} {board} {t}")));
    let n = note(&log);
    d.on_open_ranges(move |row| n(format!("ranges {row}")));

    let find = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label).next().unwrap_or_else(|| {
            let names: Vec<_> = elements(&ui).iter().filter_map(|e| e.accessible_label()).collect();
            panic!("no element called “{label}”; there are {names:?}")
        })
    };
    find("Calculate").invoke_accessible_default_action();
    find("Saved ranges for player 2").invoke_accessible_default_action();
    find("Rundown").invoke_accessible_default_action();
    let knob = |label: &'static str| {
        ElementQuery::from_root(&ui)
            .match_accessible_role(Role::Slider)
            .match_predicate(move |e| e.accessible_label().as_deref() == Some(label))
            .find_first()
            .unwrap()
    };
    knob("Preflop filter, from percentile").invoke_accessible_increment_action();
    knob("Preflop filter, to percentile").invoke_accessible_decrement_action();
    let want = ["calculate", "ranges 1", "term 1 false rundown", "filter 1 0 1 100", "filter 1 0 0 99"];
    assert_eq!(*log.borrow(), want);
}
