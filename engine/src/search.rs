//! Monte Carlo decisions (determinized rollouts, common random numbers, pruning), keep/mulligan decisions and
//! the mulligan calibration. Float sums use CPython 3.12's compensated (Neumaier) sum() (kept from the Python
//! engine this was ported from, so seeds keep their games).
use std::collections::BTreeMap;

use crate::game::{Finish, Game, Opt, Opts, Point};
use crate::rng::PyRandom;

pub const MAX_DEPTH: i32 = 8; // mulligan depth at which we always keep: 0 cards, so no limit in practice
pub const Z: f64 = 2.5;

/// CPython 3.12 sum() of a list of floats (start=0): first element exact, then Neumaier compensation.
pub fn py_fsum(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    let mut f = xs[0]; // 0 + x0
    let mut c = 0.0f64;
    for &x in &xs[1..] {
        let t = f + x;
        if f.abs() >= x.abs() {
            c += (f - t) + x;
        } else {
            c += (x - t) + f;
        }
        f = t;
    }
    if c != 0.0 && c.is_finite() {
        f += c;
    }
    f
}

pub fn mean_i(v: &[i32]) -> f64 {
    let s: i64 = v.iter().map(|&x| x as i64).sum();
    s as f64 / v.len() as f64
}

pub fn se_i(v: &[i32]) -> f64 {
    let n = v.len();
    if n < 2 {
        return f64::INFINITY;
    }
    let m = mean_i(v);
    let sq: Vec<f64> = v.iter().map(|&x| {
        let d = x as f64 - m;
        d * d
    }).collect();
    (py_fsum(&sq) / (n - 1) as f64 / n as f64).sqrt()
}

pub fn mean_f(v: &[f64]) -> f64 {
    py_fsum(v) / v.len() as f64
}

pub fn schedule(n_max: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut total = 0;
    let mut step = 16;
    while total < n_max {
        step = step.min(n_max - total);
        out.push(step);
        total += step;
        if out.len() >= 2 {
            step *= 2;
        }
    }
    out
}

pub fn value(turn: Option<i32>, opts: &Opts) -> i32 {
    turn.unwrap_or(opts.max_turns + 1)
}

pub struct Search {
    pub rng: PyRandom,
    pub opts: &'static Opts,
    pub stats: BTreeMap<&'static str, i64>,
    pub last_value: f64,
}

impl Search {
    pub fn new(rng: PyRandom, opts: &'static Opts) -> Search {
        Search { rng, opts, stats: BTreeMap::new(), last_value: 0.0 }
    }

    fn stat(&mut self, k: &'static str, n: i64) {
        *self.stats.entry(k).or_insert(0) += n;
    }

    fn rollouts(&mut self, g: &Game, prepare: &dyn Fn(&mut Game), point: Point, seeds: &[u32]) -> Vec<i32> {
        let mut out = Vec::with_capacity(seeds.len());
        for &s in seeds {
            crate::prof!(7);
            let mut c = g.clone_game();
            c.setup_keeper = true;
            c.set_rng(PyRandom::new(s as u64));
            c.determinize();
            prepare(&mut c);
            out.push(value(c.play_from(point), self.opts));
        }
        self.stat("rollouts", seeds.len() as i64);
        out
    }

    /// Returns (index of the best option, info text for the log).
    pub fn choose(&mut self, g: &Game, options: &[Opt], finish: Finish, point: Point, default: Option<usize>) -> (usize, String) {
        crate::prof!(37);
        let n_max = self.opts.mc_rollouts;
        let seeds: Vec<u32> = (0..n_max).map(|_| self.rng.getrandbits(32)).collect();
        let mut vals: Vec<Vec<i32>> = vec![Vec::new(); options.len()];
        let mut active: Vec<usize> = (0..options.len()).collect();
        let mut done = 0;
        for step in schedule(n_max) {
            let batch = &seeds[done..done + step];
            done += step;
            for &i in &active {
                let o = &options[i];
                let r = self.rollouts(g, &|c: &mut Game| finish(c, Some(o)), point, batch);
                vals[i].extend(r);
            }
            let best = first_min(&active, |i| mean_i(&vals[i]));
            let mut keep = Vec::new();
            for &i in &active {
                if i == best {
                    keep.push(i);
                    continue;
                }
                let d: Vec<i32> = vals[i].iter().zip(vals[best].iter()).map(|(a, b)| a - b).collect();
                let (m, se) = (mean_i(&d), se_i(&d));
                if !(m > Z * se && m > 0.0) {
                    keep.push(i);
                }
            }
            active = keep;
            if active.len() == 1 {
                break;
            }
        }
        let best = first_min(&active, |i| mean_i(&vals[i]));
        self.last_value = mean_i(&vals[best]);
        self.stat("decisions", 1);
        if Some(best) != default {
            self.stat("overrides", 1);
        }
        // info (logs only)
        let mut ranked: Vec<usize> = (0..options.len()).collect();
        ranked.sort_by(|&a, &b| mean_i(&vals[a]).partial_cmp(&mean_i(&vals[b])).unwrap());
        let parts: Vec<String> = ranked.iter().take(4).map(|&i| format!("{} {:.2}", options[i].key, mean_i(&vals[i]))).collect();
        let mut info = parts.join(", ");
        if Some(best) != default {
            let dn = default.map_or("nothing".to_string(), |d| options[d].key.clone());
            info += &format!("  [rules would pick {dn}]");
        }
        (best, info)
    }

    pub fn can_judge_hand(&self, n: i32) -> bool {
        match &self.opts.mull_table {
            Some(t) => self.opts.mc_mulligan && n < MAX_DEPTH && t.get((n + 1) as usize).map_or(false, |v| v.is_some()),
            None => false,
        }
    }

    pub fn keep_value(&mut self, g: &Game, n: i32, seeds: &[u32]) -> Vec<i32> {
        if self.opts.mull_pilot > 0 {
            return seeds.iter().map(|&s| pilot_game(g, n, s, self.opts)).collect();
        }
        self.rollouts(
            g,
            &|c: &mut Game| {
                c.mulligans = n;
                c.bottom((n - 1).max(0) as usize, None);
            },
            Point::Start,
            seeds,
        )
    }

    pub fn keep_decision(&mut self, g: &Game, n: i32) -> (bool, String) {

        crate::prof!(38);
        let v_mull = self.opts.mull_table.as_ref().unwrap()[(n + 1) as usize].unwrap();
        let mut vals: Vec<i32> = Vec::new();
        for step in schedule(self.opts.mc_rollouts.max(24)) {
            let seeds: Vec<u32> = (0..step).map(|_| self.rng.getrandbits(32)).collect();
            let r = self.keep_value(g, n, &seeds);
            vals.extend(r);
            let (m, se) = (mean_i(&vals), se_i(&vals));
            if (m - v_mull).abs() > Z * se {
                break;
            }
        }
        let m = mean_i(&vals);
        let rules = g.keepable(n);
        let keep = m <= v_mull;
        self.stat("mulligan decisions", 1);
        if keep != rules {
            self.stat("mulligan overrides", 1);
        }
        (keep, format!("(Monte Carlo: keep ≈ {:.2} vs mulligan ≈ {:.2})", m, v_mull))
    }
}

/// One rollout of a kept hand played by the real game's pilot (`opts.mull_pilot`: 1 planner, 2 planner + Monte
/// Carlo decisions): no rollout Keeper setup, rule bottoms (no nested bottom search).
pub fn pilot_game(g: &Game, n: i32, seed: u32, opts: &'static Opts) -> i32 {
    let mut c = g.clone_game();
    c.setup_keeper = false;
    c.set_rng(PyRandom::new(seed as u64));
    c.determinize();
    c.mulligans = n;
    c.bottom((n - 1).max(0) as usize, None);
    c.planning = true;
    if opts.mull_pilot >= 2 {
        c.search = Some(Box::new(Search::new(PyRandom::new((seed ^ 0xC0FFEE) as u64), opts)));
    }
    value(c.play_from(Point::Start), opts)
}

fn first_min(xs: &[usize], key: impl Fn(usize) -> f64) -> usize {
    let mut best = xs[0];
    let mut bk = key(best);
    for &x in &xs[1..] {
        let k = key(x);
        if k < bk {
            best = x;
            bk = k;
        }
    }
    best
}
