"""Goldfish game engine + heuristic pilot for Shigeki.

Simplifications (deliberate):
  * No opponents: no removal, counters, combat damage to us, graveyard hate.
  * Everything happens in precombat main. At the start of main we tap every
    mana source and float the mana (no reason to hold mana in a goldfish).
    Mana from lands that enter untapped later is added immediately; a land aura
    cast this turn adds its bonus immediately (as if cast before tapping).
  * "Any color" mana is treated as green. Colorless only from Sol Ring,
    Demolition Field and Eldrazi Spawn.
  * The game ends when the solver finds an infinite-mana loop we can start.
"""
from __future__ import annotations

import random
from dataclasses import dataclass
from itertools import combinations

from .cards import Card, LANDISH
from .solver import find_combo, regrowth_ok, productions, MIN_LOOP_PRODUCTION, UNTAP_KINDS, _state_key

_WHATIF_NONE: set = set()  # states where no hypothetical tutor / setup-Channel line works (see check)


@dataclass
class Opts:
    max_turns: int = 12
    draw_first_turn: bool = True        # multiplayer commander: nobody skips the first draw
    hierarch_connect: float = 1.0       # chance each Honored Hierarch attack connects (retried every turn until renowned)
    keeper_early: bool = False          # cast Keeper of Progenitus as plain ramp
    mulligan: bool = True
    trace: bool = False
    mc: bool = False                    # Monte Carlo decisions (see search.py)
    mc_rollouts: int = 64               # max rollouts per option
    mc_mulligan: bool = True            # with mc: also decide mulligans by rollouts
    plan: bool = True                   # one-turn-ahead setup planner (see Game.maybe_plan)
    plan_samples: int = 12              # sampled draws per plan
    plan_horizon: int = 2               # plans are scored by "infinite within this many turns" (incl. this one)
    keeper_combo_only: bool = False     # Keeper may only enter the battlefield on the turn we go infinite
    mull_table: dict | None = None      # expected turn after mulliganing to depth n (search.calibrate)


class Perm:
    __slots__ = ("card", "token", "sick", "tapped", "level", "renowned", "bonus", "counters")

    def __init__(self, card=None, token=None, sick=True):
        self.card = card
        self.token = token
        self.sick = sick
        self.tapped = False
        self.level = 0
        self.renowned = False
        self.bonus = 0
        self.counters = 0

    def __repr__(self):
        return self.card.name if self.card else f"<{self.token}>"

    def copy(self):
        p = Perm.__new__(Perm)
        for k in Perm.__slots__:
            setattr(p, k, getattr(self, k))
        return p


def is_ramp1(c: Card) -> bool:
    if c.p.get("suspend"):
        return True
    return c.kind in ("dork", "arbor", "joraga", "hierarch", "molt", "rock", "land_aura") and c.cost <= 1


PLAN_RELEVANT = {"tutor", "keeper", "druid", "untapper", "regrowth", "haste_equip"}
SAC_FODDER_ORDER = {"body": 0, "mill": 1, "blank": 2, "dork": 3, "arbor": 3, "molt": 3, "hierarch": 3}


class _Choice:
    def __init__(self, name, names):
        self.name, self.names = name, names


class Game:
    def __init__(self, deck: list[Card], commander: Card, rng: random.Random, opts: Opts | None = None):
        self.rng = rng
        self.opts = opts or Opts()
        self.library: list[Card] = list(deck)  # top of library = end of list
        self.hand: list[Card] = []
        self.gy: list[Card] = []
        self.exile: list[Card] = []
        self.lands: list[Perm] = []
        self.creatures: list[Perm] = []
        self.artifacts: list[Perm] = []
        self.enchantments: list[Perm] = []   # auras and sagas
        self.suspended: list[list] = []      # [card, time counters]
        self.cmd = commander
        self.sz = "cz"                       # Shigeki zone: cz / hand / bf / gy
        self.s_sick = False
        self.s_hasted = False
        self.tax = 0
        self.pool_g = 0
        self.pool_c = 0
        self.spawns = 0
        self.turn = 0
        self.land_played = False
        self.shriek_used = False
        self.result = None
        self.mulligans = 0
        self.clues = 0
        self.floated = False
        self.recorder = None  # list -> a full state snapshot is appended on every log() call
        self.search = None    # search.Search -> Monte Carlo decisions; None -> rules only
        self.known_bottom = 0  # cards at the bottom of the library whose position we know (mulligan)
        self.quiet = False     # suppress logging (hypothetical what-if plays)
        # Keeper of Progenitus cast from hand should be cast *before* tapping Forests. The engine floats
        # everything up front, so the solver credits back one mana per Forest that could have been tapped
        # after Keeper. forests_floated counts Forest taps this turn; whatif_* describe hypothetical
        # spending (tutors, setup Channel) that could have happened after Keeper.
        self.forests_floated = 0
        self.whatif_pool_g = None
        self.whatif_pre_keeper = 0
        self.planning = True   # False inside planner / Monte Carlo playouts (no nested planning)
        self.whatif_depth = 0  # >0 while trying hypothetical lines (they never shuffle: state is restored)
        self.hold_shigeki = False  # planner chose to keep Shigeki in hand this turn
        self.channel_asked = 0     # last turn we considered Channel-for-value
        self.n_actions = 0         # actions taken so far (lets a probe tell whether extra mana gets used)
        self.molt_probe = False    # inside a_molt_mana's what-if copy

    # ------------------------------------------------------------ search support
    def clone(self):
        """Independent copy for rollouts (cards are immutable and shared)."""
        c = Game.__new__(Game)
        c.__dict__.update(self.__dict__)
        c.library = list(self.library)
        c.hand = list(self.hand)
        c.gy = list(self.gy)
        c.exile = list(self.exile)
        c.lands = [p.copy() for p in self.lands]
        c.creatures = [p.copy() for p in self.creatures]
        c.artifacts = [p.copy() for p in self.artifacts]
        c.enchantments = [p.copy() for p in self.enchantments]
        c.suspended = [list(x) for x in self.suspended]
        c.recorder = None
        c.search = None
        c.planning = False
        # Own RNG, so nothing done on the copy (peeks, plan probes) changes the real game's shuffles.
        # Planner samples and Monte Carlo playouts replace it with their own seeded RNG anyway.
        c.rng = random.Random(0)
        return c

    def determinize(self):
        """Forget the library order we aren't supposed to know: reshuffle all but the known bottom."""
        k = self.known_bottom
        top = self.library[k:]
        self.rng.shuffle(top)
        self.library[k:] = top

    def decide(self, label, options, finish, default, point):
        """Make a choice. finish(game, choice) applies it to `game`; point is where play resumes
        afterwards ('main' or 'pre_main'). Rules pick `default`; with search, rollouts pick."""
        seen, opts = set(), []
        for o in ([default] if default is not None else []) + list(options):
            key = o.name if o is not None else None
            if key not in seen:
                seen.add(key)
                opts.append(o)
        if self.search is None or len(opts) < 2:
            finish(self, default)
            return default
        best, info = self.search.choose(self, opts, finish, point, label, default)
        finish(self, best)
        self.log(f"  (Monte Carlo {label}: {info})")
        return best

    # ------------------------------------------------------------------ utils
    def log(self, *a):
        if self.quiet:
            return
        if self.opts.trace:
            print(f"  T{self.turn} [{self.pool_g}g {self.pool_c + self.spawns}c]", *a)
        if self.recorder is not None:
            self.recorder.append(self.snapshot(" ".join(str(x) for x in a)))

    def snapshot(self, text):
        cn = lambda c: [c.uid, c.name]
        diag = {}
        if self.result is None:
            find_combo(self, diag)
        prod = productions(self, self.keepers())
        return {
            "turn": self.turn, "text": text,
            "pool": {"g": self.pool_g, "c": self.pool_c, "spawns": self.spawns},
            "shigeki": {"zone": self.sz, "sick": self.s_sick, "hasted": self.s_hasted, "tax": self.tax},
            "hand": [cn(c) for c in self.hand],
            "gy": [cn(c) for c in self.gy],
            "exile": [cn(c) for c in self.exile],
            "lib_n": len(self.library),
            "lib_top": [cn(c) for c in reversed(self.library[-10:])],
            "lands": [{"uid": p.card.uid, "name": p.card.name, "tapped": p.tapped, "bonus": p.bonus} for p in self.lands],
            "creatures": [{"uid": p.card.uid if p.card else f"tok{i}", "name": p.card.name if p.card else p.token + " token",
                           "sick": p.sick, "tapped": p.tapped,
                           "note": ("level %d" % p.level if p.level else "renowned" if p.renowned else "")}
                          for i, p in enumerate(self.creatures)],
            "artifacts": [{"uid": a.card.uid, "name": a.card.name, "tapped": a.tapped,
                           "note": ("%d charges" % a.counters if a.card.kind == "shriekhorn" else "")} for a in self.artifacts],
            "enchantments": [{"uid": e.card.uid, "name": e.card.name,
                              "note": ("chapter %d" % e.counters if e.card.kind == "saga_tutor" else "")} for e in self.enchantments],
            "suspended": [[c.uid, c.name, n] for c, n in self.suspended],
            "clues": self.clues,
            "prod": prod, "keepers": self.keepers(),
            "diag": diag,
            "result": self.result,
        }

    def total(self):
        return self.pool_g + self.pool_c + self.spawns

    def can_pay(self, gen, green):
        return self.pool_g >= green and self.pool_g - green + self.pool_c + self.spawns >= gen

    def pay(self, gen, green):
        assert self.can_pay(gen, green), (gen, green, self.pool_g, self.pool_c, self.spawns)
        self.pool_g -= green
        c = min(self.pool_c, gen)
        self.pool_c -= c
        gen -= c
        g = min(self.pool_g, gen)
        self.pool_g -= g
        gen -= g
        self.spawns -= gen

    def keepers(self):
        return sum(1 for p in self.creatures if p.card is not None and p.card.kind == "keeper")

    def draw(self, n=1):
        for _ in range(n):
            if not self.library:
                return
            self.hand.append(self.library.pop())

    def mill(self, n):
        out = []
        for _ in range(min(n, len(self.library))):
            out.append(self.library.pop())
        return out

    def shuffle(self):
        self.rng.shuffle(self.library)
        self.known_bottom = 0

    def accessible(self, c: Card):
        return c in self.hand or c in self.gy

    def has_kind(self, zone, kind):
        return any(c.kind == kind for c in zone)

    def eq_on_bf(self):
        return min((a.card.p["equip"] for a in self.artifacts if a.card.kind == "haste_equip"), default=None)

    def card_types_in_gy(self):
        t = set()
        for c in self.gy:
            t |= c.types & {"Land", "Creature", "Instant", "Sorcery", "Artifact", "Enchantment", "Kindred", "Planeswalker", "Battle"}
        return len(t)

    def land_yield(self, p: Perm):
        y = 1 + (self.keepers() if p.card.is_forest else 0)
        return y, p.bonus

    def add_land(self, card: Card, tapped: bool):
        p = Perm(card, sick=False)
        self.lands.append(p)
        if not tapped and self.floated:
            p.tapped = True
            self.produce_land(p)

    def produce_land(self, p: Perm, keepers=None):
        if p.card.is_forest:
            self.forests_floated += 1
        if keepers is None:
            y, bonus = self.land_yield(p)
        else:
            y, bonus = 1 + (keepers if p.card.is_forest else 0), p.bonus
        if p.card.is_forest or p.card.is_basic:
            self.pool_g += y
        else:
            self.pool_c += y
        self.pool_g += bonus

    def fetch_basic(self) -> Card | None:
        for i in range(len(self.library) - 1, -1, -1):
            c = self.library[i]
            if c.is_basic and c.is_land:
                return self.library.pop(i)
        return None

    # ------------------------------------------------------------ mulligans
    def hand_score(self, hand):
        lands = sum(1 for c in hand if c.is_land or c.name in LANDISH)
        ramp = sum(1 for c in hand if is_ramp1(c))
        return lands, ramp

    def keepable(self, hand, n_mull):
        lands, ramp = self.hand_score(hand)
        if n_mull <= 1:  # first mulligan is free in multiplayer
            return (2 <= lands <= 5 and ramp >= 1) or (lands == 1 and ramp >= 2)
        if n_mull == 2:
            return 2 <= lands <= 5
        return True

    def bottom_value(self, c, lands_seen):
        if c.is_land or c.name in LANDISH:
            return 100 if lands_seen <= 3 else (40 if lands_seen == 4 else 5)
        if is_ramp1(c):
            return 90
        return {"fetch": 60, "mill": 50, "tutor": 45, "haste_equip": 35, "untapper": 30, "druid": 30,
                "keeper": 30, "regrowth": 25, "shriekhorn": 40, "saga_tutor": 30,
                "cantrip": 20, "body": 10}.get(c.kind, 5)

    def mulligan(self):
        n = 0
        while True:
            self.shuffle()
            self.hand = [self.library.pop() for _ in range(7)]
            lands, ramp = self.hand_score(self.hand)
            info = ""
            if not self.opts.mulligan:
                keep = True
            elif self.search is not None and self.search.can_judge_hand(n):
                keep, info = self.search.keep_decision(self, n)
            else:
                keep = self.keepable(self.hand, n)
            self.log(f"opening hand #{n + 1}: {lands} lands, {ramp} one-mana ramp ->",
                     "KEEP" if keep else "MULLIGAN", info)
            if keep:
                break
            self.library.extend(self.hand)
            self.hand = []
            n += 1
        self.mulligans = n
        self.bottom(max(0, n - 1))

    def bottom(self, to_bottom):
        if to_bottom:
            scored = []
            lands_seen = 0
            for c in sorted(self.hand, key=lambda c: not (c.is_land or c.name in LANDISH)):
                if c.is_land or c.name in LANDISH:
                    lands_seen += 1
                scored.append((self.bottom_value(c, lands_seen), c))
            scored.sort(key=lambda t: t[0])
            for _, c in scored[:to_bottom]:
                self.hand.remove(c)
                self.library.insert(0, c)
            self.known_bottom = to_bottom
            self.log("put on bottom:", [c for _, c in scored[:to_bottom]])

    # ------------------------------------------------------------ main loop
    def run(self):
        self.floated = False
        self.mulligan()
        return self.play_from("start")

    def play_from(self, point):
        """Play the game to the end from a resume point: 'start' (before turn 1),
        'pre_main' (start of this turn's main phase) or 'main' (inside the main phase,
        right after an action). Returns the turn of infinite mana or None."""
        if point == "start":
            t0 = 1
        else:
            done = self.main_phase() if point == "pre_main" else (self.check() or self.main_loop())
            if done:
                return self.turn
            self.end_turn()
            t0 = self.turn + 1
        for t in range(t0, self.opts.max_turns + 1):
            self.turn = t
            if self.take_turn():
                return t
        return None

    def take_turn(self):
        self.begin_turn()
        if self.main_phase():
            return True
        self.end_turn()
        return False

    def begin_turn(self, draw=True):
        # untap
        for p in self.lands + self.creatures + self.artifacts:
            p.tapped = False
            p.sick = False
        self.s_sick = False
        self.pool_g = self.pool_c = 0
        self.land_played = False
        self.shriek_used = False
        self.floated = False
        self.forests_floated = 0
        self.hold_shigeki = False
        # upkeep: suspend
        for s in list(self.suspended):
            s[1] -= 1
            if s[1] <= 0:
                self.suspended.remove(s)
                c = s[0]
                if c.kind == "fetch":
                    land = self.fetch_basic()
                    if land:
                        self.add_land(land, tapped=False)
                    self.shuffle()
                    self.gy.append(c)
                else:
                    self.creatures.append(Perm(c, sick=False))  # suspend gives haste
                self.log("suspend resolves:", c)
        # draw
        if draw and (self.turn > 1 or self.opts.draw_first_turn):
            self.draw()
            self.log(f"=== TURN {self.turn} === untap, draw", self.hand[-1] if self.hand else "")
        else:
            self.log(f"=== TURN {self.turn} === untap (no draw)")
        # sagas
        for e in list(self.enchantments):
            if e.card.kind == "saga_tutor":
                e.counters += 1
                if e.counters == 2:
                    self.huntsman_ch2()
                elif e.counters >= 3:
                    self.enchantments.remove(e)
                    self.gy.append(e.card)

    def end_turn(self):
        # combat: Honored Hierarch tries to get renowned
        for p in self.creatures:
            if p.card is not None and p.card.kind == "hierarch" and not p.renowned and not p.sick:
                if self.rng.random() < self.opts.hierarch_connect:
                    p.renowned = True
                    self.log("combat: Honored Hierarch connects, becomes renowned")
        # cleanup: discard to 7
        while len(self.hand) > 7:
            c = min(self.hand, key=lambda c: self.bottom_value(c, 5))
            self.hand.remove(c)
            self.gy.append(c)
            self.log("discard to hand size:", c)

    def check(self):
        if self._check_once():
            return True
        # Molt Tender's mana isn't floated up front (see a_molt_mana): try the combo with it too
        molts = self._untapped_molts()
        x = self.expendable_gy_card() if molts else None
        if x is None or self.molt_probe:
            return False
        c = self.clone()  # try it on a copy first, so a failed attempt leaves nothing behind
        c.quiet, c.molt_probe = True, True
        c.creatures[self.creatures.index(molts[0])].tapped = True
        c.gy.remove(x)
        c.pool_g += 1
        if not c._check_once():
            return False
        molts[0].tapped = True
        self.gy.remove(x)
        self.exile.append(x)
        self.pool_g += 1
        self.log("Molt Tender: exile", x, "for mana")
        return self._check_once()

    def _check_once(self):
        if self.result is not None:
            return True
        res = find_combo(self)
        if res is None:
            key = self.whatif_key()
            if key not in _WHATIF_NONE:
                res = self.tutor_whatif() or self.setup_channel_whatif()
                if res is None:
                    if len(_WHATIF_NONE) > 300_000:
                        _WHATIF_NONE.clear()
                    _WHATIF_NONE.add(key)
        if res is not None:
            res["turn"] = self.turn
            self.result = res
            self.log("*** INFINITE:", res)
            return True
        return False

    def main_phase(self):
        self.play_land()
        self.float_all()
        self.log(f"tap everything: {self.pool_g} green + {self.pool_c} colorless floating")
        self.activate_shriekhorn()
        if self.check():
            return True
        self.maybe_plan()
        if self.check():
            return True
        return self.main_loop()

    def main_loop(self):
        actions = [
            self.a_sol_ring, self.a_ramp1, self.a_regrow_shigeki, self.a_joraga, self.a_flare_free, self.a_big_ramp,
            self.a_spin, self.a_channel_value, self.a_mill, self.a_equipment, self.a_land_tutor, self.a_regrowth_value,
            self.a_grapple, self.a_huntsman, self.a_cantrip, self.a_clue, self.a_fodder,
            self.a_haste_spin, self.a_keeper, self.a_setup_keeper, self.a_cast_shigeki, self.a_molt_mana, self.a_molt_mill,
        ]
        guard = 0
        while guard < 60:
            guard += 1
            for act in actions:
                if act():
                    self.n_actions += 1
                    if self.check():
                        return True
                    break
            else:
                break
        return False

    # ------------------------------------------------------------ mana
    def play_land(self):
        lands = [c for c in self.hand if c.is_land]
        if not lands:
            return
        c = next((c for c in lands if c.is_forest), lands[0])
        self.hand.remove(c)
        self.add_land(c, tapped=False)
        self.land_played = True
        self.log("play land", c)

    def float_all(self):
        k = self.keepers()
        for p in self.lands:
            if not p.tapped:
                p.tapped = True
                self.produce_land(p, k)
        for p in self.creatures:
            if p.sick or p.tapped or p.card is None:
                continue
            k = p.card.kind
            if k == "dork":
                self.pool_g += p.card.p["mana"]
            elif k == "joraga" and p.level >= 1:
                self.pool_g += 2
            elif k == "hierarch" and p.renowned:
                self.pool_g += 1
            elif k == "molt":
                continue  # taps for mana only when that mana gets used (a_molt_mana), else mills
            elif k == "arbor":
                forests = [l for l in self.lands if l.card.is_forest]
                if forests:
                    best = max(forests, key=lambda l: l.bonus)
                    self.produce_land(best)
            else:
                continue
            p.tapped = True
        for a in self.artifacts:
            if a.card.kind == "rock" and not a.tapped:
                a.tapped = True
                self.pool_c += a.card.p["mana"]
        self.floated = True

    def _untapped_molts(self):
        return [p for p in self.creatures
                if p.card is not None and p.card.kind == "molt" and not p.sick and not p.tapped]

    def a_molt_mana(self):
        """Once nothing else can be done: an untapped Molt Tender taps for mana (exiling a card from the
        graveyard) only if that one extra mana lets the pilot do something more this turn; otherwise
        a_molt_mill mills with it."""
        if self.molt_probe:
            return False
        for p in self._untapped_molts():
            x = self.expendable_gy_card()
            if x is None:
                return False
            c = self.clone()
            c.quiet, c.molt_probe = True, True
            c.creatures[self.creatures.index(p)].tapped = True
            c.gy.remove(x)
            c.pool_g += 1
            before = c.n_actions
            if not (c.check() or c.main_loop() or c.n_actions > before):
                return False
            p.tapped = True
            self.gy.remove(x)
            self.exile.append(x)
            self.pool_g += 1
            self.log("Molt Tender: exile", x, "for mana")
            return True
        return False

    def a_molt_mill(self):
        """End of the main phase: an unused Molt Tender mills a card instead."""
        for p in self._untapped_molts():
            p.tapped = True
            m = self.mill(1)
            self.gy.extend(m)
            self.log("Molt Tender mills", m)
            return True
        return False

    def expendable_gy_card(self):
        """Card Molt Tender / evidence may exile: lands first, then blanks."""
        lands = [c for c in self.gy if c.is_land]
        if len(lands) >= 2:
            return lands[0]
        for c in self.gy:
            if c.kind in ("blank", "body"):
                return c
        return None

    def reserve(self):
        """Mana to keep for Shigeki this turn."""
        t = self.total()
        if self.sz == "bf" and (not self.s_sick or self.s_hasted):
            # activate + recast if we can afford both, else at least activate
            return 4 if t >= 4 else (2 if t >= 2 else 0)
        if self.sz == "cz":
            c = 2 + 2 * self.tax
            return c if t >= c else 0
        if self.sz == "hand":
            return 2 if t >= 2 and not self.hold_shigeki else 0
        return 0

    def spare(self):
        return self.total() - self.reserve()

    def leaves_reserve(self, gen, green, gain_g=0):
        """After paying {gen}{G*green} (and gaining gain_g green), is the Shigeki reserve still castable?
        Every Shigeki cast/activation needs one green, so the reserve needs reserve/2 green, not just mana."""
        r = self.reserve()
        if r == 0:
            return True
        g, c, s = self.pool_g - green, self.pool_c, self.spawns
        c_used = min(c, gen)
        g_used = min(g, gen - c_used)
        s_used = gen - c_used - g_used
        g, c, s = g - g_used + gain_g, c - c_used, s - s_used
        return g + c + s >= r and g >= r // 2

    def affordable(self, c: Card, extra_gen=0, respect_reserve=True):
        gen = c.gen + extra_gen
        if not self.can_pay(gen, c.green):
            return False
        return not respect_reserve or self.leaves_reserve(gen, c.green)

    # ------------------------------------------------------------ actions
    def take_from_hand(self, c):
        self.hand.remove(c)

    def a_sol_ring(self):
        for c in self.hand:
            if c.kind == "rock" and self.can_pay(c.gen, c.green):
                self.take_from_hand(c)
                self.pay(c.gen, c.green)
                p = Perm(c, sick=False)
                p.tapped = True
                self.artifacts.append(p)
                self.pool_c += c.p["mana"]
                self.log("cast", c)
                return True
        return False

    def a_ramp1(self):
        cands = [c for c in self.hand if is_ramp1(c) and c.kind != "rock"]
        # auras first (immediate mana), then dorks, then suspends
        cands.sort(key=lambda c: (c.kind != "land_aura", bool(c.p.get("suspend"))))
        for c in cands:
            if c.p.get("suspend"):
                if self.turn <= 3 and self.can_pay(0, 1) and self.leaves_reserve(0, 1):
                    self.take_from_hand(c)
                    self.pay(0, 1)
                    self.suspended.append([c, c.p["suspend"]])
                    self.log("suspend", c)
                    return True
                continue
            if c.kind == "land_aura":
                if self.cast_land_aura(c):
                    return True
                continue
            if self.affordable(c):
                self.take_from_hand(c)
                self.pay(c.gen, c.green)
                self.creatures.append(Perm(c))
                self.log("cast", c)
                return True
        return False

    def cast_land_aura(self, c, respect_reserve=True):
        targets = [l for l in self.lands if l.card.is_forest] if c.p.get("forest_only") else list(self.lands)
        if not targets:
            return False
        if not self.can_pay(c.gen, c.green):
            return False
        net = c.cost - c.p["bonus"]
        if respect_reserve and not self.leaves_reserve(c.gen, c.green, gain_g=c.p["bonus"]):
            return False
        if self.total() - c.cost < 0:
            return False
        t = min(targets, key=lambda l: (not l.card.is_forest, l.bonus))
        self.take_from_hand(c)
        self.pay(c.gen, c.green)
        t.bonus += c.p["bonus"]
        self.pool_g += c.p["bonus"]
        self.enchantments.append(Perm(c, sick=False))
        self.log("cast", c)
        return True

    def a_joraga(self):
        for p in self.creatures:
            if p.card is not None and p.card.kind == "joraga" and p.level == 0:
                if self.can_pay(1, 1) and self.leaves_reserve(1, 1):
                    self.pay(1, 1)
                    p.level = 1
                    if not p.sick and not p.tapped:
                        p.tapped = True
                        self.pool_g += 2
                    self.log("level up Joraga")
                    return True
        return False

    def sac_fodder(self, nontoken_green=False, exclude_dorks=False):
        best, best_k = None, 99
        for p in self.creatures:
            if p.card is None:
                if nontoken_green:
                    continue
                k = -1
            else:
                k = SAC_FODDER_ORDER.get(p.card.kind, 99)
                if exclude_dorks and k == 3:
                    continue
                if p.card.kind == "hierarch" and p.renowned:
                    k = 3
            if k < best_k:
                best, best_k = p, k
        if best is None and not nontoken_green and self.spawns > 0:
            return "spawn"
        return best

    def sacrifice(self, p):
        if p == "spawn":
            self.spawns -= 1
            return
        self.creatures.remove(p)
        if p.card is not None:
            self.gy.append(p.card)

    def a_flare_free(self):
        for c in self.hand:
            if c.name == "Flare of Cultivation" or (c.kind == "fetch" and c.p.get("alt_sac")):
                p = self.sac_fodder(nontoken_green=True)
                if p is None or p == "spawn":
                    return False
                self.take_from_hand(c)
                self.sacrifice(p)
                self.resolve_fetch(c, kicked=False)
                self.log("cast", c, "(alt cost, sac", p, ")")
                return True
        return False

    def resolve_fetch(self, c, kicked):
        p = c.p
        n = p["n"]
        if kicked and "kicked_n" in p:
            n = p["kicked_n"]
        if "threshold_n" in p and len(self.gy) >= 7:
            n = p["threshold_n"]
        for _ in range(n):
            land = self.fetch_basic()
            if land is not None:
                self.add_land(land, tapped=p["tapped"])
        for _ in range(p.get("to_hand", 0)):
            land = self.fetch_basic()
            if land is not None:
                self.hand.append(land)
        self.shuffle()
        self.gy.append(c)

    def fetch_value(self, c):
        """(priority, net mana spent now) - lower priority value is better."""
        p = c.p
        if p.get("kicked_n") and self.sac_fodder() is not None:
            return 0
        if c.kind == "land_aura":
            return 1
        if p.get("sac_land"):
            return 2
        if p.get("threshold_n") and len(self.gy) >= 7:
            return 3
        return 5

    def a_big_ramp(self):
        cands = [c for c in self.hand if (c.kind == "fetch" and not is_ramp1(c)) or
                 (c.kind == "land_aura" and c.cost > 1)]
        # also hard-cast suspend cards late
        cands += [c for c in self.hand if c.p.get("suspend") and self.turn > 3]
        cands.sort(key=self.fetch_value)
        for c in cands:
            if c.kind == "land_aura":
                if self.cast_land_aura(c):
                    return True
                continue
            if c.kind == "dork":  # Rift Sower hard cast
                if self.affordable(c):
                    self.take_from_hand(c)
                    self.pay(c.gen, c.green)
                    self.creatures.append(Perm(c))
                    self.log("cast", c)
                    return True
                continue
            immediate = 0
            kicked = False
            if c.p.get("kicked_n") and self.sac_fodder() is not None:
                kicked = True
                immediate = 0 if c.p["tapped"] else c.p["kicked_n"]
            elif not c.p["tapped"]:
                immediate = c.p["n"]
            if c.p.get("sac_land"):
                immediate -= 0  # sacrifice an already-tapped land: no mana lost now
                if len(self.lands) < 3:
                    continue
            fodder = self.sac_fodder() if kicked else None
            spawn_cost = 1 if fodder == "spawn" else 0  # a Spawn sacrificed for kicker can't also pay mana
            self.spawns -= spawn_cost
            if not self.can_pay(c.gen, c.green) or not self.leaves_reserve(c.gen, c.green, gain_g=immediate):
                self.spawns += spawn_cost
                continue
            self.take_from_hand(c)
            self.pay(c.gen, c.green)
            if kicked and fodder != "spawn":
                self.sacrifice(fodder)
            if c.p.get("sac_land"):
                victim = min(self.lands, key=lambda l: (l.bonus > 0, l.card.is_forest))
                self.lands.remove(victim)
                self.gy.append(victim.card)
            self.resolve_fetch(c, kicked)
            self.log("cast", c, "(kicked)" if kicked else "")
            return True
        return False

    # --- Shigeki
    def can_activate(self):
        return self.sz == "bf" and (not self.s_sick or self.s_hasted)

    def shigeki_activate(self):
        self.pay(1, 1)
        self.sz = "hand"
        self.s_hasted = False
        top = self.mill(4)
        lands = [c for c in top if c.is_land]
        if lands:
            land = next((c for c in lands if c.is_forest), lands[0])
            top.remove(land)
            self.add_land(land, tapped=True)
        self.gy.extend(top)
        self.log("spin Shigeki, milled", top, "land:", lands[:1])

    def cast_shigeki(self):
        if self.sz == "cz":
            self.pay(1 + 2 * self.tax, 1)
            self.tax += 1
        else:
            self.pay(1, 1)
        self.sz = "bf"
        self.s_sick = True
        self.s_hasted = False
        self.log("cast Shigeki")

    def a_spin(self):
        if not self.can_activate() or not self.can_pay(1, 1):
            return False
        before = len(self.gy)
        self.shigeki_activate()
        if not self.check():
            revealed = self.gy[before:]
            if any(c.kind in PLAN_RELEVANT for c in revealed):
                self.maybe_plan()  # the spin revealed something a plan could use: re-plan
        return True

    def a_haste_spin(self):
        eq = self.eq_on_bf()
        if eq is None or self.hold_shigeki:
            return False
        if self.sz == "hand" and self.can_pay(eq + 3, 1):
            self.cast_shigeki()
        if self.sz == "bf" and not self.can_activate() and self.can_pay(eq + 3, 1):
            # equip (eq) + activate (2) + recast (2) next
            self.pay(eq, 0)
            self.s_hasted = True
            self.log("equip haste to Shigeki")
        if self.can_activate() and self.can_pay(3, 1):
            self.shigeki_activate()
            if self.check():
                return True
            if self.can_pay(1, 1):
                self.cast_shigeki()
            return True
        return False

    def combo_possible_soon(self):
        """Cheap necessary condition for next turn's combo: a Regrowth and a reachable untapper, and
        enough lands after at most two more land drops (land drop + suspended Search for Tomorrow)."""
        if not any(c.kind == "regrowth" for c in self.hand) and not any(c.kind == "regrowth" for c in self.gy):
            return False
        if not (any(c.kind in UNTAP_KINDS for c in self.hand) or any(c.kind in UNTAP_KINDS for c in self.gy)
                or any(p.card is not None and p.card.kind == "druid" for p in self.creatures)
                or any(c.kind == "tutor" for c in self.hand + self.gy)):
            return False
        k = self.keepers() or (1 if any(c.kind == "keeper" for c in self.hand + self.gy + self.library) else 0)
        return productions(self, k)["all"] + 2 * (1 + k) >= MIN_LOOP_PRODUCTION

    def next_turn_combo(self, recast: bool) -> bool:
        """Deterministic peek: with no new draw, does next turn's combo check succeed if we
        (don't) recast Shigeki now?"""
        if self.turn >= self.opts.max_turns:
            return False
        c = self.clone()
        c.quiet = True
        if recast:
            c.cast_shigeki()
        c.end_turn()
        c.turn += 1
        c.begin_turn(draw=False)
        c.play_land()
        c.float_all()
        return c.check()

    def a_cast_shigeki(self):
        if self.hold_shigeki and self.sz == "hand":
            return False
        if self.sz == "hand" and self.turn >= 3 and self.can_pay(1, 1) and self.combo_possible_soon() \
                and self.next_turn_combo(recast=False) and not self.next_turn_combo(recast=True):
            self.hold_shigeki = True
            self.log("keep Shigeki in hand: next turn's combo needs it there")
            return False
        if self.sz in ("cz", "hand"):
            cost = 2 + (2 * self.tax if self.sz == "cz" else 0)
            if self.can_pay(cost - 1, 1):
                self.cast_shigeki()
                return True
        return False

    # --- mill / card selection
    def want_score(self, c: Card) -> int:
        k = c.kind
        if k == "haste_equip":
            return 90 if not (self.has_kind(self.hand, "haste_equip") or self.eq_on_bf() is not None) else 3
        if k == "keeper":
            return 80 if not self.has_kind(self.hand, "keeper") and self.keepers() == 0 else 5
        if c.is_land:
            return 70 if not any(x.is_land for x in self.hand) else 30
        if is_ramp1(c):
            return 60 if self.turn <= 4 else 15
        if k == "land_aura" or k == "fetch":
            return 50
        if k == "druid":
            return 40
        if k == "mill":
            return 35
        if k == "shriekhorn":
            return 25
        if k == "body":
            return 10
        return 1

    def pick(self, cards, pred):
        cands = [c for c in cards if pred(c)]
        if not cands:
            return None
        return max(cands, key=self.want_score)

    def resolve_mill_spell(self, c):
        p = c.p
        top = self.mill(p["n"])
        take = p["take"]
        if p.get("spawn"):
            self.spawns += p["spawn"]
        if take == "lands_all":
            got = [x for x in top if x.is_land]
            for x in got:
                top.remove(x)
                self.hand.append(x)
            self.gy.extend(top)
            self.log("cast", c, "milled", top, "took", got)
            return
        pred = (lambda x: x.is_land) if take == "land" else (lambda x: x.is_permanent)

        def finish(g, x):
            rest = list(top)
            if x is not None:
                rest.remove(x)
                g.hand.append(x)
            g.gy.extend(rest)
            g.log("cast", c, "milled", rest, "took", [x] if x else [])

        self.decide(f"take from {c.name}", [x for x in top if pred(x)], finish, self.pick(top, pred), "main")

    def cast_mill(self, c, respect_reserve=True):
        if not self.affordable(c, respect_reserve=respect_reserve):
            return False
        self.hand.remove(c)
        self.pay(c.gen, c.green)
        if c.is_creature:
            self.creatures.append(Perm(c))
        else:
            self.gy.append(c)  # before resolving, so the logged snapshot shows it there
        self.resolve_mill_spell(c)
        return True

    def a_mill(self):
        cands = sorted((c for c in self.hand if c.kind in ("mill", "shriekhorn")), key=lambda c: c.cost)
        for c in cands:
            if c.kind == "shriekhorn":
                if self.affordable(c):
                    self.take_from_hand(c)
                    self.pay(c.gen, c.green)
                    p = Perm(c, sick=False)
                    p.counters = c.p["charges"]
                    self.artifacts.append(p)
                    self.log("cast", c)
                    self.activate_shriekhorn()
                    return True
                continue
            if self.cast_mill(c):
                return True
        return False

    def activate_shriekhorn(self):
        for a in self.artifacts:
            if a.card.kind == "shriekhorn" and not a.tapped and a.counters > 0:
                a.tapped = True
                a.counters -= 1
                m = self.mill(a.card.p["n"])
                self.gy.extend(m)
                self.log("Shriekhorn mills", m)

    def a_equipment(self):
        if self.eq_on_bf() is not None:
            return False
        eqs = sorted((c for c in self.hand if c.kind == "haste_equip"), key=lambda c: c.cost)
        for c in eqs:
            if self.affordable(c):
                self.take_from_hand(c)
                self.pay(c.gen, c.green)
                self.artifacts.append(Perm(c, sick=False))
                self.log("cast", c)
                return True
        return False

    # --- tutors
    def delirium(self):
        return self.card_types_in_gy() >= 4

    def evidence_cards(self, need=8):
        """Pick graveyard cards worth >= need MV that aren't combo-relevant."""
        protected = ("regrowth", "untapper", "druid", "keeper", "haste_equip", "mill", "tutor")
        pool = sorted((c for c in self.gy if c.mv > 0 and c.kind not in protected), key=lambda c: -c.mv)
        chosen, s = [], 0
        for c in pool:
            if s >= need:
                break
            chosen.append(c)
            s += c.mv
        return chosen if s >= need else None

    def tutor_options(self, t: Card, target: Card):
        """(gen, green, onto_battlefield) or None if t can't find target now."""
        mode = t.p.get("mode")
        if target.is_land:
            if mode in ("traverse", "analyze"):
                return (0, 1, False)
            return None
        if not target.is_creature:
            return None
        if mode == "traverse":
            return (0, 1, False) if self.delirium() else None
        if mode == "analyze":
            return (0, 1, False) if self.evidence_cards() is not None else None
        if mode == "reunion":
            return (target.mv, 1, self.can_behold(target))
        return None

    def can_behold(self, target: Card) -> bool:
        """Celestial Reunion: behold two creatures (on the battlefield or revealed from hand) sharing a
        creature type with the target, so the target goes onto the battlefield. Keeper and Llanowar Druid
        are Elf Druids; Shigeki (Snake Druid) and Honored Hierarch (Human Druid) count as Druids."""
        mine = [p.card for p in self.creatures if p.card is not None]
        mine += [c for c in self.hand if c.is_creature and c is not target]
        if self.sz in ("hand", "bf"):
            mine.append(self.cmd)
        return any(sum(1 for c in mine if t in c.subtypes) >= 2 for t in target.subtypes)

    def keeper_entered(self):
        """Keeper arrived mid-turn. We'd really have cast it before tapping our Forests, so every Forest
        whose mana is still unspent taps for one more (the engine floats everything up front)."""
        if self.floated and self.whatif_pool_g is None:
            credit = max(0, min(self.forests_floated, self.pool_g))
            self.pool_g += credit
            self.forests_floated = 0  # don't credit the same Forests twice
            if credit:
                self.log(f"Keeper arrives before the Forests are tapped: +{credit} mana")

    def do_tutor(self, t, target, opt):
        gen, green, onto = opt
        self.hand.remove(t)
        self.pay(gen, green)
        if t.p.get("mode") == "analyze" and not target.is_land:
            for x in self.evidence_cards():
                self.gy.remove(x)
                self.exile.append(x)
        self.library.remove(target)
        if onto:
            self.creatures.append(Perm(target))
        else:
            self.hand.append(target)
        self.gy.append(t)
        if self.whatif_depth == 0:  # hypothetical lines are undone (or end the game): skip the shuffle
            self.shuffle()
        self.log("tutor", t, "->", target, "(onto battlefield)" if onto else "")
        if onto and target.kind == "keeper":
            self.keeper_entered()

    # --- hypothetical setup plays for the combo check (state is restored unless the combo is found)
    def _snap(self):
        # no RNG state: nothing random happens inside a hypothetical line
        return (self.pool_g, self.pool_c, self.spawns, list(self.hand), list(self.gy), list(self.library),
                list(self.creatures), list(self.exile), self.known_bottom, self.sz, self.s_sick, self.s_hasted)

    def _restore(self, snap):
        (self.pool_g, self.pool_c, self.spawns, self.hand, self.gy, self.library, self.creatures,
         self.exile, self.known_bottom, self.sz, self.s_sick, self.s_hasted) = snap

    def whatif_key(self):
        """Everything the hypothetical tutor / setup-Channel lines depend on, on top of the solver's state."""
        tutors = tuple(c for c in self.hand if c.kind == "tutor")
        tutors_gy = tuple(c for c in self.gy if c.kind == "tutor")
        modes = {c.p["mode"] for c in tutors + tutors_gy}
        return (_state_key(self), self.pool_c, self.spawns, tutors, tutors_gy,  # payments spend C before spawns
                # delirium / evidence can change mid-line (a setup Channel removes cards), so key on the
                # whole graveyard when they matter
                tuple(self.gy) if ("traverse" in modes or "analyze" in modes) else None,
                (tuple(p.card for p in self.creatures if p.card is not None),
                 tuple(c for c in self.hand if c.is_creature)) if "reunion" in modes else None,
                any(c.kind == "keeper" for c in self.library), any(c.kind == "druid" for c in self.library))

    def whatif_can_help(self, druid_from_library):
        """Necessary conditions for any hypothetical line to find a combo (exact, never a false 'no'):
        a Regrowth somewhere in hand/graveyard, an untapper reachable, and enough lands."""
        if not any(c.kind == "regrowth" for c in self.hand) and not any(c.kind == "regrowth" for c in self.gy):
            return False
        unt = any(c.kind in UNTAP_KINDS for c in self.hand) or any(c.kind in UNTAP_KINDS for c in self.gy) \
            or any(p.card is not None and p.card.kind == "druid" for p in self.creatures)
        if not unt and not (druid_from_library and any(c.kind == "druid" for c in self.library)):
            return False
        k = self.keepers()
        if k == 0 and (any(c.kind == "keeper" for c in self.hand) or any(c.kind == "keeper" for c in self.gy)
                       or any(c.kind == "keeper" for c in self.library)):
            k = 1
        return productions(self, k)["all"] >= MIN_LOOP_PRODUCTION

    def tutor_whatif(self):
        """Would tutoring Keeper or Llanowar Druid (from a tutor in hand) let us combo right now?"""
        tutors = [c for c in self.hand if c.kind == "tutor"]
        if not tutors or not self.whatif_can_help(True):
            return None
        targets = []
        for kind in ("keeper", "druid"):
            c = next((c for c in self.library if c.kind == kind), None)
            if c is not None:
                targets.append(c)
        for t in tutors:
            for tgt in targets:
                opt = self.tutor_options(t, tgt)
                if opt is None or not self.can_pay(opt[0], opt[1]):
                    continue
                snap = self._snap()
                outer = self.whatif_pool_g is None
                if outer:
                    self.whatif_pool_g = self.pool_g
                pre = opt[0] + opt[1] if tgt.kind == "keeper" and not opt[2] else 0  # must precede Keeper
                self.whatif_pre_keeper += pre
                self.quiet = True
                self.whatif_depth += 1
                self.do_tutor(t, tgt, opt)
                self.whatif_depth -= 1
                self.quiet = False
                if tgt.kind == "keeper" and opt[2]:
                    # Reunion resolves before the Forests are tapped: the ones not used to pay double
                    base = self.whatif_pool_g
                    self.pool_g += max(0, min(self.forests_floated, base - self.whatif_pre_keeper - opt[0] - opt[1]))
                res = find_combo(self)
                self.whatif_pre_keeper -= pre
                if outer:
                    self.whatif_pool_g = None
                if res is not None:
                    res["tutored"] = f"{t.name} -> {tgt.name}"
                    self.log("tutor", t, "->", tgt, "(enables the combo)")
                    return res
                self._restore(snap)
        return None

    def setup_channel_whatif(self):
        """Channel Shigeki to get back a tutor / Keeper (plus a Regrowth and haste equipment if needed),
        then go off with Shigeki in the graveyard, Regrowth-ing it back. Covers lines like
        'Channel for Reunion + Revival + Skateboard, Reunion for Druid, Revival Shigeki, loop'."""
        if self.sz not in ("hand", "bf") or (self.sz == "bf" and self.s_sick and not self.s_hasted):
            return None
        gy = self.gy
        cheapest = lambda xs: min(xs, key=lambda c: c.cost, default=None)
        tutor = cheapest([c for c in gy if c.kind == "tutor" and
                          (c.p["mode"] == "reunion" or (c.p["mode"] == "traverse" and self.delirium()))])
        keeper = next((c for c in gy if c.kind == "keeper"), None)
        if tutor is None and keeper is None:
            return None
        if not self.whatif_can_help(True):  # a tutor in hand can fetch Druid too
            return None
        reg = cheapest([c for c in gy if c.kind == "regrowth"])
        eq = None
        if self.eq_on_bf() is None and not self.has_kind(self.hand, "haste_equip"):
            eq = cheapest([c for c in gy if c.kind == "haste_equip"])
        reg_in_hand = self.has_kind(self.hand, "regrowth")
        cands = [c for c in (tutor, keeper, reg, eq) if c is not None]
        activation = 2 if self.sz == "bf" else 0
        for n in range(1, len(cands) + 1):
            for sub in combinations(cands, n):
                if tutor not in sub and keeper not in sub:
                    continue
                if not reg_in_hand and reg not in sub:
                    continue  # nothing would bring Shigeki back
                x = len(sub)
                if not self.can_pay(2 * x + activation, 2):
                    continue
                snap = self._snap()
                outer = self.whatif_pool_g is None
                if outer:
                    self.whatif_pool_g = self.pool_g
                pre = 2 * x + 2 + activation if keeper in sub else 0
                self.whatif_pre_keeper += pre
                self.pay(2 * x + activation, 2)
                for c in sub:
                    self.gy.remove(c)
                    self.hand.append(c)
                self.sz, self.s_sick, self.s_hasted = "gy", False, False
                self.whatif_depth += 1
                res = find_combo(self) or self.tutor_whatif()
                self.whatif_depth -= 1
                self.whatif_pre_keeper -= pre
                if outer:
                    self.whatif_pool_g = None
                if res is not None:
                    res["setup"] = f"Channel X={x} for " + ", ".join(c.name for c in sub)
                    self.log("Channel Shigeki X=%d for" % x, list(sub), "(sets up the combo)")
                    return res
                self._restore(snap)
        return None

    def a_land_tutor(self):
        if any(c.is_land for c in self.hand):
            return False
        for t in self.hand:
            if t.kind == "tutor" and t.p.get("mode") in ("traverse", "analyze") and self.can_pay(0, 1) \
                    and self.leaves_reserve(0, 1):
                land = next((c for c in reversed(self.library) if c.is_basic and c.is_land), None)
                if land is None:
                    return False
                opts = [land] + [self.first_in_library(k) for k in ("keeper", "druid", "mill", "dork")]
                opts = [x for x in opts if x is not None and self.tutor_options(t, x) is not None]

                def finish(g, x, t=t):
                    g.do_tutor(t, x, g.tutor_options(t, x))

                self.decide(f"{t.name} target", opts, finish, land, "main")
                return True
        return False

    def huntsman_ch2(self):
        p = self.sac_fodder(exclude_dorks=True)
        if p is None:
            return
        self.sacrifice(p)
        target = None
        if self.keepers() == 0 and not self.has_kind(self.hand, "keeper"):
            target = self.first_in_library("keeper")
        if target is None and not any(c.kind == "druid" for c in self.hand + self.gy):
            target = self.first_in_library("druid")
        land = next((c for c in self.library if c.is_basic and c.is_land), None)
        if target is None:
            target = land
        if target is None:
            return
        opts = [land] + [self.first_in_library(k) for k in ("keeper", "druid", "mill", "dork")]

        def finish(g, x):
            g.library.remove(x)
            g.hand.append(x)
            g.shuffle()
            g.log("Huntsman's Redemption II ->", x)

        self.decide("Huntsman's Redemption target", [x for x in opts if x is not None], finish, target, "pre_main")

    def first_in_library(self, kind):
        """First library card of a kind (creatures only for mill/dork kinds)."""
        for c in self.library:
            if c.kind == kind and (c.is_creature or kind in ("keeper", "druid")):
                return c
        return None

    def a_huntsman(self):
        for c in self.hand:
            if c.kind == "saga_tutor" and self.affordable(c):
                self.take_from_hand(c)
                self.pay(c.gen, c.green)
                e = Perm(c, sick=False)
                e.counters = 1
                self.enchantments.append(e)
                self.creatures.append(Perm(None, token="Beast"))
                self.log("cast", c)
                return True
        return False

    # --- regrowth for value
    REGROW_VALUE = {"mill": 50, "fetch": 45, "land_aura": 45, "tutor": 20, "saga_tutor": 20}

    def a_regrowth_value(self):
        if self.sz == "gy":
            return False  # the Regrowth is for Shigeki (a_regrow_shigeki)
        regs = [c for c in self.hand if c.kind == "regrowth" and c.p["target"] not in ("creature_land",)]
        if not regs:
            return False
        for r in sorted(regs, key=lambda c: c.cost):
            best, bv, cands = None, 0, []
            for x in self.gy:
                v = self.REGROW_VALUE.get(x.kind, 0)
                if v and regrowth_ok(r, x) and not x.is_creature and self.can_pay(r.gen + x.gen, r.green + x.green) \
                        and self.leaves_reserve(r.gen + x.gen, r.green + x.green):
                    if x.kind == "fetch" and x.p.get("threshold_n"):
                        v += 10
                    cands.append(x)
                    if v > bv:
                        best, bv = x, v
            if best is not None:
                self.hand.remove(r)
                self.pay(r.gen, r.green)

                def finish(g, x, r=r):
                    g.gy.remove(x)
                    g.gy.append(r)
                    g.hand.append(x)
                    if r.p.get("clue"):
                        g.clues += 1
                    g.log("regrow", x, "with", r)

                self.decide(f"{r.name} target", cands, finish, best, "main")
                return True
        return False

    def a_grapple(self):
        for r in self.hand:
            if r.kind == "regrowth" and r.p.get("mill") and self.affordable(r):
                # Plain self-mill with spare mana: from the graveyard it still works in combo loops
                # (Channel returns it), so there's no reason to hold it in a goldfish game.
                self.hand.remove(r)
                self.pay(r.gen, r.green)
                m = self.mill(r.p["mill"])
                self.gy.extend(m)
                pred = lambda x: x.is_land or x.is_creature
                got = self.pick(self.gy, pred)

                def finish(g, x, r=r, m=m):
                    if x is not None:
                        g.gy.remove(x)
                        g.hand.append(x)
                    g.gy.append(r)
                    g.log("cast", r, "milled", m, "returned", x)

                self.decide(f"{r.name} return", [x for x in self.gy if pred(x) and x.kind != "blank"],
                            finish, got, "main")
                return True
        return False

    def a_cantrip(self):
        for c in self.hand:
            if c.kind == "cantrip" and self.affordable(c):
                self.take_from_hand(c)
                self.pay(c.gen, c.green)
                self.draw()
                self.gy.append(c)  # treat as eventually gone; irrelevant
                self.log("cast", c)
                return True
        return False

    def a_clue(self):
        if self.clues > 0 and self.spare() >= 2 and self.can_pay(2, 0):
            self.clues -= 1
            self.pay(2, 0)
            self.draw()
            return True
        return False

    def a_fodder(self):
        if not any(c.kind == "fetch" and (c.p.get("kicked_n") or c.p.get("alt_sac")) for c in self.hand):
            return False
        if self.sac_fodder() is not None:
            return False
        for c in self.hand:
            if c.kind == "body" and self.affordable(c):
                self.take_from_hand(c)
                self.pay(c.gen, c.green)
                self.creatures.append(Perm(c))
                self.log("cast fodder", c)
                return True
        return False

    def a_keeper(self):
        if not self.opts.keeper_early or self.opts.keeper_combo_only:
            return False
        for c in self.hand:
            if c.kind == "keeper" and self.affordable(c):
                self.take_from_hand(c)
                self.pay(c.gen, c.green)
                self.creatures.append(Perm(c))
                self.keeper_entered()
                return True
        return False

    def a_setup_keeper(self):
        """Only inside planner/Monte Carlo playouts (the real pilot plans this instead): put Keeper onto
        the battlefield with a beholding Celestial Reunion, or cast it from hand."""
        if self.planning or self.keepers() > 0 or self.opts.keeper_combo_only:
            return False
        for c in self.hand:
            if c.kind == "keeper" and self.affordable(c):
                return self.m_cast(c)
        k = next((c for c in self.library if c.kind == "keeper"), None)
        if k is None:
            return False
        for t in self.hand:
            if t.kind == "tutor":
                opt = self.tutor_options(t, k)
                if opt and opt[2] and self.can_pay(opt[0], opt[1]) and self.leaves_reserve(opt[0], opt[1]):
                    self.do_tutor(t, k, opt)
                    return True
        return False

    # ------------------------------------------------------------ lookahead planner
    def plan_moves(self):
        """Setup moves worth considering now: (label, apply(game) -> bool)."""
        moves, seen = [], set()

        def add(label, fn):
            if label not in seen:
                seen.add(label)
                moves.append((label, fn))

        keeper_ok = self.keepers() == 0 and not self.has_kind(self.hand, "keeper")
        druid_ok = not any(c.kind == "druid" for c in self.hand)
        eq_ok = self.eq_on_bf() is None and not self.has_kind(self.hand, "haste_equip")
        for t in self.hand:
            if t.kind != "tutor":
                continue
            for kind, ok in (("keeper", keeper_ok), ("druid", druid_ok)):
                tgt = next((c for c in self.library if c.kind == kind), None) if ok else None
                opt = self.tutor_options(t, tgt) if tgt is not None else None
                if opt is not None and kind == "keeper" and self.opts.keeper_combo_only:
                    opt = (opt[0], opt[1], False)  # don't behold: Keeper goes to hand, not the battlefield
                if opt is not None and self.can_pay(opt[0], opt[1]):
                    add(f"{t.name} -> {tgt.name}" + (" (onto the battlefield)" if opt[2] else ""),
                        lambda g, t=t, k=kind: g.m_tutor(t, k))
        for r in self.hand:
            if r.kind != "regrowth" or not self.can_pay(r.gen, r.green):
                continue
            for x in self.gy:
                useful = x.kind == "tutor" or (x.kind == "keeper" and keeper_ok) or (x.kind == "haste_equip" and eq_ok)
                if useful and regrowth_ok(r, x):
                    add(f"{r.name} -> {x.name}", lambda g, r=r, x=x: g.m_regrow(r, x))
        if not self.hold_shigeki and (self.sz == "hand" or self.can_activate()):
            add("keep Shigeki in hand at end of turn", lambda g: g.m_hold())
        for sub in self.channel_value_sets():
            add(f"Channel Shigeki X={len(sub)} for " + ", ".join(c.name for c in sub),
                lambda g, names=tuple(c.name for c in sub): g.m_channel(names))
        for c in self.hand:
            if c.kind == "keeper" and self.can_pay(c.gen, c.green) and not self.opts.keeper_combo_only:
                add(f"cast {c.name}", lambda g, c=c: g.m_cast(c))
            if c.kind == "haste_equip" and eq_ok and self.can_pay(c.gen, c.green):
                add(f"cast {c.name}", lambda g, c=c: g.m_cast(c))
        return moves

    def channel_value_sets(self):
        """Channel Shigeki from hand mid-game for value: get back a Regrowth (to return Shigeki itself),
        haste equipment (so Shigeki can be cast and spun in the same turn, several times a turn), a
        tutor / Keeper, and self-mill spells to dig with spare mana. Only a few candidate sets (prefixes
        of that priority order), to keep the search small."""
        if self.sz != "hand" or self.hold_shigeki:
            return []
        gy = self.gy
        cheapest = lambda xs: min(xs, key=lambda c: c.cost, default=None)
        shig_reg = lambda c: c.kind == "regrowth" and regrowth_ok(c, self.cmd)
        order = []
        if not any(shig_reg(c) for c in self.hand):
            order.append(cheapest([c for c in gy if shig_reg(c)]))
        if self.eq_on_bf() is None and not self.has_kind(self.hand, "haste_equip"):
            order.append(cheapest([c for c in gy if c.kind == "haste_equip"]))
        if not self.has_kind(self.hand, "tutor"):
            order.append(cheapest([c for c in gy if c.kind == "tutor"]))
        if self.keepers() == 0 and not self.has_kind(self.hand, "keeper"):
            order.append(next((c for c in gy if c.kind == "keeper"), None))
        order = [c for c in order if c is not None]
        # diggers: self-mill spells and Huntsman's Redemption, to find the missing combo pieces
        diggers = sorted((c for c in gy if c.kind in ("mill", "saga_tutor") and c not in order),
                         key=lambda c: c.cost)
        afford = lambda n: self.can_pay(2 * n, 2)
        out = []
        for x in range(1, len(order) + 1):  # the pieces, in priority order
            if afford(x) and any(c.kind != "regrowth" for c in order[:x]):
                out.append(order[:x])
        # the pieces plus as many diggers as we could also cast this turn (or half as many)
        base = order[:max((len(o) for o in out), default=0)]
        budget = self.total() - 2 * len(base) - 2
        picked = []
        for c in diggers:
            if afford(len(base) + len(picked) + 1) and budget - 2 - c.cost >= 0:
                picked.append(c)
                budget -= 2 + c.cost
        for k in sorted({len(picked), (len(picked) + 1) // 2}):
            if k:
                out.append(base + picked[:k])
        return out

    def m_channel(self, names):
        """Channel Shigeki ({X}{X}{G}{G}, discard it) returning the named cards from the graveyard.
        Shigeki stays in the graveyard if a Regrowth in hand can return it, else goes to the command zone."""
        if self.sz != "hand":
            return False
        sub = []
        for n in names:
            c = next((c for c in self.gy if c.name == n and c not in sub), None)
            if c is None:
                return False
            sub.append(c)
        x = len(sub)
        if not self.can_pay(2 * x, 2):
            return False
        self.pay(2 * x, 2)
        for c in sub:
            self.gy.remove(c)
            self.hand.append(c)
        if any(c.kind == "regrowth" and regrowth_ok(c, self.cmd) for c in self.hand):
            self.sz = "gy"
        else:
            self.sz = "cz"
        self.s_sick, self.s_hasted = False, False
        self.log(f"Channel Shigeki X={x} for", sub, "(setup; Shigeki to",
                 "graveyard)" if self.sz == "gy" else "command zone)")
        return True

    def a_channel_value(self):
        """Monte Carlo only: with Shigeki in hand, consider Channeling it for value (see channel_value_sets).
        The rule pilot never does this; rollouts play the game out, so they can see the payoff of a
        haste engine on later turns, which the 2-turn planner can't."""
        if self.search is None or self.sz != "hand" or self.channel_asked == self.turn:
            return False
        sets = self.channel_value_sets()
        if not sets:
            return False
        self.channel_asked = self.turn
        opts = [_Choice("Channel X=%d for %s" % (len(s), ", ".join(c.name for c in s)),
                        tuple(c.name for c in s)) for s in sets]

        no = _Choice("don't Channel", None)

        def finish(g, o):
            g.channel_asked = g.turn
            if o.names is not None:
                g.m_channel(o.names)

        return self.decide("Channel Shigeki for value", opts, finish, no, "main") is not no

    def a_regrow_shigeki(self):
        """Shigeki in the graveyard (after a Channel for value): Regrowth it once we can also recast it."""
        if self.sz != "gy":
            return False
        regs = sorted((r for r in self.hand if r.kind == "regrowth" and regrowth_ok(r, self.cmd)),
                      key=lambda r: r.cost)
        for r in regs:
            if self.can_pay(r.gen + 1, r.green + 1):
                self.hand.remove(r)
                self.pay(r.gen, r.green)
                self.gy.append(r)
                if r.p.get("clue"):
                    self.clues += 1
                self.sz = "hand"
                self.log("regrow Shigeki with", r)
                return True
        return False

    def m_hold(self):
        self.hold_shigeki = True
        return True

    def m_tutor(self, t, kind):
        tgt = next((c for c in self.library if c.kind == kind), None)
        if t not in self.hand or tgt is None:
            return False
        opt = self.tutor_options(t, tgt)
        if opt is None or not self.can_pay(opt[0], opt[1]):
            return False
        if kind == "keeper" and self.opts.keeper_combo_only:
            opt = (opt[0], opt[1], False)
        self.do_tutor(t, tgt, opt)
        return True

    def m_regrow(self, r, x):
        if r not in self.hand or x not in self.gy or not self.can_pay(r.gen, r.green):
            return False
        self.hand.remove(r)
        self.pay(r.gen, r.green)
        self.gy.remove(x)
        self.gy.append(r)
        self.hand.append(x)
        if r.p.get("clue"):
            self.clues += 1
        self.log("regrow", x, "with", r, "(setup)")
        return True

    def m_cast(self, c):
        if c not in self.hand or not self.can_pay(c.gen, c.green):
            return False
        self.hand.remove(c)
        self.pay(c.gen, c.green)
        if c.kind == "keeper":
            self.creatures.append(Perm(c))
            self.keeper_entered()
        else:
            self.artifacts.append(Perm(c, sick=False))
        self.log("cast", c, "(setup)")
        return True

    def plan_value(self, moves, seeds, floor=None):
        """In how many sampled futures do we go infinite within the horizon after making `moves`
        and then playing on with the normal pilot? The library is reshuffled for each sample."""
        wins = 0  # points: a win k turns from now scores (horizon - k), so sooner is better
        h = self.opts.plan_horizon
        for i, s in enumerate(seeds):
            # can't reach the best plan so far even if every remaining sample wins now: stop early
            if floor is not None and wins + (len(seeds) - i) * h < floor:
                return wins
            c = self.clone()
            c.quiet = True
            c.rng = random.Random(s)
            c.determinize()
            if not all(fn(c) for _, fn in moves):
                return -1
            done = c.check() or c.main_loop()
            k = 0
            while not done and k < self.opts.plan_horizon - 1 and c.turn < self.opts.max_turns:
                c.end_turn()
                c.turn += 1
                k += 1
                done = c.take_turn()
            if done:
                wins += self.opts.plan_horizon - k
        return wins

    def maybe_plan(self):
        if not (self.opts.plan and self.planning):
            return
        first = self.plan_moves()
        if not first:
            return
        plans = [[m] for m in first]
        for m in first:  # two-move plans, e.g. Regrowth a tutor, then cast it
            probe = self.clone()
            probe.quiet = True
            if not m[1](probe):
                continue
            for m2 in probe.plan_moves():
                if m2[0] != m[0]:
                    plans.append([m, m2])
        plans = plans[:40]
        last = {}
        for i, p in enumerate(plans):
            last[frozenset(l for l, _ in p)] = i
        plans = [p for i, p in enumerate(plans) if last[frozenset(l for l, _ in p)] == i]
        seeds = [self.rng.getrandbits(32) for _ in range(self.opts.plan_samples)]
        rng_state = self.rng.getstate()
        base = self.plan_value([], seeds)
        top = None  # (score, -len, index): same choice as max() over all fully scored plans
        for i, p in enumerate(plans):
            v = self.plan_value(p, seeds, floor=top[0] if top else None)
            if top is None or (v, -len(p), i) > top:
                top = (v, -len(p), i)
        self.rng.setstate(rng_state)
        best, _, i = top
        if best >= base + 2:  # with 12 samples: clearly better, not noise
            plan = plans[i]
            n = len(seeds)
            self.log(f"plan: {' then '.join(l for l, _ in plan)} "
                     f"(score {best} vs {base} without; {n} sampled draws, a win this turn scores "
                     f"{self.opts.plan_horizon}, each later turn 1 less)")
            for _, fn in plan:
                fn(self)
