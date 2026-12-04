//! The goldfish game + rule pilot + planner. (Ported from a Python engine, since removed: lists keep insertion
//! order and ties break first-wins, like Python's min/max/sorted, so every seed still plays the game it did.)
use std::sync::OnceLock;

use crate::cards::{Card, Db, Kind, Mode, Take, What, C, T_BATTLE, T_ENCHANTMENT, T_KINDRED};
use crate::rng::PyRandom;
use crate::search::Search;
use crate::solver::{combos, find_combo, is_untap_kind, productions, regrowth_ok, ComboRes, MIN_LOOP_PRODUCTION};

#[derive(Clone, Debug)]
pub struct Opts {
    pub max_turns: i32,
    pub draw_first_turn: bool,
    pub hierarch_connect: f64,
    pub keeper_early: bool,
    pub mulligan: bool,
    pub mc: bool,
    pub mc_rollouts: usize,
    pub mc_mulligan: bool,
    pub plan: bool,
    pub plan_samples: usize,
    pub plan_horizon: i32,
    pub keeper_combo_only: bool,
    /// expected turn after mulliganing to depth n (index n), from calibration
    pub mull_table: Option<Vec<Option<f64>>>,
    /// pilot of the mulligan rollouts (keep values, calibration): 0 rule pilot, 1 planner, 2 planner + Monte Carlo
    pub mull_pilot: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Zone {
    Cz,
    Hand,
    Bf,
    Gy,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Point {
    Start,
    PreMain,
    Main,
}

#[derive(Clone, Debug)]
pub struct Perm {
    pub card: Option<C>,
    pub token: bool, // the Beast token (card None)
    pub sick: bool,
    pub tapped: bool,
    pub level: i32,
    pub renowned: bool,
    pub bonus: i32,
    pub counters: i32,
}

impl Perm {
    fn new(card: C, sick: bool) -> Perm {
        Perm { card: Some(card), token: false, sick, tapped: false, level: 0, renowned: false, bonus: 0, counters: 0 }
    }
}

/// One tap of a land for mana this turn (Arbor Elf's untap-and-tap is a tap of the land it untaps).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tap {
    pub land: C,
    pub arbor: bool,
    pub forest: bool,
    pub out: i16,
    /// how much of out is green
    pub gout: i16,
    /// -1: tapped up front ("tap everything"); k: tapped after event k (so its mana can't have paid for events <= k)
    pub after: i8,
    /// can't be moved later any more (its land was sacrificed)
    pub fixed: bool,
}

/// This turn's land taps, for plays that pay off only if a land is tapped *after* them, although "tap everything"
/// floated all the mana up front: a land aura (that land's tap then makes the aura's mana too) and Keeper of
/// Progenitus entering (it doubles the Forests tapped after it). Each such play is an event, with the pool left
/// right after paying for it; moving a tap after event k takes its mana out of every event it now follows, and the
/// pool left at each event must still cover the taps that come after it (in total and in green). Without this, each
/// play checked only its own land against the pool, and two plays could count the same mana as unspent (user's
/// seed 630369719: Wild Growth then Overgrowth, each "tapped after"; Keeper doubling the Forests that paid for it).
/// Fixed-size (no allocation when game copies clone it): a turn has far fewer land taps and such plays.
#[derive(Clone, Copy, Default)]
pub struct Ledger {
    pub taps: crate::av::Av<Tap, 48>,
    /// per event: (pool left, green left) after paying for it, minus the mana of the taps that come after it
    pub slack: crate::av::Av<(i32, i32), 16>,
    /// changes to existing taps (what-if snapshots keep only the lengths: a what-if may add taps, never change them)
    pub mods: u32,
}

impl Ledger {
    fn event(&mut self, total: i32, green: i32) -> i32 {
        self.slack.push((total, green));
        self.slack.len() as i32 - 1
    }

    /// Move these taps after event k, if every event they move past can spare their mana.
    fn defer(&mut self, taps: &[usize], k: i32) -> bool {
        for j in 0..=k {
            let (mut t, mut g) = self.slack[j as usize];
            for &i in taps {
                let tp = &self.taps[i];
                if (tp.after as i32) < j {
                    t -= tp.out as i32;
                    g -= tp.gout as i32;
                }
            }
            if t < 0 || g < 0 {
                return false;
            }
        }
        for j in 0..=k {
            for &i in taps {
                let tp = self.taps[i];
                if (tp.after as i32) < j {
                    self.slack[j as usize].0 -= tp.out as i32;
                    self.slack[j as usize].1 -= tp.gout as i32;
                }
            }
        }
        for &i in taps {
            self.taps[i].after = self.taps[i].after.max(k as i8);
        }
        self.mods += 1;
        true
    }

    /// The taps of this land: its own tap (if it was tapped for mana) and Arbor Elf's re-tap of it.
    fn taps_of(&self, land: C) -> (Option<usize>, Option<usize>) {
        let own = self.taps.iter().position(|t| t.land == land && !t.arbor && !t.fixed);
        let arbor = self.taps.iter().position(|t| t.land == land && t.arbor && !t.fixed);
        (own, arbor)
    }

    /// Keeper of Progenitus enters with this pool left after paying for it: tap as many Forests as can wait until
    /// after it (cheapest first; a land's own tap takes Arbor Elf's re-tap of it along). Returns how many.
    pub fn keeper_enters(&mut self, total: i32, green: i32) -> i32 {
        let k = self.event(total, green);
        let mut order: Vec<usize> = (0..self.taps.len()).filter(|&i| self.taps[i].forest && !self.taps[i].fixed).collect();
        order.sort_by_key(|&i| (self.taps[i].out, !self.taps[i].arbor));
        let mut n = 0;
        for i in order {
            if self.taps[i].after as i32 >= k {
                continue;
            }
            let mut group = vec![i];
            if !self.taps[i].arbor {
                if let (_, Some(a)) = self.taps_of(self.taps[i].land) {
                    if (self.taps[a].after as i32) < k {
                        group.push(a);
                    }
                }
            }
            if self.defer(&group, k) {
                for &g in &group {
                    self.taps[g].out += 1;
                    self.taps[g].gout += 1;
                }
                n += group.len() as i32;
            }
        }
        n
    }

    /// A cheap digest of everything Keeper's credit depends on (the solver's cache key).
    pub fn digest(&self) -> u64 {
        let mut h: u64 = 0x9E37_79B9_7F4A_7C15 ^ self.taps.len() as u64;
        let mut mix = |x: u64| h = (h ^ x).wrapping_mul(0x0100_0000_01B3).rotate_left(23);
        for t in self.taps.iter() {
            mix((t.out as u16 as u64) | (t.gout as u16 as u64) << 32);
            mix((t.after as u8 as u64) | (t.forest as u64) << 32 | (t.arbor as u64) << 33 | (t.fixed as u64) << 34 | (t.land as u64) << 40);
        }
        for &(a, b) in self.slack.iter() {
            mix((a as u32 as u64) | (b as u32 as u64) << 32);
        }
        h
    }

    /// What keeper_enters would give, without changing anything (the solver's what-ifs). No events yet (most
    /// turns): the same greedy fill against one budget, without copying the ledger.
    pub fn keeper_credit(&self, total: i32, green: i32) -> i32 {
        if !self.slack.is_empty() || self.taps.len() > 64 {
            return self.clone().keeper_enters(total, green);
        }
        let mut order: crate::av::Av<usize, 64> = crate::av::Av::new();
        for (i, t) in self.taps.iter().enumerate() {
            if t.forest && !t.fixed {
                order.push(i);
            }
        }
        order.as_mut_slice().sort_by_key(|&i| (self.taps[i].out, !self.taps[i].arbor));
        let mut taken = [false; 64];
        let (mut rt, mut rg, mut n) = (total, green, 0);
        for &i in order.iter() {
            if taken[i] {
                continue;
            }
            let (mut out, mut gout, mut a) = (self.taps[i].out as i32, self.taps[i].gout as i32, None);
            if !self.taps[i].arbor {
                if let (_, Some(j)) = self.taps_of(self.taps[i].land) {
                    if !taken[j] {
                        out += self.taps[j].out as i32;
                        gout += self.taps[j].gout as i32;
                        a = Some(j);
                    }
                }
            }
            if rt >= out && rg >= gout {
                rt -= out;
                rg -= gout;
                taken[i] = true;
                n += 1;
                if let Some(j) = a {
                    taken[j] = true;
                    n += 1;
                }
            }
        }
        n
    }
}

/// An option of a decision point: a card, a set of cards, or a labelled choice (Python: Card / _Choice / None).
#[derive(Clone, Debug)]
pub struct Opt {
    pub key: String, // Card.name or _Choice.name (decide dedupes on it)
    pub card: Option<C>,
    pub cards: Option<Vec<C>>, // _Choice.names for card tuples (bottoms) / name lists (Channel) as card ids
}

impl Opt {
    fn card(g: &Game, c: C) -> Opt {
        Opt { key: g.cd(c).name.clone(), card: Some(c), cards: None }
    }
}

pub type Finish<'a> = &'a dyn Fn(&mut Game, Option<&Opt>);

#[derive(Clone)]
pub struct LogEntry {
    pub turn: i32,
    pub pool_g: i32,
    pub pool_c: i32,
    pub spawns: i32,
    pub text: String,
    pub snap: Option<serde_json::Value>, // the whole state, for the viewer (Game.snaps)
}

/// A planner move (Python: (label, fn)).
#[derive(Clone)]
enum MoveFn {
    Tutor(C, Kind),
    Regrow(C, C),
    Hold,
    Channel(Vec<u16>), // card name ids
    Cast(C),
}

#[derive(Clone)]
struct Move {
    label: String,
    f: MoveFn,
}

#[derive(Clone)]
struct Snap {
    ledger: (usize, usize, u32), // lengths of the ledger's taps and events, and its change count
    pool_g: i32,
    pool_c: i32,
    pool_a: i32,
    spawns: i32,
    pact_due: i32,
    lost: bool,
    hand: Vec<C>,
    gy: Vec<C>,
    library: Vec<C>,
    lands: Vec<Perm>,
    creatures: Vec<Perm>,
    artifacts: Vec<Perm>,
    enchantments: Vec<Perm>,
    exile: Vec<C>,
    known_bottom: usize,
    sz: Zone,
    s_sick: bool,
    s_hasted: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fodder {
    Perm(usize),
    Spawn,
}

thread_local! {
    /// whatif states where no tutor / setup-Channel line works (Python: _WHATIF_NONE)
    static WHATIF_NONE: std::cell::RefCell<rustc_hash::FxHashSet<u128>> = Default::default();
}

/// Empty the what-if cache (see solver::clear_cache).
pub fn clear_cache() {
    WHATIF_NONE.with(|w| w.borrow_mut().clear());
}

/// A combo result as the viewer reads it (Python: the find_combo dict).
pub fn combo_json(r: &ComboRes) -> serde_json::Value {
    let mut v = serde_json::json!({
        "czc": r.czc, "untappers": r.untappers, "shigeki_regrowth": r.shigeki_regrowth,
        "extra_regrowths": r.extra_regrowths, "keeper": r.keeper, "equipment": r.equipment,
        "net_per_loop": r.net_per_loop, "line": r.line, "turn": r.turn,
    });
    if let Some(t) = &r.tutored {
        v["tutored"] = serde_json::json!(t);
    }
    if let Some(t) = &r.setup {
        v["setup"] = serde_json::json!(t);
    }
    v
}

fn r0_template() -> &'static PyRandom {
    static R0: OnceLock<PyRandom> = OnceLock::new();
    R0.get_or_init(|| PyRandom::new(0))
}

pub fn is_ramp1(c: &Card) -> bool {
    if c.p.suspend != 0 {
        return true;
    }
    matches!(c.kind, Kind::Dork | Kind::Arbor | Kind::Joraga | Kind::Hierarch | Kind::Molt | Kind::Rock | Kind::LandAura)
        && c.cost() <= 1
}

fn plan_relevant(k: Kind) -> bool {
    matches!(k, Kind::Tutor | Kind::Keeper | Kind::Druid | Kind::Untapper | Kind::Regrowth | Kind::HasteEquip)
}

fn sac_fodder_order(k: Kind) -> Option<i32> {
    match k {
        Kind::Body => Some(0),
        Kind::Mill => Some(1),
        Kind::Blank => Some(2),
        Kind::Dork | Kind::Arbor | Kind::Molt | Kind::Hierarch => Some(3),
        _ => None,
    }
}

fn regrow_value(k: Kind) -> i32 {
    match k {
        Kind::Mill => 50,
        Kind::Fetch | Kind::LandAura => 45,
        Kind::Tutor | Kind::SagaTutor => 20,
        _ => 0,
    }
}

/// Python's min(xs, key) / max(xs, key): the first of equal elements.
fn first_min_by<T: Copy, K: PartialOrd>(xs: impl IntoIterator<Item = T>, key: impl Fn(T) -> K) -> Option<T> {
    let mut best: Option<(T, K)> = None;
    for x in xs {
        let k = key(x);
        match &best {
            Some((_, bk)) if !(k < *bk) => {}
            _ => best = Some((x, k)),
        }
    }
    best.map(|b| b.0)
}

fn first_max_by<T: Copy, K: PartialOrd>(xs: impl IntoIterator<Item = T>, key: impl Fn(T) -> K) -> Option<T> {
    let mut best: Option<(T, K)> = None;
    for x in xs {
        let k = key(x);
        match &best {
            Some((_, bk)) if !(k > *bk) => {}
            _ => best = Some((x, k)),
        }
    }
    best.map(|b| b.0)
}

fn remove_first(v: &mut Vec<C>, c: C) {
    let i = v.iter().position(|&x| x == c).expect("list.remove(x): x not in list");
    v.remove(i);
}

/// Python repr() of a str (quote choice as CPython; the card names have no backslashes or control chars).
pub fn py_repr_str(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', "\\'"))
    }
}

pub struct Game {
    pub db: &'static Db,
    pub opts: &'static Opts,
    rng: Option<PyRandom>, // None: a fresh random.Random(0) (what clone() gives), created on first use
    pub library: Vec<C>,   // top of library = end
    pub hand: Vec<C>,
    pub gy: Vec<C>,
    pub exile: Vec<C>,
    pub lands: Vec<Perm>,
    pub creatures: Vec<Perm>,
    pub artifacts: Vec<Perm>,
    pub enchantments: Vec<Perm>,
    pub suspended: Vec<(C, i32)>,
    pub cmd: C,
    pub sz: Zone,
    pub s_sick: bool,
    pub s_hasted: bool,
    pub tax: i32,
    pub pool_g: i32,
    pub pool_c: i32,
    /// Green/colorless mana usable only for creature activated abilities (Shang-Chi).
    pub pool_a: i32,
    pub spawns: i32,
    pub pact_due: i32,
    pub lost: bool,
    pub turn: i32,
    pub land_played: bool,
    pub shriek_used: bool,
    pub result: Option<ComboRes>,
    pub mulligans: i32,
    pub clues: i32,
    pub floated: bool,
    pub log: Option<Vec<LogEntry>>, // the recorder (Python: recorder); None in copies
    pub snaps: bool,                // with log: also record a full state snapshot per entry (the viewer)
    pub search: Option<Box<Search>>,
    pub known_bottom: usize,
    pub quiet: bool,
    /// this turn's land taps and the plays that need lands tapped after them (see Ledger)
    pub ledger: Ledger,
    pub whatif_pool_g: Option<i32>,
    pub whatif_pre_keeper: i32,
    pub planning: bool,
    pub whatif_depth: i32,
    pub hold_shigeki: bool,
    pub reserve_off: bool,   // Monte Carlo chose to spend the Shigeki mana reserve this turn
    pub reserve_asked: bool, // ... and that choice has been made this turn
    pub channel_asked: i32,
    pub n_actions: i64,
    pub molt_probe: bool,
    support_held: Vec<C>,
}

macro_rules! lg {
    ($g:expr, $($arg:tt)*) => {
        if $g.tracing() {
            let s = format!($($arg)*);
            $g.push_log(s);
        }
    };
}

impl Game {
    pub fn new(db: &'static Db, opts: &'static Opts, rng: PyRandom) -> Game {
        Game {
            db,
            opts,
            rng: Some(rng),
            library: db.deck.clone(),
            hand: Vec::new(),
            gy: Vec::new(),
            exile: Vec::new(),
            lands: Vec::new(),
            creatures: Vec::new(),
            artifacts: Vec::new(),
            enchantments: Vec::new(),
            suspended: Vec::new(),
            cmd: db.cmd,
            sz: Zone::Cz,
            s_sick: false,
            s_hasted: false,
            tax: 0,
            pool_g: 0,
            pool_c: 0,
            pool_a: 0,
            spawns: 0,
            pact_due: 0,
            lost: false,
            turn: 0,
            land_played: false,
            shriek_used: false,
            result: None,
            mulligans: 0,
            clues: 0,
            floated: false,
            log: None,
            snaps: false,
            search: None,
            known_bottom: 0,
            quiet: false,
            ledger: Ledger::default(),
            whatif_pool_g: None,
            whatif_pre_keeper: 0,
            planning: true,
            whatif_depth: 0,
            hold_shigeki: false,
            reserve_off: false,
            reserve_asked: false,
            channel_asked: 0,
            n_actions: 0,
            molt_probe: false,
            support_held: Vec::new(),
        }
    }

    #[inline]
    pub fn cd(&self, c: C) -> &'static Card {
        &self.db.cards[c as usize]
    }

    pub fn set_rng(&mut self, r: PyRandom) {
        self.rng = Some(r);
    }

    pub fn rng(&mut self) -> &mut PyRandom {
        self.rng.get_or_insert_with(|| r0_template().clone())
    }

    // ------------------------------------------------------------ search support
    pub fn clone_game(&self) -> Game {
        crate::prof!(3);
        Game {
            db: self.db,
            opts: self.opts,
            rng: None,
            library: self.library.clone(),
            hand: self.hand.clone(),
            gy: self.gy.clone(),
            exile: self.exile.clone(),
            lands: self.lands.clone(),
            creatures: self.creatures.clone(),
            artifacts: self.artifacts.clone(),
            enchantments: self.enchantments.clone(),
            suspended: self.suspended.clone(),
            cmd: self.cmd,
            sz: self.sz,
            s_sick: self.s_sick,
            s_hasted: self.s_hasted,
            tax: self.tax,
            pool_g: self.pool_g,
            pool_c: self.pool_c,
            pool_a: self.pool_a,
            spawns: self.spawns,
            pact_due: self.pact_due,
            lost: self.lost,
            turn: self.turn,
            land_played: self.land_played,
            shriek_used: self.shriek_used,
            result: self.result.clone(),
            mulligans: self.mulligans,
            clues: self.clues,
            floated: self.floated,
            log: None,
            snaps: false,
            search: None,
            known_bottom: self.known_bottom,
            quiet: self.quiet,
            ledger: self.ledger.clone(),
            whatif_pool_g: self.whatif_pool_g,
            whatif_pre_keeper: self.whatif_pre_keeper,
            planning: false,
            whatif_depth: self.whatif_depth,
            hold_shigeki: self.hold_shigeki,
            reserve_off: self.reserve_off,
            reserve_asked: self.reserve_asked,
            channel_asked: self.channel_asked,
            n_actions: self.n_actions,
            molt_probe: self.molt_probe,
            support_held: self.support_held.clone(),
        }
    }

    pub fn determinize(&mut self) {
        crate::prof!(19);
        let k = self.known_bottom;
        let mut top: Vec<C> = self.library[k..].to_vec();
        self.rng().shuffle(&mut top);
        self.library.truncate(k);
        self.library.extend(top);
    }

    /// Make a choice: rules pick `default`, with search the rollouts pick. Returns the chosen option.
    pub fn decide(&mut self, label: &str, options: Vec<Opt>, finish: Finish, default: Option<Opt>, point: Point) -> Option<Opt> {
        let mut opts: Vec<Opt> = Vec::new();
        let has_default = default.is_some();
        // dedupe by key; None (no default) is never in the list
        for o in default.iter().cloned().chain(options.into_iter()) {
            if !opts.iter().any(|x| x.key == o.key) {
                opts.push(o);
            }
        }
        if self.search.is_none() || opts.len() < 2 {
            finish(self, default.as_ref());
            return default;
        }
        let mut s = self.search.take().unwrap();
        let (best, info) = s.choose(self, &opts, finish, point, if has_default { Some(0) } else { None });
        self.search = Some(s);
        let chosen = opts[best].clone();
        finish(self, Some(&chosen));
        lg!(self, "  (Monte Carlo {label}: {info})");
        Some(chosen)
    }

    // ------------------------------------------------------------------ utils
    #[inline]
    pub fn tracing(&self) -> bool {
        !self.quiet && self.log.is_some()
    }

    pub fn push_log(&mut self, text: String) {
        let snap = if self.snaps { Some(self.snapshot(&text)) } else { None };
        let e = LogEntry { turn: self.turn, pool_g: self.pool_g, pool_c: self.pool_c, spawns: self.spawns, text, snap };
        if let Some(l) = self.log.as_mut() {
            l.push(e);
        }
    }

    /// The viewer's picture of the game at a log entry (zones, mana, Shigeki, the solver's verdict).
    pub fn snapshot(&self, text: &str) -> serde_json::Value {
        use serde_json::json;
        let cn = |c: C| json!([self.cd(c).uid, self.cd(c).name]);
        let cns = |cs: &[C]| -> Vec<serde_json::Value> { cs.iter().map(|&c| cn(c)).collect() };
        let mut diag = serde_json::Map::new();
        if self.result.is_none() {
            let (_, d) = crate::solver::find_combo_diag(self);
            if let Some(b) = d.blocker {
                diag.insert("blocker".into(), json!(b));
            }
            if let Some(b) = d.best_net {
                diag.insert("best_net".into(), json!(b));
            }
            if let Some(b) = d.best_loop {
                diag.insert("best_loop".into(), json!(b));
            }
        }
        let k = self.keepers();
        let prod = productions(self, k);
        let zone = match self.sz {
            Zone::Cz => "cz",
            Zone::Hand => "hand",
            Zone::Bf => "bf",
            Zone::Gy => "gy",
        };
        let top: Vec<C> = self.library.iter().rev().take(10).copied().collect();
        let lands: Vec<serde_json::Value> = self
            .lands
            .iter()
            .map(|p| {
                let c = self.cd(p.card.unwrap());
                json!({"uid": c.uid, "name": c.name, "tapped": p.tapped, "bonus": p.bonus})
            })
            .collect();
        let creatures: Vec<serde_json::Value> = self
            .creatures
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let note = if p.level != 0 {
                    format!("level {}", p.level)
                } else if p.renowned {
                    "renowned".to_string()
                } else {
                    String::new()
                };
                match p.card {
                    Some(c) => json!({"uid": self.cd(c).uid, "name": self.cd(c).name, "sick": p.sick,
                                      "tapped": p.tapped, "note": note}),
                    None => json!({"uid": format!("tok{i}"), "name": "Beast token", "sick": p.sick,
                                   "tapped": p.tapped, "note": note}),
                }
            })
            .collect();
        let artifacts: Vec<serde_json::Value> = self
            .artifacts
            .iter()
            .map(|a| {
                let c = self.cd(a.card.unwrap());
                let note = if c.kind == Kind::Shriekhorn { format!("{} charges", a.counters) } else { String::new() };
                json!({"uid": c.uid, "name": c.name, "tapped": a.tapped, "note": note})
            })
            .collect();
        let enchantments: Vec<serde_json::Value> = self
            .enchantments
            .iter()
            .map(|e| {
                let c = self.cd(e.card.unwrap());
                let note = if c.kind == Kind::SagaTutor { format!("chapter {}", e.counters) } else { String::new() };
                json!({"uid": c.uid, "name": c.name, "note": note})
            })
            .collect();
        let suspended: Vec<serde_json::Value> =
            self.suspended.iter().map(|&(c, n)| json!([self.cd(c).uid, self.cd(c).name, n])).collect();
        json!({
            "turn": self.turn, "text": text,
            "pool": {"g": self.pool_g, "c": self.pool_c, "spawns": self.spawns, "creature_abilities": self.pool_a},
            "pact_due": self.pact_due, "lost": self.lost,
            "shigeki": {"zone": zone, "sick": self.s_sick, "hasted": self.s_hasted, "tax": self.tax},
            "hand": cns(&self.hand), "gy": cns(&self.gy), "exile": cns(&self.exile),
            "lib_n": self.library.len(), "lib_top": cns(&top),
            "lands": lands, "creatures": creatures, "artifacts": artifacts, "enchantments": enchantments,
            "suspended": suspended,
            "clues": self.clues,
            "prod": {"basics": prod.basics, "forests": prod.forests, "all": prod.all},
            "keepers": k,
            "diag": diag,
            "result": self.result.as_ref().map(combo_json),
        })
    }

    pub fn names(&self, cs: &[C]) -> String {
        let v: Vec<&str> = cs.iter().map(|&c| self.cd(c).name.as_str()).collect();
        format!("[{}]", v.join(", "))
    }

    fn perm_repr(&self, p: &Perm) -> String {
        match p.card {
            Some(c) => self.cd(c).name.clone(),
            None => "<Beast>".to_string(),
        }
    }

    #[inline]
    pub fn total(&self) -> i32 {
        self.pool_g + self.pool_c + self.spawns
    }

    pub fn discount(&self) -> i32 {
        self.artifacts.iter().filter(|p| self.cd(p.card.unwrap()).kind == Kind::Medallion).count() as i32
    }

    pub fn spell_gen(&self, c: &Card) -> i32 {
        (c.gen - if c.is_green { self.discount() } else { 0 }).max(0)
    }

    pub fn spell_cost(&self, c: &Card) -> i32 {
        self.spell_gen(c) + c.green
    }

    fn shigeki_gen(&self) -> i32 {
        (1 + if self.sz == Zone::Cz { 2 * self.tax } else { 0 } - self.discount()).max(0)
    }

    pub fn can_pay_ability(&self, gen: i32, green: i32) -> bool {
        self.pool_g + self.pool_a >= green && self.total() + self.pool_a >= gen + green
    }

    pub fn pay_ability(&mut self, gen: i32, green: i32) {
        assert!(self.can_pay_ability(gen, green));
        let a_green = self.pool_a.min(green);
        self.pool_a -= a_green;
        let a_gen = self.pool_a.min(gen);
        self.pool_a -= a_gen;
        self.pay(gen - a_gen, green - a_green);
    }

    pub fn creature_haste(&self) -> bool {
        self.creatures.iter().any(|p| p.card.map_or(false, |c| self.cd(c).kind == Kind::ShangChi))
    }

    pub fn heartbeats(&self) -> i32 {
        self.enchantments.iter().filter(|p| self.cd(p.card.unwrap()).kind == Kind::Heartbeat).count() as i32
    }

    fn orb_untaps(&mut self, n: usize) {
        let orbs = self.artifacts.iter().filter(|p| self.cd(p.card.unwrap()).kind == Kind::Orb).count();
        if n > 0 && orbs > 0 {
            let cards = self.mill((n * orbs) as i32);
            self.gy.extend_from_slice(&cards);
            lg!(self, "Mesmeric Orb: {} untaps, mill {}", n, self.names(&cards));
        }
    }

    fn heartbeat_enters(&mut self) {
        if !self.floated {
            return;
        }
        let event = self.ledger.event(self.total(), self.pool_g);
        let taps: Vec<usize> = (0..self.ledger.taps.len())
            .filter(|&i| (self.ledger.taps[i].after as i32) < event && !self.ledger.taps[i].fixed)
            .collect();
        for i in taps {
            if !self.ledger.defer(&[i], event) {
                continue;
            }
            let card = self.cd(self.ledger.taps[i].land);
            let green = card.is_forest || card.is_basic;
            self.ledger.taps[i].out += 1;
            if green {
                self.ledger.taps[i].gout += 1;
                self.pool_g += 1;
            } else {
                self.pool_c += 1;
            }
        }
    }

    #[inline]
    pub fn can_pay(&self, gen: i32, green: i32) -> bool {
        self.pool_g >= green && self.pool_g - green + self.pool_c + self.spawns >= gen
    }

    pub fn pay(&mut self, gen: i32, green: i32) {
        assert!(self.can_pay(gen, green), "pay {gen} {green} with {} {} {}", self.pool_g, self.pool_c, self.spawns);
        let mut gen = gen;
        self.pool_g -= green;
        let c = self.pool_c.min(gen);
        self.pool_c -= c;
        gen -= c;
        let g = self.pool_g.min(gen);
        self.pool_g -= g;
        gen -= g;
        self.spawns -= gen;
    }

    pub fn keepers(&self) -> i32 {
        self.creatures.iter().filter(|p| p.card.map_or(false, |c| self.cd(c).kind == Kind::Keeper)).count() as i32
    }

    fn draw(&mut self) {
        if let Some(c) = self.library.pop() {
            self.hand.push(c);
        } else {
            self.lost = true;
            lg!(self, "lose: draw from an empty library");
        }
    }

    fn mill(&mut self, n: i32) -> Vec<C> {
        crate::prof!(24);
        let mut out = Vec::new();
        let k = (n.max(0) as usize).min(self.library.len());
        for _ in 0..k {
            out.push(self.library.pop().unwrap());
        }
        out
    }

    pub fn shuffle(&mut self) {
        crate::prof!(24);
        let mut lib = std::mem::take(&mut self.library);
        self.rng().shuffle(&mut lib);
        self.library = lib;
        self.known_bottom = 0;
    }

    fn has_kind(&self, zone: &[C], kind: Kind) -> bool {
        zone.iter().any(|&c| self.cd(c).kind == kind)
    }

    pub fn eq_on_bf(&self) -> Option<i32> {
        if self.creature_haste() {
            return Some(0);
        }
        self.artifacts
            .iter()
            .filter(|a| self.cd(a.card.unwrap()).kind == Kind::HasteEquip)
            .map(|a| self.cd(a.card.unwrap()).p.equip)
            .min()
    }

    fn card_types_in_gy(&self) -> u32 {
        let mut t = 0u16;
        for &c in &self.gy {
            t |= self.cd(c).types;
        }
        let _ = (T_KINDRED, T_BATTLE);
        t.count_ones()
    }

    /// Tap a land for mana (Arbor Elf: untap it and tap it again) and record the tap in the ledger.
    fn tap_land(&mut self, card: C, bonus: i32, keepers: Option<i32>, arbor: bool) {
        let (g0, c0) = (self.pool_g, self.pool_c);
        self.produce_land(card, bonus, keepers);
        let (gout, cout) = (self.pool_g - g0, self.pool_c - c0);
        let forest = self.cd(card).is_forest;
        self.ledger.taps.push(Tap { land: card, arbor, forest, out: (gout + cout) as i16, gout: gout as i16, after: -1, fixed: false });
    }

    fn produce_land(&mut self, card: C, bonus: i32, keepers: Option<i32>) {
        let cc = self.cd(card);
        let k = match keepers {
            Some(k) => k,
            None => self.keepers(),
        };
        let y = 1 + self.heartbeats() + if cc.is_forest { k } else { 0 };
        if cc.is_forest || cc.is_basic {
            self.pool_g += y;
        } else {
            self.pool_c += y;
        }
        self.pool_g += bonus;
    }

    fn add_land(&mut self, card: C, tapped: bool) {
        let mut p = Perm::new(card, false);
        if !tapped && self.floated {
            p.tapped = true;
            self.lands.push(p);
            self.tap_land(card, 0, None, false);
        } else {
            // enters tapped: no mana this turn (it used to enter untapped, and a later float_all tapped it for mana;
            // user's seed 517463744: the spin's Forest paid for an Early Harvest that couldn't be cast)
            p.tapped = tapped;
            self.lands.push(p);
        }
    }

    fn fetch_basic(&mut self) -> Option<C> {
        for i in (0..self.library.len()).rev() {
            let c = self.cd(self.library[i]);
            if c.is_basic && c.is_land {
                return Some(self.library.remove(i));
            }
        }
        None
    }

    // ------------------------------------------------------------ mulligans
    fn hand_score(&self) -> (i32, i32) {
        let lands = self.hand.iter().filter(|&&c| self.cd(c).landish).count() as i32;
        let ramp = self.hand.iter().filter(|&&c| is_ramp1(self.cd(c))).count() as i32;
        (lands, ramp)
    }

    pub fn keepable(&self, n_mull: i32) -> bool {
        let (lands, ramp) = self.hand_score();
        if n_mull <= 1 {
            return ((2..=5).contains(&lands) && ramp >= 1) || (lands == 1 && ramp >= 2);
        }
        if n_mull == 2 {
            return (2..=5).contains(&lands);
        }
        true
    }

    fn bottom_value(&self, c: C, lands_seen: i32) -> i32 {
        let cc = self.cd(c);
        if cc.landish {
            return if lands_seen <= 3 { 100 } else if lands_seen == 4 { 40 } else { 5 };
        }
        if is_ramp1(cc) {
            return 90;
        }
        match cc.kind {
            Kind::Fetch => 60,
            Kind::Mill => 50,
            Kind::Tutor => 45,
            Kind::HasteEquip => 35,
            Kind::Untapper | Kind::Druid | Kind::Keeper | Kind::SagaTutor => 30,
            Kind::Regrowth => 25,
            Kind::Shriekhorn => 40,
            Kind::Cantrip => 20,
            Kind::Body => 10,
            _ => 5,
        }
    }

    fn mulligan(&mut self) {
        let mut n = 0;
        let (mut lands, mut ramp, mut info);
        loop {
            self.shuffle();
            self.hand = (0..7).map(|_| self.library.pop().unwrap()).collect();
            let hs = self.hand_score();
            lands = hs.0;
            ramp = hs.1;
            info = String::new();
            let keep;
            if !self.opts.mulligan {
                keep = true;
            } else if self.search.as_ref().map_or(false, |s| s.can_judge_hand(n)) {
                let mut s = self.search.take().unwrap();
                let (k, i) = s.keep_decision(self, n);
                self.search = Some(s);
                keep = k;
                info = i;
            } else {
                keep = self.keepable(n);
            }
            if keep {
                break;
            }
            lg!(self, "opening hand #{}: {} lands, {} one-mana ramp -> MULLIGAN {}", n + 1, lands, ramp, info);
            let h = std::mem::take(&mut self.hand);
            self.library.extend(h);
            n += 1;
        }
        self.mulligans = n;
        let to_bottom = (n - 1).max(0) as usize;
        let mut info2 = info;
        self.bottom(to_bottom, Some(&mut |g: &mut Game, value: Option<f64>| {
            if info2.is_empty() {
                if let Some(v) = value {
                    info2 = format!("(Monte Carlo: keep ≈ {:.2}; {} cards: always keep)", v, 7 - (n - 1).max(0));
                }
            }
            lg!(g, "opening hand #{}: {} lands, {} one-mana ramp -> KEEP {}", n + 1, lands, ramp, info2);
        }));
    }

    fn rule_bottoms(&self, to_bottom: usize) -> Vec<C> {
        let mut sorted: Vec<C> = self.hand.clone();
        sorted.sort_by_key(|&c| !self.cd(c).landish); // stable: lands first
        let mut scored: Vec<(i32, C)> = Vec::new();
        let mut lands_seen = 0;
        for c in sorted {
            if self.cd(c).landish {
                lands_seen += 1;
            }
            scored.push((self.bottom_value(c, lands_seen), c));
        }
        scored.sort_by_key(|t| t.0);
        scored.iter().take(to_bottom).map(|t| t.1).collect()
    }

    pub fn put_bottom(&mut self, cards: &[C]) {
        for &c in cards {
            remove_first(&mut self.hand, c);
            self.library.insert(0, c);
        }
        self.known_bottom = cards.len();
        lg!(self, "put on bottom: {}", self.names(cards));
    }

    pub fn bottom(&mut self, to_bottom: usize, announce: Option<&mut dyn FnMut(&mut Game, Option<f64>)>) {
        let mut choice: Vec<C> = if to_bottom > 0 { self.rule_bottoms(to_bottom) } else { Vec::new() };
        let mut info: Option<String> = None;
        let mut value: Option<f64> = None;
        if to_bottom > 0 && self.search.is_some() && self.opts.mc_mulligan {
            let mut key = |cs: &[C]| -> Vec<String> {
                let mut v: Vec<String> = cs.iter().map(|&c| self.cd(c).name.clone()).collect();
                v.sort();
                v
            };
            let label = |g: &Game, cs: &[C]| -> String {
                let v: Vec<&str> = cs.iter().map(|&c| g.cd(c).name.as_str()).collect();
                format!("bottom {}", v.join(", "))
            };
            let mut options = vec![Opt { key: label(self, &choice), card: None, cards: Some(choice.clone()) }];
            let mut seen = vec![key(&choice)];
            let hand = self.hand.clone();
            combos(hand.len(), to_bottom, |idx| {
                let sub: Vec<C> = idx.iter().map(|&i| hand[i]).collect();
                let k = key(&sub);
                if !seen.contains(&k) {
                    seen.push(k);
                    options.push(Opt { key: label(self, &sub), card: None, cards: Some(sub) });
                }
                false
            });
            if options.len() > 1 {
                let finish = |g: &mut Game, o: Option<&Opt>| {
                    let cs = o.unwrap().cards.clone().unwrap();
                    g.put_bottom(&cs);
                };
                let mut s = self.search.take().unwrap();
                let (best, i) = s.choose(self, &options, &finish, Point::Start, Some(0));
                value = Some(s.last_value);
                self.search = Some(s);
                choice = options[best].cards.clone().unwrap();
                info = Some(i);
            }
        }
        if let Some(a) = announce {
            a(self, value);
        }
        if to_bottom > 0 {
            self.put_bottom(&choice);
            if let Some(i) = info {
                if !i.is_empty() {
                    lg!(self, "  (Monte Carlo mulligan bottoms: {i})");
                }
            }
        }
    }

    // ------------------------------------------------------------ main loop
    pub fn run(&mut self) -> Option<i32> {
        self.floated = false;
        self.mulligan();
        self.play_from(Point::Start)
    }

    pub fn play_from(&mut self, point: Point) -> Option<i32> {
        let t0;
        if point == Point::Start {
            t0 = 1;
        } else {
            let done = if point == Point::PreMain { self.main_phase() } else { self.check() || self.main_loop() };
            if done {
                return Some(self.turn);
            }
            self.end_turn();
            t0 = self.turn + 1;
        }
        for t in t0..=self.opts.max_turns {
            self.turn = t;
            if self.lost {
                return None;
            }
            if self.take_turn() {
                return Some(t);
            }
        }
        None
    }

    pub fn take_turn(&mut self) -> bool {
        self.begin_turn(true);
        if self.lost {
            return false;
        }
        if self.main_phase() {
            return true;
        }
        self.end_turn();
        false
    }

    fn begin_turn(&mut self, draw: bool) {
        crate::prof!(20);
        let untaps = self.lands.iter().chain(&self.creatures).chain(&self.artifacts).filter(|p| p.tapped).count();
        for p in self.lands.iter_mut().chain(self.creatures.iter_mut()).chain(self.artifacts.iter_mut()) {
            p.tapped = false;
            p.sick = false;
        }
        self.s_sick = false;
        self.pool_g = 0;
        self.pool_c = 0;
        self.pool_a = 0;
        self.land_played = false;
        self.shriek_used = false;
        self.floated = false;
        self.ledger = Ledger::default();
        self.hold_shigeki = false;
        self.reserve_off = false;
        self.reserve_asked = false;
        self.support_held.clear();
        self.orb_untaps(untaps);
        // upkeep: suspend (iterate a snapshot, as Python's `for s in list(self.suspended)`)
        let snapshot: Vec<C> = self.suspended.iter().map(|s| s.0).collect();
        for c in snapshot {
            let i = self.suspended.iter().position(|s| s.0 == c).unwrap();
            self.suspended[i].1 -= 1;
            if self.suspended[i].1 <= 0 {
                self.suspended.remove(i);
                if self.cd(c).kind == Kind::Fetch {
                    if let Some(land) = self.fetch_basic() {
                        self.add_land(land, false);
                    }
                    self.shuffle();
                    self.gy.push(c);
                } else {
                    self.creatures.push(Perm::new(c, false)); // suspend gives haste
                }
                lg!(self, "suspend resolves: {}", self.cd(c).name);
            }
        }
        for _ in 0..self.pact_due {
            self.upkeep_mana();
            if !self.can_pay(2, 2) {
                self.lost = true;
                lg!(self, "lose: cannot pay Summoner's Pact upkeep (2GG)");
                return;
            }
            self.pay(2, 2);
            lg!(self, "pay Summoner's Pact upkeep (2GG)");
        }
        if self.pact_due > 0 {
            // mana empties between steps: what the upkeep tapped is gone, and those taps can't wait for later plays
            self.pool_g = 0;
            self.pool_c = 0;
            self.ledger = Ledger::default();
        }
        self.pact_due = 0;
        // draw
        if draw && (self.turn > 1 || self.opts.draw_first_turn) {
            self.draw();
            if self.tracing() {
                let last = self.hand.last().map(|&c| self.cd(c).name.clone()).unwrap_or_default();
                lg!(self, "=== TURN {} === untap, draw {}", self.turn, last);
            }

        } else {
            lg!(self, "=== TURN {} === untap (no draw)", self.turn);
        }
        // sagas
        let snapshot: Vec<C> = self.enchantments.iter().map(|e| e.card.unwrap()).collect();
        for c in snapshot {
            if self.cd(c).kind != Kind::SagaTutor {
                continue;
            }
            let i = match self.enchantments.iter().position(|e| e.card == Some(c)) {
                Some(i) => i,
                None => continue,
            };
            self.enchantments[i].counters += 1;
            let n = self.enchantments[i].counters;
            if n == 2 {
                self.huntsman_ch2();
            } else if n >= 3 {
                self.enchantments.remove(i);
                self.gy.push(c);
            }
        }
    }

    fn upkeep_mana(&mut self) {
        for i in 0..self.lands.len() {
            if self.can_pay(2, 2) {
                return;
            }
            if !self.lands[i].tapped {
                self.lands[i].tapped = true;
                let (card, bonus) = (self.lands[i].card.unwrap(), self.lands[i].bonus);
                self.tap_land(card, bonus, None, false);
            }
        }
        for i in 0..self.creatures.len() {
            if self.can_pay(2, 2) {
                return;
            }
            let p = &self.creatures[i];
            if p.tapped || (p.sick && !self.creature_haste()) {
                continue;
            }
            let c = match p.card {
                Some(c) => c,
                None => continue,
            };
            match self.cd(c).kind {
                Kind::Dork => {
                    if self.cd(c).p.colorless {
                        self.pool_c += self.cd(c).p.mana;
                    } else {
                        self.pool_g += self.cd(c).p.mana;
                    }
                    self.creatures[i].tapped = true;
                }
                Kind::Joraga if p.level >= 1 => {
                    self.pool_g += 2;
                    self.creatures[i].tapped = true;
                }
                Kind::Hierarch if p.renowned => {
                    self.pool_g += 1;
                    self.creatures[i].tapped = true;
                }
                Kind::Arbor => {
                    let forests: Vec<usize> =
                        (0..self.lands.len()).filter(|&j| self.cd(self.lands[j].card.unwrap()).is_forest).collect();
                    if let Some(j) = first_max_by(forests, |j| (self.lands[j].tapped, self.lands[j].bonus)) {
                        if self.lands[j].tapped {
                            self.orb_untaps(1);
                        }
                        self.lands[j].tapped = true;
                        let (land, bonus) = (self.lands[j].card.unwrap(), self.lands[j].bonus);
                        self.tap_land(land, bonus, None, true);
                        self.creatures[i].tapped = true;
                    }
                }
                Kind::Molt => {
                    if let Some(x) = self.expendable_gy_card() {
                        remove_first(&mut self.gy, x);
                        self.exile.push(x);
                        self.creatures[i].tapped = true;
                        self.pool_g += 1;
                    }
                }
                _ => {}
            }
        }
        for i in 0..self.artifacts.len() {
            if self.can_pay(2, 2) {
                return;
            }
            let c = self.cd(self.artifacts[i].card.unwrap());
            if !self.artifacts[i].tapped && c.kind == Kind::Rock {
                self.pool_c += c.p.mana;
                self.artifacts[i].tapped = true;
            }
        }
    }

    pub fn end_turn(&mut self) {
        crate::prof!(21);
        for i in 0..self.creatures.len() {
            let p = &self.creatures[i];
            if p.card.map_or(false, |c| self.cd(c).kind == Kind::Hierarch) && !p.renowned && !p.sick {
                let r = self.rng().random();
                if r < self.opts.hierarch_connect {
                    self.creatures[i].renowned = true;
                    lg!(self, "combat: Honored Hierarch connects, becomes renowned");
                }
            }
        }
        while self.hand.len() > 7 {
            let c = first_min_by(self.hand.clone(), |c| self.bottom_value(c, 5)).unwrap();
            remove_first(&mut self.hand, c);
            self.gy.push(c);
            lg!(self, "discard to hand size: {}", self.cd(c).name);
        }
    }

    pub fn check(&mut self) -> bool {
        if self.check_once() {
            return true;
        }
        if self.land_regrow_check() {
            return true;
        }
        let molts = self.untapped_molts();
        let x = if !molts.is_empty() { self.expendable_gy_card() } else { None };
        let x = match x {
            Some(x) if !self.molt_probe => x,
            _ => return false,
        };
        let mut c = self.clone_game();
        c.quiet = true;
        c.molt_probe = true;
        c.creatures[molts[0]].tapped = true;
        remove_first(&mut c.gy, x);
        c.pool_g += 1;
        if !c.check_once() {
            return false;
        }
        self.creatures[molts[0]].tapped = true;
        remove_first(&mut self.gy, x);
        self.exile.push(x);
        self.pool_g += 1;
        lg!(self, "Molt Tender: exile {} for mana", self.cd(x).name);
        self.check_once()
    }

    /// The land drop is unused and no land is in hand: a regrowth that returns a land from the graveyard, played at
    /// once, may be what the combo needs (seed 998805484: Recollect a Forest, then Keeper + Early Harvest loops).
    /// Keeper from hand is cast first in that line, so it still doubles the Forests paying for the regrowth.
    fn land_regrow_check(&mut self) -> bool {
        if self.land_played || self.whatif_depth > 0 || self.hand.iter().any(|&c| self.cd(c).is_land) {
            return false;
        }
        let land = first_min_by(self.gy.iter().copied().filter(|&c| self.cd(c).is_land), |c| {
            let cc = self.cd(c);
            (!cc.is_forest) as i32 * 2 + (!cc.is_basic) as i32
        });
        let land = match land {
            Some(l) => l,
            None => return false,
        };
        let mut regs: Vec<C> = self
            .hand
            .iter()
            .copied()
            .filter(|&r| {
                let rc = self.cd(r);
                rc.kind == Kind::Regrowth && regrowth_ok(rc, self.cd(land)) && self.can_pay(self.spell_gen(rc), rc.green)
            })
            .collect();
        regs.sort_by_key(|&r| self.spell_cost(self.cd(r)));
        regs.dedup_by_key(|r| self.cd(*r).name_id);
        for r in regs {
            let mut c = self.clone_game();
            c.quiet = true;
            if !c.land_regrow_apply(r, land) {
                continue;
            }
            let found = c.check_once();
            c.whatif_pool_g = None;
            if !found {
                continue;
            }
            lg!(self, "{} -> {} to play it (enables the combo)", self.cd(r).name, self.cd(land).name);
            self.land_regrow_apply(r, land);
            let ok = self.check_once();
            self.whatif_pool_g = None;
            return ok;
        }
        false
    }

    fn land_regrow_apply(&mut self, r: C, land: C) -> bool {
        let before = self.pool_g;
        if !self.m_regrow(r, land) {
            return false;
        }
        self.play_land();
        self.float_all();
        // Keeper from hand goes first: it doubles the Forest mana that paid for the regrowth too
        self.whatif_pool_g = Some(before + (self.pool_g - before + self.spell_cost(self.cd(r))).max(0));
        true
    }

    fn check_once(&mut self) -> bool {
        if self.lost {
            return false;
        }
        crate::prof!(18);
        if self.result.is_some() {
            return true;
        }
        let h = crate::solver::state_hash(self);
        let mut res = crate::solver::find_combo_keyed(self, h.finish());
        if res.is_none() {
            let mut wk = h;
            self.whatif_extra(&mut wk);
            let key = wk.finish();
            if !WHATIF_NONE.with(|w| w.borrow().contains(&key)) {
                res = self.tutor_whatif();
                if res.is_none() {
                    res = self.setup_channel_whatif();
                }
                if res.is_none() {
                    WHATIF_NONE.with(|w| {
                        let mut w = w.borrow_mut();
                        if w.len() >= 1_000_000 {
                            w.clear();
                        }
                        w.insert(key);
                    });
                }
            }
            if res.is_none() {
                for c in self.hand.clone() {
                    if !matches!(self.cd(c).kind, Kind::Medallion | Kind::Heartbeat | Kind::ShangChi) {
                        continue;
                    }
                    let mut probe = self.clone_game();
                    probe.quiet = true;
                    if probe.m_cast(c) {
                        if let Some(r) = find_combo(&probe) {
                            self.m_cast(c);
                            res = Some(r);
                            break;
                        }
                    }
                }
            }
        }
        if let Some(mut r) = res {
            r.turn = self.turn;
            let s = if self.tracing() { Some(self.combo_repr(&r)) } else { None };
            self.result = Some(r); // before the log entry, so its snapshot shows the result
            if let Some(s) = s {
                lg!(self, "*** INFINITE: {s}");
            }
            return true;
        }
        false
    }

    /// Everything the tutor / setup-Channel what-ifs depend on beyond the solver state (Python: whatif_key,
    /// minus the solver state itself, which the caller has already pushed). Lists end with SEP; -2 = absent.
    fn whatif_extra(&self, k: &mut impl crate::solver::KeySink) {
        crate::prof!(17);
        use crate::solver::SEP;
        k.push(self.pool_c);
        k.push(self.spawns);
        let mut traverse_or_analyze = false;
        let mut reunion = false;
        for zone in [&self.hand, &self.gy] {
            for &c in zone.iter() {
                let cc = self.cd(c);
                if cc.kind == Kind::Tutor {
                    k.push(c as i32);
                    match cc.p.mode {
                        Mode::Traverse | Mode::Analyze => traverse_or_analyze = true,
                        Mode::Reunion => reunion = true,
                        Mode::Archdruid | Mode::Rhythm | Mode::Evolution | Mode::Summons | Mode::Pact | Mode::None => {}
                    }
                }
            }
            k.push(SEP);
        }
        if traverse_or_analyze {
            for &c in &self.gy {
                k.push(c as i32);
            }
            k.push(SEP);
        } else {
            k.push(-2);
        }
        if reunion {
            for p in &self.creatures {
                if let Some(c) = p.card {
                    k.push(c as i32);
                }
            }
            k.push(SEP);
            for &c in &self.hand {
                if self.cd(c).is_creature {
                    k.push(c as i32);
                }
            }
            k.push(SEP);
        } else {
            k.push(-2);
        }
        k.push(self.library.iter().any(|&c| self.cd(c).kind == Kind::Keeper) as i32);
        k.push(self.library.iter().any(|&c| self.cd(c).kind == Kind::Druid) as i32);
    }

    /// Python repr of the result dict (for logs)
    pub fn combo_repr(&self, r: &ComboRes) -> String {
        let opt = |o: &Option<String>| o.as_ref().map_or("None".to_string(), |s| py_repr_str(s));
        let list = |v: &Vec<String>| format!("[{}]", v.iter().map(|s| py_repr_str(s)).collect::<Vec<_>>().join(", "));
        let mut s = format!(
            "{{'czc': {}, 'untappers': {}, 'shigeki_regrowth': {}, 'extra_regrowths': {}, 'keeper': {}, 'equipment': {}, 'net_per_loop': {}, 'line': {}",
            opt(&r.czc), list(&r.untappers), py_repr_str(&r.shigeki_regrowth), list(&r.extra_regrowths),
            opt(&r.keeper), opt(&r.equipment), r.net_per_loop, py_repr_str(&r.line)
        );
        if let Some(t) = &r.tutored {
            s += &format!(", 'tutored': {}", py_repr_str(t));
        }
        if let Some(t) = &r.setup {
            s += &format!(", 'setup': {}", py_repr_str(t));
        }
        s += &format!(", 'turn': {}}}", r.turn);
        s
    }

    fn main_phase(&mut self) -> bool {
        crate::prof!(22);
        self.play_land();
        self.float_all();
        lg!(self, "tap everything: {} green + {} colorless floating", self.pool_g, self.pool_c);
        self.activate_shriekhorn();
        if self.check() {
            return true;
        }
        self.maybe_plan();
        if self.check() {
            return true;
        }
        self.main_loop()
    }

    /// One pass of the priority list: the index of the action taken, or None.
    fn step(&mut self) -> Option<usize> {
        self.step_skip(&[]).map(|a| a.min(24))
    }

    /// step() without the actions in `skip` (ids: 0..24 act(), 24 support, 25 Gift, 26 creature tutor).
    fn step_skip(&mut self, skip: &[usize]) -> Option<usize> {
        crate::prof!(23);
        (24..27).chain(0..24).filter(|a| !skip.contains(a)).find(|&a| self.play(a))
    }

    /// One main-loop play by id: step_skip's ids, plus 100 aura_first and 101 mill_first.
    fn play(&mut self, a: usize) -> bool {
        match a {
            24 => self.a_support(),
            25 => self.a_gift(),
            26 => self.a_creature_tutor(),
            100 => self.aura_first(),
            101 => self.mill_first(),
            _ => self.act(a),
        }
    }

    /// Next upkeep can pay every Summoner's Pact due (always true without a debt or on the last turn).
    fn pact_safe(&self) -> bool {
        if self.pact_due == 0 || self.turn >= self.opts.max_turns {
            return true;
        }
        let mut c = self.clone_game();
        c.quiet = true;
        c.whatif_depth += 1;
        c.end_turn();
        c.turn += 1;
        c.begin_turn(false);
        !c.lost
    }

    /// With a Pact due: the next play that either wins now or keeps next upkeep's payment, tried on a copy first
    /// (Molt Tender exiling the last spare card, a Spawn or a creature spent can each leave it unpaid).
    fn guarded_play(&mut self) -> bool {
        let mut skip: Vec<usize> = Vec::new();
        loop {
            let mut c = self.clone_game();
            c.quiet = true;
            let a = if !skip.contains(&100) && c.aura_first() {
                100
            } else if !skip.contains(&101) && c.mill_first() {
                101
            } else {
                match c.step_skip(&skip) {
                    Some(a) => a,
                    None => return false,
                }
            };
            if c.check() || c.pact_safe() {
                return self.play(a);
            }
            skip.push(a);
        }
    }

    /// Main-loop actions that mill (put library cards into the graveyard).
    const MILL_ACTS: [usize; 3] = [9, 13, 23];
    /// Main-loop actions that neither look at the library nor depend on the graveyard: milling before them gives
    /// the same game plus what the mill shows.
    const PLAIN_ACTS: [usize; 11] = [0, 1, 2, 3, 4, 5, 10, 19, 20, 21, 22];

    /// Mill (or a land aura) first. If this turn's next plays are plain ones followed by a mill, mill before them when that changes
    /// nothing else: the plain plays then the mill (as main_loop would play them, combo checks included), and on a
    /// copy with an empty library (so it can't peek at what the mill hits) the mill then the same plain plays, must
    /// end with the same mana.
    /// A land aura that pays for itself at once (what it adds this turn, Arbor Elf's untap included, is at least its
    /// cost) goes before any other spending: cast later it can only add less (the enchanted land's and Arbor Elf's
    /// mana may be spent by then), and it shows nothing.
    fn aura_first(&mut self) -> bool {
        let auras: Vec<C> = self.hand.iter().copied().filter(|&c| self.cd(c).kind == Kind::LandAura).collect();
        for c in auras {
            let mut probe = self.clone_game();
            probe.quiet = true;
            if probe.cast_land_aura(c) && probe.pool_g >= self.pool_g && probe.total() >= self.total() {
                return self.cast_land_aura(c);
            }
        }
        false
    }

    fn mill_first(&mut self) -> bool {
        crate::prof!(23);
        let auras = |g: &Game| -> Vec<C> { g.hand.iter().copied().filter(|&c| g.cd(c).kind == Kind::LandAura).collect() };
        let can_mill = self.hand.iter().any(|&c| {
            let cc = self.cd(c);
            matches!(cc.kind, Kind::Mill | Kind::Shriekhorn) || (cc.kind == Kind::Regrowth && cc.p.mill != 0)
        }) || !self.untapped_molts().is_empty();
        let can_mill = can_mill && !self.library.is_empty();
        if !can_mill && auras(self).is_empty() {
            return false;
        }
        // the usual order, as main_loop plays it (real library: tutors and Molt Tender's mana probe may search it;
        // only its mana is compared)
        let mut plain = self.clone_game();
        plain.quiet = true;
        let mut seq = Vec::new();
        let (m, aura) = loop {
            plain.maybe_spend_reserve();
            let before = auras(&plain);
            match plain.step() {
                Some(a) => {
                    let after = auras(&plain);
                    if let Some(&c) = before.iter().find(|c| !after.contains(c)) {
                        break (a, Some(c));
                    }
                    if Self::MILL_ACTS.contains(&a) && can_mill {
                        break (a, None);
                    }
                    if !Self::PLAIN_ACTS.contains(&a) || seq.len() >= 30 {
                        return false;
                    }
                    seq.push(a);
                    if plain.check() {
                        return false;
                    }
                }
                None => return false,
            }
        };
        if seq.is_empty() {
            return false;
        }
        let mut probe = self.clone_game();
        probe.quiet = true;
        if aura.is_none() {
            probe.library.clear(); // so the check can't peek at what the mill hits
        }
        let ok = match aura {
            Some(c) => probe.cast_land_aura(c),
            None => probe.act(m),
        };
        if !ok {
            return false;
        }
        for &a in &seq {
            probe.maybe_spend_reserve();
            if probe.step() != Some(a) {
                return false;
            }
        }
        match aura {
            // a land aura adds more when cast before the other spending (the enchanted land and Arbor Elf's
            // untap stay unspent): first if that is more mana, all else the same
            Some(c) => {
                if probe.pool_g < plain.pool_g || probe.total() <= plain.total() {
                    return false;
                }
                lg!(self, "{} first: the plays before it don't change and it adds {} more", self.cd(c).name, probe.total() - plain.total());
                self.cast_land_aura(c)
            }
            None => {
                if (probe.pool_g, probe.pool_c, probe.spawns) != (plain.pool_g, plain.pool_c, plain.spawns) {
                    return false;
                }
                lg!(self, "mill first: the plays before it don't change and keep the same mana");
                self.act(m)
            }
        }
    }

    fn act(&mut self, a: usize) -> bool {
        {
            match a {
                0 => self.a_land_drop(),
                1 => self.a_sol_ring(),
                2 => self.a_ramp1(),
                3 => self.a_regrow_shigeki(),
                4 => self.a_joraga(),
                5 => self.a_flare_free(),
                6 => self.a_big_ramp(),
                7 => self.a_spin(),
                8 => self.a_channel_value(),
                9 => self.a_mill(),
                10 => self.a_equipment(),
                11 => self.a_land_tutor(),
                12 => self.a_regrowth_value(),
                13 => self.a_grapple(),
                14 => self.a_huntsman(),
                15 => self.a_cantrip(),
                16 => self.a_clue(),
                17 => self.a_fodder(),
                18 => self.a_haste_spin(),
                19 => self.a_keeper(),
                20 => self.a_setup_keeper(),
                21 => self.a_cast_shigeki(),
                22 => self.a_molt_mana(),
                _ => self.a_molt_mill(),
            }
        }
    }

    /// What the next main-loop step does on a copy, with or without the Shigeki mana reserve.
    #[allow(clippy::type_complexity)]
    fn step_result(&self, reserve_off: bool) -> (Option<usize>, Vec<C>, Vec<C>, i32, i32, i32, Zone, Vec<Option<C>>, usize, usize, usize) {
        let mut c = self.clone_game();
        c.quiet = true;
        c.reserve_off = reserve_off;
        let i = c.step();
        let cr: Vec<Option<C>> = c.creatures.iter().map(|p| p.card).collect();
        (i, c.hand, c.gy, c.pool_g, c.pool_c, c.spawns, c.sz, cr, c.artifacts.len(), c.enchantments.len(), c.lands.len())
    }

    /// Monte Carlo decision, once per turn, as soon as keeping mana for Shigeki changes the next play:
    /// keep it (the rules), spend it and cast Shigeki with what is left, or spend it and keep Shigeki in hand.
    fn maybe_spend_reserve(&mut self) {
        crate::prof!(26);
        if self.search.is_none() || self.reserve_asked || self.reserve() == 0 {
            return;
        }
        if self.step_result(false) == self.step_result(true) {
            return;
        }
        self.reserve_asked = true;
        let ch = |k: &str| Opt { key: k.to_string(), card: None, cards: None };
        let keep = ch("keep mana for Shigeki");
        let mut options = vec![keep.clone(), ch("spend it (Shigeki gets what's left)")];
        if self.sz == Zone::Hand && !self.hold_shigeki {
            options.push(ch("spend it, keep Shigeki in hand"));
        }
        let finish = |g: &mut Game, o: Option<&Opt>| {
            g.reserve_asked = true;
            let k = o.unwrap().key.as_str();
            g.reserve_off = k != "keep mana for Shigeki";
            if k == "spend it, keep Shigeki in hand" {
                g.hold_shigeki = true;
            }
        };
        self.decide("spare mana", options, &finish, Some(keep), Point::Main);
    }

    fn main_loop(&mut self) -> bool {
        let mut guard = 0;
        while guard < 60 && !self.lost {
            guard += 1;
            self.maybe_spend_reserve();
            let acted = if self.pact_due > 0 {
                self.guarded_play()
            } else {
                self.aura_first() || self.mill_first() || self.step().is_some()
            };
            if acted {
                self.n_actions += 1;
                if self.check() {
                    return true;
                }
            } else {
                break;
            }
        }
        false
    }

    fn a_support(&mut self) -> bool {
        for c in self.hand.clone() {
            if !matches!(self.cd(c).kind, Kind::Medallion | Kind::Heartbeat | Kind::Orb | Kind::ShangChi)
                || self.support_held.contains(&c)
                || !self.affordable(c, 0, true)
            {
                continue;
            }
            if self.search.is_none() {
                return self.m_cast(c);
            }
            let cast = Opt::card(self, c);
            let hold = Opt { key: format!("hold {}", self.cd(c).name), card: None, cards: None };
            let finish = |g: &mut Game, o: Option<&Opt>| {
                if o.unwrap().card.is_some() {
                    g.m_cast(c);
                } else {
                    g.support_held.push(c);
                }
            };
            self.decide(&format!("cast {} now", self.cd(c).name), vec![cast.clone(), hold], &finish, Some(cast), Point::Main);
            return true;
        }
        false
    }

    fn a_gift(&mut self) -> bool {
        for c in self.hand.clone() {
            if self.cd(c).kind != Kind::Gift || !self.affordable(c, 0, true) {
                continue;
            }
            let n = self.hand.iter().filter(|&&x| x != c && self.cd(x).is_green).count()
                + (self.sz == Zone::Hand) as usize;
            // Shigeki (an enchantment creature) in the graveyard comes back first
            let shigeki = self.sz == Zone::Gy && n > 0;
            let mut targets: Vec<C> = self.gy.iter().copied()
                .filter(|&x| self.cd(x).types & T_ENCHANTMENT != 0)
                .collect();
            targets.sort_by_key(|&x| -self.want_score(x));
            targets.truncate(n - shigeki as usize);
            if targets.is_empty() && !shigeki {
                continue;
            }
            remove_first(&mut self.hand, c);
            self.pay(self.spell_gen(self.cd(c)), self.cd(c).green);
            if shigeki {
                self.sz = Zone::Hand;
            }
            for &x in &targets {
                remove_first(&mut self.gy, x);
                self.hand.push(x);
            }
            self.gy.push(c);
            lg!(self, "cast Rofellos's Gift: reveal {} green cards, return {}{}", n,
                if shigeki { "Shigeki " } else { "" }, self.names(&targets));
            return true;
        }
        false
    }

    fn a_creature_tutor(&mut self) -> bool {
        for t in self.hand.clone() {
            if !matches!(self.cd(t).p.mode, Mode::Archdruid | Mode::Rhythm | Mode::Summons | Mode::Pact) {
                continue;
            }
            let mut targets: Vec<C> = self.library.iter().copied()
                .filter(|&x| self.tutor_options(t, x).map_or(false, |o| self.can_pay(o.0, o.1)))
                .collect();
            targets.sort_by_key(|&x| {
                let kind = self.cd(x).kind;
                let priority = match kind {
                    Kind::Keeper if self.keepers() == 0 && !self.has_kind(&self.hand, kind) => 100,
                    Kind::Druid if !self.hand.iter().chain(&self.gy).any(|&c| is_untap_kind(self.cd(c).kind)) => 95,
                    Kind::ShangChi if self.eq_on_bf().is_none() => 90,
                    _ => self.want_score(x),
                };
                -priority
            });
            let target = match targets.first() {
                Some(&c) => c,
                None => continue,
            };
            let opt = self.tutor_options(t, target).unwrap();
            if !self.leaves_reserve(opt.0, opt.1, 0) {
                continue;
            }
            if self.cd(t).p.mode == Mode::Pact {
                let mut probe = self.clone_game();
                probe.quiet = true;
                probe.whatif_depth += 1;
                probe.do_tutor(t, target, opt);
                if !probe.pact_safe() {
                    continue;
                }
            }
            let options: Vec<Opt> = targets.iter().map(|&c| Opt::card(self, c)).collect();
            let finish = |g: &mut Game, x: Option<&Opt>| {
                let target = x.unwrap().card.unwrap();
                let opt = g.tutor_options(t, target).unwrap();
                g.do_tutor(t, target, opt);
            };
            self.decide(&format!("{} target", self.cd(t).name), options, &finish, Some(Opt::card(self, target)), Point::Main);
            return true;
        }
        false
    }

    // ------------------------------------------------------------ mana
    fn play_land(&mut self) {
        let lands: Vec<C> = self.hand.iter().copied().filter(|&c| self.cd(c).is_land).collect();
        if lands.is_empty() {
            return;
        }
        let c = lands.iter().copied().find(|&c| self.cd(c).is_forest).unwrap_or(lands[0]);
        remove_first(&mut self.hand, c);
        self.add_land(c, false);
        self.land_played = true;
        lg!(self, "play land {}", self.cd(c).name);
    }

    fn float_all(&mut self) {
        let k = self.keepers();
        for i in 0..self.lands.len() {
            if !self.lands[i].tapped {
                self.lands[i].tapped = true;
                let (card, bonus) = (self.lands[i].card.unwrap(), self.lands[i].bonus);
                self.tap_land(card, bonus, Some(k), false);
            }
        }
        for i in 0..self.creatures.len() {
            let p = &self.creatures[i];
            if (p.sick && !self.creature_haste()) || p.tapped || p.card.is_none() {
                continue;
            }
            let cc = self.cd(p.card.unwrap());
            match cc.kind {
                Kind::Dork if cc.p.colorless => self.pool_c += cc.p.mana,
                Kind::Dork => self.pool_g += cc.p.mana,
                Kind::Joraga if p.level >= 1 => self.pool_g += 2,
                Kind::Hierarch if p.renowned => self.pool_g += 1,
                Kind::Molt => continue,
                Kind::ShangChi => self.pool_a += 2,
                Kind::Arbor => {
                    let forests: Vec<usize> = (0..self.lands.len()).filter(|&j| self.cd(self.lands[j].card.unwrap()).is_forest).collect();
                    if !forests.is_empty() {
                        let best = first_max_by(forests, |j| self.lands[j].bonus).unwrap();
                        if self.lands[best].tapped {
                            self.orb_untaps(1);
                        }
                        let (card, bonus) = (self.lands[best].card.unwrap(), self.lands[best].bonus);
                        self.tap_land(card, bonus, None, true);
                    }
                }
                _ => continue,
            }
            self.creatures[i].tapped = true;
        }
        for a in self.artifacts.iter_mut() {
            let cc = &self.db.cards[a.card.unwrap() as usize];
            if cc.kind == Kind::Rock && !a.tapped {
                a.tapped = true;
                self.pool_c += cc.p.mana;
            }
        }
        self.floated = true;
    }

    fn untapped_molts(&self) -> Vec<usize> {
        (0..self.creatures.len())
            .filter(|&i| {
                let p = &self.creatures[i];
                p.card.map_or(false, |c| self.cd(c).kind == Kind::Molt) && !p.sick && !p.tapped
            })
            .collect()
    }

    fn a_molt_mana(&mut self) -> bool {
        crate::prof!(35);
        crate::prof!(6);
        if self.molt_probe {
            return false;
        }
        if let Some(&pi) = self.untapped_molts().first() {
            let x = match self.expendable_gy_card() {
                None => return false,
                Some(x) => x,
            };
            let mut c = self.clone_game();
            c.quiet = true;
            c.molt_probe = true;
            c.creatures[pi].tapped = true;
            remove_first(&mut c.gy, x);
            c.pool_g += 1;
            let before = c.n_actions;
            if !(c.check() || c.main_loop() || c.n_actions > before) {
                return false;
            }
            self.creatures[pi].tapped = true;
            remove_first(&mut self.gy, x);
            self.exile.push(x);
            self.pool_g += 1;
            lg!(self, "Molt Tender: exile {} for mana", self.cd(x).name);
            return true;
        }
        false
    }

    fn a_molt_mill(&mut self) -> bool {
        crate::prof!(35);
        if let Some(&pi) = self.untapped_molts().first() {
            self.creatures[pi].tapped = true;
            let m = self.mill(1);
            self.gy.extend_from_slice(&m);
            lg!(self, "Molt Tender mills {}", self.names(&m));
            return true;
        }
        false
    }

    fn expendable_gy_card(&self) -> Option<C> {
        let lands: Vec<C> = self.gy.iter().copied().filter(|&c| self.cd(c).is_land).collect();
        if lands.len() >= 2 {
            return Some(lands[0]);
        }
        self.gy.iter().copied().find(|&c| matches!(self.cd(c).kind, Kind::Blank | Kind::Body))
    }

    fn reserve(&self) -> i32 {
        if self.reserve_off {
            return 0;
        }
        let t = self.total();
        let spin = (2 - self.pool_a.min(2)).max(0);
        let cast = self.shigeki_gen() + 1;
        // with haste equipment on the battlefield, Shigeki from hand / the command zone can also equip and spin
        if matches!(self.sz, Zone::Hand | Zone::Cz) && !self.hold_shigeki {
            if let Some(e) = self.eq_on_bf() {
                let full = cast + e + spin;
                if t >= full {
                    return full;
                }
            }
        }
        if self.sz == Zone::Bf && self.s_sick && !self.s_hasted && !self.creature_haste() {
            if let Some(e) = self.eq_on_bf() {
                if t >= e + spin {
                    return e + spin;
                }
            }
        }
        match self.sz {
            Zone::Bf if !self.s_sick || self.s_hasted || self.creature_haste() => {
                if t >= cast + spin {
                    cast + spin
                } else if t >= spin {
                    spin
                } else {
                    0
                }
            }
            Zone::Cz => {
                let c = cast;
                if t >= c {
                    c
                } else {
                    0
                }
            }
            Zone::Hand => {
                if t >= cast && !self.hold_shigeki {
                    cast
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    fn spare(&self) -> i32 {
        self.total() - self.reserve()
    }

    fn leaves_reserve(&self, gen: i32, green: i32, gain_g: i32) -> bool {
        let r = self.reserve();
        if r == 0 {
            return true;
        }
        let (g, c, s) = (self.pool_g - green, self.pool_c, self.spawns);
        let c_used = c.min(gen);
        let g_used = g.min(gen - c_used);
        let s_used = gen - c_used - g_used;
        let (g, c, s) = (g - g_used + gain_g, c - c_used, s - s_used);
        g + c + s >= r && g >= r.div_euclid(2)
    }

    fn affordable(&self, c: C, extra_gen: i32, respect_reserve: bool) -> bool {
        let cc = self.cd(c);
        let gen = self.spell_gen(cc) + extra_gen;
        if !self.can_pay(gen, cc.green) {
            return false;
        }
        !respect_reserve || self.leaves_reserve(gen, cc.green, 0)
    }

    // ------------------------------------------------------------ actions
    /// A land that reached the hand after the land step (Satyr Wayfinder, Town Greeter, ...) still uses the
    /// turn's land drop; it enters untapped and taps for mana like the rest.
    fn a_land_drop(&mut self) -> bool {
        crate::prof!(36);
        if self.land_played || !self.hand.iter().any(|&c| self.cd(c).is_land) {
            return false;
        }
        self.play_land();
        true
    }

    fn a_sol_ring(&mut self) -> bool {
        crate::prof!(36);
        for c in self.hand.clone() {
            let cc = self.cd(c);
            if cc.kind == Kind::Rock && self.can_pay(self.spell_gen(cc), cc.green) {
                remove_first(&mut self.hand, c);
                self.pay(self.spell_gen(cc), cc.green);
                let mut p = Perm::new(c, false);
                p.tapped = true;
                self.artifacts.push(p);
                self.pool_c += cc.p.mana;
                lg!(self, "cast {}", cc.name);
                return true;
            }
        }
        false
    }

    fn a_ramp1(&mut self) -> bool {
        crate::prof!(31);
        let mut cands: Vec<C> = self.hand.iter().copied().filter(|&c| is_ramp1(self.cd(c)) && self.cd(c).kind != Kind::Rock).collect();
        // Suspend before a land aura when the land drop is used and a land waits in hand: the suspended land comes a
        // turn sooner, and the aura cast next turn pays for itself (another land pays, its land is tapped after it).
        // User's seed 258080630 (Wild Growth over Search for Tomorrow on turn 1). Not when a mana creature is also
        // a candidate (that ordering measured worse). Rule pilot -0.0014 +- 0.0006 turns over 200k paired games.
        let suspend_first = self.land_played
            && self.hand.iter().any(|&c| self.cd(c).is_land)
            && !cands.iter().any(|&c| self.cd(c).kind != Kind::LandAura && self.cd(c).p.suspend == 0);
        cands.sort_by_key(|&c| {
            let (aura, susp) = (self.cd(c).kind == Kind::LandAura, self.cd(c).p.suspend != 0);
            if suspend_first { (!susp, !aura) } else { (!aura, susp) }
        });
        for c in cands {
            let cc = self.cd(c);
            if cc.p.suspend != 0 {
                if self.turn <= 3 && self.can_pay(0, 1) && self.leaves_reserve(0, 1, 0) {
                    remove_first(&mut self.hand, c);
                    self.pay(0, 1);
                    self.suspended.push((c, cc.p.suspend));
                    lg!(self, "suspend {}", cc.name);
                    return true;
                }
                continue;
            }
            if cc.kind == Kind::LandAura {
                if self.cast_land_aura(c) {
                    return true;
                }
                continue;
            }
            if self.affordable(c, 0, true) {
                remove_first(&mut self.hand, c);
                self.pay(self.spell_gen(cc), cc.green);
                self.creatures.push(Perm::new(c, true));
                lg!(self, "cast {}", cc.name);
                return true;
            }
        }
        false
    }

    /// Mana a land aura on lands[t] adds this turn, and the ledger with it. All lands are tapped up front ("tap
    /// everything"), so the aura only pays off now if its land can be tapped after it (the aura paid with other
    /// mana) and / or Arbor Elf can untap that land after it instead of the Forest it untapped. Both must fit the
    /// ledger: the mana that paid for this aura and every earlier such play can't come from taps moved after them.
    /// Returns (total gain, own-tap gain, Arbor Elf gain, ledger).
    fn aura_gain(&self, t: usize, c: C) -> (i32, i32, i32, Ledger) {
        let cc = self.cd(c);
        let b = cc.p.bonus;
        let land = self.lands[t].card.unwrap();
        let lc = self.cd(land);
        // the pool right after paying for the aura (as pay() pays)
        let mut g = self.pool_g - cc.green;
        let gen = self.spell_gen(cc);
        let c_used = self.pool_c.min(gen);
        g -= g.min(gen - c_used);
        let total = self.total() - self.spell_cost(cc);
        let mut base = self.ledger.clone();
        let k = base.event(total, g);
        let (own, arb_t) = base.taps_of(land);
        let arb_else = base.taps.iter().position(|tp| tp.arbor && !tp.fixed && tp.land != land);
        let mut best = (0, 0, 0, self.ledger.clone());
        // own: the land's own tap waits (Arbor Elf's re-tap of it too); arb_here: only Arbor Elf's re-tap of this land
        // waits; arb_move: Arbor Elf untaps this Forest after the aura instead of the one it untapped
        for (use_own, arb_here, use_arb) in [(true, false, true), (true, false, false), (false, true, false), (false, false, true)] {
            let mut l = base.clone();
            let (mut g_own, mut g_arb) = (0, 0);
            if use_own || arb_here {
                let group: Vec<usize> = if use_own { own.into_iter().chain(arb_t).collect() } else { arb_t.into_iter().collect() };
                if group.is_empty() || !l.defer(&group, k) {
                    continue;
                }
                for &i in &group {
                    l.taps[i].out += b as i16;
                    l.taps[i].gout += b as i16;
                }
                g_own = b * group.iter().filter(|&&i| !l.taps[i].arbor).count() as i32;
                g_arb = b * group.iter().filter(|&&i| l.taps[i].arbor).count() as i32;
            }
            if use_arb {
                // Arbor Elf untaps this Forest after the aura instead of the one it untapped
                let a = match arb_else {
                    Some(a) if lc.is_forest => a,
                    _ => continue,
                };
                let new_out = 1 + self.keepers() + self.lands[t].bonus + b;
                if new_out <= l.taps[a].out as i32 || !l.defer(&[a], k) {
                    continue;
                }
                g_arb += new_out - l.taps[a].out as i32;
                l.taps[a].land = land;
                l.taps[a].out = new_out as i16;
                l.taps[a].gout = new_out as i16;
            }
            if g_own + g_arb > best.0 {
                best = (g_own + g_arb, g_own, g_arb, l);
            }
        }
        best
    }

    fn cast_land_aura(&mut self, c: C) -> bool {
        let cc = self.cd(c);
        let targets: Vec<usize> = if cc.p.forest_only {
            (0..self.lands.len()).filter(|&i| self.cd(self.lands[i].card.unwrap()).is_forest).collect()
        } else {
            (0..self.lands.len()).collect()
        };
        if targets.is_empty() {
            return false;
        }
        let gen = self.spell_gen(cc);
        if !self.can_pay(gen, cc.green) {
            return false;
        }
        let t = first_min_by(targets, |i| (!self.cd(self.lands[i].card.unwrap()).is_forest, self.lands[i].bonus)).unwrap();
        let (gain_all, gain, arbor, ledger) = self.aura_gain(t, c);
        if !self.leaves_reserve(gen, cc.green, gain_all) {
            return false;
        }
        if self.total() - self.spell_cost(cc) < 0 {
            return false;
        }
        remove_first(&mut self.hand, c);
        self.pay(gen, cc.green);
        self.lands[t].bonus += cc.p.bonus;
        self.pool_g += gain_all;
        self.ledger = ledger;
        self.enchantments.push(Perm::new(c, false));
        let tn = &self.cd(self.lands[t].card.unwrap()).name;
        let ae = if arbor > 0 { format!("; Arbor Elf untaps it after the aura: +{arbor}") } else { String::new() };
        if gain != 0 {
            lg!(self, "cast {} on {} (paid with other mana; that {} is tapped after it: +{}{})", cc.name, tn, tn, gain, ae);
        } else if arbor > 0 {
            lg!(self, "cast {} on {} (that {} paid for it{})", cc.name, tn, tn, ae);
        } else {
            lg!(self, "cast {} on {} (that {} paid for it: extra mana from next turn)", cc.name, tn, tn);
        }
        true
    }

    fn a_joraga(&mut self) -> bool {
        crate::prof!(36);
        for i in 0..self.creatures.len() {
            let p = &self.creatures[i];
            if p.card.map_or(false, |c| self.cd(c).kind == Kind::Joraga) && p.level == 0 {
                // an untapped, non-sick Joraga taps for GG right away: the level-up costs no mana this turn
                let back = if !p.sick && !p.tapped { 2 } else { 0 };
                if self.can_pay_ability(1, 1) && self.leaves_reserve(1, 1, back + self.pool_a.min(2)) {
                    self.pay_ability(1, 1);
                    let p = &mut self.creatures[i];
                    p.level = 1;
                    if !p.sick && !p.tapped {
                        p.tapped = true;
                        self.pool_g += 2;
                    }
                    lg!(self, "level up Joraga");
                    return true;
                }
            }
        }
        false
    }

    fn sac_fodder(&self, nontoken_green: bool, exclude_dorks: bool) -> Option<Fodder> {
        let mut best: Option<usize> = None;
        let mut best_k = 99;
        for (i, p) in self.creatures.iter().enumerate() {
            let k;
            match p.card {
                None => {
                    if nontoken_green {
                        continue;
                    }
                    k = -1;
                }
                Some(c) => {
                    let cc = self.cd(c);
                    let mut kk = sac_fodder_order(cc.kind).unwrap_or(99);
                    if exclude_dorks && kk == 3 {
                        continue;
                    }
                    if cc.kind == Kind::Hierarch && p.renowned {
                        kk = 3;
                    }
                    k = kk;
                }
            }
            if k < best_k {
                best = Some(i);
                best_k = k;
            }
        }
        if best.is_none() && !nontoken_green && self.spawns > 0 {
            return Some(Fodder::Spawn);
        }
        best.map(Fodder::Perm)
    }

    fn sacrifice(&mut self, f: Fodder) {
        match f {
            Fodder::Spawn => self.spawns -= 1,
            Fodder::Perm(i) => {
                let p = self.creatures.remove(i);
                if let Some(c) = p.card {
                    self.gy.push(c);
                }
            }
        }
    }

    fn a_flare_free(&mut self) -> bool {
        crate::prof!(36);
        for c in self.hand.clone() {
            let cc = self.cd(c);
            if cc.name == "Flare of Cultivation" || (cc.kind == Kind::Fetch && cc.p.alt_sac) {
                let p = match self.sac_fodder(true, false) {
                    Some(Fodder::Perm(i)) => i,
                    _ => return false,
                };
                let prepr = self.perm_repr(&self.creatures[p]);
                remove_first(&mut self.hand, c);
                self.sacrifice(Fodder::Perm(p));
                self.resolve_fetch(c, false);
                lg!(self, "cast {} (alt cost, sac {} )", cc.name, prepr);
                return true;
            }
        }
        false
    }

    fn resolve_fetch(&mut self, c: C, kicked: bool) {
        let p = &self.cd(c).p;
        let mut n = p.n;
        if kicked && p.kicked_n != 0 {
            n = p.kicked_n;
        }
        if p.threshold_n != 0 && self.gy.len() >= 7 {
            n = p.threshold_n;
        }
        for _ in 0..n {
            let land = if p.any_land {
                self.library.iter().rposition(|&x| self.cd(x).is_land && self.cd(x).is_forest)
                    .or_else(|| self.library.iter().rposition(|&x| self.cd(x).is_land))
                    .map(|i| self.library.remove(i))
            } else if p.forest_search {
                self.library.iter().rposition(|&x| self.cd(x).is_land && self.cd(x).is_forest)
                    .map(|i| self.library.remove(i))
            } else {
                self.fetch_basic()
            };
            if let Some(land) = land {
                self.add_land(land, p.tapped);
            }
        }
        for _ in 0..p.to_hand {
            if let Some(land) = self.fetch_basic() {
                self.hand.push(land);
            }
        }
        self.shuffle();
        self.gy.push(c);
    }

    fn fetch_value(&self, c: C) -> i32 {
        let cc = self.cd(c);
        let p = &cc.p;
        if p.kicked_n != 0 && self.sac_fodder(false, false).is_some() {
            return 0;
        }
        if cc.kind == Kind::LandAura {
            return 1;
        }
        if p.sac_land || p.sac_lands > 0 {
            return 2;
        }
        if p.threshold_n != 0 && self.gy.len() >= 7 {
            return 3;
        }
        5
    }

    fn a_big_ramp(&mut self) -> bool {
        crate::prof!(31);
        let mut cands: Vec<C> = self
            .hand
            .iter()
            .copied()
            .filter(|&c| {
                let cc = self.cd(c);
                (cc.kind == Kind::Fetch && !is_ramp1(cc)) || (cc.kind == Kind::LandAura && cc.cost() > 1)
            })
            .collect();
        let turn = self.turn;
        cands.extend(self.hand.iter().copied().filter(|&c| self.cd(c).p.suspend != 0 && turn > 3));
        let keys: Vec<i32> = cands.iter().map(|&c| self.fetch_value(c)).collect();
        let mut order: Vec<usize> = (0..cands.len()).collect();
        order.sort_by_key(|&i| keys[i]);
        let cands: Vec<C> = order.into_iter().map(|i| cands[i]).collect();
        for c in cands {
            let cc = self.cd(c);
            if cc.kind == Kind::LandAura {
                if self.cast_land_aura(c) {
                    return true;
                }
                continue;
            }
            if cc.kind == Kind::Dork {
                if self.affordable(c, 0, true) {
                    remove_first(&mut self.hand, c);
                    self.pay(self.spell_gen(cc), cc.green);
                    self.creatures.push(Perm::new(c, true));
                    lg!(self, "cast {}", cc.name);
                    return true;
                }
                continue;
            }
            if cc.p.threshold_n != 0 && self.gy.len() < 7 && self.can_activate() && self.can_pay_ability(1, 1) {
                continue; // spin Shigeki first: its mill may turn on threshold (the lands enter tapped anyway)
            }
            let mut immediate = 0;
            let mut kicked = false;
            if cc.p.kicked_n != 0 && self.sac_fodder(false, false).is_some() {
                kicked = true;
                immediate = if cc.p.tapped { 0 } else { cc.p.kicked_n };
            } else if !cc.p.tapped {
                immediate = cc.p.n;
            }
            if cc.p.sac_land && self.lands.len() < 3 {
                continue;
            }
            if cc.p.sac_lands > 0 && self.lands.iter().filter(|l| l.bonus == 0).count() < cc.p.sac_lands as usize {
                continue;
            }
            let fodder = if kicked { self.sac_fodder(false, false) } else { None };
            let spawn_cost = if fodder == Some(Fodder::Spawn) { 1 } else { 0 };
            self.spawns -= spawn_cost;
            let gen = self.spell_gen(cc);
            if !self.can_pay(gen, cc.green) || !self.leaves_reserve(gen, cc.green, immediate) {
                self.spawns += spawn_cost;
                continue;
            }
            remove_first(&mut self.hand, c);
            self.pay(gen, cc.green);
            if kicked {
                if let Some(Fodder::Perm(i)) = fodder {
                    self.sacrifice(Fodder::Perm(i));
                }
            }
            if cc.p.sac_land {
                let victim = first_min_by(0..self.lands.len(), |i| (self.lands[i].bonus > 0, self.cd(self.lands[i].card.unwrap()).is_forest)).unwrap();
                let v = self.lands.remove(victim);
                for tp in self.ledger.taps.as_mut_slice().iter_mut().filter(|tp| Some(tp.land) == v.card) {
                    tp.fixed = true;
                }
                self.ledger.mods += 1;
                self.gy.push(v.card.unwrap());
            }
            for _ in 0..cc.p.sac_lands {
                let victim = first_min_by((0..self.lands.len()).filter(|&i| self.lands[i].bonus == 0),
                    |i| self.cd(self.lands[i].card.unwrap()).is_forest).unwrap();
                let v = self.lands.remove(victim);
                for tp in self.ledger.taps.as_mut_slice().iter_mut().filter(|tp| Some(tp.land) == v.card) {
                    tp.fixed = true;
                }
                self.ledger.mods += 1;
                self.gy.push(v.card.unwrap());
            }
            self.resolve_fetch(c, kicked);
            lg!(self, "cast {} {}", cc.name, if kicked { "(kicked)" } else { "" });
            return true;
        }
        false
    }

    // --- Shigeki
    fn can_activate(&self) -> bool {
        self.sz == Zone::Bf && (!self.s_sick || self.s_hasted || self.creature_haste())
    }

    fn shigeki_activate(&mut self) {
        self.pay_ability(1, 1);
        self.shigeki_activate_paid();
    }

    fn shigeki_activate_paid(&mut self) {
        self.sz = Zone::Hand;
        self.s_hasted = false;
        let mut top = self.mill(4);
        let lands: Vec<C> = top.iter().copied().filter(|&c| self.cd(c).is_land).collect();
        if !lands.is_empty() {
            let land = lands.iter().copied().find(|&c| self.cd(c).is_forest).unwrap_or(lands[0]);
            remove_first(&mut top, land);
            self.add_land(land, true);
        }
        self.gy.extend_from_slice(&top);
        if self.tracing() {
            let l1: Vec<C> = lands.iter().take(1).copied().collect();
            lg!(self, "spin Shigeki, milled {} land: {}", self.names(&top), self.names(&l1));
        }
    }

    fn cast_shigeki(&mut self) {
        if self.sz == Zone::Cz {
            self.pay(self.shigeki_gen(), 1);
            self.tax += 1;
        } else {
            self.pay(self.shigeki_gen(), 1);
        }
        self.sz = Zone::Bf;
        self.s_sick = true;
        self.s_hasted = false;
        lg!(self, "cast Shigeki");
    }

    fn a_spin(&mut self) -> bool {
        crate::prof!(29);
        if !self.can_activate() || !self.can_pay_ability(1, 1) {
            return false;
        }
        let before = self.gy.len();
        self.shigeki_activate();
        if !self.check() {
            // Python slicing: gy[before:] is empty if the graveyard shrank (Molt Tender exile)
            let relevant = self.gy.get(before..).unwrap_or(&[]).iter().any(|&c| plan_relevant(self.cd(c).kind));
            if relevant {
                self.maybe_plan();
            }
        }
        true
    }

    fn a_haste_spin(&mut self) -> bool {
        crate::prof!(36);
        let eq = match self.eq_on_bf() {
            Some(e) if !self.hold_shigeki => e,
            _ => return false,
        };
        if self.sz == Zone::Hand && self.can_pay(eq + self.shigeki_gen() + 2, 1) {
            self.cast_shigeki();
        }
        if self.sz == Zone::Bf && !self.can_activate() && self.can_pay_ability(eq + self.shigeki_gen() + 2, 1) {
            self.pay(eq, 0);
            self.s_hasted = true;
            lg!(self, "equip haste to Shigeki");
        }
        if self.can_activate() && self.can_pay_ability(self.shigeki_gen() + 2, 1) {
            self.shigeki_activate();
            if self.check() {
                return true;
            }
            if self.can_pay(self.shigeki_gen(), 1) {
                self.cast_shigeki();
            }
            return true;
        }
        self.haste_spin_no_recast(eq)
    }

    /// With mana to equip and activate but not to recast: equip and spin anyway (dig 4 cards; Shigeki ends in
    /// hand, where the combo starts from anyway). Mana left floating would be lost at end of turn.
    fn haste_spin_no_recast(&mut self, eq: i32) -> bool {
        if self.sz != Zone::Bf || self.can_activate() || !self.can_pay_ability(eq + 1, 1) {
            return false;
        }
        self.pay_ability(1, 1); // activation first: the equip's generic must not spend its green
        self.pay(eq, 0);
        self.s_hasted = true;
        lg!(self, "equip haste to Shigeki");
        self.shigeki_activate_paid();
        true
    }

    fn combo_possible_soon(&self) -> bool {
        crate::prof!(27);
        let reg = |z: &[C]| z.iter().any(|&c| self.cd(c).kind == Kind::Regrowth);
        if !reg(&self.hand) && !reg(&self.gy) {
            return false;
        }
        let unt = |z: &[C]| z.iter().any(|&c| is_untap_kind(self.cd(c).kind));
        let tut = |z: &[C]| z.iter().any(|&c| self.cd(c).kind == Kind::Tutor);
        if !(unt(&self.hand)
            || unt(&self.gy)
            || self.creatures.iter().any(|p| p.card.map_or(false, |c| self.cd(c).kind == Kind::Druid))
            || tut(&self.hand)
            || tut(&self.gy))
        {
            return false;
        }
        let mut k = self.keepers();
        if k == 0 {
            let has = |z: &[C]| z.iter().any(|&c| self.cd(c).kind == Kind::Keeper);
            k = if has(&self.hand) || has(&self.gy) || has(&self.library) { 1 } else { 0 };
        }
        productions(self, k).all + 2 * (1 + k) >= MIN_LOOP_PRODUCTION
    }

    fn next_turn_combo(&self, recast: bool) -> bool {
        crate::prof!(5);
        if self.turn >= self.opts.max_turns {
            return false;
        }
        let mut c = self.clone_game();
        c.quiet = true;
        if recast {
            c.cast_shigeki();
        }
        c.end_turn();
        c.turn += 1;
        c.begin_turn(false);
        c.play_land();
        c.float_all();
        c.check()
    }

    fn a_cast_shigeki(&mut self) -> bool {
        crate::prof!(28);
        if self.hold_shigeki && self.sz == Zone::Hand {
            return false;
        }
        if self.sz == Zone::Hand
            && self.turn >= 3
            && self.can_pay(self.shigeki_gen(), 1)
            && self.combo_possible_soon()
            && self.next_turn_combo(false)
            && !self.next_turn_combo(true)
        {
            self.hold_shigeki = true;
            lg!(self, "keep Shigeki in hand: next turn's combo needs it there");
            return false;
        }
        if self.sz == Zone::Cz || self.sz == Zone::Hand {
            if self.can_pay(self.shigeki_gen(), 1) {
                self.cast_shigeki();
                return true;
            }
        }
        false
    }

    // --- mill / card selection
    fn want_score(&self, c: C) -> i32 {
        let cc = self.cd(c);
        let k = cc.kind;
        if k == Kind::HasteEquip {
            return if !(self.has_kind(&self.hand, Kind::HasteEquip) || self.eq_on_bf().is_some()) { 90 } else { 3 };
        }
        if k == Kind::Keeper {
            return if !self.has_kind(&self.hand, Kind::Keeper) && self.keepers() == 0 { 80 } else { 5 };
        }
        if cc.is_land {
            return if !self.hand.iter().any(|&x| self.cd(x).is_land) { 70 } else { 30 };
        }
        if is_ramp1(cc) {
            return if self.turn <= 4 { 60 } else { 15 };
        }
        match k {
            Kind::LandAura | Kind::Fetch => 50,
            Kind::Druid => 40,
            Kind::Mill => 35,
            Kind::Shriekhorn => 25,
            Kind::Body => 10,
            _ => 1,
        }
    }

    fn pick(&self, cards: &[C], pred: impl Fn(&Card) -> bool) -> Option<C> {
        let cands: Vec<C> = cards.iter().copied().filter(|&c| pred(self.cd(c))).collect();
        first_max_by(cands, |c| self.want_score(c))
    }

    fn resolve_mill_spell(&mut self, c: C) {
        let cc = self.cd(c);
        let p = &cc.p;
        let mut top = self.mill(p.n);
        if p.spawn != 0 {
            self.spawns += p.spawn;
        }
        if p.take == Take::LandsAll {
            let got: Vec<C> = top.iter().copied().filter(|&x| self.cd(x).is_land).collect();
            for &x in &got {
                remove_first(&mut top, x);
                self.hand.push(x);
            }
            self.gy.extend_from_slice(&top);
            lg!(self, "cast {} milled {} took {}", cc.name, self.names(&top), self.names(&got));
            return;
        }
        let take_land = p.take == Take::Land;
        let pred = move |x: &Card| if take_land { x.is_land } else { x.is_permanent };
        let finish = |g: &mut Game, x: Option<&Opt>| {
            let mut rest = top.clone();
            let mut took: Vec<C> = Vec::new();
            if let Some(o) = x {
                let xc = o.card.unwrap();
                remove_first(&mut rest, xc);
                g.hand.push(xc);
                took.push(xc);
            }
            g.gy.extend_from_slice(&rest);
            lg!(g, "cast {} milled {} took {}", cc.name, g.names(&rest), g.names(&took));
        };
        let options: Vec<Opt> = top.iter().copied().filter(|&x| pred(self.cd(x))).map(|x| Opt::card(self, x)).collect();
        let default = self.pick(&top, pred).map(|x| Opt::card(self, x));
        self.decide(&format!("take from {}", cc.name), options, &finish, default, Point::Main);
    }

    fn cast_mill(&mut self, c: C) -> bool {
        self.cast_mill_r(c, true)
    }

    fn cast_mill_r(&mut self, c: C, respect_reserve: bool) -> bool {
        if !self.affordable(c, 0, respect_reserve) {
            return false;
        }
        let cc = self.cd(c);
        remove_first(&mut self.hand, c);
        self.pay(self.spell_gen(cc), cc.green);
        if cc.is_creature {
            self.creatures.push(Perm::new(c, true));
        } else {
            self.gy.push(c);
        }
        self.resolve_mill_spell(c);
        true
    }

    fn a_mill(&mut self) -> bool {
        crate::prof!(30);
        let mut cands: Vec<C> = self.hand.iter().copied().filter(|&c| matches!(self.cd(c).kind, Kind::Mill | Kind::Shriekhorn)).collect();
        cands.sort_by_key(|&c| self.cd(c).cost() - self.cd(c).p.spawn);
        for c in cands {
            let cc = self.cd(c);
            if cc.kind == Kind::Shriekhorn {
                if self.affordable(c, 0, true) {
                    remove_first(&mut self.hand, c);
                    self.pay(self.spell_gen(cc), cc.green);
                    let mut p = Perm::new(c, false);
                    p.counters = cc.p.charges;
                    self.artifacts.push(p);
                    lg!(self, "cast {}", cc.name);
                    self.activate_shriekhorn();
                    return true;
                }
                continue;
            }
            if self.cast_mill(c) {
                return true;
            }
        }
        false
    }

    fn activate_shriekhorn(&mut self) {
        for i in 0..self.artifacts.len() {
            let a = &self.artifacts[i];
            let cc = self.cd(a.card.unwrap());
            if cc.kind == Kind::Shriekhorn && !a.tapped && a.counters > 0 {
                self.artifacts[i].tapped = true;
                self.artifacts[i].counters -= 1;
                let m = self.mill(cc.p.n);
                self.gy.extend_from_slice(&m);
                lg!(self, "Shriekhorn mills {}", self.names(&m));
            }
        }
    }

    fn a_equipment(&mut self) -> bool {
        crate::prof!(36);
        if self.eq_on_bf().is_some() {
            return false;
        }
        let mut eqs: Vec<C> = self.hand.iter().copied().filter(|&c| self.cd(c).kind == Kind::HasteEquip).collect();
        eqs.sort_by_key(|&c| self.cd(c).cost());
        for c in eqs {
            if self.affordable(c, 0, true) {
                let cc = self.cd(c);
                remove_first(&mut self.hand, c);
                self.pay(self.spell_gen(cc), cc.green);
                self.artifacts.push(Perm::new(c, false));
                lg!(self, "cast {}", cc.name);
                return true;
            }
        }
        false
    }

    // --- tutors
    fn delirium(&self) -> bool {
        self.card_types_in_gy() >= 4
    }

    fn evidence_cards(&self) -> Option<Vec<C>> {
        self.evidence_sets(1).into_iter().next()
    }

    /// Analyze the Pollen's "collect evidence 8": minimal sets of graveyard cards with total mana value 8 or more,
    /// cheapest first. Nothing is off limits; a card costs by what it does (non-combo 0, mill 1, regrowth 2, tutor
    /// or haste equipment 3, untapper or Druid 4, Keeper 5), and exiling the last regrowth that returns Shigeki or
    /// the last untapper costs 100 more. The combo check tries several sets and keeps one that wins.
    fn evidence_sets(&self, max: usize) -> Vec<Vec<C>> {
        const NEED: i32 = 8;
        let weight = |c: C| match self.cd(c).kind {
            Kind::Mill => 1,
            Kind::Regrowth => 2,
            Kind::Tutor | Kind::HasteEquip => 3,
            Kind::Untapper | Kind::Druid => 4,
            Kind::Keeper => 5,
            _ => 0,
        };
        let mut cards: Vec<C> = self.gy.iter().copied().filter(|&c| self.cd(c).mv > 0).collect();
        if cards.iter().map(|&c| self.cd(c).mv).sum::<i32>() < NEED {
            return Vec::new();
        }
        cards.sort_by_key(|&c| (weight(c), -self.cd(c).mv));
        let mut found: Vec<Vec<C>> = Vec::new();
        let mut cur: Vec<C> = Vec::new();
        let mut nodes = 0;
        fn dfs(g: &Game, cards: &[C], i: usize, sum: i32, cur: &mut Vec<C>, found: &mut Vec<Vec<C>>, nodes: &mut i32) {
            *nodes += 1;
            if *nodes > 4000 || found.len() >= 64 {
                return;
            }
            if sum >= NEED {
                let min = cur.iter().map(|&c| g.cd(c).mv).min().unwrap_or(0);
                if sum - min < NEED {
                    found.push(cur.clone());
                }
                return;
            }
            for k in i..cards.len() {
                cur.push(cards[k]);
                dfs(g, cards, k + 1, sum + g.cd(cards[k]).mv, cur, found, nodes);
                cur.pop();
            }
        }
        dfs(self, &cards, 0, 0, &mut cur, &mut found, &mut nodes);
        let cmd = self.cd(self.cmd);
        let druid_bf = self.creatures.iter().any(|p| p.card.map_or(false, |c| self.cd(c).kind == Kind::Druid));
        let cost = |set: &Vec<C>| -> (i32, usize, i32) {
            let left = |f: &dyn Fn(&Card) -> bool| {
                self.hand.iter().chain(self.gy.iter()).any(|&c| !set.contains(&c) && f(self.cd(c)))
            };
            let mut w: i32 = set.iter().map(|&c| weight(c)).sum();
            if !left(&|c: &Card| c.kind == Kind::Regrowth && regrowth_ok(c, cmd)) {
                w += 100;
            }
            if !druid_bf && !left(&|c: &Card| matches!(c.kind, Kind::Untapper | Kind::Druid)) {
                w += 100;
            }
            (w, set.len(), set.iter().map(|&c| self.cd(c).mv).sum())
        };
        found.sort_by_cached_key(cost);
        found.truncate(max);
        found
    }

    /// (gen, green, onto_battlefield) or None
    fn tutor_options(&self, t: C, target: C) -> Option<(i32, i32, bool)> {
        let mode = self.cd(t).p.mode;
        let tc = self.cd(target);
        if tc.is_land {
            if mode == Mode::Traverse || mode == Mode::Analyze {
                return Some((0, 1, false));
            }
            if mode == Mode::Archdruid {
                return Some((0, 3, true));
            }
            if mode == Mode::Evolution && tc.is_basic {
                return Some(((1 - self.discount()).max(0), 1, false));
            }
            return None;
        }
        if !tc.is_creature {
            return None;
        }
        match mode {
            Mode::Traverse => {
                if self.delirium() {
                    Some((0, 1, false))
                } else {
                    None
                }
            }
            Mode::Analyze => {
                if self.evidence_cards().is_some() {
                    Some((0, 1, false))
                } else {
                    None
                }
            }
            Mode::Reunion => Some(((tc.mv - self.discount()).max(0), 1, self.can_behold(target))),
            Mode::Archdruid => Some((0, 3, false)),
            Mode::Rhythm => Some(((tc.mv - self.discount()).max(0), 2, true)),
            Mode::Summons => Some((self.spell_gen(self.cd(t)), 2, false)),
            Mode::Pact if tc.is_green => Some((0, 0, false)),
            Mode::Pact | Mode::Evolution | Mode::None => None,
        }
    }

    pub fn can_behold(&self, target: C) -> bool {
        let mut mine: Vec<C> = self.creatures.iter().filter_map(|p| p.card).collect();
        mine.extend(self.hand.iter().copied().filter(|&c| self.cd(c).is_creature && c != target));
        if self.sz == Zone::Hand || self.sz == Zone::Bf {
            mine.push(self.cmd);
        }
        self.cd(target)
            .subtypes
            .iter()
            .any(|t| mine.iter().filter(|&&c| self.cd(c).subtypes.iter().any(|s| s == t)).count() >= 2)
    }

    fn keeper_entered(&mut self) {
        if self.floated && self.whatif_pool_g.is_none() {
            let credit = self.ledger.keeper_enters(self.total(), self.pool_g);
            self.pool_g += credit;
            if credit != 0 {
                lg!(self, "Keeper arrives before the Forests are tapped: +{credit} mana");
            }
        }
    }

    fn do_tutor(&mut self, t: C, target: C, opt: (i32, i32, bool)) {
        self.do_tutor_ev(t, target, opt, None)
    }

    fn do_tutor_ev(&mut self, t: C, target: C, opt: (i32, i32, bool), ev: Option<&[C]>) {
        let (gen, green, onto) = opt;
        remove_first(&mut self.hand, t);
        self.pay(gen, green);
        if self.cd(t).p.mode == Mode::Analyze && !self.cd(target).is_land {
            let ev = ev.map(|e| e.to_vec()).unwrap_or_else(|| self.evidence_cards().unwrap());
            for x in ev {
                remove_first(&mut self.gy, x);
                self.exile.push(x);
            }
        }
        remove_first(&mut self.library, target);
        if onto && self.cd(target).is_land {
            self.add_land(target, true);
        } else if onto {
            self.creatures.push(Perm::new(target, true));
        } else {
            self.hand.push(target);
        }
        if self.cd(t).p.mode == Mode::Summons {
            if let Some(second) = self.summons_second(target) {
                remove_first(&mut self.library, second);
                self.hand.push(second);
                lg!(self, "Shared Summons second creature -> {}", self.cd(second).name);
            }
        } else if self.cd(t).p.mode == Mode::Pact {
            self.pact_due += 1;
        }
        self.gy.push(t);
        if self.whatif_depth == 0 {
            self.shuffle();
        }
        lg!(self, "tutor {} -> {} {}", self.cd(t).name, self.cd(target).name, if onto { "(onto battlefield)" } else { "" });
        if onto && self.cd(target).kind == Kind::Keeper {
            self.keeper_entered();
        }
        if onto && self.creature_haste() {
            self.float_all();
        }
    }

    fn summons_second(&self, first: C) -> Option<C> {
        let mut targets: Vec<C> = self.library.iter().copied()
            .filter(|&c| self.cd(c).is_creature && self.cd(c).name_id != self.cd(first).name_id)
            .collect();
        targets.sort_by_key(|&c| {
            let kind = self.cd(c).kind;
            let priority = match kind {
                Kind::Keeper if self.keepers() == 0 && !self.has_kind(&self.hand, kind) => 100,
                Kind::Druid if !self.hand.iter().chain(&self.gy).any(|&x| is_untap_kind(self.cd(x).kind)) => 95,
                Kind::ShangChi if self.eq_on_bf().is_none() => 90,
                _ => self.want_score(c),
            };
            -priority
        });
        targets.first().copied()
    }

    fn snap(&self) -> Snap {
        crate::prof!(39);
        Snap {
            ledger: (self.ledger.taps.len(), self.ledger.slack.len(), self.ledger.mods),
            pool_g: self.pool_g,
            pool_c: self.pool_c,
            pool_a: self.pool_a,
            spawns: self.spawns,
            pact_due: self.pact_due,
            lost: self.lost,
            hand: self.hand.clone(),
            gy: self.gy.clone(),
            library: self.library.clone(),
            lands: self.lands.clone(),
            creatures: self.creatures.clone(),
            artifacts: self.artifacts.clone(),
            enchantments: self.enchantments.clone(),
            exile: self.exile.clone(),
            known_bottom: self.known_bottom,
            sz: self.sz,
            s_sick: self.s_sick,
            s_hasted: self.s_hasted,
        }
    }

    fn restore(&mut self, s: Snap) {
        debug_assert_eq!(self.ledger.mods, s.ledger.2, "a what-if changed the ledger's taps");
        self.ledger.taps.truncate(s.ledger.0);
        self.ledger.slack.truncate(s.ledger.1);
        crate::prof!(39);
        self.pool_g = s.pool_g;
        self.pool_c = s.pool_c;
        self.pool_a = s.pool_a;
        self.spawns = s.spawns;
        self.pact_due = s.pact_due;
        self.lost = s.lost;
        self.hand = s.hand;
        self.gy = s.gy;
        self.library = s.library;
        self.lands = s.lands;
        self.creatures = s.creatures;
        self.artifacts = s.artifacts;
        self.enchantments = s.enchantments;
        self.exile = s.exile;
        self.known_bottom = s.known_bottom;
        self.sz = s.sz;
        self.s_sick = s.s_sick;
        self.s_hasted = s.s_hasted;
    }

    fn whatif_can_help(&self, druid_from_library: bool) -> bool {
        crate::prof!(11);
        let any = |z: &[C], f: &dyn Fn(Kind) -> bool| z.iter().any(|&c| f(self.cd(c).kind));
        if !any(&self.hand, &|k| k == Kind::Regrowth) && !any(&self.gy, &|k| k == Kind::Regrowth) {
            return false;
        }
        let unt = any(&self.hand, &is_untap_kind)
            || any(&self.gy, &is_untap_kind)
            || self.creatures.iter().any(|p| p.card.map_or(false, |c| self.cd(c).kind == Kind::Druid));
        if !unt && !(druid_from_library && any(&self.library, &|k| k == Kind::Druid)) {
            return false;
        }
        let mut k = self.keepers();
        if k == 0
            && (any(&self.hand, &|k| k == Kind::Keeper) || any(&self.gy, &|k| k == Kind::Keeper) || any(&self.library, &|k| k == Kind::Keeper))
        {
            k = 1;
        }
        productions(self, k).all >= crate::solver::min_loop_production(self)
    }

    fn tutor_whatif(&mut self) -> Option<ComboRes> {
        crate::prof!(1);
        let tutors: Vec<C> = self.hand.iter().copied().filter(|&c| self.cd(c).kind == Kind::Tutor).collect();
        if tutors.is_empty() || !self.whatif_can_help(true) {
            return None;
        }
        let mut targets = Vec::new();
        for kind in [Kind::Keeper, Kind::Druid, Kind::ShangChi] {
            if let Some(c) = self.library.iter().copied().find(|&c| self.cd(c).kind == kind) {
                targets.push(c);
            }
        }
        for &t in &tutors {
            for &tgt in &targets {
                let opt = match self.tutor_options(t, tgt) {
                    Some(o) if self.can_pay(o.0, o.1) => o,
                    _ => continue,
                };
                // Analyze the Pollen: try several evidence sets, cheapest first
                let evs: Vec<Option<Vec<C>>> = if self.cd(t).p.mode == Mode::Analyze {
                    self.evidence_sets(12).into_iter().map(Some).collect()
                } else {
                    vec![None]
                };
                for ev in evs {
                    let snap = self.snap();
                    let outer = self.whatif_pool_g.is_none();
                    if outer {
                        self.whatif_pool_g = Some(self.pool_g);
                    }
                    let is_keeper = self.cd(tgt).kind == Kind::Keeper;
                    let pre = if is_keeper && !opt.2 { opt.0 + opt.1 } else { 0 };
                    self.whatif_pre_keeper += pre;
                    self.quiet = true;
                    self.whatif_depth += 1;
                    self.do_tutor_ev(t, tgt, opt, ev.as_deref());
                    self.whatif_depth -= 1;
                    self.quiet = false;
                    if is_keeper && opt.2 {
                        let base = self.whatif_pool_g.unwrap();
                        let left = base - self.whatif_pre_keeper - opt.0 - opt.1;
                        self.pool_g += self.ledger.keeper_credit(left, left);
                    }
                    let mut res = find_combo(self);
                    if res.is_none() && self.cd(t).p.mode == Mode::Summons {
                        for u in self.hand.clone() {
                            if !is_untap_kind(self.cd(u).kind) {
                                continue;
                            }
                            let mut probe = self.clone_game();
                            probe.quiet = true;
                            if probe.m_ritual(u) {
                                probe.whatif_pool_g = Some(probe.pool_g);
                                probe.whatif_pre_keeper = 0;
                                res = find_combo(&probe);
                                if res.is_some() {
                                    self.m_ritual(u);
                                    break;
                                }
                            }
                        }
                    }
                    if res.is_none() && self.cd(tgt).kind == Kind::ShangChi && !opt.2 {
                        let mut probe = self.clone_game();
                        probe.quiet = true;
                        if probe.m_cast(tgt) {
                            res = find_combo(&probe);
                            if res.is_some() {
                                self.m_cast(tgt);
                            }
                        }
                    }
                    self.whatif_pre_keeper -= pre;
                    if outer {
                        self.whatif_pool_g = None;
                    }
                    if let Some(mut r) = res {
                        r.tutored = Some(format!("{} -> {}", self.cd(t).name, self.cd(tgt).name));
                        lg!(self, "tutor {} -> {} (enables the combo)", self.cd(t).name, self.cd(tgt).name);
                        return Some(r);
                    }
                    self.restore(snap);
                }
            }
        }
        None
    }

    fn setup_channel_whatif(&mut self) -> Option<ComboRes> {
        crate::prof!(2);
        if !(self.sz == Zone::Hand || self.can_activate()) {
            return None;
        }
        let cheapest = |g: &Game, f: &dyn Fn(&Card) -> bool| -> Option<C> {
            first_min_by(g.gy.iter().copied().filter(|&c| f(g.cd(c))), |c| g.cd(c).cost())
        };
        let delir = self.delirium();
        let tutor = cheapest(self, &|c: &Card| c.kind == Kind::Tutor
            && (matches!(c.p.mode, Mode::Reunion | Mode::Archdruid | Mode::Rhythm | Mode::Summons | Mode::Pact)
                || (c.p.mode == Mode::Traverse && delir)));
        let keeper = self.gy.iter().copied().find(|&c| self.cd(c).kind == Kind::Keeper);
        if tutor.is_none() && keeper.is_none() {
            return None;
        }
        if !self.whatif_can_help(true) {
            return None;
        }
        let reg = cheapest(self, &|c: &Card| c.kind == Kind::Regrowth);
        let mut eq = None;
        if self.eq_on_bf().is_none() && !self.has_kind(&self.hand, Kind::HasteEquip) {
            eq = cheapest(self, &|c: &Card| c.kind == Kind::HasteEquip);
        }
        let reg_in_hand = self.has_kind(&self.hand, Kind::Regrowth);
        let haste = self.eq_on_bf().is_some() || self.has_kind(&self.hand, Kind::HasteEquip);
        let cands: Vec<C> = [tutor, keeper, reg, eq].iter().filter_map(|x| *x).collect();
        let activation = if self.sz == Zone::Bf { 2 } else { 0 };
        let mut subs: Vec<Vec<C>> = Vec::new();
        for n in 1..=cands.len() {
            combos(cands.len(), n, |idx| {
                subs.push(idx.iter().map(|&i| cands[i]).collect());
                false
            });
        }
        for sub in subs {
            let has = |x: Option<C>| x.map_or(false, |c| sub.contains(&c));
            if !has(tutor) && !has(keeper) {
                continue;
            }
            let x = sub.len() as i32;
            if !self.can_pay_ability(2 * x + activation, 2) {
                continue;
            }
            let mut zones = Vec::new();
            if reg_in_hand || has(reg) {
                zones.push(Zone::Gy);
            }
            if haste || has(eq) {
                zones.push(Zone::Cz);
            }
            for zone in zones {
                if let Some(r) = self.setup_channel_try(&sub, zone, keeper, activation) {
                    return Some(r);
                }
            }
        }
        None
    }

    fn setup_channel_try(&mut self, sub: &[C], zone: Zone, keeper: Option<C>, activation: i32) -> Option<ComboRes> {
        let x = sub.len() as i32;
        let snap = self.snap();
        let outer = self.whatif_pool_g.is_none();
        if outer {
            self.whatif_pool_g = Some(self.pool_g);
        }
        let pre = if keeper.map_or(false, |k| sub.contains(&k)) { 2 * x + 2 + activation } else { 0 };
        self.whatif_pre_keeper += pre;
        self.pay_ability(2 * x + activation, 2);
        for &c in sub {
            remove_first(&mut self.gy, c);
            self.hand.push(c);
        }
        self.sz = zone;
        self.s_sick = false;
        self.s_hasted = false;
        self.whatif_depth += 1;
        let mut res = find_combo(self);
        if res.is_none() {
            res = self.tutor_whatif();
        }
        self.whatif_depth -= 1;
        self.whatif_pre_keeper -= pre;
        if outer {
            self.whatif_pool_g = None;
        }
        if let Some(mut r) = res {
            let cz = zone == Zone::Cz;
            let names: Vec<&str> = sub.iter().map(|&c| self.cd(c).name.as_str()).collect();
            r.setup = Some(format!("Channel X={} for {}{}", x, names.join(", "), if cz { ", Shigeki to the command zone" } else { "" }));
            lg!(self, "Channel Shigeki X={} for {} (sets up the combo; Shigeki to {}", x, self.names(sub), if cz { "command zone)" } else { "graveyard)" });
            return Some(r);
        }
        self.restore(snap);
        None
    }

    fn a_land_tutor(&mut self) -> bool {
        crate::prof!(36);
        let have_land = self.hand.iter().any(|&c| self.cd(c).is_land);
        for t in self.hand.clone() {
            let tc = self.cd(t);
            if (tc.kind == Kind::Tutor || tc.p.mode == Mode::Evolution)
                && ((matches!(tc.p.mode, Mode::Traverse | Mode::Analyze | Mode::Evolution) && !have_land)
                    || tc.p.mode == Mode::Archdruid)
            {
                let land = match self.library.iter().rev().copied().find(|&c| {
                    self.cd(c).is_land && (tc.p.mode == Mode::Archdruid || self.cd(c).is_basic)
                }) {
                    None => continue,
                    Some(l) => l,
                };
                if !matches!(self.tutor_options(t, land), Some(o) if self.can_pay(o.0, o.1) && self.leaves_reserve(o.0, o.1, 0)) {
                    continue;
                }
                let mut opts: Vec<Option<C>> = vec![Some(land)];
                for k in [Kind::Keeper, Kind::Druid, Kind::Mill, Kind::Dork] {
                    opts.push(self.first_in_library(k));
                }
                let options: Vec<Opt> = opts
                    .into_iter()
                    .flatten()
                    .filter(|&x| self.tutor_options(t, x).map_or(false, |o| self.can_pay(o.0, o.1)))
                    .map(|x| Opt::card(self, x))
                    .collect();
                let finish = |g: &mut Game, x: Option<&Opt>| {
                    let xc = x.unwrap().card.unwrap();
                    let o = g.tutor_options(t, xc).unwrap();
                    g.do_tutor(t, xc, o);
                };
                let def = Opt::card(self, land);
                self.decide(&format!("{} target", tc.name), options, &finish, Some(def), Point::Main);
                return true;
            }
        }
        false
    }

    fn huntsman_ch2(&mut self) {
        let p = match self.sac_fodder(false, true) {
            None => return,
            Some(p) => p,
        };
        self.sacrifice(p);
        let mut target = None;
        if self.keepers() == 0 && !self.has_kind(&self.hand, Kind::Keeper) {
            target = self.first_in_library(Kind::Keeper);
        }
        if target.is_none() && !(self.has_kind(&self.hand, Kind::Druid) || self.has_kind(&self.gy, Kind::Druid)) {
            target = self.first_in_library(Kind::Druid);
        }
        let land = self.library.iter().copied().find(|&c| self.cd(c).is_basic && self.cd(c).is_land);
        if target.is_none() {
            target = land;
        }
        let target = match target {
            None => return,
            Some(t) => t,
        };
        let mut opts: Vec<Option<C>> = vec![land];
        for k in [Kind::Keeper, Kind::Druid, Kind::Mill, Kind::Dork] {
            opts.push(self.first_in_library(k));
        }
        let options: Vec<Opt> = opts.into_iter().flatten().map(|x| Opt::card(self, x)).collect();
        let finish = |g: &mut Game, x: Option<&Opt>| {
            let xc = x.unwrap().card.unwrap();
            remove_first(&mut g.library, xc);
            g.hand.push(xc);
            g.shuffle();
            lg!(g, "Huntsman's Redemption II -> {}", g.cd(xc).name);
        };
        let def = Opt::card(self, target);
        self.decide("Huntsman's Redemption target", options, &finish, Some(def), Point::PreMain);
    }

    fn first_in_library(&self, kind: Kind) -> Option<C> {
        self.library
            .iter()
            .copied()
            .find(|&c| self.cd(c).kind == kind && (self.cd(c).is_creature || kind == Kind::Keeper || kind == Kind::Druid))
    }

    fn a_huntsman(&mut self) -> bool {
        crate::prof!(36);
        for c in self.hand.clone() {
            let cc = self.cd(c);
            if cc.kind == Kind::SagaTutor && self.affordable(c, 0, true) {
                self.cast_saga(c);
                lg!(self, "cast {}", self.cd(c).name);
                return true;
            }
        }
        false
    }

    /// The Huntsman's Redemption: chapter I makes a 3/3 Beast; chapter II (next turn) sacrifices it to tutor.
    fn cast_saga(&mut self, c: C) {
        let cc = self.cd(c);
        remove_first(&mut self.hand, c);
        self.pay(self.spell_gen(cc), cc.green);
        let mut e = Perm::new(c, false);
        e.counters = 1;
        self.enchantments.push(e);
        self.creatures.push(Perm { card: None, token: true, sick: true, tapped: false, level: 0, renowned: false, bonus: 0, counters: 0 });
    }

    fn a_regrowth_value(&mut self) -> bool {
        crate::prof!(32);
        if self.sz == Zone::Gy {
            return false;
        }
        let mut regs: Vec<C> = self
            .hand
            .iter()
            .copied()
            .filter(|&c| self.cd(c).kind == Kind::Regrowth && self.cd(c).p.target != crate::cards::Target::CreatureLand)
            .collect();
        if regs.is_empty() {
            return false;
        }
        regs.sort_by_key(|&c| self.cd(c).cost());
        for r in regs {
            let rc = self.cd(r);
            let mut best: Option<C> = None;
            let mut bv = 0;
            let mut cands: Vec<C> = Vec::new();
            for &x in &self.gy {
                let xc = self.cd(x);
                let mut v = regrow_value(xc.kind);
                if v != 0
                    && regrowth_ok(rc, xc)
                    && !xc.is_creature
                    && self.can_pay(self.spell_gen(rc) + self.spell_gen(xc), rc.green + xc.green)
                    && self.leaves_reserve(self.spell_gen(rc) + self.spell_gen(xc), rc.green + xc.green, 0)
                {
                    if xc.kind == Kind::Fetch && xc.p.threshold_n != 0 {
                        v += 10;
                    }
                    cands.push(x);
                    if v > bv {
                        best = Some(x);
                        bv = v;
                    }
                }
            }
            if let Some(b) = best {
                remove_first(&mut self.hand, r);
                self.pay(self.spell_gen(rc), rc.green);
                let finish = |g: &mut Game, x: Option<&Opt>| {
                    let xc = x.unwrap().card.unwrap();
                    remove_first(&mut g.gy, xc);
                    g.gy.push(r);
                    g.hand.push(xc);
                    if rc.p.clue {
                        g.clues += 1;
                    }
                    lg!(g, "regrow {} with {}", g.cd(xc).name, rc.name);
                };
                let options: Vec<Opt> = cands.iter().map(|&x| Opt::card(self, x)).collect();
                let def = Opt::card(self, b);
                self.decide(&format!("{} target", rc.name), options, &finish, Some(def), Point::Main);
                return true;
            }
        }
        false
    }

    fn a_grapple(&mut self) -> bool {
        crate::prof!(36);
        for r in self.hand.clone() {
            let rc = self.cd(r);
            if rc.kind == Kind::Regrowth && rc.p.mill != 0 && self.affordable(r, 0, true) {
                remove_first(&mut self.hand, r);
                self.pay(self.spell_gen(rc), rc.green);
                let m = self.mill(rc.p.mill);
                self.gy.extend_from_slice(&m);
                let pred = |x: &Card| x.is_land || x.is_creature;
                let got = self.pick(&self.gy, pred);
                let finish = |g: &mut Game, x: Option<&Opt>| {
                    let mut xs = "None".to_string();
                    if let Some(o) = x {
                        let xc = o.card.unwrap();
                        if xc == g.cmd {
                            g.sz = Zone::Hand;
                        } else {
                            remove_first(&mut g.gy, xc);
                            g.hand.push(xc);
                        }
                        xs = g.cd(xc).name.clone();
                    }
                    g.gy.push(r);
                    lg!(g, "cast {} milled {} returned {}", rc.name, g.names(&m), xs);
                };
                let mut options: Vec<Opt> = self
                    .gy
                    .iter()
                    .copied()
                    .filter(|&x| pred(self.cd(x)) && self.cd(x).kind != Kind::Blank)
                    .map(|x| Opt::card(self, x))
                    .collect();
                // Shigeki in the graveyard (it isn't in the gy list) comes back first: it is the engine
                let shig = self.sz == Zone::Gy && regrowth_ok(rc, self.cd(self.cmd));
                if shig {
                    options.insert(0, Opt::card(self, self.cmd));
                }
                let def = if shig { Some(Opt::card(self, self.cmd)) } else { got.map(|x| Opt::card(self, x)) };
                self.decide(&format!("{} return", rc.name), options, &finish, def, Point::Main);
                return true;
            }
        }
        false
    }

    fn a_cantrip(&mut self) -> bool {
        crate::prof!(36);
        for c in self.hand.clone() {
            let cc = self.cd(c);
            if cc.kind == Kind::Cantrip && self.affordable(c, 0, true) {
                remove_first(&mut self.hand, c);
                self.pay(self.spell_gen(cc), cc.green);
                self.draw();
                self.gy.push(c);
                lg!(self, "cast {}", cc.name);
                return true;
            }
        }
        false
    }

    fn a_clue(&mut self) -> bool {
        crate::prof!(36);
        if self.clues > 0 && self.spare() >= 2 && self.can_pay(2, 0) {
            self.clues -= 1;
            self.pay(2, 0);
            self.draw();
            return true;
        }
        false
    }

    fn a_fodder(&mut self) -> bool {
        crate::prof!(36);
        if !self.hand.iter().any(|&c| {
            let cc = self.cd(c);
            cc.kind == Kind::Fetch && (cc.p.kicked_n != 0 || cc.p.alt_sac)
        }) {
            return false;
        }
        if self.sac_fodder(false, false).is_some() {
            return false;
        }
        for c in self.hand.clone() {
            let cc = self.cd(c);
            if cc.kind == Kind::Body && self.affordable(c, 0, true) {
                remove_first(&mut self.hand, c);
                self.pay(self.spell_gen(cc), cc.green);
                self.creatures.push(Perm::new(c, true));
                lg!(self, "cast fodder {}", cc.name);
                return true;
            }
        }
        false
    }

    fn a_keeper(&mut self) -> bool {
        crate::prof!(34);
        if !self.opts.keeper_early || self.opts.keeper_combo_only {
            return false;
        }
        for c in self.hand.clone() {
            let cc = self.cd(c);
            if cc.kind == Kind::Keeper && self.affordable(c, 0, true) {
                remove_first(&mut self.hand, c);
                self.pay(self.spell_gen(cc), cc.green);
                self.creatures.push(Perm::new(c, true));
                self.keeper_entered();
                return true;
            }
        }
        false
    }

    fn a_setup_keeper(&mut self) -> bool {
        crate::prof!(34);
        if self.keepers() > 0 || self.opts.keeper_combo_only {
            return false;
        }
        for c in self.hand.clone() {
            if self.cd(c).kind == Kind::Keeper && self.affordable(c, 0, true) {
                return self.m_cast(c);
            }
        }
        let k = match self.library.iter().copied().find(|&c| self.cd(c).kind == Kind::Keeper) {
            None => return false,
            Some(k) => k,
        };
        for t in self.hand.clone() {
            if self.cd(t).kind == Kind::Tutor {
                if let Some(opt) = self.tutor_options(t, k) {
                    if opt.2 && self.can_pay(opt.0, opt.1) && self.leaves_reserve(opt.0, opt.1, 0) {
                        self.do_tutor(t, k, opt);
                        return true;
                    }
                }
            }
        }
        false
    }

    // ------------------------------------------------------------ lookahead planner
    fn plan_moves(&self) -> Vec<Move> {
        let mut moves: Vec<Move> = Vec::new();
        let mut add = |label: String, f: MoveFn| {
            if !moves.iter().any(|m| m.label == label) {
                moves.push(Move { label, f });
            }
        };
        let keeper_ok = self.keepers() == 0 && !self.has_kind(&self.hand, Kind::Keeper);
        let druid_ok = !self.has_kind(&self.hand, Kind::Druid);
        let eq_ok = self.eq_on_bf().is_none() && !self.has_kind(&self.hand, Kind::HasteEquip);
        for &t in &self.hand {
            if self.cd(t).kind != Kind::Tutor {
                continue;
            }
            for (kind, ok) in [(Kind::Keeper, keeper_ok), (Kind::Druid, druid_ok)] {
                let tgt = if ok { self.library.iter().copied().find(|&c| self.cd(c).kind == kind) } else { None };
                let mut opt = tgt.and_then(|tg| self.tutor_options(t, tg));
                if let Some(o) = opt {
                    if kind == Kind::Keeper && self.opts.keeper_combo_only {
                        opt = Some((o.0, o.1, false));
                    }
                }
                if let Some(o) = opt {
                    if self.can_pay(o.0, o.1) {
                        let label = format!(
                            "{} -> {}{}",
                            self.cd(t).name,
                            self.cd(tgt.unwrap()).name,
                            if o.2 { " (onto the battlefield)" } else { "" }
                        );
                        add(label, MoveFn::Tutor(t, kind));
                    }
                }
            }
        }
        for &r in &self.hand {
            let rc = self.cd(r);
            if rc.kind != Kind::Regrowth || !self.can_pay(self.spell_gen(rc), rc.green) {
                continue;
            }
            for &x in &self.gy {
                let xc = self.cd(x);
                let useful = xc.kind == Kind::Tutor || (xc.kind == Kind::Keeper && keeper_ok) || (xc.kind == Kind::HasteEquip && eq_ok);
                if useful && regrowth_ok(rc, xc) {
                    add(format!("{} -> {}", rc.name, xc.name), MoveFn::Regrow(r, x));
                }
            }
        }
        if !self.hold_shigeki && (self.sz == Zone::Hand || self.can_activate()) {
            add("keep Shigeki in hand at end of turn".to_string(), MoveFn::Hold);
        }
        for sub in self.channel_value_sets() {
            let names: Vec<&str> = sub.iter().map(|&c| self.cd(c).name.as_str()).collect();
            add(
                format!("Channel Shigeki X={} for {}", sub.len(), names.join(", ")),
                MoveFn::Channel(sub.iter().map(|&c| self.cd(c).name_id).collect()),
            );
        }
        for &c in &self.hand {
            let cc = self.cd(c);
            if cc.kind == Kind::Keeper && self.can_pay(self.spell_gen(cc), cc.green) && !self.opts.keeper_combo_only {
                add(format!("cast {}", cc.name), MoveFn::Cast(c));
            }
            if cc.kind == Kind::HasteEquip && eq_ok && self.can_pay(self.spell_gen(cc), cc.green) {
                add(format!("cast {}", cc.name), MoveFn::Cast(c));
            }
            // tutors Keeper or Druid next turn (chapter II)
            if cc.kind == Kind::SagaTutor && (keeper_ok || druid_ok) && self.can_pay(self.spell_gen(cc), cc.green) {
                add(format!("cast {}", cc.name), MoveFn::Cast(c));
            }
        }
        moves
    }

    fn apply_move(&mut self, m: &MoveFn) -> bool {
        match m {
            MoveFn::Tutor(t, k) => self.m_tutor(*t, *k),
            MoveFn::Regrow(r, x) => self.m_regrow(*r, *x),
            MoveFn::Hold => {
                self.hold_shigeki = true;
                true
            }
            MoveFn::Channel(names) => self.m_channel(names),
            MoveFn::Cast(c) => self.m_cast(*c),
        }
    }

    /// Channel-for-value sets, one batch per tutor in the graveyard (Traverse and Analyze the Pollen find
    /// different things), cheapest tutor first.
    fn channel_value_sets(&self) -> Vec<Vec<C>> {
        if self.sz != Zone::Hand || self.hold_shigeki {
            return Vec::new();
        }
        let mut tutors: Vec<C> = Vec::new();
        for &c in &self.gy {
            if self.cd(c).kind == Kind::Tutor && !tutors.iter().any(|&t| self.cd(t).name_id == self.cd(c).name_id) {
                tutors.push(c);
            }
        }
        tutors.sort_by_key(|&c| self.cd(c).cost());
        if tutors.len() <= 1 {
            return self.channel_sets_for(None);
        }
        let mut out: Vec<Vec<C>> = Vec::new();
        for t in tutors {
            for v in self.channel_sets_for(Some(t)) {
                if !out.contains(&v) {
                    out.push(v);
                }
            }
        }
        out
    }

    fn channel_sets_for(&self, tutor: Option<C>) -> Vec<Vec<C>> {
        let cmd = self.cd(self.cmd);
        let cheapest = |f: &dyn Fn(&Card) -> bool| -> Option<C> {
            first_min_by(self.gy.iter().copied().filter(|&c| f(self.cd(c))), |c| self.cd(c).cost())
        };
        let shig_reg = |c: &Card| c.kind == Kind::Regrowth && regrowth_ok(c, cmd);
        let mut order: Vec<Option<C>> = Vec::new();
        if !self.hand.iter().any(|&c| shig_reg(self.cd(c))) {
            order.push(cheapest(&shig_reg));
        }
        if self.eq_on_bf().is_none() && !self.has_kind(&self.hand, Kind::HasteEquip) {
            order.push(cheapest(&|c: &Card| c.kind == Kind::HasteEquip));
        }
        if !self.has_kind(&self.hand, Kind::Tutor) {
            order.push(tutor.or_else(|| cheapest(&|c: &Card| c.kind == Kind::Tutor)));
        }
        if self.keepers() == 0 && !self.has_kind(&self.hand, Kind::Keeper) {
            order.push(self.gy.iter().copied().find(|&c| self.cd(c).kind == Kind::Keeper));
        }
        if !self.hand.iter().any(|&c| is_untap_kind(self.cd(c).kind)) {
            order.push(cheapest(&|c: &Card| is_untap_kind(c.kind)));
        }
        let order: Vec<C> = order.into_iter().flatten().collect();
        let mut diggers: Vec<C> = self
            .gy
            .iter()
            .copied()
            .filter(|&c| {
                let cc = self.cd(c);
                (matches!(cc.kind, Kind::Mill | Kind::SagaTutor) || (cc.kind == Kind::Regrowth && cc.p.mill != 0)) && !order.contains(&c)
            })
            .collect();
        // net cost: Malevolent Rumble's Spawn pays back 1, so it comes before an equal-cost mill without one
        diggers.sort_by_key(|&c| self.spell_cost(self.cd(c)) - self.cd(c).p.spawn);
        let afford = |n: i32| self.can_pay(2 * n, 2);
        let mut out: Vec<Vec<C>> = Vec::new();
        for x in 1..=order.len() {
            if afford(x as i32) && order[..x].iter().any(|&c| self.cd(c).kind != Kind::Regrowth) {
                out.push(order[..x].to_vec());
            }
        }
        let base_len = out.iter().map(|o| o.len()).max().unwrap_or(0);
        let base: Vec<C> = order[..base_len].to_vec();
        let mut budget = self.total() - 2 * base.len() as i32 - 2;
        let mut picked: Vec<C> = Vec::new();
        for &c in &diggers {
            if afford((base.len() + picked.len() + 1) as i32) && budget - 2 - self.spell_cost(self.cd(c)) >= 0 {
                picked.push(c);
                budget -= 2 + self.spell_cost(self.cd(c)) - self.cd(c).p.spawn;
            }
        }
        let mut ks = vec![picked.len(), (picked.len() + 1) / 2];
        ks.sort();
        ks.dedup();
        for k in ks {
            if k != 0 {
                let mut v = base.clone();
                v.extend_from_slice(&picked[..k]);
                out.push(v);
            }
        }
        // also: as many diggers as the Channel itself pays for, cast this turn or later (Monte Carlo decides)
        let mut all = base.clone();
        all.extend_from_slice(&picked);
        for &c in &diggers {
            if !picked.contains(&c) && afford((all.len() + 1) as i32) {
                all.push(c);
            }
        }
        if all.len() > base.len() + picked.len() {
            out.push(all);
        }
        out
    }

    /// Cast an untapper as a ritual: Early Harvest untaps the basics (Rude Awakening every land), each taps again.
    fn m_ritual(&mut self, c: C) -> bool {
        let cc = self.cd(c);
        if !matches!(cc.kind, Kind::Untapper | Kind::Druid) {
            return false;
        }
        if cc.kind == Kind::Druid {
            if self.hand.contains(&c) {
                let equip = match self.eq_on_bf() {
                    Some(equip) => equip,
                    None => return false,
                };
                if !self.can_pay(self.spell_gen(cc) + equip, cc.green) {
                    return false;
                }
                remove_first(&mut self.hand, c);
                self.pay(self.spell_gen(cc) + equip, cc.green);
            } else {
                let i = match self.creatures.iter().position(|p| p.card == Some(c) && !p.tapped) {
                    Some(i) => i,
                    None => return false,
                };
                if self.creatures[i].sick && !self.creature_haste() {
                    return false;
                }
                self.creatures.remove(i);
            }
        } else {
            if !self.hand.contains(&c) || !self.can_pay(self.spell_gen(cc), cc.green) {
                return false;
            }
            remove_first(&mut self.hand, c);
            self.pay(self.spell_gen(cc), cc.green);
        }
        self.gy.push(c);
        let lands: Vec<(C, i32)> = self
            .lands
            .iter()
            .filter_map(|l| {
                let lc = self.cd(l.card?);
                let ok = match cc.p.what {
                    What::Basics => lc.is_basic,
                    What::Forests => lc.is_forest,
                    What::All => true,
                };
                if ok { Some((l.card.unwrap(), l.bonus)) } else { None }
            })
            .collect();
        let untaps = self.lands.iter().filter(|l| {
            if !l.tapped {
                return false;
            }
            let lc = self.cd(l.card.unwrap());
            match cc.p.what {
                What::Basics => lc.is_basic,
                What::Forests => lc.is_forest,
                What::All => true,
            }
        }).count();
        self.orb_untaps(untaps);
        let before = self.total();
        for (card, bonus) in lands {
            self.produce_land(card, bonus, None);
        }
        lg!(self, "cast {} for mana: untapped lands add {}", cc.name, self.total() - before);
        true
    }

    fn m_channel(&mut self, names: &[u16]) -> bool {
        if self.sz != Zone::Hand {
            return false;
        }
        let mut sub: Vec<C> = Vec::new();
        for &n in names {
            match self.gy.iter().copied().find(|&c| self.cd(c).name_id == n && !sub.contains(&c)) {
                None => return false,
                Some(c) => sub.push(c),
            }
        }
        let x = sub.len() as i32;
        if !self.can_pay_ability(2 * x, 2) {
            return false;
        }
        self.pay_ability(2 * x, 2);
        for &c in &sub {
            remove_first(&mut self.gy, c);
            self.hand.push(c);
        }
        let cmd = self.cd(self.cmd);
        if self.hand.iter().any(|&c| self.cd(c).kind == Kind::Regrowth && regrowth_ok(self.cd(c), cmd)) {
            self.sz = Zone::Gy;
        } else {
            self.sz = Zone::Cz;
        }
        self.s_sick = false;
        self.s_hasted = false;
        lg!(
            self,
            "Channel Shigeki X={} for {} (setup; Shigeki to {}",
            x,
            self.names(&sub),
            if self.sz == Zone::Gy { "graveyard)" } else { "command zone)" }
        );
        true
    }

    /// Channel-for-value choices (besides "don't Channel"): the sets, and each untapper ritual followed by a set.
    fn channel_options(&self) -> Vec<Opt> {
        let sets = self.channel_value_sets();
        let options: Vec<Opt> = sets
            .iter()
            .map(|s| {
                let names: Vec<&str> = s.iter().map(|&c| self.cd(c).name.as_str()).collect();
                Opt { key: format!("Channel X={} for {}", s.len(), names.join(", ")), card: None, cards: Some(s.clone()) }
            })
            .collect();
        let mut options = options;
        // an untapper in hand as a ritual first (Early Harvest untaps the basics): Channel with the bigger pool,
        // and maybe bring the untapper back with it
        for &u in &self.hand {
            if self.cd(u).kind != Kind::Untapper {
                continue;
            }
            let mut probe = self.clone_game();
            probe.quiet = true;
            if !probe.m_ritual(u) || probe.total() <= self.total() {
                continue;
            }
            for s in probe.channel_value_sets() {
                let names: Vec<&str> = s.iter().map(|&c| self.cd(c).name.as_str()).collect();
                options.push(Opt {
                    key: format!("{}, then Channel X={} for {}", self.cd(u).name, s.len(), names.join(", ")),
                    card: Some(u),
                    cards: Some(s),
                });
            }
        }
        options
    }

    fn a_channel_value(&mut self) -> bool {
        crate::prof!(33);
        if self.search.is_none() || self.sz != Zone::Hand || self.channel_asked == self.turn {
            return false;
        }
        let options = self.channel_options();
        if options.is_empty() {
            return false;
        }
        // a mill spell first if every Channel choice still works as well after it (paid for, and as many of the
        // spells it brings back cast this turn): the mill may show (or take) what to bring back, and Channel can
        // then also bring back the mill spell
        if !self.library.is_empty() {
            // what a choice achieves: it can be paid for, and how many of the spells it brings back are cast now
            let reach = |g: &Game, o: &Opt| -> Option<usize> {
                let mut c = g.clone_game();
                c.quiet = true;
                if let Some(u) = o.card {
                    if !c.m_ritual(u) {
                        return None;
                    }
                }
                let names: Vec<u16> = o.cards.as_ref()?.iter().map(|&x| c.cd(x).name_id).collect();
                if !c.m_channel(&names) {
                    return None;
                }
                let mut back: Vec<C> = c.hand.iter().copied().filter(|&x| c.cd(x).kind == Kind::Mill).collect();
                back.sort_by_key(|&x| c.cd(x).cost() - c.cd(x).p.spawn);
                Some(back.into_iter().filter(|&x| c.cast_mill_r(x, false)).count())
            };
            let mut blank = self.clone_game();
            blank.library.clear();
            let before: Vec<Option<usize>> = options.iter().map(|o| reach(&blank, o)).collect();
            let mut mills: Vec<C> = self.hand.iter().copied().filter(|&c| self.cd(c).kind == Kind::Mill).collect();
            mills.sort_by_key(|&c| self.cd(c).cost() - self.cd(c).p.spawn);
            for c in mills {
                let mut probe = self.clone_game();
                probe.quiet = true;
                probe.library.clear(); // decide without seeing what the mill hits
                if !probe.cast_mill(c) {
                    continue;
                }
                // (+1: the mill spell itself, which the usual order casts after the Channel)
                if options.iter().zip(&before).all(|(o, b)| reach(&probe, o).map(|n| n + 1) >= *b) {
                    lg!(self, "{} first: every Channel choice is still there after it", self.cd(c).name);
                    return self.cast_mill(c);
                }
            }
        }
        self.channel_asked = self.turn;
        let no = Opt { key: "don't Channel".to_string(), card: None, cards: None };
        let finish = |g: &mut Game, o: Option<&Opt>| {
            g.channel_asked = g.turn;
            if let Some(u) = o.and_then(|o| o.card) {
                g.m_ritual(u);
            }
            if let Some(cs) = o.and_then(|o| o.cards.as_ref()) {
                let names: Vec<u16> = cs.iter().map(|&c| g.cd(c).name_id).collect();
                g.m_channel(&names);
            }
        };
        let chosen = self.decide("Channel Shigeki for value", options, &finish, Some(no), Point::Main);
        chosen.map_or(false, |c| c.key != "don't Channel")
    }

    fn a_regrow_shigeki(&mut self) -> bool {
        crate::prof!(36);
        if self.sz != Zone::Gy {
            return false;
        }
        let cmd = self.cd(self.cmd);
        let mut regs: Vec<C> = self.hand.iter().copied().filter(|&r| self.cd(r).kind == Kind::Regrowth && regrowth_ok(self.cd(r), cmd)).collect();
        regs.sort_by_key(|&r| self.cd(r).cost());
        for r in regs {
            let rc = self.cd(r);
            if self.can_pay(self.spell_gen(rc) + self.shigeki_gen(), rc.green + 1) {
                remove_first(&mut self.hand, r);
                self.pay(self.spell_gen(rc), rc.green);
                let m = if rc.p.mill != 0 { self.mill(rc.p.mill) } else { Vec::new() };
                self.gy.extend_from_slice(&m);
                self.gy.push(r);
                if rc.p.clue {
                    self.clues += 1;
                }
                self.sz = Zone::Hand;
                if m.is_empty() {
                    lg!(self, "regrow Shigeki with {}", rc.name);
                } else {
                    lg!(self, "regrow Shigeki with {}, milled {}", rc.name, self.names(&m));
                }
                return true;
            }
        }
        false
    }

    fn m_tutor(&mut self, t: C, kind: Kind) -> bool {
        let tgt = self.library.iter().copied().find(|&c| self.cd(c).kind == kind);
        let tgt = match tgt {
            Some(x) if self.hand.contains(&t) => x,
            _ => return false,
        };
        let mut opt = match self.tutor_options(t, tgt) {
            Some(o) if self.can_pay(o.0, o.1) => o,
            _ => return false,
        };
        if kind == Kind::Keeper && self.opts.keeper_combo_only {
            opt = (opt.0, opt.1, false);
        }
        self.do_tutor(t, tgt, opt);
        true
    }

    fn m_regrow(&mut self, r: C, x: C) -> bool {
        let rc = self.cd(r);
        if !self.hand.contains(&r) || !self.gy.contains(&x) || !self.can_pay(self.spell_gen(rc), rc.green) {
            return false;
        }
        remove_first(&mut self.hand, r);
        self.pay(self.spell_gen(rc), rc.green);
        remove_first(&mut self.gy, x);
        self.gy.push(r);
        self.hand.push(x);
        if rc.p.clue {
            self.clues += 1;
        }
        lg!(self, "regrow {} with {} (setup)", self.cd(x).name, rc.name);
        true
    }

    fn m_cast(&mut self, c: C) -> bool {
        let cc = self.cd(c);
        if !self.hand.contains(&c) || !cc.is_permanent || cc.is_land || !self.can_pay(self.spell_gen(cc), cc.green) {
            return false;
        }
        if cc.kind == Kind::SagaTutor {
            self.cast_saga(c);
            lg!(self, "cast {} (setup)", cc.name);
            return true;
        }
        remove_first(&mut self.hand, c);
        self.pay(self.spell_gen(cc), cc.green);
        if cc.is_creature {
            self.creatures.push(Perm::new(c, true));
            if cc.kind == Kind::Keeper {
                self.keeper_entered();
            }
        } else if cc.types & T_ENCHANTMENT != 0 {
            if cc.kind == Kind::Heartbeat {
                self.heartbeat_enters();
            }
            self.enchantments.push(Perm::new(c, false));
        } else {
            self.artifacts.push(Perm::new(c, false));
        }
        if self.floated && self.creature_haste() {
            self.float_all();
        }
        lg!(self, "cast {} (setup)", cc.name);
        true
    }

    fn plan_value(&self, moves: &[&Move], seeds: &[u32], floor: Option<i32>) -> i32 {
        crate::prof!(4);
        let mut wins = 0;
        let h = self.opts.plan_horizon;
        for (i, &s) in seeds.iter().enumerate() {
            if let Some(f) = floor {
                if wins + (seeds.len() - i) as i32 * h < f {
                    return wins;
                }
            }
            let mut c = self.clone_game();
            c.quiet = true;
            c.set_rng(PyRandom::new(s as u64));
            c.determinize();
            for m in moves {
                if !c.apply_move(&m.f) {
                    return -1;
                }
            }
            let mut done = c.check() || c.main_loop();
            let mut k = 0;
            while !done && k < h - 1 && c.turn < self.opts.max_turns {
                c.end_turn();
                c.turn += 1;
                k += 1;
                done = c.take_turn();
            }
            if done {
                wins += h - k;
            }
        }
        wins
    }

    fn maybe_plan(&mut self) {
        crate::prof!(25);
        if !(self.opts.plan && self.planning) {
            return;
        }
        let first = self.plan_moves();
        if first.is_empty() {
            return;
        }
        let mut plans: Vec<Vec<Move>> = first.iter().map(|m| vec![m.clone()]).collect();
        for m in &first {
            let mut probe = self.clone_game();
            probe.quiet = true;
            if !probe.apply_move(&m.f) {
                continue;
            }
            for m2 in probe.plan_moves() {
                if m2.label != m.label {
                    plans.push(vec![m.clone(), m2]);
                }
            }
        }
        plans.truncate(40);
        // dedupe on the set of labels, keeping the last occurrence
        let keyset = |p: &Vec<Move>| -> Vec<String> {
            let mut v: Vec<String> = p.iter().map(|m| m.label.clone()).collect();
            v.sort();
            v.dedup();
            v
        };
        let keys: Vec<Vec<String>> = plans.iter().map(keyset).collect();
        let plans: Vec<Vec<Move>> = plans
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !keys[i + 1..].iter().any(|k| *k == keys[*i]))
            .map(|(_, p)| p)
            .collect();
        let n = self.opts.plan_samples;
        let seeds: Vec<u32> = (0..n).map(|_| self.rng().getrandbits(32)).collect();
        let base = self.plan_value(&[], &seeds, None);
        let mut top: Option<(i32, i32, usize)> = None;
        for (i, p) in plans.iter().enumerate() {
            let refs: Vec<&Move> = p.iter().collect();
            let v = self.plan_value(&refs, &seeds, top.map(|t| t.0));
            let cand = (v, -(p.len() as i32), i);
            if top.map_or(true, |t| cand > t) {
                top = Some(cand);
            }
        }
        let (best, _, i) = top.unwrap();
        if best >= base + 2 {
            let plan = plans[i].clone();
            if self.tracing() {
                let labels: Vec<&str> = plan.iter().map(|m| m.label.as_str()).collect();
                lg!(
                    self,
                    "plan: {} (score {} vs {} without; {} sampled draws, a win this turn scores {}, each later turn 1 less)",
                    labels.join(" then "),
                    best,
                    base,
                    seeds.len(),
                    self.opts.plan_horizon
                );
            }
            if self.mill_before_tutor(&plan) {
                return self.maybe_plan(); // plan again with what the mill showed
            }
            // Holding Shigeki gives up next turn's spin, which pays off after the planner's horizon: with Monte
            // Carlo on, rollouts to the end of the game decide it (the planner's choice is the default).
            if self.search.is_some() && plan.iter().any(|m| matches!(m.f, MoveFn::Hold)) {
                let finish = |g: &mut Game, o: Option<&Opt>| {
                    let hold = o.map_or(true, |o| o.key == "keep Shigeki in hand");
                    for m in &plan {
                        if hold || !matches!(m.f, MoveFn::Hold) {
                            g.apply_move(&m.f);
                        }
                    }
                };
                let ch = |k: &str| Opt { key: k.to_string(), card: None, cards: None };
                self.decide(
                    "hold Shigeki",
                    vec![ch("recast Shigeki")],
                    &finish,
                    Some(ch("keep Shigeki in hand")),
                    Point::Main,
                );
                return;
            }
            for m in &plan {
                self.apply_move(&m.f);
            }
        }
    }

    /// The plan tutors: if a self-mill spell in hand still leaves enough mana for the whole plan, cast it first
    /// (what it mills or finds can change the plan, at no cost). True if it cast one.
    fn mill_before_tutor(&mut self, plan: &[Move]) -> bool {
        if !plan.iter().any(|m| matches!(m.f, MoveFn::Tutor(..))) {
            return false;
        }
        let mut plain = self.clone_game();
        plain.quiet = true;
        if !plan.iter().all(|m| plain.apply_move(&m.f)) {
            return false;
        }
        let mut mills: Vec<C> = self.hand.iter().copied().filter(|&c| self.cd(c).kind == Kind::Mill).collect();
        mills.sort_by_key(|&c| self.cd(c).cost() - self.cd(c).p.spawn);
        for c in mills {
            let cc = self.cd(c);
            if !self.can_pay(self.spell_gen(cc), cc.green) {
                continue;
            }
            let mut probe = self.clone_game();
            probe.quiet = true;
            remove_first(&mut probe.hand, c);
            probe.pay(probe.spell_gen(cc), cc.green);
            // the plan still works and loses no mana (Keeper onto the battlefield doubles unspent Forests)
            if plan.iter().all(|m| probe.apply_move(&m.f)) && probe.total() == plain.total() - self.spell_cost(cc) {
                lg!(self, "{} first: the plan still has the same mana after it", cc.name);
                return self.cast_mill_r(c, false);
            }
        }
        false
    }
}

// ------------------------------------------------------------ hand-built positions (tests)
/// Build a game from a position description and run operations on it (task "position"; tests/test_solver.py).
/// Cards are indexes into the request's deck. position: {hand, gy, library (bottom first), lands: [{card, tapped,
/// bonus}], creatures: [{card, sick, tapped, renowned, level}], artifacts, sz, tax, s_sick, s_hasted, pool_g, pool_c,
/// spawns, forests_floated, floated, turn}. ops: [{op: find_combo | tutor_whatif | setup_channel_whatif |
/// can_behold (card) | cast_land_aura (card) | main_loop | float_all | set (any of sz, s_sick, tax, pool_g, pool_c,
/// forests_floated)}]. Returns [{value, state}] per op (state: the viewer snapshot after the op).
pub fn run_position(db: &'static Db, opts: &'static Opts, pos: &serde_json::Value, ops: &[serde_json::Value]) -> serde_json::Value {
    use serde_json::{json, Value};
    let mut g = Game::new(db, opts, PyRandom::new(0));
    let ids = |v: &Value| -> Vec<C> {
        v.as_array().map(|a| a.iter().map(|x| db.deck[x.as_u64().unwrap() as usize]).collect()).unwrap_or_default()
    };
    let int = |v: &Value, k: &str, d: i64| v.get(k).and_then(|x| x.as_i64()).unwrap_or(d) as i32;
    let flag = |v: &Value, k: &str, d: bool| v.get(k).and_then(|x| x.as_bool()).unwrap_or(d);
    let zone = |z: &str| match z {
        "cz" => Zone::Cz,
        "hand" => Zone::Hand,
        "bf" => Zone::Bf,
        "gy" => Zone::Gy,
        _ => panic!("bad zone {z}"),
    };
    g.hand = ids(&pos["hand"]);
    g.gy = ids(&pos["gy"]);
    g.library = ids(&pos["library"]);
    for l in pos["lands"].as_array().cloned().unwrap_or_default() {
        let mut p = Perm::new(db.deck[l["card"].as_u64().unwrap() as usize], false);
        p.tapped = flag(&l, "tapped", true);
        p.bonus = int(&l, "bonus", 0);
        g.lands.push(p);
    }
    for c in pos["creatures"].as_array().cloned().unwrap_or_default() {
        let mut p = Perm::new(db.deck[c["card"].as_u64().unwrap() as usize], flag(&c, "sick", false));
        p.tapped = flag(&c, "tapped", false);
        p.renowned = flag(&c, "renowned", false);
        p.level = int(&c, "level", 0);
        g.creatures.push(p);
    }
    for c in ids(&pos["artifacts"]) {
        g.artifacts.push(Perm::new(c, false));
    }
    for c in ids(&pos["enchantments"]) {
        g.enchantments.push(Perm::new(c, false));
    }
    let set = |g: &mut Game, v: &Value| {
        if let Some(z) = v.get("sz").and_then(|x| x.as_str()) {
            g.sz = zone(z);
        }
        g.s_sick = flag(v, "s_sick", g.s_sick);
        g.s_hasted = flag(v, "s_hasted", g.s_hasted);
        g.tax = int(v, "tax", g.tax as i64);
        g.pool_g = int(v, "pool_g", g.pool_g as i64);
        g.pool_c = int(v, "pool_c", g.pool_c as i64);
        g.pool_a = int(v, "pool_a", g.pool_a as i64);
        g.pact_due = int(v, "pact_due", g.pact_due as i64);
        g.spawns = int(v, "spawns", g.spawns as i64);
        if v.get("forests_floated").is_some() {
            // that many tapped Forests whose mana was floated (their taps can still wait, e.g. for Keeper)
            let n = int(v, "forests_floated", 0) as usize;
            let k = g.keepers();
            g.ledger = Ledger::default();
            let forests: Vec<(C, i32)> = g.lands.iter().filter(|l| l.tapped && g.cd(l.card.unwrap()).is_forest).map(|l| (l.card.unwrap(), l.bonus)).take(n).collect();
            for (land, bonus) in forests {
                let out = 1 + k + bonus;
                g.ledger.taps.push(Tap { land, arbor: false, forest: true, out: out as i16, gout: out as i16, after: -1, fixed: false });
            }
        }
        g.floated = flag(v, "floated", g.floated);
        g.land_played = flag(v, "land_played", g.land_played);
        g.turn = int(v, "turn", g.turn as i64);
    };
    set(&mut g, pos);
    let res = |r: Option<ComboRes>| r.as_ref().map(combo_json).unwrap_or(Value::Null);
    let mut out = Vec::new();
    for op in ops {
        let card = || db.deck[op["card"].as_u64().unwrap() as usize];
        let value = match op["op"].as_str().unwrap() {
            "find_combo" => res(find_combo(&g)),
            "tutor_whatif" => res(g.tutor_whatif()),
            "setup_channel_whatif" => res(g.setup_channel_whatif()),
            "can_behold" => json!(g.can_behold(card())),
            "cast_land_aura" => json!(g.cast_land_aura(card())),
            "cast" => json!(g.m_cast(card())),
            "cast_shigeki" => {
                if matches!(g.sz, Zone::Hand | Zone::Cz) && g.can_pay(g.shigeki_gen(), 1) {
                    g.cast_shigeki();
                    json!(true)
                } else {
                    json!(false)
                }
            }
            "ritual" => json!(g.m_ritual(card())),
            "gift" => json!(g.a_gift()),
            "spin" => json!(g.a_spin()),
            "channel" => {
                let names: Vec<u16> = ids(&op["cards"]).iter().map(|&c| g.cd(c).name_id).collect();
                json!(g.m_channel(&names))
            }
            "tutor" => {
                let target = db.deck[op["target"].as_u64().unwrap() as usize];
                if let Some(opt) = g.tutor_options(card(), target).filter(|o| g.can_pay(o.0, o.1)) {
                    if g.hand.contains(&card()) && g.library.contains(&target) {
                        g.do_tutor(card(), target, opt);
                        json!(true)
                    } else {
                        json!(false)
                    }
                } else {
                    json!(false)
                }
            }
            "begin_turn" => {
                g.turn += 1;
                g.begin_turn(flag(op, "draw", true));
                Value::Null
            }
            "main_loop" => json!(g.main_loop()),
            "check" => json!(g.check()),
            "float_all" => {
                g.float_all();
                Value::Null
            }
            "set" => {
                set(&mut g, op);
                Value::Null
            }
            o => panic!("unknown op {o}"),
        };
        out.push(json!({"value": value, "state": g.snapshot("")}));
    }
    json!(out)
}
