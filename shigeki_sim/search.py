"""Monte Carlo decisions.

At a decision point every option is applied to a copy of the game, the hidden
library order is reshuffled (so the search can't peek at upcoming draws), and the
rest of the game is played out by the rule pilot. The option with the lowest
average turn-to-infinite wins.

* All options are evaluated on the same set of reshuffles (common random numbers),
  so differences between options aren't drowned in shuffle noise.
* Options that are clearly worse (paired difference > Z standard errors) are dropped
  early; the rest get more rollouts, up to Opts.mc_rollouts.
* Mulligans: a hand is kept if its rollout average beats the value of mulliganing,
  V[n+1] (expected turn after going to mulligan depth n+1), taken from a table that
  calibrate() computes once per decklist.
"""
from __future__ import annotations

import math
import random
from collections import Counter
from concurrent.futures import ProcessPoolExecutor

MAX_DEPTH = 3     # mulligan depth at which we always keep (5 cards)
Z = 2.5           # pruning threshold in standard errors


def _value(turn, opts):
    return turn if turn is not None else opts.max_turns + 1


class Search:
    def __init__(self, rng: random.Random, opts):
        self.rng = rng
        self.opts = opts
        self.stats = Counter()  # decisions / overrides / rollouts, for reporting

    # ---------------------------------------------------------------- rollouts
    def rollouts(self, g, prepare, point, seeds):
        out = []
        for s in seeds:
            c = g.clone()
            c.rng = random.Random(s)
            c.determinize()
            prepare(c)
            out.append(_value(c.play_from(point), self.opts))
        self.stats["rollouts"] += len(seeds)
        return out

    # ---------------------------------------------------------------- choices
    def choose(self, g, options, finish, point, label, default):
        n_max = self.opts.mc_rollouts
        seeds = [self.rng.getrandbits(32) for _ in range(n_max)]
        vals = [[] for _ in options]
        active = list(range(len(options)))
        done = 0
        for step in _schedule(n_max):
            batch = seeds[done:done + step]
            done += step
            for i in active:
                vals[i] += self.rollouts(g, lambda c, o=options[i]: finish(c, o), point, batch)
            best = min(active, key=lambda i: _mean(vals[i]))
            keep = []
            for i in active:
                if i == best:
                    keep.append(i)
                    continue
                d = [a - b for a, b in zip(vals[i], vals[best])]
                m, se = _mean(d), _se(d)
                if not (m > Z * se and m > 0):
                    keep.append(i)
            active = keep
            if len(active) == 1:
                break
        best = min(active, key=lambda i: _mean(vals[i]))
        self.stats["decisions"] += 1
        if options[best] is not default:
            self.stats["overrides"] += 1
        ranked = sorted(range(len(options)), key=lambda i: _mean(vals[i]))
        info = ", ".join(f"{_name(options[i])} {_mean(vals[i]):.2f}" for i in ranked[:4])
        if options[best] is not default:
            info += f"  [rules would pick {_name(default)}]"
        return options[best], info

    # ---------------------------------------------------------------- mulligans
    def can_judge_hand(self, n):
        t = self.opts.mull_table
        return self.opts.mc_mulligan and t is not None and n < MAX_DEPTH and (n + 1) in t

    def keep_value(self, g, n, seeds):
        def prepare(c):
            c.mulligans = n
            c.bottom(max(0, n - 1))
        return self.rollouts(g, prepare, "start", seeds)

    def keep_decision(self, g, n):
        v_mull = self.opts.mull_table[n + 1]
        vals = []
        for step in _schedule(max(24, self.opts.mc_rollouts)):
            vals += self.keep_value(g, n, [self.rng.getrandbits(32) for _ in range(step)])
            m, se = _mean(vals), _se(vals)
            if abs(m - v_mull) > Z * se:
                break
        m, se = _mean(vals), _se(vals)
        rules = g.keepable(g.hand, n)
        keep, note = _keep_choice(m, se, v_mull, rules)
        self.stats["mulligan decisions"] += 1
        if keep != rules:
            self.stats["mulligan overrides"] += 1
        return keep, f"(Monte Carlo: keep ≈ {m:.2f} vs mulligan ≈ {v_mull:.2f}{note})"


def _keep_choice(m, se, v_mull, rules_keep):
    """Keep if the rollouts' average beats the value of mulliganing (close calls included: the rules'
    opinion as a tie-break measured ~0.04 turns slower)."""
    return m <= v_mull, ""


def _schedule(n_max):
    """Rollout batch sizes: 16, 16, 32, ... summing to n_max."""
    out, total, step = [], 0, 16
    while total < n_max:
        step = min(step, n_max - total)
        out.append(step)
        total += step
        if len(out) >= 2:
            step *= 2
    return out


def _mean(v):
    return sum(v) / len(v)


def _se(v):
    n = len(v)
    if n < 2:
        return float("inf")
    m = _mean(v)
    return math.sqrt(sum((x - m) ** 2 for x in v) / (n - 1) / n)


def _name(o):
    return o.name if o is not None else "nothing"


# -------------------------------------------------------------------- calibration
def _fresh(deck, cmd, seed, opts, depth):
    """A game with a random 7-card hand drawn at mulligan depth `depth`."""
    from .game import Game
    g = Game(deck, cmd, random.Random(seed), opts)
    g.shuffle()
    g.hand = [g.library.pop() for _ in range(7)]
    g.mulligans = depth
    return g


def _calib_worker(args):
    path, depth, seeds, opts, rollouts = args
    from .cards import load_decklist
    deck, cmd = load_decklist(path, quiet=True)
    out = []
    for seed in seeds:
        g = _fresh(deck, cmd, seed, opts, depth)
        # Same pilot as the Monte Carlo playouts (which never run the planner), so "value of keeping"
        # and "value of mulliganing" are measured in the same units. Also ~100x faster.
        g.planning = False
        if rollouts == 0:  # forced keep: play it out once
            g.bottom(max(0, depth - 1))
            out.append(_value(g.play_from("start"), opts))
        else:
            # decide on one set of rollouts and value the decision on another: taking the better of two noisy
            # estimates on the same rollouts would make mulligans look ~0.04 turns better than they are
            s = Search(random.Random(seed ^ 0x5EED), opts)
            a = s.keep_value(g, depth, [s.rng.getrandbits(32) for _ in range(rollouts)])
            b = s.keep_value(g, depth, [s.rng.getrandbits(32) for _ in range(rollouts)])
            out.append((_mean(a), _se(a), _mean(b), g.keepable(g.hand, depth)))
    return out


def calibrate(path, opts, jobs=1, hands=400, rollouts=48, seed=12345, log=print):
    """Expected turn-to-infinite after mulliganing to depth n, for n = MAX_DEPTH .. 1,
    when every later keep/mulligan choice is also made by rollouts."""
    import dataclasses
    base = dataclasses.replace(opts, mc=False, mull_table=None, trace=False)
    rng = random.Random(seed)
    table = {}

    def run(depth, n, r):
        seeds = [rng.getrandbits(32) for _ in range(n)]
        if jobs <= 1:
            return _calib_worker((path, depth, seeds, base, r))
        size = math.ceil(n / (jobs * 2))
        chunks = [(path, depth, seeds[i:i + size], base, r) for i in range(0, n, size)]
        with ProcessPoolExecutor(jobs) as ex:
            return [v for part in ex.map(_calib_worker, chunks) for v in part]

    table[MAX_DEPTH] = _mean(run(MAX_DEPTH, hands * 8, 0))
    for depth in range(MAX_DEPTH - 1, 0, -1):
        ests = run(depth, hands, rollouts)
        nxt = table[depth + 1]
        keeps = [_keep_choice(m, se, nxt, rules)[0] for m, se, _, rules in ests]
        table[depth] = _mean([b if k else nxt for k, (_, _, b, _) in zip(keeps, ests)])
        log(f"  mulligan to depth {depth}: keep rate {100 * sum(keeps) / len(keeps):.0f}%")
    return table


def describe_table(table):
    names = {1: "free mulligan (new 7)", 2: "mulligan to 6", 3: "mulligan to 5 (always keep)"}
    return "\n".join(f"  {names.get(k, k)}: expected turn {v:.2f}" for k, v in sorted(table.items()))


# -------------------------------------------------------------------- on-disk cache of calibrations
_CALIB_CACHE = __import__("pathlib").Path(__file__).resolve().parent.parent / "data" / "mulligan_tables.json"


def calibrate_cached(path, opts, jobs=1, log=print):
    """calibrate(), remembered in data/mulligan_tables.json. The key covers the decklist's contents, the
    options that affect play, and the engine source, so any change recalculates automatically."""
    import hashlib
    import json
    from pathlib import Path
    src = Path(__file__).resolve().parent
    h = hashlib.sha256()
    h.update(Path(path).read_bytes())
    for f in ("game.py", "solver.py", "search.py", "cards.py"):
        h.update((src / f).read_bytes())
    h.update(repr((opts.max_turns, opts.draw_first_turn, opts.hierarch_connect, opts.keeper_early,
                   opts.keeper_combo_only, opts.mc_rollouts)).encode())
    key = h.hexdigest()
    try:
        cache = json.loads(_CALIB_CACHE.read_text())
    except (OSError, ValueError):
        cache = {}
    if key in cache:
        return {int(k): v for k, v in cache[key].items()}
    table = calibrate(path, opts, jobs=jobs, log=log)
    cache[key] = table
    try:
        _CALIB_CACHE.write_text(json.dumps(cache, indent=1))
    except OSError:
        pass
    return table
