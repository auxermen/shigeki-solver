"""Infinite-mana detector.

A loop iteration (steady state, Shigeki in hand, loop pieces in graveyard):
    1. Channel Shigeki for X = number of loop pieces          cost 2X + 2
    2. Cast every untapper in S (each untaps lands -> +P_u)   cost c_u
    3. Each "extra" regrowth returns an untapper, recast it    cost c_r + c_u, +P_u
    4. Regrowth r0 returns Shigeki (2-slot r0 may also return Druid, recast it)
Net per iteration > 0  =>  infinite mana (the primer's "Frankenstein" rule).

Since every extra regrowth contributes independently, for each (S, r0) pair the
best set of extras is chosen greedily. Each positive candidate is then checked
by explicitly simulating the first two iterations from the *current* state
(cards in hand vs graveyard, Shigeki's zone, floating mana, haste, Keeper),
so a combo is only reported if it can actually be started this turn.
"""
from __future__ import annotations

from itertools import combinations

UNTAP_KINDS = ("untapper", "druid")


def regrowth_ok(r, c) -> bool:
    t = r.p["target"]
    if t == "any":
        return True
    if t == "green":
        return c.is_green
    if t == "permanent":
        return c.is_permanent
    if t == "creature":
        return c.is_creature
    if t == "creature_land":
        return c.is_creature or c.is_land
    if t == "cdc":
        return c.is_creature or c.is_artifact or c.is_enchantment or c.is_land
    if t == "season":
        return c.is_creature or c.is_enchantment
    return False


def land_counts(g):
    """(basics, forests, all, #basic forests, #forests): mana from one untap with no Keeper, plus how
    many lands of each group a Keeper adds one mana to. productions() is linear in the Keeper count."""
    basics = forests = alll = nbf = nf = 0
    for land in g.lands:
        c = land.card
        y = 1 + land.bonus
        alll += y
        if c.is_basic:
            basics += y
        if c.is_forest:
            forests += y
            nf += 1
            if c.is_basic:
                nbf += 1
    return basics, forests, alll, nbf, nf


def productions(g, keepers: int, counts=None) -> dict:
    """Mana made by tapping all basics / forests / all lands once."""
    basics, forests, alll, nbf, nf = counts or land_counts(g)
    return {"basics": basics + keepers * nbf, "forests": forests + keepers * nf, "all": alll + keepers * nf}


# No loop can be mana-positive if one untap makes less than this. Worst case for the bound: Early Harvest
# + Llanowar Druid with Call Damage Control returning Shigeki and Druid: net = -2 + (P-5) + (P-5) - 4 + (P-3),
# positive from P = 7 (more untappers/extras only add (gain - 2) or (gain - 4) each, all <= 0 below 7).
MIN_LOOP_PRODUCTION = 7


class _Fail(Exception):
    pass


class _NoDiag(dict):
    def __setitem__(self, k, v):
        pass


def _signature(r, in_hand):
    """Regrowths with the same cost, targets, slots and zone are interchangeable for the solver."""
    return (r.gen, r.green, r.p["target"], r.p.get("slots", 1), in_hand)


_RELEVANT = ("untapper", "druid", "regrowth", "haste_equip", "keeper")
_CACHE: dict = {}
_CACHE_MAX = 300_000


def _state_key(g):
    """Everything find_combo looks at (relevant cards in order, mana, lands, Shigeki, Keeper...)."""
    return (tuple(c for c in g.hand if c.kind in _RELEVANT),
            tuple(c for c in g.gy if c.kind in _RELEVANT),
            tuple((p.card, p.sick) for p in g.creatures if p.card is not None and p.card.kind in ("druid", "keeper")),
            tuple(a.card.p["equip"] for a in g.artifacts if a.card.kind == "haste_equip"),
            land_counts(g), g.pool_g, g.pool_c + g.spawns, g.sz, g.s_sick, g.s_hasted, g.tax,
            g.whatif_pool_g, g.whatif_pre_keeper, g.forests_floated)


def find_combo(g, diag=None):
    """Return a dict describing an infinite mana line startable right now, else None.
    If `diag` is a dict, the reason no combo was found is written to diag["blocker"].
    Results are cached per exact solver-relevant state (planner samples revisit states a lot)."""
    if diag is not None:
        return _find_combo(g, diag)
    key = _state_key(g)
    if key in _CACHE:
        res = _CACHE[key]
    else:
        if len(_CACHE) >= _CACHE_MAX:
            _CACHE.clear()
        res = _CACHE[key] = _find_combo(g, None)
    return dict(res) if res is not None else None


def _find_combo(g, diag=None):
    real_diag = diag is not None
    if diag is None:
        diag = _NoDiag()
    hand, gy = g.hand, g.gy
    druid_bf = None
    for p in g.creatures:
        if p.card is not None and p.card.kind == "druid":
            druid_bf = p
            break
    unt = [c for c in hand if c.kind in UNTAP_KINDS] + [c for c in gy if c.kind in UNTAP_KINDS]
    if druid_bf is not None:
        unt.append(druid_bf.card)
    if not unt:
        diag["blocker"] = "no untapper (Early Harvest / Rude Awakening / Llanowar Druid) in hand or graveyard"
        return None
    regs = [c for c in hand if c.kind == "regrowth"] + [c for c in gy if c.kind == "regrowth"]
    if not regs:
        diag["blocker"] = "no Regrowth effect in hand or graveyard"
        return None
    if g.sz == "gy" and not any(c.kind == "regrowth" for c in hand):
        diag["blocker"] = "Shigeki is in the graveyard and no Regrowth in hand"
        return None

    eq_bf = min((a.card.p["equip"] for a in g.artifacts if a.card.kind == "haste_equip"), default=None)
    eq_hand = sorted((c for c in hand if c.kind == "haste_equip"), key=lambda c: c.cost + c.p["equip"])
    eq_gy = sorted((c for c in gy if c.kind == "haste_equip"), key=lambda c: c.cost + c.p["equip"])
    keeper_hand = next((c for c in hand if c.kind == "keeper"), None)
    keeper_gy = next((c for c in gy if c.kind == "keeper"), None)
    k0 = g.keepers()
    counts = land_counts(g)

    # Exact early exit (see MIN_LOOP_PRODUCTION).
    prod_max = productions(g, k0 + (1 if keeper_hand or keeper_gy else 0), counts)["all"]
    if prod_max < MIN_LOOP_PRODUCTION and not real_diag:
        return None
    # Interchangeable regrowths: only the first of each kind can matter as the Shigeki-regrowth;
    # all of them still count as extras.
    hand_set = set(hand)
    r0_choices, seen_sig = [], set()
    for r in regs:
        sig = _signature(r, r in hand_set)
        if sig not in seen_sig:
            seen_sig.add(sig)
            r0_choices.append(r)

    # setup options. Keeper / haste equipment may come from hand (cast before
    # the loop) or from the graveyard (returned by the first Channel, then cast).
    keeper_opts = [(None, None)]
    if keeper_hand is not None:
        keeper_opts.append(("hand", keeper_hand))
    if keeper_gy is not None:
        keeper_opts.append(("gy", keeper_gy))
    if eq_bf is not None:
        eq_opts = [(eq_bf, "bf", None)]
    else:
        eq_opts = [(None, None, None)]
        if eq_hand:
            eq_opts.append((eq_hand[0].p["equip"], "hand", eq_hand[0]))
        if eq_gy:
            eq_opts.append((eq_gy[0].p["equip"], "gy", eq_gy[0]))

    candidates = []
    for ksrc, kcard in keeper_opts:
        prod = productions(g, k0 + (1 if ksrc else 0), counts)
        for eq_cost, eq_src, eq_card in eq_opts:
            gains = {}
            for u in unt:
                if u.kind == "druid":
                    if eq_cost is None:
                        continue  # not loopable without haste
                    gains[u] = prod["forests"] - u.cost - eq_cost
                else:
                    gains[u] = prod[u.p["what"]] - u.cost
            loopable = [u for u in gains if gains[u] > 0]
            for n in range(1, len(loopable) + 1):
                for S in combinations(loopable, n):
                    base = sum(gains[u] - 2 for u in S) - 2
                    # best extra (re-buy an untapper) per regrowth, independent of r0
                    extra_of = {}
                    for r in regs:
                        best_u, best_v = None, 0
                        for u in S:
                            if regrowth_ok(r, u):
                                v = gains[u] - r.cost - 2
                                if v > best_v:
                                    best_u, best_v = u, v
                        if best_u is not None:
                            extra_of[r] = (best_u, best_v)
                    for r0 in r0_choices:
                        net = base - r0.cost - 2
                        r0_druid = None
                        if r0.p.get("slots", 1) == 2:
                            for u in S:
                                if u.kind == "druid" and regrowth_ok(r0, u):
                                    r0_druid = u
                                    net += gains[u]
                        ext = sorted(((r, extra_of[r]) for r in regs if r is not r0 and r in extra_of),
                                     key=lambda t: -t[1][1])
                        full = net + sum(v for _, (_, v) in ext)
                        if real_diag and full > diag.get("best_net", -999):
                            diag["best_net"] = full
                            diag["best_loop"] = "+".join(u.name for u in S) + f" / {r0.name}" + \
                                "".join(f" / {r.name}" for r, _ in ext)
                        # Every extra Regrowth must also come back with the first Channel, so with many of
                        # them the opening Channel can be unaffordable: also try the loop with only the
                        # best k extras (k = all .. 0).
                        setup = (ksrc, kcard, eq_cost, eq_src, eq_card)
                        for k in range(len(ext), -1, -1):
                            nk = net + sum(v for _, (_, v) in ext[:k])
                            if nk > 0:
                                candidates.append((nk, setup, S, r0, r0_druid, [(r, u) for r, (u, _) in ext[:k]]))
    if not candidates:
        if "best_net" not in diag:
            diag["blocker"] = "no untapper makes more mana than it costs yet (too few lands / no haste for Druid)"
        else:
            diag["blocker"] = f"best loop loses {1 - diag['best_net']} mana per iteration: need that much more per untap"
        return None
    candidates.sort(key=lambda t: (-t[0], len(t[2]) + len(t[5]) + (t[1][0] is not None)))
    for net, setup, S, r0, r0_druid, extras in candidates:
        if _simulate(g, k0, setup, S, r0, r0_druid, extras, druid_bf, unt, counts):
            pieces = sorted({u.name for u in S})
            ksrc, _, _, eq_src, eq_card = setup
            return {
                "untappers": pieces,
                "shigeki_regrowth": r0.name,
                "extra_regrowths": [r.name for r, _ in extras] + ([r0.name + " (2nd slot)"] if r0_druid else []),
                "keeper": (f"from {ksrc}" if ksrc else ("on battlefield" if k0 else None)),
                "equipment": (f"{eq_card.name} from {eq_src}" if eq_card is not None else None),
                "net_per_loop": net,
                "line": "+".join(pieces) + (" (frankenstein)" if extras or r0_druid or len(S) > 1 else ""),
            }
    diag["blocker"] = (f"{len(candidates)} mana-positive loop(s) exist but none can be started this turn "
                       f"(not enough floating mana / Shigeki not reachable)")
    return None


def _simulate(g, k0, setup, S, r0, r0_druid, extras, druid_bf, unt_all, counts) -> bool:
    ksrc, kcard, eq_cost, eq_src, eq_card = setup
    pool = [g.pool_g, g.pool_c + g.spawns]  # green, colorless
    prods = {k0: productions(g, k0, counts), k0 + 1: productions(g, k0 + 1, counts)}
    st = {"k": k0, "eq": eq_src in ("bf", "hand")}  # current keepers, haste equipment ready?

    def can(gen, green):
        return pool[0] >= green and pool[0] - green + pool[1] >= gen

    def pay(gen, green):
        if not can(gen, green):
            raise _Fail
        pool[0] -= green
        c = min(pool[1], gen)
        pool[1] -= c
        pool[0] -= gen - c

    def prod_of(u):
        return prods[st["k"]][u.p["what"]]

    def ucost(u):
        return u.gen + (eq_cost if u.kind == "druid" else 0), u.green

    def cast_untapper(u):
        if u.kind == "druid" and not st["eq"]:
            raise _Fail
        pay(*ucost(u))
        pool[0] += prod_of(u)

    hand = set(g.hand)
    pieces = list(S) + [r0] + [r for r, _ in extras]
    zone = {}
    for c in pieces:
        if c in hand:
            zone[c] = "hand"
        elif druid_bf is not None and c is druid_bf.card:
            zone[c] = "bf"
        else:
            zone[c] = "gy"
    try:
        if ksrc == "hand":
            pay(kcard.gen, kcard.green)
            st["k"] += 1
            # Keeper goes down before the Forests are tapped: every Forest not needed to pay for it
            # (or for earlier spending) taps for one extra mana.
            base = g.whatif_pool_g if g.whatif_pool_g is not None else g.pool_g
            pool[0] += max(0, min(g.forests_floated, base - g.whatif_pre_keeper - kcard.cost))
        if eq_src == "hand":
            pay(eq_card.gen, 0)
        # --- get Shigeki into hand
        sz = g.sz
        if sz == "bf":
            if g.s_sick and not g.s_hasted:
                if not st["eq"]:
                    return False
                pay(eq_cost, 0)
            pay(1, 1)
        elif sz == "cz":
            if not st["eq"]:
                return False
            pay(1 + 2 * g.tax, 1)
            pay(eq_cost, 0)
            pay(1, 1)
        elif sz == "gy":
            r = min((c for c in g.hand if c.kind == "regrowth"), key=lambda c: c.cost)
            pay(r.gen, r.green)
            if r in zone:
                zone[r] = "gy"
            hand.discard(r)
        # --- pre-channel: one-shot rituals and in-hand loop pieces
        if druid_bf is not None and (not druid_bf.sick or st["eq"]):
            if druid_bf.sick:
                pay(eq_cost, 0)
            pool[0] += prods[st["k"]]["forests"]
            if druid_bf.card in zone:
                zone[druid_bf.card] = "gy"
        for u in sorted(S, key=lambda u: u.cost):
            if zone[u] == "hand" and (u.kind != "druid" or st["eq"]) and can(*ucost(u)):
                cast_untapper(u)
                zone[u] = "gy"
        for u in unt_all:  # untappers not in the loop: use once if it helps
            if u in zone or u not in hand:
                continue
            if u.kind == "druid" and not st["eq"]:
                continue
            gc, gr = ucost(u)
            if prod_of(u) - gc - gr > 0 and can(gc, gr):
                cast_untapper(u)
        for r, u in extras:
            if zone[r] == "hand" and zone[u] == "gy" and (u.kind != "druid" or st["eq"]):
                gc, gr = ucost(u)
                if can(r.gen + gc, r.green + gr):
                    pay(r.gen, r.green)
                    zone[r] = "gy"
                    cast_untapper(u)
        # --- two loop iterations (the first may also fetch setup cards)
        totals = []
        for it in range(2):
            x = sum(1 for c in pieces if zone[c] == "gy")
            fetch_k = it == 0 and ksrc == "gy"
            fetch_eq = it == 0 and eq_src == "gy"
            pay(2 * (x + fetch_k + fetch_eq), 2)
            for c in pieces:
                if zone[c] == "gy":
                    zone[c] = "hand"
            if fetch_k:
                pay(kcard.gen, kcard.green)
                st["k"] += 1
            if fetch_eq:
                pay(eq_card.gen, 0)
                st["eq"] = True
            for u in S:
                cast_untapper(u)
                zone[u] = "gy"
            for r, u in extras:
                pay(r.gen, r.green)
                zone[r] = "gy"
                cast_untapper(u)
            pay(r0.gen, r0.green)
            zone[r0] = "gy"
            if r0_druid is not None:
                cast_untapper(r0_druid)
            totals.append(pool[0] + pool[1])
        return totals[1] > totals[0]
    except _Fail:
        return False
