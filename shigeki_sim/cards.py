"""Card database: rules data from Scryfall (data/oracle.json) + behaviour kinds.

Every card gets a `kind` (what the simulator does with it) and params `p`.
Costs, types and mana value come from oracle.json, so adding a card that fits
an existing template is a one-line entry in KINDS (after fetching its oracle
text with tools/fetch_oracle.py). Cards without an entry are "blank": they are
never cast (interaction is irrelevant in a goldfish game).
"""
from __future__ import annotations

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ORACLE_PATH = ROOT / "data" / "oracle.json"

PERMANENT_TYPES = {"Creature", "Artifact", "Enchantment", "Land", "Planeswalker", "Battle"}

# name -> (kind, params)
KINDS: dict[str, tuple[str, dict]] = {
    # --- commander
    "Shigeki, Jukai Visionary": ("shigeki", {}),
    # --- lands
    "Forest": ("land", {}),
    "Demolition Field": ("land", {}),
    # --- one-mana ramp
    "Llanowar Elves": ("dork", {"mana": 1}),
    "Elvish Mystic": ("dork", {"mana": 1}),
    "Fyndhorn Elves": ("dork", {"mana": 1}),
    "Birds of Paradise": ("dork", {"mana": 1}),
    "Boreal Druid": ("dork", {"mana": 1, "colorless": True}),
    "Rift Sower": ("dork", {"mana": 1, "suspend": 2}),
    "Arbor Elf": ("arbor", {}),
    "Joraga Treespeaker": ("joraga", {}),
    "Honored Hierarch": ("hierarch", {}),
    "Molt Tender": ("molt", {}),
    "Sol Ring": ("rock", {"mana": 2}),
    "Emerald Medallion": ("medallion", {}),
    "Heartbeat of Spring": ("heartbeat", {}),
    "Mesmeric Orb": ("orb", {}),
    "Shang-Chi, Master of Kung Fu": ("shang_chi", {}),
    "Rofellos's Gift": ("gift", {}),
    "Wild Growth": ("land_aura", {"bonus": 1}),
    "Utopia Sprawl": ("land_aura", {"bonus": 1, "forest_only": True}),
    "Overgrowth": ("land_aura", {"bonus": 2}),
    "Dawn's Reflection": ("land_aura", {"bonus": 2}),
    "Market Festival": ("land_aura", {"bonus": 2}),
    # --- land ramp. n = lands to battlefield
    "Search for Tomorrow": ("fetch", {"n": 1, "tapped": False, "suspend": 2}),
    "Far Wanderings": ("fetch", {"n": 1, "tapped": True, "threshold_n": 3}),
    "Primal Growth": ("fetch", {"n": 1, "tapped": False, "kicked_n": 2}),
    "Flare of Cultivation": ("fetch", {"n": 1, "tapped": True, "to_hand": 1, "alt_sac": True}),
    "Harrow": ("fetch", {"n": 2, "tapped": False, "sac_land": True}),
    "Nature's Lore": ("fetch", {"n": 1, "forest_search": True}),
    "Three Visits": ("fetch", {"n": 1, "forest_search": True}),
    "Skyshroud Claim": ("fetch", {"n": 2, "forest_search": True}),
    "Crop Rotation": ("fetch", {"n": 1, "sac_lands": 1, "any_land": True}),
    "Planar Engineering": ("fetch", {"n": 4, "tapped": True, "sac_lands": 2}),
    # --- combo untappers. what: which lands get untapped
    "Early Harvest": ("untapper", {"what": "basics"}),
    "Rude Awakening": ("untapper", {"what": "all"}),
    "Llanowar Druid": ("druid", {"what": "forests"}),
    "Keeper of Progenitus": ("keeper", {}),
    # --- regrowths. target: any | green | permanent | creature | creature_land | cdc | season
    "Regrowth": ("regrowth", {"target": "any"}),
    "Recollect": ("regrowth", {"target": "any"}),
    "Dryad's Revival": ("regrowth", {"target": "any"}),
    "Revive": ("regrowth", {"target": "green"}),
    "Peerless Recycling": ("regrowth", {"target": "permanent", "slots": 2}),
    "True Ancestry": ("regrowth", {"target": "permanent", "clue": True}),
    "Grapple with the Past": ("regrowth", {"target": "creature_land", "mill": 3}),
    "Say Its Name": ("regrowth", {"target": "creature_land", "mill": 3}),
    "Call Damage Control": ("regrowth", {"target": "cdc", "slots": 2}),
    "Season of Renewal": ("regrowth", {"target": "season", "slots": 2}),
    "Wildwood Rebirth": ("regrowth", {"target": "creature"}),
    "Evolution Charm": ("regrowth", {"target": "creature", "mode": "evolution"}),
    # --- self mill. take: permanent | land | lands_all
    "Mulch": ("mill", {"n": 4, "take": "lands_all"}),
    "Midnight Tilling": ("mill", {"n": 4, "take": "permanent"}),
    "Cache Grab": ("mill", {"n": 4, "take": "permanent"}),
    "Something Worth Saving": ("mill", {"n": 4, "take": "permanent"}),
    "Malevolent Rumble": ("mill", {"n": 4, "take": "permanent", "spawn": 1}),
    "Satyr Wayfinder": ("mill", {"n": 4, "take": "land"}),
    "Town Greeter": ("mill", {"n": 4, "take": "land"}),
    "Shriekhorn": ("shriekhorn", {"charges": 3, "n": 2}),
    # --- haste equipment
    "Lightning Greaves": ("haste_equip", {"equip": 0}),
    "Skateboard": ("haste_equip", {"equip": 1}),
    "Lavaspur Boots": ("haste_equip", {"equip": 1}),
    "Ring of Valkas": ("haste_equip", {"equip": 1}),
    "Strider Harness": ("haste_equip", {"equip": 1}),
    "Haunted Cloak": ("haste_equip", {"equip": 1}),
    "Cloak of the Bat": ("haste_equip", {"equip": 2}),
    "Fleetfeather Sandals": ("haste_equip", {"equip": 2}),
    # --- tutors (creature/land)
    "Traverse the Ulvenwald": ("tutor", {"mode": "traverse"}),
    "Analyze the Pollen": ("tutor", {"mode": "analyze"}),
    "Celestial Reunion": ("tutor", {"mode": "reunion"}),
    "Archdruid's Charm": ("tutor", {"mode": "archdruid"}),
    "Nature's Rhythm": ("tutor", {"mode": "rhythm"}),
    "Shared Summons": ("tutor", {"mode": "summons"}),
    "Summoner's Pact": ("tutor", {"mode": "pact"}),
    "The Huntsman's Redemption": ("saga_tutor", {}),
    # --- misc
    "Kenrith's Transformation": ("cantrip", {}),
    # creatures with no goldfish text: castable as sacrifice fodder
    "Spore Frog": ("body", {}),
    "Voracious Varmint": ("body", {}),
    "Scavenging Ooze": ("body", {}),
}

# Known cards that do nothing in a goldfish game (no notice printed for these)
KNOWN_BLANK = {"Beast Within", "Lignify", "Lizard, Connors's Curse", "Trickster's Elk",
               "Oblivion Stone", "Wear Down", "Autumn's Veil", "Fog", "Seedtime"}

# Cards that count as lands for mulligan/land-count purposes
LANDISH = {"Traverse the Ulvenwald", "Analyze the Pollen"}


class Card:
    __slots__ = ("name", "gen", "green", "mv", "types", "subtypes", "kind", "p",
                 "is_land", "is_basic", "is_forest", "is_creature", "is_artifact",
                 "is_enchantment", "is_permanent", "is_green", "is_legendary", "is_elf",
                 "is_instant_sorcery", "uid")

    def __repr__(self):
        return self.name

    @property
    def cost(self):
        return self.gen + self.green


def parse_cost(mana_cost: str) -> tuple[int, int]:
    gen = green = 0
    for sym in re.findall(r"\{([^}]+)\}", mana_cost or ""):
        if sym.isdigit():
            gen += int(sym)
        elif sym == "X":
            pass
        elif "G" in sym:
            green += 1
        else:
            gen += 1
    return gen, green


_ORACLE: dict | None = None


def oracle() -> dict:
    global _ORACLE
    if _ORACLE is None:
        _ORACLE = json.loads(ORACLE_PATH.read_text())
    return _ORACLE


def make_card(name: str, uid: int = 0) -> Card:
    o = oracle().get(name)
    if o is None:
        raise KeyError(f"'{name}' not in {ORACLE_PATH}; run: python tools/fetch_oracle.py <decklist>")
    c = Card()
    c.name = name
    c.uid = uid
    mana_cost = o["mana_cost"] if o["mana_cost"] is not None else (o["faces"][0]["mana_cost"] if o.get("faces") else "")
    c.gen, c.green = parse_cost(mana_cost)
    c.mv = int(o.get("cmc") or 0)
    tl = o["type_line"] or ""
    left, _, right = tl.partition("—")
    c.types = frozenset(left.split())
    c.subtypes = frozenset(right.split())
    c.is_land = "Land" in c.types
    c.is_basic = "Basic" in c.types
    c.is_forest = "Forest" in c.subtypes
    c.is_creature = "Creature" in c.types
    c.is_artifact = "Artifact" in c.types
    c.is_enchantment = "Enchantment" in c.types
    c.is_permanent = bool(c.types & PERMANENT_TYPES)
    c.is_instant_sorcery = bool(c.types & {"Instant", "Sorcery"})
    c.is_green = "G" in (mana_cost or "") or name == "Summoner's Pact"
    c.is_legendary = "Legendary" in c.types
    c.is_elf = "Elf" in c.subtypes
    kind, p = KINDS.get(name, ("land" if c.is_land else "blank", {}))
    c.kind = kind
    c.p = p
    return c


def load_decklist(path: str | Path, quiet: bool = False) -> tuple[list[Card], Card]:
    """Returns (99 cards, commander). The commander is the card whose kind is 'shigeki'."""
    cards: list[Card] = []
    commander = None
    uid = 0
    unknown = set()
    for line in Path(path).read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        m = re.match(r"^(\d+)x?\s+(.+?)\s*$", line)
        n, name = (int(m.group(1)), m.group(2)) if m else (1, line)
        for _ in range(n):
            uid += 1
            c = make_card(name, uid)
            if c.kind == "shigeki":
                commander = c
            else:
                if name not in KINDS and name not in KNOWN_BLANK and not c.is_land:
                    unknown.add(name)
                cards.append(c)
    if commander is None:
        raise ValueError("decklist has no Shigeki, Jukai Visionary")
    if quiet:
        return cards, commander
    if len(cards) != 99:
        print(f"warning: {path}: {len(cards)} cards besides the commander (expected 99)")
    if unknown:
        print(f"note: {path}: treated as blank (never cast): {', '.join(sorted(unknown))}")
    return cards, commander
