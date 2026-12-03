"""Build the static game viewer (GitHub Pages) in site/: the viewer page with the Rust engine compiled to
WebAssembly, so games are played in the visitor's browser and no server is needed.

    python3 tools/build_site.py                    # every decklist*.txt
    python3 tools/build_site.py decklist.txt --out site
    python3 -m http.server -d site 8000            # try it locally (http://localhost:8000)

site/ holds index.html (shigeki_sim/viz.html in static mode), viz_worker.js, engine.wasm and site.json (the
decks' card data, the default options and the Monte Carlo mulligan tables, which are too slow to calibrate in a
browser). .github/workflows/pages.yml runs this on every push to master and publishes the result.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from shigeki_sim import engine  # noqa: E402
from shigeki_sim.cards import load_decklist, oracle  # noqa: E402
from shigeki_sim.mulligan import calibrate_cached  # noqa: E402
from shigeki_sim.opts import Opts  # noqa: E402
from shigeki_sim.viz import card_meta  # noqa: E402

WASM = ROOT / "engine" / "target" / "wasm32-unknown-unknown" / "release" / "shigeki_engine.wasm"
TABLE_TURNS = (12,)  # max-turns settings that get Monte Carlo mulligan tables (the viewer's default)


def build_wasm():
    cargo = engine._cargo()
    if cargo is None:
        raise SystemExit("needs Rust (https://rustup.rs) with: rustup target add wasm32-unknown-unknown")
    env = dict(os.environ, CARGO_PROFILE_RELEASE_DEBUG="0", CARGO_PROFILE_RELEASE_STRIP="true")
    print("building the engine for WebAssembly ...")
    subprocess.run([cargo, "rustc", "--lib", "--release", "--target", "wasm32-unknown-unknown",
                    "--crate-type", "cdylib"], cwd=ROOT / "engine", env=env, check=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("decklists", nargs="*")
    ap.add_argument("--out", default=str(ROOT / "site"))
    a = ap.parse_args()
    paths = a.decklists or sorted(p.name for p in ROOT.glob("decklist*.txt"))
    os.chdir(ROOT)  # deck names in the viewer are paths relative to the repo, as with viz.py
    build_wasm()
    decks, loaded = [], []
    for path in paths:
        cards, cmd = load_decklist(path, quiet=True)
        loaded.append((path, cards, cmd))
        tables = {}
        for turns in TABLE_TURNS:
            for kco in (False, True):
                o = Opts(mc=True, max_turns=turns, keeper_combo_only=kco)
                print(f"mulligan table: {path}, max turns {turns}, Keeper only on combo turn {kco}")
                t = calibrate_cached(path, o)
                tables[f"{turns}|0|{int(kco)}"] = {str(k): v for k, v in t.items()}
        decks.append({"name": path, "deck": [engine.card_json(c) for c in cards],
                      "commander": engine.card_json(cmd), "tables": tables})
    cards = card_meta(loaded)
    for name, c in cards.items():
        imgs = oracle().get(name, {}).get("images") or {}
        c["img"] = {k: imgs[k] for k in ("small", "normal") if imgs.get(k)}
    site = {"decks": decks, "cards": cards, "opts": engine.opts_json(Opts()), "table_turns": list(TABLE_TURNS)}

    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    html = (ROOT / "shigeki_sim" / "viz.html").read_text(encoding="utf-8")
    assert html.count("</head>") == 1
    html = html.replace("</head>", "<script>window.STATIC_SITE = true;</script>\n</head>")
    (out / "index.html").write_text(html, encoding="utf-8", newline="\n")
    shutil.copy(ROOT / "shigeki_sim" / "viz_worker.js", out / "viz_worker.js")
    shutil.copy(WASM, out / "engine.wasm")
    (out / "site.json").write_text(json.dumps(site, separators=(",", ":")), encoding="utf-8")
    (out / ".nojekyll").write_text("")
    for f in sorted(out.iterdir()):
        print(f"  {f.name:16} {f.stat().st_size / 1024:8.0f} KB")
    print(f"built {out}")


if __name__ == "__main__":
    main()
