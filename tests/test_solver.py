"""Combo solver and pilot checks, built from the worked examples in primer.txt and the user's reported games.

Run: python tests/test_solver.py   (or python -m pytest tests)

Positions are built here and played by the Rust engine (task "position", engine/src/game.rs run_position).
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from shigeki_sim import engine  # noqa: E402
from shigeki_sim.cards import make_card  # noqa: E402
from shigeki_sim.opts import Opts  # noqa: E402


class Pos:
    """A hand-built game position. Zones hold card names; lands / creatures are dicts. Methods run one engine
    operation on it and return its value (the engine's state afterwards is in self.after)."""

    def __init__(self):
        self.hand, self.gy, self.library, self.artifacts = [], [], [], []
        self.lands, self.creatures = [], []
        self.sz, self.tax, self.s_sick, self.turn, self.floated = "hand", 0, False, 0, False
        self.pool_g = self.pool_c = self.forests_floated = 0
        self.after = None

    def run(self, *ops):
        deck = []

        def add(name):
            deck.append(make_card(name, 2000 + len(deck)))
            return len(deck) - 1
        hand = [add(n) for n in self.hand]
        pos = {
            "hand": hand, "gy": [add(n) for n in self.gy], "library": [add(n) for n in self.library],
            "artifacts": [add(n) for n in self.artifacts],
            "lands": [dict(l, card=add(l["name"])) for l in self.lands],
            "creatures": [dict(c, card=add(c["name"])) for c in self.creatures],
            "sz": self.sz, "tax": self.tax, "s_sick": self.s_sick, "turn": self.turn, "floated": self.floated,
            "pool_g": self.pool_g, "pool_c": self.pool_c, "forests_floated": self.forests_floated,
        }
        req_ops = []
        for op in ops:
            op = dict(op)
            if "card" in op:  # a card in hand, else a new card outside the game
                n = op["card"]
                op["card"] = next((i for i, j in enumerate(hand) if self.hand[i] == n), None)
                op["card"] = hand[op["card"]] if op["card"] is not None else add(n)
            req_ops.append(op)
        out = engine.run({"task": "position", "deck": [engine.card_json(c) for c in deck],
                          "commander": engine.card_json(make_card("Shigeki, Jukai Visionary", 1)),
                          "opts": engine.opts_json(Opts()), "position": pos, "ops": req_ops})["results"]
        self.after = out[-1]["state"]
        return out

    def find_combo(self):
        return self.run({"op": "find_combo"})[-1]["value"]

    def tutor_whatif(self):
        return self.run({"op": "tutor_whatif"})[-1]["value"]

    def setup_channel_whatif(self):
        return self.run({"op": "setup_channel_whatif"})[-1]["value"]

    def can_behold(self, name):
        return self.run({"op": "can_behold", "card": name})[-1]["value"]


def find_combo(g):
    return g.find_combo()


def state(forests, hand=(), gy=(), sz="hand", artifacts=(), creatures=(), keepers=0, pool=None):
    """forests tapped Forests whose mana is floating (pool: how much of it is left)."""
    g = Pos()
    g.lands = [{"name": "Forest", "tapped": True} for _ in range(forests)]
    g.hand, g.gy, g.sz, g.artifacts = list(hand), list(gy), sz, list(artifacts)
    g.creatures = [{"name": n, "sick": False} for n in creatures]
    g.creatures += [{"name": "Keeper of Progenitus", "sick": False} for _ in range(keepers)]
    g.pool_g = forests * (1 + keepers) if pool is None else pool
    g.forests_floated = forests if pool is None or pool >= forests else pool
    return g


def _hierarch(g):
    g.creatures.append({"name": "Honored Hierarch", "sick": False, "renowned": True})


def test_early_harvest_needs_12():
    assert find_combo(state(12, hand=["Early Harvest"], gy=["Regrowth"])) is not None
    assert find_combo(state(11, hand=["Early Harvest"], gy=["Regrowth"])) is None


def test_rude_awakening_needs_14():
    # RA 5 + channel X=2 6 + regrowth 2 = 13 -> need 14 lands
    assert find_combo(state(14, hand=["Rude Awakening"], gy=["Regrowth"])) is not None
    assert find_combo(state(13, hand=["Rude Awakening"], gy=["Regrowth"])) is None


def test_druid_needs_12_with_ring():
    # Druid 2 + equip 1 + channel 6 + regrowth 2 = 11 -> 12 forests
    assert find_combo(state(12, hand=["Llanowar Druid"], gy=["Regrowth"], artifacts=["Ring of Valkas"])) is not None
    assert find_combo(state(11, hand=["Llanowar Druid"], gy=["Regrowth"], artifacts=["Ring of Valkas"])) is None
    assert find_combo(state(14, hand=["Llanowar Druid"], gy=["Regrowth"])) is None  # no haste


def test_frankenstein_revive_10_forests():
    # primer: Early Harvest + Revive + Regrowth goes infinite with 10 forests, not 9
    assert find_combo(state(10, hand=["Early Harvest", "Revive"], gy=["Regrowth"])) is not None
    assert find_combo(state(9, hand=["Early Harvest", "Revive"], gy=["Regrowth"])) is None


def test_call_damage_control_druid():
    # CDC returns Shigeki + Druid: druid cast twice per loop.
    # cost: channel X=2 (6) + CDC 2 + 2x(druid 2 + equip 1) = 14 ; gain 2F -> F >= 8
    g = state(8, hand=["Llanowar Druid"], gy=["Call Damage Control"], artifacts=["Skateboard"])
    assert find_combo(g) is not None
    g = state(7, hand=["Llanowar Druid"], gy=["Call Damage Control"], artifacts=["Skateboard"])
    assert find_combo(g) is None


def test_keeper_doubles():
    # 6 forests + Keeper = 12 mana per untap
    assert find_combo(state(6, hand=["Early Harvest"], gy=["Regrowth"], keepers=1)) is not None
    assert find_combo(state(6, hand=["Early Harvest"], gy=["Regrowth"])) is None


def test_keeper_in_hand_cast_first():
    # 7 forests, Keeper in hand: pay 4 for keeper, 3 left. EH -> +14. loop nets 14-11 = 3
    assert find_combo(state(7, hand=["Early Harvest", "Keeper of Progenitus"], gy=["Regrowth"])) is not None


def test_not_enough_starting_mana():
    # 12 forests but all mana already spent: can't pay for first Early Harvest
    assert find_combo(state(12, hand=["Early Harvest"], gy=["Regrowth"], pool=0)) is None


def test_shigeki_on_battlefield_costs_activation():
    g = state(12, hand=["Early Harvest"], gy=["Regrowth"], sz="bf")
    assert find_combo(g) is not None  # 12 - 2 activation = 10 >= 3 for EH, fine
    g.s_sick = True
    assert find_combo(g) is None  # summoning sick, no haste


def test_permanent_only_regrowth_cant_loop_early_harvest_extra():
    # Peerless Recycling can return Shigeki but not Early Harvest
    assert find_combo(state(11, hand=["Early Harvest"], gy=["Peerless Recycling"])) is None
    assert find_combo(state(12, hand=["Early Harvest"], gy=["Peerless Recycling"])) is not None


def test_equipment_from_graveyard_via_channel():
    # game-7 style: Druid + CDC + Skateboard all in graveyard, Shigeki in hand.
    # 12 floating: Channel X=3 (8) -> 4, Skateboard (1) -> 3, Druid+equip (3) -> 0 +12,
    # CDC (2) returns Shigeki+Druid, Druid again (3) +12 ... with 11 forests we're 1 short.
    assert find_combo(state(12, gy=["Llanowar Druid", "Call Damage Control", "Skateboard"])) is not None
    assert find_combo(state(11, gy=["Llanowar Druid", "Call Damage Control", "Skateboard"])) is None
    assert find_combo(state(12, gy=["Llanowar Druid", "Call Damage Control"])) is None


def test_keeper_from_graveyard_via_channel():
    # EH loop alone needs 12 forests. 9 floating: EH (3) +9 -> 15, Channel X=3 (8) -> 7,
    # Keeper (4) -> 3, EH -> 0 + 18, Regrowth ... loop nets 7. With 8 we run dry after Keeper.
    g = state(9, hand=["Early Harvest"], gy=["Regrowth", "Keeper of Progenitus"])
    assert find_combo(g) is not None
    assert find_combo(state(8, hand=["Early Harvest"], gy=["Regrowth", "Keeper of Progenitus"])) is None
    assert find_combo(state(9, hand=["Early Harvest"], gy=["Regrowth"])) is None


def test_keeper_cast_before_tapping_forests():
    # 6 forests: Keeper paid with 4 of them, the other 2 tap for 4 -> Early Harvest (3), +12, loop nets 1.
    # Floated up front that's 6 - 4 = 2 left, too little for Early Harvest, unless credited.
    g = state(6, hand=["Early Harvest", "Keeper of Progenitus"], gy=["Regrowth"], pool=6)
    assert find_combo(g) is not None
    g.forests_floated = 0  # same mana but no Forests left to double: not enough
    assert find_combo(g) is None


def test_user_line_turn6_reunion_for_druid():
    # Keeper, Celestial Reunion, Skateboard, Dryad's Revival in hand, Shigeki in graveyard,
    # 8 forests + renowned Hierarch. Keeper first, Reunion X=2 for Druid, Skateboard, Druid,
    # Revival Shigeki back, loop Druid + Revival with Keeper doubling.
    g = state(8, hand=["Keeper of Progenitus", "Celestial Reunion", "Skateboard", "Dryad's Revival"],
              sz="gy", pool=9)
    g.library = ["Llanowar Druid", "Forest"]
    _hierarch(g)
    assert find_combo(g) is None
    assert g.tutor_whatif() is not None


def test_setup_channel_for_tutor():
    # Keeper out, 9 forests (+Hierarch): Channel X=3 for Reunion, Revival, Skateboard,
    # Reunion for Druid, Revival Shigeki back, go off.
    g = state(9, gy=["Celestial Reunion", "Dryad's Revival", "Skateboard"], keepers=1, pool=19)
    g.library = ["Llanowar Druid", "Forest"]
    _hierarch(g)
    assert find_combo(g) is None and g.tutor_whatif() is None
    res = g.setup_channel_whatif()
    assert res is not None and "Celestial Reunion" in res["setup"]
    # with only 5 forests (11 mana) it can't be done
    g = state(5, gy=["Celestial Reunion", "Dryad's Revival", "Skateboard"], keepers=1, pool=11)
    g.library = ["Llanowar Druid", "Forest"]
    _hierarch(g)
    assert g.setup_channel_whatif() is None


def test_behold_druids():
    # Shigeki in hand + Honored Hierarch are both Druids, so Reunion puts Keeper (Elf Druid) onto the battlefield
    g = state(5, sz="hand", pool=6)
    _hierarch(g)
    assert g.can_behold("Keeper of Progenitus")
    g.sz = "bf"
    assert g.can_behold("Keeper of Progenitus")       # Shigeki on the battlefield counts too
    g.sz = "gy"
    assert not g.can_behold("Keeper of Progenitus")   # only one Druid left


def test_user_line_turn6_keeper_already_out():
    # Turn 5: Reunion (X=4) beholding Shigeki + Hierarch put Keeper onto the battlefield.
    # Turn 6: 8 forests doubled + Hierarch = 17. Channel X=3 for Reunion, Revival, Skateboard (8),
    # Reunion X=2 for Druid (3), Skateboard (1), Druid + equip (3), sac +16, Revival Shigeki, loop.
    g = state(8, gy=["Celestial Reunion", "Dryad's Revival", "Skateboard"], keepers=1, pool=17)
    g.library = ["Llanowar Druid", "Forest"]
    _hierarch(g)
    assert find_combo(g) is None and g.tutor_whatif() is None
    res = g.setup_channel_whatif()
    assert res is not None and res["tutored"] == "Celestial Reunion -> Llanowar Druid"


def test_many_regrowths_dont_block_the_loop():
    # Seed 11002936, turn 8: 17 Forests, 16 floating after the spin. Druid + Cloak + one Regrowth loops fine,
    # but taking every Regrowth as an extra makes the opening Channel X=8 (18 mana): must also try fewer.
    gy = ["Llanowar Druid", "Cloak of the Bat", "Regrowth", "Revive", "True Ancestry", "Say Its Name",
          "Recollect", "Dryad's Revival", "Grapple with the Past"]
    assert find_combo(state(17, gy=gy, pool=16)) is not None


def test_command_zone_channeling_primer():
    # Primer, Key Card Interactions: 8 Forests, Ring of Valkas, Shigeki + Keeper in hand, Early Harvest +
    # True Ancestry in graveyard, Shigeki cast once. Keeper (4), Channel X=1 for Early Harvest with Shigeki
    # to the command zone, Early Harvest (+16), Shigeki from the command zone (4), equip, return to hand, loop.
    def g(forests=8, tax=1):
        s = state(forests, hand=["Keeper of Progenitus"], gy=["Early Harvest", "True Ancestry"],
                  artifacts=["Ring of Valkas"])
        s.tax = tax
        return s
    res = find_combo(g())
    assert res is not None and res["czc"] and "Early Harvest" in res["czc"]
    assert find_combo(g(tax=2)) is None   # Shigeki would cost 2 more
    assert find_combo(g(forests=7)) is None
    s = g()
    s.artifacts = []
    assert find_combo(s) is None          # no haste: Shigeki can't come back from the command zone


def test_land_aura_on_the_land_that_paid_for_it_adds_nothing_this_turn():
    # User's seed 183038531, turn 1: one Forest (tapped, 1 green floating), Utopia Sprawl + Wild Growth +
    # Llanowar Elves in hand. Utopia Sprawl can only go on the Forest that paid for it: no mana this turn,
    # so nothing else is castable.
    g = state(1, hand=["Utopia Sprawl", "Wild Growth", "Llanowar Elves"], sz="cz")
    g.floated = True
    g.turn = 1
    g.run({"op": "main_loop"})
    st = g.after
    assert [x[1] for x in st["hand"]] == ["Wild Growth", "Llanowar Elves"], st["hand"]
    assert st["pool"]["g"] == 0 and st["lands"][0]["bonus"] == 1
    # with a second Forest's mana unspent, the aura goes on that Forest and adds its mana at once
    g = state(2, hand=["Utopia Sprawl"], sz="cz")
    g.floated = True
    g.turn = 1
    assert g.run({"op": "cast_land_aura", "card": "Utopia Sprawl"})[-1]["value"]
    assert g.after["pool"]["g"] == 2


def test_arbor_elf_untaps_the_forest_that_got_the_aura():
    # User's seed 774206554, turn 4: Arbor Elf + Wild Growth. Tap a Forest for Wild Growth on the other Forest,
    # tap that one for 2, Arbor Elf untaps it, tap it for 2 again: 4 green left (Arbor Elf on a plain Forest: 3).
    g = Pos()
    g.lands = [{"name": "Forest", "tapped": False} for _ in range(2)]
    g.creatures = [{"name": "Arbor Elf", "sick": False}]
    g.hand, g.turn, g.sz = ["Wild Growth"], 4, "cz"
    r = g.run({"op": "float_all"}, {"op": "cast_land_aura", "card": "Wild Growth"})
    assert r[0]["state"]["pool"]["g"] == 3
    assert r[1]["value"] and g.after["pool"]["g"] == 4, g.after["pool"]
    # one Forest: tap it for Wild Growth on itself, Arbor Elf untaps it, tap for 2: 2 left (not 3)
    g.lands = g.lands[:1]
    r = g.run({"op": "float_all"}, {"op": "cast_land_aura", "card": "Wild Growth"})
    assert r[1]["value"] and g.after["pool"]["g"] == 2, g.after["pool"]


def test_two_land_auras_cant_both_use_the_same_unspent_mana():
    # User's seed 630369719, turn 2: 2 Forests + Arbor Elf (3 green). Wild Growth paid by one Forest, the other
    # tapped after it for 2, Arbor Elf untaps it for 2 more: 4. Overgrowth's 3 then has to come from mana already
    # made, so it adds nothing this turn: 1 left (it used to count the first Forest's mana as unspent again: +2).
    g = Pos()
    g.lands = [{"name": "Forest", "tapped": False} for _ in range(2)]
    g.creatures = [{"name": "Arbor Elf", "sick": False}]
    g.hand, g.turn, g.sz = ["Wild Growth", "Overgrowth"], 2, "gy"
    r = g.run({"op": "float_all"}, {"op": "cast_land_aura", "card": "Wild Growth"},
              {"op": "cast_land_aura", "card": "Overgrowth"})
    assert [x["state"]["pool"]["g"] for x in r] == [3, 4, 1], [x["state"]["pool"] for x in r]


def test_keeper_doubles_only_forests_that_can_wait():
    # User's seed 630369719, turn 3: Forests with Overgrowth (3), Wild Growth (2) and a plain one (1), Arbor Elf
    # re-taps the Overgrowth one (3): 9 green. Keeper (4) is paid with the Overgrowth Forest's two taps (6, 2
    # floating); the other two are tapped after it, doubled: 3 + 2, 7 in all (it used to double all four: 9).
    g = Pos()
    g.lands = [{"name": "Forest", "tapped": False, "bonus": 2}, {"name": "Forest", "tapped": False, "bonus": 1},
               {"name": "Forest", "tapped": False}]
    g.creatures = [{"name": "Arbor Elf", "sick": False}]
    g.hand, g.turn, g.sz = ["Keeper of Progenitus"], 3, "gy"
    r = g.run({"op": "float_all"}, {"op": "main_loop"})
    assert r[0]["state"]["pool"]["g"] == 9, r[0]["state"]["pool"]
    assert g.after["keepers"] == 1 and g.after["pool"]["g"] == 7, (g.after["keepers"], g.after["pool"])


def test_land_aura_that_pays_for_itself_goes_before_other_spending():
    # User's seed 63394034, turn 3: 4 Forests, Arbor Elf, Overgrowth and Rift Sower in hand (5 green). Overgrowth
    # first, paid with 3 plain Forests: the enchanted Forest taps for 3 and Arbor Elf untaps it for 3 more (6 left),
    # then suspend Rift Sower: 5. Suspending first left only 3 (Arbor Elf on a plain Forest).
    g = Pos()
    g.lands = [{"name": "Forest", "tapped": False} for _ in range(4)]
    g.creatures = [{"name": "Arbor Elf", "sick": False}]
    g.hand, g.turn, g.sz = ["Overgrowth", "Rift Sower"], 3, "gy"
    g.run({"op": "float_all"}, {"op": "main_loop"})
    assert g.after["pool"]["g"] == 5, g.after["pool"]


def test_regrow_a_land_for_the_land_drop():
    # User's seed 998805484, turn 4: 4 Forests and a level-1 Joraga (6 green), land drop unused, no land in hand,
    # Forests in the graveyard. Keeper first (it doubles the Forest mana still unspent), Recollect a Forest and play
    # it, then Early Harvest loops with Revive and Dryad's Revival.
    g = Pos()
    g.lands = [{"name": "Forest", "tapped": False} for _ in range(4)]
    g.creatures = [{"name": "Joraga Treespeaker", "sick": False, "level": 1}]
    g.hand = ["Keeper of Progenitus", "Early Harvest", "Recollect", "Revive", "Dryad's Revival", "Wear Down"]
    g.gy = ["Forest", "Forest", "Flare of Cultivation"]
    g.turn, g.sz = 4, "hand"
    assert g.run({"op": "float_all"}, {"op": "find_combo"})[-1]["value"] is None
    assert g.run({"op": "float_all"}, {"op": "check"})[-1]["value"] is True


def test_spin_land_enters_tapped():
    # User's seed 517463744, turn 3: Keeper just cast, 4 green left, Shigeki ready to spin. The spin's Forest enters
    # tapped, so True Ancestry -> Forest + the land drop leaves 2 green, not the 3 Early Harvest needs (the engine
    # used to put the spin's land in untapped and tap it for 2 more).
    g = Pos()
    g.lands = [{"name": "Forest", "tapped": True} for _ in range(4)]
    g.creatures = [{"name": "Keeper of Progenitus", "sick": True}]  # Sol Ring's mana went to Keeper: left out
    g.hand = ["True Ancestry", "Lignify", "Early Harvest"]
    g.gy = ["Primal Growth", "Honored Hierarch"]
    g.library = ["Forest", "Forest", "Celestial Reunion", "Molt Tender"]
    g.turn, g.sz, g.floated, g.pool_g = 3, "bf", True, 4
    assert g.run({"op": "main_loop"})[-1]["value"] is False
    assert len(g.after["lands"]) >= 5 and all(l["tapped"] for l in g.after["lands"])


def test_analyze_the_pollen_collects_evidence_with_a_spare_regrowth():
    # User's seed 295333575, turn 5: the graveyard's only non-combo card with mana value is Trickster's Elk (4), so
    # evidence 8 also exiles Season of Renewal (Peerless Recycling in hand still returns Shigeki). Analyze the Pollen
    # -> Keeper, Keeper doubles the Forests, Channel back Rude Awakening, loop with Peerless Recycling.
    g = Pos()
    g.lands = [{"name": "Forest", "tapped": False} for _ in range(8)]
    g.creatures = [{"name": "Joraga Treespeaker", "sick": False, "level": 1}]
    g.hand = ["Analyze the Pollen", "Peerless Recycling", "Voracious Varmint"]
    g.gy = ["Forest", "Call Damage Control", "Trickster's Elk", "Rude Awakening", "Season of Renewal"]
    g.library = ["Keeper of Progenitus", "Forest", "Forest"]
    g.turn, g.sz = 5, "hand"
    assert g.run({"op": "float_all"}, {"op": "tutor_whatif"})[-1]["value"] is not None


def test_user_line_druid_untaps_before_shigeki_from_command_zone():
    # User's seed 924420813, turn 8: 12 Forests already spent, 4 green + 1 colorless floating, Keeper and
    # Cloak of the Bat in hand, Llanowar Druid on the battlefield, Shigeki in the command zone (tax 2),
    # regrowths in the graveyard. Keeper, tap Druid (24 mana), Cloak, Shigeki from the command zone, equip,
    # spin it back to hand, loop. The Druid has to untap the Forests before Shigeki is paid for.
    def g():
        s = state(12, hand=["Keeper of Progenitus", "Cloak of the Bat", "Mulch"],
                  gy=["Regrowth", "Revive", "Grapple with the Past"], creatures=["Llanowar Druid"],
                  sz="cz", pool=4)
        s.pool_c = 1
        s.forests_floated = 0
        s.tax = 2
        return s
    assert find_combo(g()) is not None
    s = g()
    s.hand = [c for c in s.hand if c != "Keeper of Progenitus"]
    assert find_combo(s) is None  # without Keeper: 12 from the Druid isn't enough


if __name__ == "__main__":
    for name, f in list(globals().items()):
        if name.startswith("test_"):
            f()
            print("ok", name)
