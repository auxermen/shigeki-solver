"""Replay one game by seed, exactly as the viewer / CLI plays it, and print every step.

    python3 tools/replay.py 302538444                 # Monte Carlo pilot (the default), like the viewer
    python3 tools/replay.py 302538444 --no-mc         # rule pilot
    python3 tools/replay.py 302538444 --diag 8        # also print the combo check's blocker at every check on turn 8
    python3 tools/replay.py 302538444 --keeper-combo-only --no-plan

Use it to reproduce a screenshot from the viewer: same seed + same checkboxes = same game.
"""
import argparse
import dataclasses
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from shigeki_sim import game as G  # noqa: E402
from shigeki_sim.cards import load_decklist  # noqa: E402
from shigeki_sim.game import Game, Opts  # noqa: E402
from shigeki_sim.search import Search, calibrate_cached  # noqa: E402
from shigeki_sim.solver import _find_combo  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("seed", type=int)
    ap.add_argument("--deck", default="decklist.txt")
    ap.add_argument("--no-mc", action="store_true")
    ap.add_argument("--no-plan", action="store_true")
    ap.add_argument("--keeper-combo-only", action="store_true")
    ap.add_argument("--no-mulligan", action="store_true")
    ap.add_argument("--max-turns", type=int, default=12)
    ap.add_argument("--diag", type=int, metavar="TURN", help="print the solver's blocker at every check on TURN")
    ap.add_argument("--all", action="store_true", help="also print 'play land' / 'tap everything' steps")
    a = ap.parse_args()

    opts = Opts(max_turns=a.max_turns, mc=not a.no_mc, plan=not a.no_plan,
                keeper_combo_only=a.keeper_combo_only, mulligan=not a.no_mulligan)
    if opts.mc:  # same mulligan table as the viewer and CLI (cached in data/mulligan_tables.json)
        opts = dataclasses.replace(opts, mull_table=calibrate_cached(a.deck, opts, jobs=8, log=lambda *x: None))

    if a.diag is not None:
        orig = G.Game.check

        def check(self):
            r = orig(self)
            if self.turn == a.diag and self.recorder is not None:  # the real game, not a playout copy
                d = {}
                _find_combo(self, d)
                print(f"   [check T{self.turn} shigeki={self.sz} pool={self.pool_g}g{self.pool_c}c "
                      f"lands={len(self.lands)}] -> {bool(r)} {d.get('blocker', '')}")
            return r
        G.Game.check = check

    deck, cmd = load_decklist(a.deck, quiet=True)
    g = Game(deck, cmd, random.Random(a.seed), opts)
    if opts.mc:  # same seeding as the CLI and viewer
        g.search = Search(random.Random(a.seed ^ 0xC0FFEE), opts)
    g.recorder = []
    turn = g.run()
    for st in g.recorder:
        t = st["text"]
        if not a.all and t.startswith(("play land", "tap everything")):
            continue
        print(f"T{st['turn']:<2} {t}")
    print(f"\ninfinite on turn {turn}" if turn else f"\nno infinite by turn {opts.max_turns}")


if __name__ == "__main__":
    main()
