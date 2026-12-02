"""Find slow games and classify why they were slow.

    python3 tools/slow_games.py                    # 4000 Monte Carlo games (~3 min on 8 cores), slow = turn >= 9
    python3 tools/slow_games.py -n 10000 --no-mc   # rule pilot, much faster
    python3 tools/slow_games.py --min-turn 8 --show 5

For every slow game it looks at the moment each turn's mana has just been tapped ("tap everything") and records
the combo check's blocker, then tallies the blockers at the start of turns 5-8 and lists the slow games at turn 8
with the key cards in hand / graveyard. "Loop exists but can't start" with plenty of mana usually means a pilot or
solver bug worth replaying with tools/replay.py --diag TURN.
"""
import argparse
import collections
import dataclasses
import random
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from shigeki_sim.cards import load_decklist  # noqa: E402
from shigeki_sim.game import Game, Opts  # noqa: E402
from shigeki_sim.search import Search, calibrate_cached  # noqa: E402

UNT = {"Early Harvest", "Rude Awakening", "Llanowar Druid"}
EQ = {"Cloak of the Bat", "Haunted Cloak", "Skateboard", "Ring of Valkas", "Strider Harness"}
TUT = {"Celestial Reunion", "Traverse the Ulvenwald", "Analyze the Pollen", "The Huntsman's Redemption"}


def category(blocker):
    if blocker is None:
        return "won"
    if blocker.startswith("no untapper ("):
        return "A no untapper in hand/graveyard"
    if blocker.startswith("no untapper makes"):
        return "B untapper but no positive loop (Druid w/o haste, too few lands)"
    if blocker.startswith("best loop loses"):
        return "C loop loses mana"
    if "can be started" in blocker:
        return "D loop exists but can't start (check for a bug!)"
    if "Regrowth" in blocker:
        return "E no Regrowth"
    return "? " + blocker[:60]


def _play(args):
    deck_path, seed, opts, record = args
    deck, cmd = load_decklist(deck_path, quiet=True)
    g = Game(deck, cmd, random.Random(seed), opts)
    if opts.mc:
        g.search = Search(random.Random(seed ^ 0xC0FFEE), opts)
    if record:
        g.recorder = []
    turn = g.run()
    if not record:
        return seed, turn
    per = {}
    for st in g.recorder:
        if st["text"].startswith("tap everything") and st["turn"] not in per:
            b = None if st.get("result") else (st.get("diag") or {}).get("blocker")
            per[st["turn"]] = (category(b), [x[1] for x in st["hand"]], [x[1] for x in st["gy"]])
    return seed, turn, per


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("-n", type=int, default=4000)
    ap.add_argument("--seed", type=int, default=11, help="same seeding as the CLI's --seed")
    ap.add_argument("--deck", default="decklist.txt")
    ap.add_argument("--no-mc", action="store_true")
    ap.add_argument("--min-turn", type=int, default=9)
    ap.add_argument("--jobs", type=int, default=8)
    ap.add_argument("--show", type=int, default=100, help="max slow games to list")
    a = ap.parse_args()
    opts = Opts(mc=not a.no_mc)
    if opts.mc:
        opts = dataclasses.replace(opts, mull_table=calibrate_cached(a.deck, opts, jobs=a.jobs))
    seeds = [a.seed * 1_000_003 + i for i in range(a.n)]
    with ProcessPoolExecutor(a.jobs) as ex:
        res = list(ex.map(_play, [(a.deck, s, opts, False) for s in seeds], chunksize=16))
        dist = collections.Counter(t for _, t in res)
        slow = [s for s, t in res if t is None or t >= a.min_turn]
        print("turn distribution:", sorted(dist.items(), key=lambda x: (x[0] is None, x[0] or 0)))
        print(f"slow (turn >= {a.min_turn} or never): {len(slow)} of {a.n}")
        det = list(ex.map(_play, [(a.deck, s, opts, True) for s in slow]))
    last = a.min_turn - 1
    for T in range(5, last + 1):
        c = collections.Counter(per.get(T, ("-",))[0] for _, _, per in det)
        print(f"\nstart of turn {T}:")
        for k, v in c.most_common():
            print(f"  {v:4d}  {k}")
    print(f"\nslow games at the start of turn {last} (replay with tools/replay.py SEED):")
    f = lambda z, S: [x for x in z if x in S]
    for seed, turn, per in sorted(det, key=lambda d: d[2].get(last, ("",))[0])[:a.show]:
        if last not in per:
            continue
        cat, hand, gy = per[last]
        print(f"  {seed} T{turn} {cat[:1]} | untappers {f(hand, UNT)}/{f(gy, UNT)} | haste {f(hand, EQ)}/{f(gy, EQ)}"
              f" | tutors {f(hand, TUT)}/{f(gy, TUT)}   (hand/graveyard)")


if __name__ == "__main__":
    main()
