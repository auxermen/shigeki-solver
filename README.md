# Shigeki goldfish simulator

Monte Carlo estimate of **the turn this Shigeki deck makes infinite mana**, for comparing decklists.

```
python3 -m shigeki_sim decklist.txt                      # 10,000 games, all CPU cores, Monte Carlo pilot (~8 min)
python3 -m shigeki_sim decklist.txt --no-mc              # rule-based pilot: ~1.5 min, ~0.3 turns slower
python3 -m shigeki_sim decklist.txt variant.txt -n 50000 # compare lists (first one is the baseline)
python3 -m shigeki_sim decklist.txt --trace 3            # play-by-play of 3 games
python3 tests/test_solver.py                             # combo-math checks from the primer
```

Step-through viewer (opens a local web page):

```
python3 -m shigeki_sim.viz decklist.txt [variant.txt ...]   # then open http://localhost:8765
python3 -m shigeki_sim.viz decklist.txt --reload            # restarts itself when the code changes
```

* **New game** starts a random game. **Slow game** / **Fast game** keep generating games until one goes infinite on turn ≥ N
  (or never) / ≤ N. The seed is shown and saved in the URL, so a game can always be reloaded.
* Step through every play, mulligans included: ← → for steps, ↑ ↓ for turns, or click a play in the left column.
  Cards that changed zone in the current step are highlighted. Hover a card to see its rules text and its
  simulator type.
* **Card images** (toggle in the header): cards are shown as Scryfall images, with full-size images on hover.
  The server downloads each image the first time it's needed and caches it in `data/images/` (about 15 KB per
  thumbnail, 100 KB per full-size image). After that the viewer works offline. Uncheck the toggle for compact
  text chips.
* The **Combo check** panel shows why the solver can't combo yet: a missing untapper or Regrowth, or a loop
  that is short by N mana. It also shows the closest loop and where the haste equipment and Keeper are.

Terminal tools:

```
python3 tools/replay.py SEED [--no-mc] [--diag TURN]   # print a viewer game step by step (same seed = same game)
python3 tools/slow_games.py [-n 4000] [--no-mc]         # find games that take 9+ turns and tally why
```

Options: `--max-turns 12`, `--seed 1`, `--jobs N`, `--no-mulligan`, `--keeper-early`
(cast Keeper of Progenitus as plain ramp), `--hierarch-connect 1.0`.

The output gives the mean turn with a 95% confidence interval, the median, a per-turn histogram,
which combo lines were used, and how many mulligans were taken. When comparing lists it says
whether each difference is statistically significant. The same seed gives the same games.
Plain Python plays about 0.6 ms per game, so 50k games take a few seconds on a multi-core machine.

## What a game is

* Solo goldfish: no opponents, no interaction. The game ends when an infinite mana loop can be **started this turn**.
* London mulligan with a free first mulligan. Keeps follow the primer: 2–5 lands (Traverse and Analyze count
  as lands) and at least one 1-mana ramp piece for 7-card hands; any 2–5 lands at 6 cards; always keep at 5.
* You draw on turn 1 (multiplayer rules).
* All mana is floated at the start of main phase 1. There's no reason to hold mana up without opponents.

## How combos are found (`shigeki_sim/solver.py`)

After every action, the solver checks whether some loop from the primer is mana-positive *and* can be started
from the current state:

* **Untappers:** Early Harvest (basics), Rude Awakening (all lands), Llanowar Druid (forests; needs haste equipment).
* **Regrowths:** each one has its own legal targets (e.g. Peerless Recycling and True Ancestry only return
  permanents, so they can bring back Shigeki or the Druid but not Early Harvest). Call Damage Control,
  Season of Renewal and gifted Peerless Recycling return Shigeki **and** Druid together.
* **Frankenstein lines:** extra Regrowths re-buy an untapper inside the loop, using the primer's rule
  "total produced > total cost".
* **Setup:** Shigeki on the battlefield (activate to return it to hand), in the command zone (needs haste) or in the
  graveyard (needs a Regrowth in hand). Keeper of Progenitus and haste equipment can come from hand, or from the
  graveyard by including them in the first Channel. A Druid already on the battlefield or untappers in hand
  can be used once as rituals.
* **Keeper ordering:** a Keeper cast from hand is assumed to go down before the Forests are tapped. Every Forest
  not needed to pay for it taps for double.
* **Setup Channel:** Channel Shigeki to get back a tutor or Keeper (plus a Regrowth and haste equipment if
  needed), then go off with Shigeki in the graveyard and Regrowth it back. For example: Channel for Celestial
  Reunion + Dryad's Revival + Skateboard, Reunion for Llanowar Druid, Revival Shigeki, loop.
* **Tutors:** Traverse (delirium), Analyze the Pollen (evidence) and Celestial Reunion (beholding two Elves
  puts the card onto the battlefield) are tried for Keeper or Druid if that would win this turn.

The first two loop iterations are played out with exact mana, so a combo is only counted when you can actually
pay for it, not just when the steady-state math works.

## Lookahead planner (on by default, `--no-plan` to turn off)

At the start of each main phase, and again after a Shigeki spin that reveals something useful, the pilot
lists setup plans of up to two moves:
- tutor for Keeper or Llanowar Druid (Celestial Reunion beholding two Druids/Elves puts it onto the battlefield)
- Regrowth a tutor, Keeper or haste equipment
- cast Keeper or haste equipment
- keep Shigeki in hand at end of turn

Each plan, including "no plan", is scored by playing out this turn and the next with the normal pilot over 12
samples of the unknown draws (`--plan-samples`). A win this turn scores 2 and a win next turn scores 1
(`--plan-horizon 2`, the default; 3 is slower and no better on average). A plan is used only if it beats "no plan"
by at least 2 points.

Separately, before recasting Shigeki at end of turn, the pilot checks whether next turn's combo only works with
Shigeki still in hand (Channel needs it there), and if so it keeps it.

| Pilot | Mean turn (this list) | 10k games |
|---|---|---|
| `--no-mc --no-plan` | 6.57 | ~2 s |
| `--no-mc` (planner) | 6.20 | ~1.5 min |
| default (planner + Monte Carlo mulligans/choices) | **~5.99** | ~8 min |

Use `--no-mc --no-plan` for quick screening of many variants, and the default for final comparisons (5k games give about
±0.035 turns).

**`--keeper-combo-only`** (viewer: "Keeper only on combo turn"): Keeper of Progenitus may only enter the battlefield
on the turn you go infinite, as the primer advises at real tables. Tutors then fetch it to hand (Reunion doesn't
behold), and the planner never casts it early. On this list it costs about 0.1 turns (6.43 → 6.54).

## The pilot (`shigeki_sim/game.py`)

A fixed priority list, roughly following the primer's "Mana Curve" section: Sol Ring, then 1-drop ramp and land
auras, then cast Shigeki, then free Flare / big ramp, then spin Shigeki (activate + recast), then self-mill,
then haste equipment, then a land tutor if you're out of lands, then Regrowth a mill or ramp spell, then
Grapple / Say Its Name (cast as ordinary self-mill whenever there's spare mana), then Huntsman's Redemption,
then extra spins with haste. Molt Tender taps for mana (exiling a spare graveyard card) only when that mana lets
the pilot do something more this turn or completes the combo; otherwise it mills at the end of the turn. It holds back mana for
Shigeki when that matters.

**The number measures this deck played by this pilot.** A strong human will be somewhat faster. See also the
Monte Carlo pilot below. Things neither pilot does: Early Harvest or Druid as rituals just to dig, sequencing that plans
turns ahead.

## Monte Carlo pilot (default; `--no-mc` to turn off, `shigeki_sim/search.py`)

```
python3 -m shigeki_sim decklist.txt -n 5000                 # Monte Carlo mulligans + card choices
python3 -m shigeki_sim decklist.txt --mc-rules-mulligan      # card choices only
```

Some decisions are made by search: the option is applied to a copy of the game, the **unknown library is
reshuffled** (the search can't peek at upcoming draws), and the rest of the game is played by the rule pilot.
This is repeated many times, and the option with the best average turn to infinite wins. Every option is
tested on the same shuffles, and clearly worse options stop being tested early (up to `--mc-rollouts`, default
64, per option).

* **Decisions searched:** keep or mulligan, Channeling Shigeki for value mid-game (back come a Regrowth for
  Shigeki itself, haste equipment so it can spin several times a turn, a tutor / Keeper, and self-mill spells to
  dig with spare mana; the rule pilot
  never does this, and the 2-turn planner can't see its payoff), the card to take from Midnight Tilling, Cache Grab, Something Worth
  Saving and Malevolent Rumble, Huntsman's Redemption chapter II, what Grapple with the Past and Say Its Name
  return, Regrowth-for-value targets, and the Traverse / Analyze target when out of lands.
* **Mulligans:** before the first game, each decklist gets a table of what a mulligan to each depth is worth
  (about 10 s the first time, then cached in `data/mulligan_tables.json` until the decklist, options or engine change). A hand is kept if its own rollouts beat the value of the next mulligan.
* **Cost:** about 250 rollouts per game, so roughly 200x slower than rules only. That's still about a minute
  for 5k games on a multi-core machine.
* **Viewer:** "Monte Carlo pilot" is ticked by default (untick for the rule pilot). Each searched decision shows its estimates, e.g.
  `keep ≈ 6.59 vs mulligan ≈ 7.17`, or `Forest 6.41, Keeper 6.88 [rules would pick Keeper]`.

Results on this list, from the same 3,000 games: rules 7.26 → Monte Carlo card choices 7.07 → plus Monte Carlo
mulligans **6.86**. The Monte Carlo pilot mulligans more (keeps the first 7 only about a third of the time, vs ~60% for the rules) and
mostly keeps hands with an untapper in them. Caveats:
* In a real game, mulligans also cost you in the long game and against interaction, so the goldfish value of
  mulliganing is an upper bound.
* Close card choices (estimates within about 0.3 turns) are partly noise.
* The mulligan table decides and values each hand on separate rollouts, so it isn't biased toward mulligans.

## Reading results / caveats

* **Interaction always looks bad.** Beast Within, Lignify, Lizard, Trickster's Elk, Voracious Varmint, Oblivion
  Stone, Wear Down, Scavenging Ooze and Spore Frog do nothing here, except as sacrifice fodder. Swapping them for
  ramp will always "improve" the number. Compare lists with the same amount of interaction.
* Win conversion isn't modelled. Infinite mana with this deck's loopers is treated as the win.
* Colorless mana is tracked only for Sol Ring, Demolition Field and Eldrazi Spawn. "Any color" mana counts as green.
* About 0.1 turns is the smallest difference worth trusting at 20k games. Check the "significant" line.

## Adding / changing cards

1. Put the card in a decklist and run `python3 tools/fetch_oracle.py yourlist.txt`. This adds its cost and type
   from Scryfall to `data/oracle.json`.
2. If the card fits an existing template, add one line to `KINDS` in `shigeki_sim/cards.py`, e.g.
   ```python
   "Wildwood Rebirth": ("regrowth", {"target": "creature"}),
   "Cultivate":        ("fetch", {"n": 1, "tapped": True, "to_hand": 1}),
   "Boreal Druid":     ("dork", {"mana": 1}),
   ```
   Templates: `dork`, `rock`, `land_aura`, `fetch`, `untapper`, `druid`, `keeper`, `regrowth`, `mill`,
   `shriekhorn`, `haste_equip`, `tutor`, `saga_tutor`, `cantrip`, `body`, `land`. Cards without an entry are
   "blank" (never cast), and the run prints a note listing them.
3. Cards that don't fit a template need code in `game.py` (and in `solver.py` if they affect combos).
