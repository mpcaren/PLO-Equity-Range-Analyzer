//! Where things live on disk, and the small JSON state file (settings and
//! the last calculator setup). Every read is forgiving: a missing or
//! malformed file just means defaults.

use std::path::{Path, PathBuf};

use plo5::api::Presets;
use serde::{Deserialize, Serialize};

use crate::calc::{Saved, SavedRange};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub precision: usize,
    pub auto: bool,
    pub build_ranks: bool,
    pub four_color: bool,
    pub reduced_motion: bool,
    pub view: usize,
    /// rank flops over every runout instead of a sample
    pub exact_flops: bool,
    /// stack-off trainer: which hands are played preflop (index)
    pub trainer_pre: usize,
    pub trainer_margin: u32,
    /// guess-equity trainer: street, opponents, what they hold, two boards
    pub quiz: [i32; 3],
    pub quiz_double: bool,
    /// 0 automatic, 1 GPU, 2 software (see platform.rs)
    pub renderer: usize,
    /// where Poker Solver is, if the user showed it
    pub solver: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { precision: 1, auto: true, build_ranks: true, four_color: true, reduced_motion: false, view: 0, exact_flops: true, trainer_pre: 2, trainer_margin: 5, quiz: [2, 0, 0], quiz_double: false, renderer: 0, solver: String::new() }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TrainerStats {
    pub eq_n: u32,
    pub eq_sum: f64,
    pub eq_best: Option<f64>,
    pub spr_n: u32,
    pub spr_right: u32,
    pub spr_streak: u32,
    pub spr_best: u32,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub settings: Settings,
    pub calc: Option<Saved>,
    pub stats: TrainerStats,
    pub ranges: Vec<SavedRange>,
}

pub struct Paths {
    pub data_dir: PathBuf,
    pub state: PathBuf,
    pub ranks: PathBuf,
    pub config: Option<PathBuf>,
}

pub fn resolve() -> Paths {
    let data_dir = dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("PLO5 Equity Lab");
    let _ = std::fs::create_dir_all(&data_dir);
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    // the repository root, where the C tools keep their copies (dev builds)
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let dev = cfg!(debug_assertions);

    let mut ranks: Vec<PathBuf> = std::env::var_os("PLO5_RANKS").map(PathBuf::from).into_iter().collect();
    if dev {
        ranks.push(repo.join("plo5rank.bin"));
    }
    ranks.push(data_dir.join("plo5rank.bin"));
    if let Some(d) = &exe_dir {
        ranks.push(d.join("plo5rank.bin"));
    }
    if !dev {
        ranks.push(repo.join("plo5rank.bin"));
    }
    let rank = ranks.iter().find(|p| p.is_file()).cloned().unwrap_or_else(|| data_dir.join("plo5rank.bin"));

    let mut cfgs: Vec<PathBuf> = std::env::var_os("PLO5_CONFIG").map(PathBuf::from).into_iter().collect();
    if dev {
        cfgs.push(repo.join("plo5config.ini"));
    }
    cfgs.push(data_dir.join("plo5config.ini"));
    if let Some(d) = &exe_dir {
        cfgs.push(d.join("plo5config.ini"));
    }
    let config = cfgs.into_iter().find(|p| p.is_file());

    let clean = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    Paths { state: data_dir.join("state.json"), ranks: clean(rank), config: config.map(clean), data_dir }
}

pub fn load_state(p: &Path) -> State {
    std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_state(p: &Path, s: &State) {
    if let Ok(text) = serde_json::to_string_pretty(s) {
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, p);
        }
    }
}

/// Poker Solver's program: where the user said, or near this one, or in the
/// usual folders of the drives in use.
pub fn find_solver(told: &str) -> Option<PathBuf> {
    let told = PathBuf::from(told);
    if told.is_file() {
        return Some(told);
    }
    let exe = std::env::current_exe().ok();
    let mut roots: Vec<PathBuf> = exe.iter().flat_map(|e| e.ancestors().skip(1)).map(Path::to_path_buf).collect();
    if cfg!(windows) {
        roots.extend(["C:\\", "D:\\", "E:\\"].map(PathBuf::from));
        roots.extend(["ProgramFiles", "LOCALAPPDATA"].iter().filter_map(std::env::var_os).map(PathBuf::from));
    }
    roots.extend(dirs::home_dir());
    solver_in(&roots)
}

fn solver_in(roots: &[PathBuf]) -> Option<PathBuf> {
    let exe = format!("poker-solver{}", std::env::consts::EXE_SUFFIX);
    let folders = ["", "Poker Solver", "poker-solver", "PokerSolver"];
    roots
        .iter()
        .flat_map(|r| folders.iter().map(move |f| r.join(f)))
        .flat_map(|d| [d.join(&exe), d.join("target").join("release").join(&exe)])
        .find(|p| p.is_file())
}

/// plo5config.ini (written by plo5setup): threads + trial presets
pub fn read_config(path: Option<&Path>) -> (usize, Presets) {
    let mut threads = 0usize;
    let mut presets = Presets::default();
    if let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) {
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            let num = || v.parse::<f64>().ok().filter(|x| *x > 0.0).map(|x| x as u64);
            match k.trim() {
                "threads" => threads = v.parse().unwrap_or(0),
                "trials_fast" => presets.0[0] = num().unwrap_or(presets.0[0]),
                "trials_balanced" => presets.0[1] = num().unwrap_or(presets.0[1]),
                "trials_precise" => presets.0[2] = num().unwrap_or(presets.0[2]),
                _ => {}
            }
        }
    }
    (threads, presets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_solver() {
        let dir = std::env::temp_dir().join(format!("plo5-solver-{}", std::process::id()));
        let at = dir.join("Poker Solver").join("target").join("release");
        std::fs::create_dir_all(&at).unwrap();
        assert_eq!(solver_in(std::slice::from_ref(&dir)), None);
        let exe = at.join(format!("poker-solver{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, "").unwrap();
        assert_eq!(solver_in(std::slice::from_ref(&dir)), Some(exe.clone()));
        assert_eq!(find_solver(&exe.display().to_string()), Some(exe));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn old_settings_load() {
        let s: State = serde_json::from_str(r#"{"settings":{"precision":2,"deck_open":false,"view":3},"stats":{"eq_n":4}}"#).unwrap();
        assert_eq!((s.settings.precision, s.settings.view, s.settings.quiz[0], s.stats.eq_n), (2, 3, 2, 4));
    }
}
