"""The Monte Carlo pilot's mulligan value table: expected turn-to-infinite after mulliganing to depth n.

The Rust engine computes it (task "calibrate", ~10 s); it is remembered in data/mulligan_tables.json, keyed on
the decklist, the engine's sources and the options that affect play, so any change recalculates it.
"""
from __future__ import annotations

import hashlib
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
_CACHE = ROOT / "data" / "mulligan_tables.json"


def describe_table(table):
    last = max(table)

    def name(k):
        return "free mulligan (new 7)" if k == 1 else f"mulligan to {8 - k}" + (" (always keep)" if k == last else "")
    return "\n".join(f"  {name(k)}: expected turn {v:.2f}" for k, v in sorted(table.items()))


def calibrate_cached(path, opts, jobs=0, log=print):
    from . import engine
    h = hashlib.sha256()
    h.update(Path(path).read_bytes())
    h.update((ROOT / "shigeki_sim" / "cards.py").read_bytes())
    for f in sorted((ROOT / "engine" / "src").glob("*.rs")):
        h.update(f.read_bytes())
    h.update(repr((opts.max_turns, opts.draw_first_turn, opts.hierarch_connect, opts.keeper_early,
                   opts.keeper_combo_only, opts.mc_rollouts)).encode())
    if opts.mull_pilot:
        h.update(repr((opts.mull_pilot, opts.plan, opts.plan_samples, opts.plan_horizon)).encode())
    key = h.hexdigest()
    try:
        cache = json.loads(_CACHE.read_text())
    except (OSError, ValueError):
        cache = {}
    if key in cache:
        return {int(k): v for k, v in cache[key].items()}
    table = engine.calibrate(path, opts, jobs=jobs, log=log)
    cache[key] = table
    try:
        _CACHE.write_text(json.dumps(cache, indent=1))
    except OSError:
        pass
    return table
