"""Step-through game viewer.

    python3 -m shigeki_sim.viz [decklist.txt variant.txt ...] [--port 8765]

then open http://localhost:8765 . Each game is generated on demand from its
seed, so a seed shown in the viewer always reproduces the same game.
"""
from __future__ import annotations

import argparse
import json
import random
import re
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, unquote, urlparse

import dataclasses
import os

from . import engine
from .cards import load_decklist, oracle
from .mulligan import calibrate_cached
from .opts import Opts

HTML = Path(__file__).with_name("viz.html")
IMG_DIR = Path(__file__).resolve().parent.parent / "data" / "images"
IMG_SIZES = ("small", "normal")
_img_lock = threading.Lock()
_img_slots = threading.BoundedSemaphore(4)  # don't hit Scryfall with dozens of parallel requests


def card_image(size: str, name: str) -> bytes | None:
    """Card image from the local cache, downloading it from Scryfall the first time."""
    slug = re.sub(r"[^A-Za-z0-9]+", "_", name).strip("_")
    path = IMG_DIR / size / f"{slug}.jpg"
    if path.exists():
        return path.read_bytes()
    url = (oracle().get(name, {}).get("images") or {}).get(size)
    if not url:  # card fetched before image URLs were stored: ask Scryfall by name
        url = ("https://api.scryfall.com/cards/named?format=image&version=" + size +
               "&exact=" + urllib.parse.quote(name))
    req = urllib.request.Request(url, headers={"User-Agent": "shigeki-sim/0.1", "Accept": "image/*"})
    data, err = None, None
    with _img_slots:
        if path.exists():  # another request downloaded it while we waited
            return path.read_bytes()
        for attempt in range(3):
            try:
                with urllib.request.urlopen(req, timeout=20) as r:
                    data = r.read()
                if data[:2] == b"\xff\xd8":  # JPEG
                    break
                err, data = "response was not a JPEG", None
            except urllib.error.HTTPError as e:
                err = e
                if e.code in (400, 404):  # no such card/image: retrying won't help
                    break
            except Exception as e:
                err = e
            time.sleep(0.5 * 3 ** attempt)
    if data is None:
        print(f"image download failed for {name!r}: {err}")
        return None
    with _img_lock:
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_suffix(".part")
        tmp.write_bytes(data)
        tmp.replace(path)
    return data


class State:
    decks: list = []      # [(path, cards, commander)]
    tables: dict = {}     # (deck index, max_turns) -> mulligan value table for Monte Carlo mode
    lock = threading.Lock()


def with_table(deck_i, opts):
    """Monte Carlo mode needs the deck's mulligan value table (computed once, ~10 s)."""
    if not opts.mc:
        return opts
    key = (deck_i, opts.max_turns, opts.plan, opts.keeper_combo_only)
    with State.lock:
        if key not in State.tables:
            print(f"calibrating mulligan values for {State.decks[deck_i][0]} (first Monte Carlo game only) ...")
            State.tables[key] = calibrate_cached(State.decks[deck_i][0], opts)
    return dataclasses.replace(opts, mull_table=State.tables[key])


def game_json(deck_i, seed, opts):
    """The game for this seed, with a state snapshot per step (the Rust engine records them)."""
    tr = engine.trace(State.decks[deck_i][0], seed, opts, snaps=True)
    turn, line, mulligans, tutored, stats = tr["game"]
    return {
        "deck": State.decks[deck_i][0], "seed": seed, "turn": turn,
        "result": tr["result"], "mulligans": mulligans, "max_turns": opts.max_turns, "mc": opts.mc,
        "commander_uid": tr["commander_uid"], "steps": tr["steps"],
    }


def search_limit(opts):
    """Slow / Fast game's default number of games to try (the viewer's "search up to" field overrides it)."""
    return 5000 if opts.mc else 50000


def find_seed(deck_i, opts, pred, limit):
    """A random seed whose game satisfies pred(turn), searched in batches with the engine (at most `limit` games)."""
    rng = random.Random()
    tried = 0
    while tried < limit:
        n = min(200 if opts.mc else 2000, limit - tried)
        seeds = [rng.randrange(1, 10 ** 9) for _ in range(n)]
        tried += n
        games = engine.simulate(State.decks[deck_i][0], seeds, opts, jobs=os.cpu_count() or 1)
        for s, r in zip(seeds, games):
            if pred(r[0]):
                return s
    return None


def card_meta(decks=None):
    """Per card name: sim kind, mana cost, type line, oracle text (decks: [(path, cards, commander)], default the
    server's)."""
    names = {c.name: c for _, cards, cmd in (State.decks if decks is None else decks) for c in cards + [cmd]}
    out = {}
    for n, c in names.items():
        o = oracle().get(n, {})
        text = o.get("oracle_text") or "\n//\n".join(f.get("oracle_text") or "" for f in (o.get("faces") or []))
        out[n] = {"kind": c.kind, "cost": o.get("mana_cost") or "", "type": o.get("type_line") or "", "text": text}
    return out


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def send(self, code, body, ctype="application/json", cache="no-store"):
        data = body if isinstance(body, bytes) else body.encode()
        self.send_response(code)
        self.send_header("Content-Type", ctype if ctype.startswith("image/") else ctype + "; charset=utf-8")
        self.send_header("Cache-Control", cache)
        self.send_header("Content-Length", str(len(data)))
        try:
            self.end_headers()
            self.wfile.write(data)
        except ConnectionError:
            pass  # nobody is listening any more; nothing to report

    def do_GET(self):
        u = urlparse(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}
        try:
            if u.path == "/":
                return self.send(200, HTML.read_bytes(), "text/html")
            if u.path.startswith("/img/"):
                _, _, size, name = u.path.split("/", 3)
                name = unquote(name)
                if size not in IMG_SIZES:
                    return self.send(404, json.dumps({"error": "bad size"}))
                data = card_image(size, name)
                if data is None:
                    return self.send(404, json.dumps({"error": "no image"}))
                return self.send(200, data, "image/jpeg", cache="max-age=604800")
            if u.path == "/api/meta":
                return self.send(200, json.dumps({"decks": [d[0] for d in State.decks], "cards": card_meta()}))
            deck_i = int(q.get("deck", 0))
            opts = Opts(max_turns=int(q.get("max_turns", 12)), mulligan=q.get("mulligan", "1") == "1",
                        keeper_early=q.get("keeper_early", "0") == "1", mc=q.get("mc", "1") == "1",
                        plan=q.get("plan", "1") == "1", keeper_combo_only=q.get("keeper_combo_only", "0") == "1")
            opts = with_table(deck_i, opts)
            if u.path == "/api/game":
                seed = int(q["seed"]) if q.get("seed") else random.randrange(1, 10 ** 9)
                return self.send(200, json.dumps(game_json(deck_i, seed, opts)))
            if u.path == "/api/find":
                lo, hi = q.get("min_turn"), q.get("max_turn")
                if lo:
                    lo = int(lo)
                    pred = lambda t: t is None or t >= lo
                else:
                    hi = int(hi)
                    pred = lambda t: t is not None and t <= hi
                limit = int(q["limit"]) if q.get("limit") else search_limit(opts)
                seed = find_seed(deck_i, opts, pred, max(1, limit))
                if seed is None:
                    return self.send(404, json.dumps({"error": f"no matching game in {limit:,} games; try a less "
                                                                f"extreme turn limit or search more games"}))
                return self.send(200, json.dumps(game_json(deck_i, seed, opts)))
            return self.send(404, json.dumps({"error": "not found"}))
        except ConnectionError:  # the browser left (reload / new request) before the game was ready
            return
        except Exception as e:  # show errors in the page instead of a dead request
            import traceback
            traceback.print_exc()
            return self.send(500, json.dumps({"error": f"{type(e).__name__}: {e}"}))


def supervise(args):
    """Run the viewer in a child process and restart it whenever a .py file in shigeki_sim/ or the oracle
    data changes. (The page itself is re-read on every request: just reload the browser. The Rust engine
    rebuilds itself on the next request when engine/src changes.)"""
    import signal
    import subprocess
    import sys
    watched = lambda: {p: p.stat().st_mtime for p in list(Path(__file__).parent.glob("*.py")) +
                       [Path(__file__).resolve().parent.parent / "data" / "oracle.json"] if p.exists()}

    def stop(child):
        # the viewer may have worker processes (mulligan calibration) that share its port: stop the whole group
        if os.name == "nt":  # no process groups / SIGKILL on Windows: kill the process tree
            if child.poll() is None:
                subprocess.run(["taskkill", "/T", "/F", "/PID", str(child.pid)],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                child.wait(5)
            except subprocess.TimeoutExpired:
                pass
            time.sleep(0.2)
            return
        for sig, wait in ((signal.SIGTERM, 5), (signal.SIGKILL, 5)):
            try:
                os.killpg(child.pid, sig)
            except ProcessLookupError:
                return
            try:
                child.wait(wait)
                time.sleep(0.2)  # let the group's other processes exit too
                return
            except subprocess.TimeoutExpired:
                pass

    def on_term(*_):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, on_term)  # e.g. the terminal closing: take the viewer down with us

    while True:
        seen = watched()
        child = subprocess.Popen([sys.executable, "-m", "shigeki_sim.viz", *args], start_new_session=True)
        try:
            while child.poll() is None and watched() == seen:
                time.sleep(1)
            if child.poll() is None:
                changed = sorted(p.name for p, m in watched().items() if seen.get(p) != m)
                print(f"\n{', '.join(changed)} changed: restarting the viewer ...")
                stop(child)
            else:  # crashed (syntax error mid-edit, port still busy, ...): retry on a change or after 5 s
                stop(child)
                print("viewer exited; restarting on the next code change (or in 5 s) ...")
                for _ in range(5):
                    if watched() != seen:
                        break
                    time.sleep(1)
        except KeyboardInterrupt:
            stop(child)
            return


def main():
    ap = argparse.ArgumentParser(prog="shigeki_sim.viz")
    ap.add_argument("decklists", nargs="*", default=["decklist.txt"])
    ap.add_argument("--port", type=int, default=8765)
    ap.add_argument("--reload", action="store_true",
                    help="restart the server automatically when the simulator's code changes")
    a = ap.parse_args()
    if a.reload:
        return supervise([a for a in __import__("sys").argv[1:] if a != "--reload"])
    for p in a.decklists:
        cards, cmd = load_decklist(p)
        State.decks.append((p, cards, cmd))
    srv = ThreadingHTTPServer(("127.0.0.1", a.port), Handler)
    print(f"Shigeki game viewer: http://localhost:{a.port}   (Ctrl+C to stop)")
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
