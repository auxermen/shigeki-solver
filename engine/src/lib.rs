//! shigeki_engine: the simulator's game engine. `handle` answers one JSON request with one JSON answer. The
//! native binary (main.rs) reads it on stdin (driven by shigeki_sim/engine.py, which sends the card data from
//! cards.py); the WebAssembly build (`wasm` below, for the static viewer site) gets it from JavaScript.
//!
//! tasks:
//!   sim        {seeds}                      -> {"games": [[turn|null, line|null, mulligans, tutored|null, stats], ...]}
//!   trace      {seed, snaps}                -> {"game": [...], "log": [[turn, pool_g, pool_c, spawns, text], ...],
//!                                               "steps": [state snapshot per log entry, if snaps], "result", "commander_uid"}
//!   traces     {seeds, snaps}               -> {"games": [{"game": [...], "steps": [...]}, ...]}
//!   position   {position, ops}              -> {"results": [{"value", "state"}, ...]} (tests; see game::run_position)
//!   calibrate  {hands, rollouts, seed}      -> {"table": {"1": v, ...}}
mod av;
mod cards;
pub mod prof;
mod game;
mod rng;
mod search;
mod solver;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{json, Value};

use cards::{CardJson, Db};
use game::{Game, Opts, Point};
use rng::PyRandom;
use search::{mean_f, mean_i, se_i, value, Search, MAX_DEPTH};

#[derive(Deserialize)]
struct OptsJson {
    max_turns: i32,
    draw_first_turn: bool,
    hierarch_connect: f64,
    keeper_early: bool,
    mulligan: bool,
    mc: bool,
    mc_rollouts: usize,
    mc_mulligan: bool,
    plan: bool,
    plan_samples: usize,
    plan_horizon: i32,
    keeper_combo_only: bool,
    mull_table: Option<std::collections::BTreeMap<String, f64>>,
    #[serde(default)]
    mull_pilot: u8,
}

#[derive(Deserialize)]
struct Request {
    task: String,
    deck: Vec<CardJson>,
    commander: CardJson,
    opts: OptsJson,
    #[serde(default)]
    seeds: Vec<u64>,
    #[serde(default)]
    seed: u64,
    #[serde(default)]
    jobs: usize,
    #[serde(default)]
    hands: usize,
    #[serde(default)]
    rollouts: usize,
    #[serde(default)]
    snaps: bool,
    #[serde(default)]
    position: Value,
    #[serde(default)]
    ops: Vec<Value>,
}

fn to_opts(o: OptsJson) -> Opts {
    let mull_table = o.mull_table.map(|t| {
        let mut v: Vec<Option<f64>> = vec![None; 16];
        for (k, x) in t {
            v[k.parse::<usize>().unwrap()] = Some(x);
        }
        v
    });
    Opts {
        max_turns: o.max_turns,
        draw_first_turn: o.draw_first_turn,
        hierarch_connect: o.hierarch_connect,
        keeper_early: o.keeper_early,
        mulligan: o.mulligan,
        mc: o.mc,
        mc_rollouts: o.mc_rollouts,
        mc_mulligan: o.mc_mulligan,
        plan: o.plan,
        plan_samples: o.plan_samples,
        plan_horizon: o.plan_horizon,
        keeper_combo_only: o.keeper_combo_only,
        mull_table,
        mull_pilot: o.mull_pilot,
    }
}

/// Run f over 0..n on `jobs` threads; results in index order.
fn par_map<T: Send>(n: usize, jobs: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    if cfg!(target_arch = "wasm32") || jobs <= 1 {
        return (0..n).map(f).collect();
    }
    let jobs = jobs.max(1).min(n.max(1));
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<T>>> = Mutex::new((0..n).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                let r = f(i);
                out.lock().unwrap()[i] = Some(r);
            });
        }
    });
    out.into_inner().unwrap().into_iter().map(|x| x.unwrap()).collect()
}

/// One game: ([turn, line, mulligans, tutored, stats], its log if `record`, its result for the viewer).
fn play_one(db: &'static Db, opts: &'static Opts, seed: u64, record: bool, snaps: bool) -> (Value, Option<Vec<game::LogEntry>>, Value) {
    let mut g = Game::new(db, opts, PyRandom::new(seed));
    if record {
        g.log = Some(Vec::new());
        g.snaps = snaps;
    }
    if opts.mc {
        g.search = Some(Box::new(Search::new(PyRandom::new(seed ^ 0xC0FFEE), opts)));
    }
    let turn = g.run();
    let (line, tut) = match &g.result {
        Some(r) => (Value::from(r.line.clone()), r.tutored.clone().map(Value::from).unwrap_or(Value::Null)),
        None => (Value::Null, Value::Null),
    };
    let stats: serde_json::Map<String, Value> = match &g.search {
        Some(s) => s.stats.iter().map(|(k, v)| (k.to_string(), json!(v))).collect(),
        None => serde_json::Map::new(),
    };
    let result = g.result.as_ref().map(game::combo_json).unwrap_or(Value::Null);
    (json!([turn, line, g.mulligans, tut, stats]), g.log.take(), result)
}

fn calib_worker(db: &'static Db, base: &'static Opts, depth: i32, seed: u32, rollouts: usize) -> Value {
    let mut g = Game::new(db, base, PyRandom::new(seed as u64));
    g.shuffle();
    g.hand = (0..7).map(|_| g.library.pop().unwrap()).collect();
    g.mulligans = depth;
    g.planning = false;
    g.setup_keeper = true;
    if rollouts == 0 && base.mull_pilot > 0 {
        return json!(search::pilot_game(&g, depth, seed ^ 0xF00D, base));
    }
    if rollouts == 0 {
        g.bottom((depth - 1).max(0) as usize, None);
        return json!(value(g.play_from(Point::Start), base));
    }
    let mut s = Search::new(PyRandom::new((seed ^ 0x5EED) as u64), base);
    let sa: Vec<u32> = (0..rollouts).map(|_| s.rng.getrandbits(32)).collect();
    let a = s.keep_value(&g, depth, &sa);
    let sb: Vec<u32> = (0..rollouts).map(|_| s.rng.getrandbits(32)).collect();
    let b = s.keep_value(&g, depth, &sb);
    json!([mean_i(&a), se_i(&a), mean_i(&b), g.keepable(depth)])
}

fn calibrate(db: &'static Db, opts: &Opts, jobs: usize, hands: usize, rollouts: usize, seed: u64) -> Value {
    let mut base = opts.clone();
    base.mc = false;
    base.mull_table = None;
    let base: &'static Opts = Box::leak(Box::new(base));
    let mut rng = PyRandom::new(seed);
    let mut table: Vec<f64> = vec![0.0; (MAX_DEPTH + 1) as usize];
    let mut run = |rng: &mut PyRandom, depth: i32, n: usize, r: usize| -> Vec<Value> {
        let seeds: Vec<u32> = (0..n).map(|_| rng.getrandbits(32)).collect();
        par_map(n, jobs, |i| calib_worker(db, base, depth, seeds[i], r))
    };
    let forced: Vec<i32> = run(&mut rng, MAX_DEPTH, hands * 8, 0).iter().map(|v| v.as_i64().unwrap() as i32).collect();
    table[MAX_DEPTH as usize] = mean_i(&forced);
    let mut log = Vec::new();
    for depth in (1..MAX_DEPTH).rev() {
        let ests = run(&mut rng, depth, hands, rollouts);
        let nxt = table[(depth + 1) as usize];
        let mut vals = Vec::new();
        let mut keeps = 0;
        for e in &ests {
            let m = e[0].as_f64().unwrap();
            let b = e[2].as_f64().unwrap();
            let k = m <= nxt;
            keeps += k as usize;
            vals.push(if k { b } else { nxt });
        }
        table[depth as usize] = mean_f(&vals);
        log.push(format!("  mulligan to depth {}: keep rate {:.0}%", depth, 100.0 * keeps as f64 / ests.len() as f64));
    }
    let mut t = serde_json::Map::new();
    for d in 1..=MAX_DEPTH {
        t.insert(d.to_string(), json!(table[d as usize]));
    }
    json!({"table": t, "log": log})
}

/// Answer one request (see the task list at the top). Caches start empty, as in a fresh native process.
pub fn handle(input: &str) -> String {
    solver::clear_cache();
    game::clear_cache();

    let req: Request = serde_json::from_str(input).expect("bad request JSON");
    let db: &'static Db = Box::leak(Box::new(Db::from_json(req.deck, req.commander)));
    let opts: &'static Opts = Box::leak(Box::new(to_opts(req.opts)));
    let jobs = if req.jobs == 0 { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) } else { req.jobs };
    let out = match req.task.as_str() {
        "sim" => {
            let seeds = req.seeds;
            let games = par_map(seeds.len(), jobs, |i| play_one(db, opts, seeds[i], false, false).0);
            json!({ "games": games })
        }
        "trace" => {
            let (gm, log, result) = play_one(db, opts, req.seed, true, req.snaps);
            let log = log.unwrap_or_default();
            let steps: Vec<Value> = log.iter().filter_map(|e| e.snap.clone()).collect();
            let log: Vec<Value> = log.into_iter().map(|e| json!([e.turn, e.pool_g, e.pool_c, e.spawns, e.text])).collect();
            json!({ "game": gm, "log": log, "steps": steps, "result": result,
                    "commander_uid": db.cards[db.cmd as usize].uid })
        }
        "traces" => {
            // many games with their snapshots, in parallel (tools/slow_games.py)
            let seeds = req.seeds;
            let snaps = req.snaps;
            let games = par_map(seeds.len(), jobs, |i| {
                let (gm, log, _) = play_one(db, opts, seeds[i], true, snaps);
                let steps: Vec<Value> = log.unwrap_or_default().into_iter().filter_map(|e| e.snap).collect();
                json!({ "game": gm, "steps": steps })
            });
            json!({ "games": games })
        }
        "calibrate" => calibrate(db, opts, jobs, req.hands, req.rollouts, req.seed),
        "position" => json!({ "results": game::run_position(db, opts, &req.position, &req.ops) }),
        t => panic!("unknown task {t}"),
    };
    out.to_string()
}

/// The WebAssembly interface (no wasm-bindgen): JavaScript writes the request's UTF-8 bytes into memory from
/// `alloc(len)`, calls `run(ptr, len)` (returns the answer's length), and reads the answer at `out_ptr()`.
#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::cell::RefCell;

    thread_local! {
        static OUT: RefCell<Vec<u8>> = RefCell::new(Vec::new());
    }

    #[no_mangle]
    pub extern "C" fn alloc(len: usize) -> *mut u8 {
        let mut v = Vec::<u8>::with_capacity(len);
        let p = v.as_mut_ptr();
        std::mem::forget(v);
        p
    }

    /// # Safety
    /// `ptr` must come from `alloc(len)` with `len` bytes of UTF-8 written; it is freed here.
    #[no_mangle]
    pub unsafe extern "C" fn run(ptr: *mut u8, len: usize) -> usize {
        let input = String::from_utf8(Vec::from_raw_parts(ptr, len, len)).expect("request is not UTF-8");
        let out = super::handle(&input).into_bytes();
        let n = out.len();
        OUT.with(|o| *o.borrow_mut() = out);
        n
    }

    #[no_mangle]
    pub extern "C" fn out_ptr() -> *const u8 {
        OUT.with(|o| o.borrow().as_ptr())
    }
}
