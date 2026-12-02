"""Usage:
    python -m shigeki_sim decklist.txt [other_decklist.txt ...] [-n 10000] [--seed 1] [--jobs 8]
    python -m shigeki_sim decklist.txt --trace 3        # print 3 games play-by-play
"""
from __future__ import annotations

import argparse
import dataclasses
import math
import os
import random
import statistics
from collections import Counter
from concurrent.futures import ProcessPoolExecutor

from .cards import load_decklist
from .game import Game, Opts
from .search import Search, calibrate_cached, describe_table


def play_one(deck, commander, seed, opts):
    rng = random.Random(seed)
    g = Game(deck, commander, rng, opts)
    if opts.mc:
        g.search = Search(random.Random(seed ^ 0xC0FFEE), opts)
    turn = g.run()
    line = g.result["line"] if g.result else None
    tut = g.result.get("tutored") if g.result else None
    return turn, line, g.mulligans, tut, dict(g.search.stats) if g.search else {}


def _chunk(args):
    path, seeds, opts = args
    deck, commander = load_decklist(path, quiet=True) if not hasattr(_chunk, "cache") or _chunk.cache[0] != path \
        else _chunk.cache[1]
    _chunk.cache = (path, (deck, commander))
    return [play_one(deck, commander, s, opts) for s in seeds]


def simulate(path, n, seed, jobs, opts):
    seeds = [seed * 1_000_003 + i for i in range(n)]
    if jobs <= 1:
        return _chunk((path, seeds, opts))
    size = math.ceil(n / (jobs * 4))
    chunks = [(path, seeds[i:i + size], opts) for i in range(0, n, size)]
    out = []
    with ProcessPoolExecutor(jobs) as ex:
        for r in ex.map(_chunk, chunks):
            out.extend(r)
    return out


def summarize(path, results, max_turns):
    n = len(results)
    turns = [t for t, *_ in results]
    done = [t for t in turns if t is not None]
    # DNF games are counted as max_turns + 1 for the mean (a conservative floor)
    capped = [t if t is not None else max_turns + 1 for t in turns]
    mean = statistics.fmean(capped)
    sd = statistics.pstdev(capped)
    se = sd / math.sqrt(n)
    med = statistics.median(capped)
    print(f"\n=== {path}  ({n} games)")
    print(f"mean turn to infinite: {mean:.3f} ± {1.96 * se:.3f} (95% CI)   median: {med:g}   sd: {sd:.2f}")
    if len(done) < n:
        print(f"did not go infinite by turn {max_turns}: {100 * (n - len(done)) / n:.1f}% (counted as turn {max_turns + 1} in mean)")
    c = Counter(turns)
    cum = 0
    print("turn   %games   cumulative")
    for t in range(1, max_turns + 1):
        cum += c.get(t, 0)
        if cum == 0:
            continue
        bar = "#" * round(50 * c.get(t, 0) / n)
        print(f"{t:>4}  {100 * c.get(t, 0) / n:6.1f}%   {100 * cum / n:6.1f}%  {bar}")
    lines = Counter(l for _, l, *_ in results if l)
    print("combo lines:")
    for l, k in lines.most_common(8):
        print(f"  {100 * k / n:5.1f}%  {l}")
    tut = sum(1 for r in results if r[3])
    print(f"won off a tutor this turn: {100 * tut / n:.1f}%")
    mull = Counter(r[2] for r in results)
    print("mulligans:", ", ".join(f"{k}: {100 * v / n:.1f}%" for k, v in sorted(mull.items())))
    st = Counter()
    for r in results:
        st.update(r[4])
    if st:
        print(f"Monte Carlo: {st['decisions'] / n:.1f} card choices/game, rules overridden in "
              f"{100 * st['overrides'] / max(1, st['decisions']):.0f}%; mulligan decisions overridden in "
              f"{100 * st['mulligan overrides'] / max(1, st['mulligan decisions']):.0f}%; "
              f"{st['rollouts'] / n:.0f} rollouts/game")
    return mean, se


def main():
    ap = argparse.ArgumentParser(prog="shigeki_sim")
    ap.add_argument("decklists", nargs="+")
    ap.add_argument("-n", "--games", type=int, default=10000)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 1)
    ap.add_argument("--max-turns", type=int, default=12)
    ap.add_argument("--no-mulligan", action="store_true")
    ap.add_argument("--keeper-early", action="store_true", help="cast Keeper of Progenitus as normal ramp")
    ap.add_argument("--hierarch-connect", type=float, default=1.0)
    ap.add_argument("--mc", action="store_true", help="(default) Monte Carlo pilot; kept for old command lines")
    ap.add_argument("--no-mc", action="store_true",
                    help="rule-based mulligans and card choices instead of Monte Carlo (much faster)")
    ap.add_argument("--mc-rules-mulligan", action="store_true",
                    help="with --mc: keep the rule-based mulligans, search only card choices")
    ap.add_argument("--mc-rollouts", type=int, default=64, help="max rollouts per option (default 64)")
    ap.add_argument("--keeper-combo-only", action="store_true",
                    help="Keeper of Progenitus may only enter the battlefield on the turn you go infinite")
    ap.add_argument("--no-plan", action="store_true", help="turn off the lookahead planner (about 10x faster)")
    ap.add_argument("--plan-horizon", type=int, default=2,
                    help="planner scores plans by 'infinite within N turns', counting this one (default 2)")
    ap.add_argument("--plan-samples", type=int, default=12, help="sampled draws per plan (default 12)")
    ap.add_argument("--trace", type=int, default=0, metavar="N", help="print N games play-by-play")
    a = ap.parse_args()
    opts = Opts(max_turns=a.max_turns, mulligan=not a.no_mulligan, keeper_early=a.keeper_early,
                hierarch_connect=a.hierarch_connect, mc=not a.no_mc, mc_rollouts=a.mc_rollouts,
                mc_mulligan=not a.mc_rules_mulligan, plan=not a.no_plan, plan_horizon=a.plan_horizon,
                keeper_combo_only=a.keeper_combo_only,
                plan_samples=a.plan_samples)

    def deck_opts(path):
        if not opts.mc or not opts.mc_mulligan:
            return opts
        print(f"calibrating mulligan values for {path} ...")
        table = calibrate_cached(path, opts, jobs=a.jobs)
        print(describe_table(table))
        return dataclasses.replace(opts, mull_table=table)

    if a.trace:
        opts.trace = True
        deck, cmd = load_decklist(a.decklists[0])
        topts = deck_opts(a.decklists[0])
        topts.trace = True
        for i in range(a.trace):
            print(f"\n######## game {i + 1}")
            t, line, m, tut, _ = play_one(deck, cmd, a.seed * 1_000_003 + i, topts)
            print(f"=> infinite on turn {t}: {line}" + (f" (tutored {tut})" if tut else ""))
        return

    for path in a.decklists:  # validate + print notes once, before spawning workers
        load_decklist(path)
    stats = []
    for path in a.decklists:
        res = simulate(path, a.games, a.seed, a.jobs, deck_opts(path))
        stats.append((path, *summarize(path, res, a.max_turns)))
    if len(stats) > 1:
        print("\n=== comparison (vs first list)")
        base_path, base_mean, base_se = stats[0]
        for path, mean, se in stats[1:]:
            d = mean - base_mean
            dse = math.sqrt(se ** 2 + base_se ** 2)
            verdict = "faster" if d < 0 else "slower"
            sig = "significant" if abs(d) > 1.96 * dse else "NOT significant (run more games)"
            print(f"{path}: {d:+.3f} turns ({verdict}), ±{1.96 * dse:.3f} -> {sig}")


if __name__ == "__main__":
    main()
