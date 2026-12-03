"""Bridge to the game engine (Rust crate in engine/): JSON over stdin/stdout.

Python keeps the card data (cards.py), the command line, the viewer and the tools; the Rust binary plays the
games. The binary is rebuilt automatically (cargo build --release) when engine/src is newer than it.
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

from .cards import LANDISH, load_decklist

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "engine"
BIN = CRATE / "target" / "release" / ("shigeki_engine.exe" if os.name == "nt" else "shigeki_engine")


def _cargo():
    c = shutil.which("cargo")
    if c is None:
        home = Path.home() / ".cargo" / "bin" / ("cargo.exe" if os.name == "nt" else "cargo")
        c = str(home) if home.exists() else None
    return c


def ensure_built(quiet=False):
    """Build the engine if it's missing or older than its sources."""
    srcs = list((CRATE / "src").glob("*.rs")) + [CRATE / "Cargo.toml"]
    newest = max(p.stat().st_mtime for p in srcs)
    if BIN.exists() and BIN.stat().st_mtime >= newest:
        return
    cargo = _cargo()
    if cargo is None:
        if BIN.exists():
            return
        raise RuntimeError("the engine needs Rust: install it from https://rustup.rs (then rerun; it builds itself)")
    if not quiet:
        print("building the Rust engine (cargo build --release) ...")
    r = subprocess.run([cargo, "build", "--release"], cwd=CRATE, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError("cargo build failed:\n" + r.stderr[-4000:])


def card_json(c):
    return {"uid": c.uid, "name": c.name, "gen": c.gen, "green": c.green, "mv": c.mv,
            "types": sorted(c.types), "subtypes": sorted(c.subtypes), "is_land": c.is_land, "is_basic": c.is_basic,
            "is_forest": c.is_forest, "is_creature": c.is_creature, "is_permanent": c.is_permanent,
            "is_green": c.is_green, "landish": c.is_land or c.name in LANDISH, "kind": c.kind, "p": c.p}


def opts_json(o):
    return {"max_turns": o.max_turns, "draw_first_turn": o.draw_first_turn, "hierarch_connect": o.hierarch_connect,
            "keeper_early": o.keeper_early, "mulligan": o.mulligan, "mc": o.mc, "mc_rollouts": o.mc_rollouts,
            "mc_mulligan": o.mc_mulligan, "plan": o.plan, "plan_samples": o.plan_samples,
            "plan_horizon": o.plan_horizon, "keeper_combo_only": o.keeper_combo_only,
            "mull_pilot": o.mull_pilot,
            "mull_table": {str(k): v for k, v in o.mull_table.items()} if o.mull_table else None}


def run(req):
    """Send one request (a dict with task, deck, commander, opts, ...) and return the answer."""
    ensure_built()
    r = subprocess.run([str(BIN)], input=json.dumps(req), capture_output=True, text=True, encoding="utf-8")
    if r.returncode != 0:
        raise RuntimeError(f"engine failed ({req.get('task')}):\n" + r.stderr[-4000:])
    return json.loads(r.stdout)


def request(path, opts, task, **kw):
    deck, cmd = load_decklist(path, quiet=True)
    return run({"task": task, "deck": [card_json(c) for c in deck], "commander": card_json(cmd),
                "opts": opts_json(opts), **kw})


def simulate(path, seeds, opts, jobs=0):
    """Play the games with these seeds: [(turn, line, mulligans, tutored, Monte Carlo stats)]."""
    out = request(path, opts, "sim", seeds=list(seeds), jobs=jobs)
    return [tuple(g) for g in out["games"]]


def trace(path, seed, opts, snaps=False):
    """One game with everything it logged: {"game": result tuple, "log": [[turn, pool_g, pool_c, spawns,
    text]], "steps": [state snapshot per log line, if snaps], "result": combo dict or None, "commander_uid"}."""
    return request(path, opts, "trace", seed=seed, jobs=1, snaps=snaps)


def traces(path, seeds, opts, snaps=True, jobs=0):
    """Many games with their snapshots, in parallel: [{"game": ..., "steps": [...]}]."""
    return request(path, opts, "traces", seeds=list(seeds), snaps=snaps, jobs=jobs)["games"]


def calibrate(path, opts, jobs=0, hands=400, rollouts=48, seed=12345, log=print):
    out = request(path, opts, "calibrate", jobs=jobs, hands=hands, rollouts=rollouts, seed=seed)
    for line in out["log"]:
        log(line)
    return {int(k): v for k, v in out["table"].items()}
