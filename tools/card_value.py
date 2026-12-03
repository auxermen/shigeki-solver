"""How much each card is worth: replace one copy of it with a blank card (or with --with NAME) and replay the
same seeds. The deck keeps its size and the blank sits at the card's position, so the shuffles are identical:
games where the card is never seen come out the same, and the difference is the card's own effect.

    python tools/card_value.py decklist.txt [-n 20000] [--seed 1] [--pilot rule|plan|mc] [--with Forest]

Prints, per card, how many turns slower the deck gets without it (+ = the card helps), with a 95% interval
from the paired per-game differences, and how many games got faster / slower. Cards at the bottom are the
first to replace. Monte Carlo uses the full deck's mulligan table for every variant.
"""
from __future__ import annotations

import argparse
import dataclasses
import math
import os
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from shigeki_sim import engine  # noqa: E402
from shigeki_sim.cards import load_decklist, make_card  # noqa: E402
from shigeki_sim.opts import Opts  # noqa: E402


def blank_json(uid):
    return {"uid": uid, "name": "(blank)", "gen": 0, "green": 0, "mv": 0, "types": [], "subtypes": [],
            "is_land": False, "is_basic": False, "is_forest": False, "is_creature": False, "is_permanent": False,
            "is_green": False, "landish": False, "kind": "blank", "p": {}}


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("decklist")
    ap.add_argument("-n", "--games", type=int, default=20000)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--pilot", choices=("rule", "plan", "mc"), default="rule")
    ap.add_argument("--with", dest="repl", default=None, help="replace with this card instead of a blank")
    ap.add_argument("--only", nargs="*", default=None, help="only these cards")
    ap.add_argument("--jobs", type=int, default=0)
    a = ap.parse_args()

    opts = Opts(mc=a.pilot == "mc", plan=a.pilot != "rule")
    if a.pilot == "mc":
        from shigeki_sim.mulligan import calibrate_cached
        opts = dataclasses.replace(opts, mull_table=calibrate_cached(a.decklist, opts, log=lambda *x: None))
    deck, cmd = load_decklist(a.decklist, quiet=True)
    seeds = [a.seed * 1_000_003 + i for i in range(a.games)]
    max_t = opts.max_turns + 1

    def run(cards):
        out = engine.run({"task": "sim", "deck": cards, "commander": engine.card_json(cmd),
                          "opts": engine.opts_json(opts), "seeds": seeds, "jobs": a.jobs})
        return [g[0] if g[0] is not None else max_t for g in out["games"]]

    base_json = [engine.card_json(c) for c in deck]
    t0 = time.time()
    base = run(base_json)
    mean0 = sum(base) / len(base)
    print(f"{a.decklist}: {a.pilot} pilot, {a.games} games, mean turn {mean0:.3f} ({time.time() - t0:.1f}s per run)",
          flush=True)

    first = {}
    for i, c in enumerate(deck):
        first.setdefault(c.name, i)
    names = [n for n in first if a.only is None or n in a.only]
    rows = []
    for k, name in enumerate(names):
        i = first[name]
        cards = list(base_json)
        if a.repl:
            r = make_card(a.repl, deck[i].uid)
            if r.name == name:
                continue
            cards[i] = engine.card_json(r)
        else:
            cards[i] = blank_json(deck[i].uid)
        res = run(cards)
        d = [x - y for x, y in zip(res, base)]
        m = sum(d) / len(d)
        sd = math.sqrt(sum((x - m) ** 2 for x in d) / max(1, len(d) - 1))
        ci = 1.96 * sd / math.sqrt(len(d))
        rows.append((m, ci, sum(x > 0 for x in d), sum(x < 0 for x in d), name))
        print(f"  [{k + 1}/{len(names)}] {name}: {m:+.4f}", file=sys.stderr, flush=True)

    rows.sort(reverse=True)
    what = a.repl or "a blank"
    print(f"\nturns lost by replacing one copy with {what} (+ = the card helps); 95% interval; "
          f"games slower / faster without it")
    for m, ci, slow, fast, name in rows:
        print(f"{m:+8.4f}  ±{ci:.4f}  {slow:6d} / {fast:<6d} {name}")


if __name__ == "__main__":
    main()
