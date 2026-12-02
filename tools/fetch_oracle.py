"""Fetch Scryfall oracle data for every card in the given decklists that isn't in data/oracle.json yet.

    python tools/fetch_oracle.py decklist.txt my_variant.txt
"""
import json
import re
import sys
import urllib.request
from pathlib import Path

ORACLE = Path(__file__).resolve().parent.parent / "data" / "oracle.json"


def names_in(path):
    for line in Path(path).read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        m = re.match(r"^(\d+)x?\s+(.+?)\s*$", line)
        yield m.group(2) if m else line


def main(paths):
    db = json.loads(ORACLE.read_text()) if ORACLE.exists() else {}
    wanted = {n for p in paths for n in names_in(p)}
    # also refresh entries saved before image URLs were stored
    missing = sorted(n for n in wanted if n not in db or "images" not in db[n])
    if not missing:
        print("all cards already in", ORACLE)
        return
    for i in range(0, len(missing), 70):
        body = json.dumps({"identifiers": [{"name": n} for n in missing[i:i + 70]]}).encode()
        req = urllib.request.Request("https://api.scryfall.com/cards/collection", data=body,
                                     headers={"Content-Type": "application/json", "Accept": "application/json",
                                              "User-Agent": "shigeki-sim/0.1"})
        r = json.load(urllib.request.urlopen(req))
        for nf in r.get("not_found", []):
            print("NOT FOUND on Scryfall:", nf["name"])
        for c in r["data"]:
            f = lambda x: {k: x.get(k) for k in ("name", "mana_cost", "type_line", "oracle_text")}
            faces = c.get("card_faces")
            iu = c.get("image_uris") or (faces[0].get("image_uris") if faces else None) or {}
            images = {k: iu.get(k) for k in ("small", "normal", "art_crop")}
            db[c["name"]] = {**f(c), "cmc": c.get("cmc"), "faces": [f(x) for x in faces] if faces else None,
                             "images": images}
            print("added:", c["name"], "|", c.get("mana_cost"), "|", c["type_line"])
    ORACLE.write_text(json.dumps(db, indent=1))


if __name__ == "__main__":
    main(sys.argv[1:] or ["decklist.txt"])
