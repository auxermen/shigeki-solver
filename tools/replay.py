"""Replay one game by seed, exactly as the viewer / CLI plays it, and print every step.

    python3 tools/replay.py 302538444                 # Monte Carlo pilot (the default), like the viewer
    python3 tools/replay.py 302538444 --no-mc         # planner pilot
    python3 tools/replay.py 302538444 --diag 8        # also print the combo check's verdict after each step of turn 8
    python3 tools/replay.py 302538444 --keeper-combo-only --no-plan

Use it to reproduce a screenshot from the viewer: same seed + same checkboxes = same game.
"""
import argparse
import dataclasses
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from shigeki_sim import engine  # noqa: E402
from shigeki_sim.mulligan import calibrate_cached  # noqa: E402
from shigeki_sim.opts import Opts  # noqa: E402


def main():
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("seed", type=int)
    ap.add_argument("--deck", default="decklist.txt")
    ap.add_argument("--no-mc", action="store_true")
    ap.add_argument("--no-plan", action="store_true")
    ap.add_argument("--keeper-combo-only", action="store_true")
    ap.add_argument("--no-mulligan", action="store_true")
    ap.add_argument("--max-turns", type=int, default=12)
    ap.add_argument("--diag", type=int, metavar="TURN", help="print the combo check's verdict after each step of TURN")
    ap.add_argument("--all", action="store_true", help="also print 'play land' / 'tap everything' steps")
    a = ap.parse_args()

    opts = Opts(max_turns=a.max_turns, mc=not a.no_mc, plan=not a.no_plan,
                keeper_combo_only=a.keeper_combo_only, mulligan=not a.no_mulligan)
    if opts.mc:  # same mulligan table as the viewer and CLI (cached in data/mulligan_tables.json)
        opts = dataclasses.replace(opts, mull_table=calibrate_cached(a.deck, opts, log=lambda *x: None))
    tr = engine.trace(a.deck, a.seed, opts, snaps=a.diag is not None)
    steps = tr["steps"] or [None] * len(tr["log"])
    for (turn, g, c, sp, text), st in zip(tr["log"], steps):
        if not a.all and text.startswith(("play land", "tap everything")) and turn != a.diag:
            continue
        print(f"T{turn:<2} {text}")
        if st is not None and turn == a.diag:
            d = st["diag"]
            verdict = "INFINITE" if st["result"] else d.get("blocker", "")
            print(f"      [{st['pool']['g']}g {st['pool']['c'] + st['pool']['spawns']}c, Shigeki {st['shigeki']['zone']}, "
                  f"{len(st['lands'])} lands] {verdict}" + (f"; closest loop {d['best_loop']} (net {d['best_net']})"
                                                           if not st["result"] and "best_loop" in d else ""))
    turn = tr["game"][0]
    print(f"\ninfinite on turn {turn}" if turn else f"\nno infinite by turn {opts.max_turns}")


if __name__ == "__main__":
    main()
