"""Combo solver checks, built from the worked examples in primer.txt.

Run: python -m pytest tests  (or python tests/test_solver.py)
"""
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from shigeki_sim.cards import make_card
from shigeki_sim.game import Game, Perm
from shigeki_sim.solver import find_combo

_uid = [1000]


def card(name):
    _uid[0] += 1
    return make_card(name, _uid[0])


def state(forests, hand=(), gy=(), sz="hand", artifacts=(), creatures=(), keepers=0, pool=None):
    g = Game([], card("Shigeki, Jukai Visionary"), random.Random(0))
    for _ in range(forests):
        p = Perm(card("Forest"), sick=False)
        p.tapped = True
        g.lands.append(p)
    g.hand = [card(n) for n in hand]
    g.gy = [card(n) for n in gy]
    g.sz = sz
    for n in artifacts:
        g.artifacts.append(Perm(card(n), sick=False))
    for n in creatures:
        g.creatures.append(Perm(card(n), sick=False))
    for _ in range(keepers):
        g.creatures.append(Perm(card("Keeper of Progenitus"), sick=False))
    # default: all forests were just tapped, mana floating
    g.pool_g = forests * (1 + keepers) if pool is None else pool
    g.forests_floated = forests if pool is None or pool >= forests else pool
    return g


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
    g = state(12, hand=["Early Harvest"], gy=["Regrowth"], sz="bf")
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


def _hierarch(g):
    h = Perm(card("Honored Hierarch"), sick=False)
    h.renowned = True
    g.creatures.append(h)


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
    g.library = [card("Llanowar Druid"), card("Forest")]
    _hierarch(g)
    assert find_combo(g) is None
    assert g.tutor_whatif() is not None


def test_setup_channel_for_tutor():
    # Keeper out, 9 forests (+Hierarch): Channel X=3 for Reunion, Revival, Skateboard,
    # Reunion for Druid, Revival Shigeki back, go off.
    g = state(9, gy=["Celestial Reunion", "Dryad's Revival", "Skateboard"], keepers=1, pool=19)
    g.library = [card("Llanowar Druid"), card("Forest")]
    _hierarch(g)
    assert find_combo(g) is None and g.tutor_whatif() is None
    res = g.setup_channel_whatif()
    assert res is not None and "Celestial Reunion" in res["setup"]
    # with only 5 forests (11 mana) it can't be done
    g = state(5, gy=["Celestial Reunion", "Dryad's Revival", "Skateboard"], keepers=1, pool=11)
    g.library = [card("Llanowar Druid"), card("Forest")]
    _hierarch(g)
    assert g.setup_channel_whatif() is None


def test_behold_druids():
    # Shigeki in hand + Honored Hierarch are both Druids, so Reunion puts Keeper (Elf Druid) onto the battlefield
    g = state(5, sz="hand", pool=6)
    _hierarch(g)
    keeper = card("Keeper of Progenitus")
    assert g.can_behold(keeper)
    g.sz = "bf"
    assert g.can_behold(keeper)       # Shigeki on the battlefield counts too
    g.sz = "gy"
    assert not g.can_behold(keeper)   # only one Druid left


def test_user_line_turn6_keeper_already_out():
    # Turn 5: Reunion (X=4) beholding Shigeki + Hierarch put Keeper onto the battlefield.
    # Turn 6: 8 forests doubled + Hierarch = 17. Channel X=3 for Reunion, Revival, Skateboard (8),
    # Reunion X=2 for Druid (3), Skateboard (1), Druid + equip (3), sac +16, Revival Shigeki, loop.
    g = state(8, gy=["Celestial Reunion", "Dryad's Revival", "Skateboard"], keepers=1, pool=17)
    g.library = [card("Llanowar Druid"), card("Forest")]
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


if __name__ == "__main__":
    for name, f in list(globals().items()):
        if name.startswith("test_"):
            f()
            print("ok", name)
