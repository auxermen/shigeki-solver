"""Profile the Rust engine: builds it with --features prof and plays games on one thread, then prints calls,
inclusive and self time per probe (crate::prof!(i) in engine/src; names in engine/src/prof.rs).

    python3 tools/profile_engine.py mc 150       # Monte Carlo pilot, 150 games
    python3 tools/profile_engine.py plan 1500    # planner pilot

The profiled binary is left in engine/target/release; the next normal run rebuilds without probes.
"""
import dataclasses
import json
import os
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from shigeki_sim import engine  # noqa: E402
from shigeki_sim.cards import load_decklist  # noqa: E402
from shigeki_sim.opts import Opts  # noqa: E402
from shigeki_sim.mulligan import calibrate_cached  # noqa: E402


def main():
    pilot = sys.argv[1] if len(sys.argv) > 1 else "mc"
    n = int(sys.argv[2]) if len(sys.argv) > 2 else 150
    deck_path = sys.argv[3] if len(sys.argv) > 3 else "decklist.txt"
    opts = Opts(mc=pilot == "mc", plan=pilot != "rule")
    if opts.mc:
        opts = dataclasses.replace(opts, mull_table=calibrate_cached(deck_path, opts, jobs=os.cpu_count(),
                                                                     log=lambda *a: None))
    r = subprocess.run([engine._cargo(), "build", "--release", "--features", "prof"], cwd=engine.CRATE,
                       capture_output=True, text=True)
    if r.returncode != 0:
        sys.exit(r.stderr[-4000:])
    deck, cmd = load_decklist(deck_path, quiet=True)
    req = {"task": "sim", "deck": [engine.card_json(c) for c in deck], "commander": engine.card_json(cmd),
           "opts": engine.opts_json(opts), "seeds": [11 * 1_000_003 + i for i in range(n)], "jobs": 1}
    t = time.time()
    r = subprocess.run([str(engine.BIN)], input=json.dumps(req), capture_output=True, text=True)
    print(f"{n} games ({pilot} pilot), one thread: {time.time() - t:.2f}s (probes add ~30%)")
    print(r.stderr)
    # make the next normal run rebuild without probes
    (engine.CRATE / "src" / "main.rs").touch()


if __name__ == "__main__":
    main()
