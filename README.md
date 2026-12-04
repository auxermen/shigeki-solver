# Shigeki goldfish simulator

Monte Carlo estimate of **the turn this Shigeki deck makes infinite mana**, for comparing decklists.

```
python3 -m shigeki_sim decklist.txt                      # 10,000 games, all CPU cores, Monte Carlo pilot (~1 min)
python3 -m shigeki_sim decklist.txt --no-mc              # rule-based pilot: ~25 s, ~0.25 turns slower
python3 -m shigeki_sim decklist.txt variant.txt -n 50000 # compare lists (first one is the baseline)
python3 -m shigeki_sim decklist.txt --trace 3            # play-by-play of 3 games
python3 tests/test_solver.py                             # combo-math checks from the primer
```

The games are played by the engine in `engine/` (Rust), which is built automatically with `cargo` the first time
anything needs it (install Rust from https://rustup.rs). Python (`shigeki_sim/`) holds the card data, the command
line, the viewer and the tools; they all send their games to the engine.

Step-through viewer (opens a local web page):

```
python3 -m shigeki_sim.viz decklist.txt [variant.txt ...]   # then open http://localhost:8765
python3 -m shigeki_sim.viz decklist.txt --reload            # restarts itself when the code changes
```

* **New game** starts a random game. **Slow game** / **Fast game** keep generating games until one goes infinite on turn ≥ N
  (or never) / ≤ N. By default they try up to 5,000 games (Monte Carlo) or 50,000 (other pilots), so even
  turn-10 games (about 0.1%) turn up; **search up to N games** in the ⚙ options changes that. The seed is shown
  and saved in the URL, so a game can always be reloaded.
* Step through every play, mulligans included: ← → for steps, ↑ ↓ for turns, or click a play in the left column.
  Cards that changed zone in the current step are highlighted. Hover a card to see its rules text and its
  simulator type.
* **Card images** (toggle in the header): cards are shown as Scryfall images, with full-size images on hover.
  The server downloads each image the first time it's needed and caches it in `data/images/` (about 15 KB per
  thumbnail, 100 KB per full-size image). After that the viewer works offline. Uncheck the toggle for compact
  text chips.
* The **Combo check** panel shows why the solver can't combo yet: a missing untapper or Regrowth, or a loop
  that is short by N mana. It also shows the closest loop and where the haste equipment and Keeper are.

The same viewer also runs without a server, at https://auxermen.github.io/shigeki-solver/ (GitHub Pages). There,
the Rust engine is compiled to WebAssembly and plays the games in the browser, so a seed gives the same game as on
the command line. A Monte Carlo game takes well under a second, and **Slow game** uses every core. The site has
Monte Carlo mulligan values for max turns 12 only (calibrating them in a browser is too slow); other settings use
the rule mulligans and say so. A GitHub Action (`.github/workflows/pages.yml`) rebuilds the site on every push to
`master`. To build it yourself (needs `rustup target add wasm32-unknown-unknown`):

```
python3 tools/build_site.py              # every decklist*.txt -> site/
python3 -m http.server -d site 8000      # then open http://localhost:8000
```

Terminal tools:

```
python3 tools/replay.py SEED [--no-mc] [--diag TURN]   # print a viewer game step by step (same seed = same game)
python3 tools/slow_games.py [-n 4000] [--no-mc]         # find games that take 9+ turns and tally why
python3 tools/card_value.py decklist.txt [--pilot rule|plan|mc] [--with Forest]  # turns each card saves
```

Options: `--max-turns 12`, `--seed 1`, `--jobs N`, `--no-mulligan`, `--keeper-early`
(cast Keeper of Progenitus as plain ramp), `--hierarch-connect 1.0`.

The output gives the mean turn with a 95% confidence interval, the median, a per-turn histogram,
which combo lines were used, and how many mulligans were taken. When comparing lists it says
whether each difference is statistically significant. The same seed gives the same games.

## What a game is

* Solo goldfish: no opponents, no interaction. The game ends when an infinite mana loop can be **started this turn**.
* London mulligan with a free first mulligan. The rule pilot's keeps loosely follow the primer's hand advice: 2–5
  lands (Traverse and Analyze count as lands) and at least one 1-mana ramp piece for 7-card hands; any 2–5 lands
  at 6 cards; always keep at 5 (the engine's simplification, not the primer's). The Monte Carlo pilot judges every
  hand against the value of mulliganing again, with no limit (it keeps 96% of 4-card hands).
* You draw on turn 1 (multiplayer rules).
* All mana is floated at the start of main phase 1. There's no reason to hold mana up without opponents.

## How combos are found (`engine/src/solver.rs`)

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
  can be used once as rituals. With the land drop unused and no land in hand, a Regrowth in hand can return a land
  from the graveyard to play first.
* **Keeper ordering:** a Keeper cast from hand is assumed to go down before the Forests are tapped. Every Forest
  not needed to pay for it taps for double.
* **Command Zone Channeling (CZC, primer "Key Card Interactions"):** with haste equipment available, the first
  Channel can fetch only some of the loop's untappers (plus haste equipment / Keeper from the graveyard) and send
  Shigeki to the command zone. The untappers resolve, then Shigeki is recast with commander tax, equipped and
  returned to hand, and the normal loop starts. This wins when the board's mana is already tapped and the
  first untap has to come before the full Channel. The primer's example (8 Forests, Ring of Valkas, Keeper and
  Shigeki in hand, Early Harvest + True Ancestry in the graveyard, tax 2) is a test.
* **Setup Channel:** Channel Shigeki to get back a tutor or Keeper (plus a Regrowth and haste equipment if
  needed), then go off with Shigeki in the graveyard and Regrowth it back, or, with haste, send Shigeki to the
  command zone and recast it. For example: Channel for Celestial Reunion + Dryad's Revival + Skateboard,
  Reunion for Llanowar Druid, Revival Shigeki, loop.
* **Tutors:** Traverse (delirium), Analyze the Pollen (evidence) and Celestial Reunion (beholding two Elves
  puts the card onto the battlefield) are tried for Keeper or Druid if that would win this turn. Evidence for
  Analyze can exile anything: the combo check tries several sets, cheapest first (non-combo cards, then mills,
  regrowths, tutors / equipment, untappers, Keeper; keeping a Shigeki regrowth and an untapper if it can).

The first two loop iterations are played out with exact mana, so a combo is only counted when you can actually
pay for it, not just when the steady-state math works.

## Lookahead planner (on by default, `--no-plan` to turn off)

At the start of each main phase, and again after a Shigeki spin that reveals something useful, the pilot
lists setup plans of up to two moves:
- tutor for Keeper or Llanowar Druid (Celestial Reunion beholding two Druids/Elves puts it onto the battlefield)
- Regrowth a tutor, Keeper or haste equipment
- cast Keeper or haste equipment
- cast The Huntsman's Redemption (chapter II tutors Keeper or Druid next turn), ahead of ramp and the spin
- keep Shigeki in hand at end of turn

Each plan, including "no plan", is scored by playing out this turn and the next with the normal pilot over 48
samples of the unknown draws (`--plan-samples`). A win this turn scores 2 and a win next turn scores 1
(`--plan-horizon 2`, the default; 3 is slower and no better on average). A plan is used only if it beats "no plan"
by at least 2 points. (12 samples is 4x faster but about 0.02 turns worse: noisy scores let lucky plans win, e.g.
keeping Shigeki in hand instead of recasting it for next turn's spin.)

When the chosen plan tutors and a self-mill spell in hand leaves the plan exactly the same mana, the pilot casts the
mill first and plans again with what it showed (e.g. Mulch before committing Celestial Reunion). "The same mana"
matters: Keeper put onto the battlefield doubles the Forests whose mana is still unspent.

With the Monte Carlo pilot, a plan to keep Shigeki in hand is checked by rollouts to the end of the game (holding
gives up next turn's spin, whose payoff the 2-turn planner can't see).

Separately, before recasting Shigeki at end of turn, the pilot checks whether next turn's combo only works with
Shigeki still in hand (Channel needs it there), and if so it keeps it.

| Pilot | Mean turn (this list) | 10k games |
|---|---|---|
| `--no-mc --no-plan` | 6.45 | < 1 s |
| `--no-mc` (planner) | 6.03 | ~25 s |
| default (planner + Monte Carlo mulligans/choices) | **~5.81** | ~1 min |

(Times on 8 cores.)

Use `--no-mc --no-plan` for quick screening of many variants, and the default for final comparisons (5k games give about
±0.035 turns).

**`--keeper-combo-only`** (viewer: "Keeper only on combo turn"): Keeper of Progenitus may only enter the battlefield
on the turn you go infinite, as the primer advises at real tables. Tutors then fetch it to hand (Reunion doesn't
behold), and the planner never casts it early. On this list it costs about 0.1 turns (6.43 → 6.54).

## The pilot (`engine/src/game.rs`)

A fixed priority list, roughly following the primer's "Mana Curve" section: Sol Ring, then 1-drop ramp and land
auras, then cast Shigeki, then free Flare / big ramp, then spin Shigeki (activate + recast), then self-mill,
then haste equipment, then a land tutor if you're out of lands, then Regrowth a mill or ramp spell, then
Grapple / Say Its Name (cast as ordinary self-mill whenever there's spare mana), then Huntsman's Redemption,
then extra spins with haste. A land that reaches the hand after the land step (Satyr Wayfinder, Town Greeter, ...)
is played at once if the turn's land drop is unused. Far Wanderings without threshold waits until after this turn's
spin, whose mill may turn threshold on (its lands enter tapped, so nothing is lost). With haste equipment out and
mana to equip and spin a summoning-sick Shigeki but not to recast him, it equips and spins anyway: the mana would be
lost, and the combo starts from Shigeki in hand. A land aura cast after the mana is tapped only adds mana this turn if
the enchanted land's mana is still unspent; Arbor Elf, if its mana is unspent too, untaps the enchanted Forest instead
of a plain one, so a land aura that pays for itself right away is cast before anything else. Self-mill of any kind (mill spells and creatures, Shriekhorn, Grapple / Say Its Name, Molt Tender)
goes before the plays that don't depend on it (land drop, ramp, Joraga, Keeper, equipment, casting Shigeki) when
those plays then happen exactly the same, with the same mana: it shows more cards before anything is committed.
Leveling an untapped Joraga is free this turn (it taps for GG at once). Molt Tender taps for mana (exiling a spare graveyard card) only when that mana lets
the pilot do something more this turn or completes the combo; otherwise it mills at the end of the turn. It holds back mana for
Shigeki when that matters.

**The number measures this deck played by this pilot.** A strong human will be somewhat faster. See also the
Monte Carlo pilot below. Things neither pilot does: Early Harvest or Druid as rituals just to dig (the Monte Carlo pilot does cast an
untapper as a ritual to pay for a bigger Shigeki Channel, which can bring it back), sequencing that plans
turns ahead.

## Monte Carlo pilot (default; `--no-mc` to turn off, `engine/src/search.rs`)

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
  dig with spare mana, Grapple with the Past and Say Its Name included: they also return Shigeki; the rule pilot
  never does this, and the 2-turn planner can't see its payoff), the card to take from Midnight Tilling, Cache Grab, Something Worth
  Saving and Malevolent Rumble, Huntsman's Redemption chapter II, what Grapple with the Past and Say Its Name
  return, Regrowth-for-value targets, and the Traverse / Analyze target when out of lands.
* **Spare mana vs Shigeki:** the rule pilot keeps mana back to spin / recast Shigeki (with haste equipment on the battlefield: to
  cast, equip and spin it). Once per turn, as soon as
  that reserve changes the next play (a step is tried on a copy with and without it), the search picks: keep the
  mana for Shigeki, spend it (Shigeki gets what's left), or spend it and keep Shigeki in hand. Example: with
  Town Greeter in hand, casting it and keeping Shigeki in hand to Channel next turn can beat recasting Shigeki.
  Worth about 0.05 turns on this list (5.94 → 5.89 over the same 10,000 games).
* **Mulligans:** before the first game, each decklist gets a table of what a mulligan to each depth is worth
  (about 10 s the first time, then cached in `data/mulligan_tables.json` until the decklist, options or engine change). A hand is kept if its own rollouts beat the value of the next mulligan.
  After a keep at 6 or 5 cards, every distinct choice of bottom cards is played out from turn 1 and the best is
  bottomed. The rule table ranks Regrowth effects low, but they're often worth more than Shriekhorn or a second
  1-mana dork. Hand values for keep/mulligan still assume the rule table's bottoms, the same as the calibration.
* **Cost:** about 650 rollouts per game, so roughly 100x slower than the planner pilot: about a minute for 10k games
  on 8 cores.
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
* Autumn's Veil, Fog and Seedtime do nothing in this opponent-free goldfish. Archdruid's Charm uses its land or
  creature search; Evolution Charm uses its basic-land search or creature regrowth; Nature's Rhythm searches for a
  creature from hand, but its graveyard harmonize ability is not modeled. Creature-tutor choices are limited to
  the setup cards the pilot considers.
* Crop Rotation and Planar Engineering only sacrifice unenchanted lands; the pilot does not currently model which
  auras fall off a sacrificed land.
* Emerald Medallion reduces only the generic portion of green spell costs, including commander tax and X costs,
  not Channel, equip or other activated abilities. Heartbeat of Spring adds one mana per land tap, stacking
  additively with Keeper, not multiplying land-aura bonuses.
* Mesmeric Orb mills for actual untaps, including lands, mana creatures, artifacts, Arbor Elf and land-untap
  spells/abilities. Milling an empty library is harmless; trying to draw from it loses the game.
* Rofellos's Gift reveals other green cards still in hand (including Shigeki there) and returns up to that many
  enchantments, Shigeki from the graveyard first. The Gift itself and cards it returns cannot count toward that
  cast's reveal.
* Shang-Chi grants activation haste, not combat haste. Its mana can pay for Shigeki's activation/Channel or
  Joraga's level-up, never spells, equipment abilities or Pact upkeep.
* Shared Summons finds up to two differently named creatures. Summoner's Pact finds only green creatures and
  requires a separate 2GG payment per cast at the next upkeep, before drawing or playing a land. Unpaid Pacts and
  empty-library draws are losses, counted as turn `max_turns + 1`. With a Pact due, the pilot skips plays that
  would leave the next upkeep unpaid unless they win this turn; mana left over after the payment is lost.
* Win conversion isn't modelled. Infinite mana with this deck's loopers is treated as the win.
* Colorless mana is tracked for Sol Ring, Demolition Field, Boreal Druid and Eldrazi Spawn. "Any color" mana counts as green.
* About 0.1 turns is the smallest difference worth trusting at 20k games. Check the "significant" line.

## Adding / changing cards

1. Put the card in a decklist and run `python3 tools/fetch_oracle.py yourlist.txt`. This adds its cost and type
   from Scryfall to `data/oracle.json`.
2. If the card fits an existing template, add one line to `KINDS` in `shigeki_sim/cards.py`, e.g.
   ```python
   "Wildwood Rebirth": ("regrowth", {"target": "creature"}),
   "Cultivate":        ("fetch", {"n": 1, "tapped": True, "to_hand": 1}),
   "Boreal Druid":     ("dork", {"mana": 1, "colorless": True}),
   ```
   Templates: `dork`, `rock`, `land_aura`, `fetch`, `untapper`, `druid`, `keeper`, `regrowth`, `mill`,
   `shriekhorn`, `haste_equip`, `tutor`, `saga_tutor`, `cantrip`, `body`, `land`, `medallion`, `heartbeat`, `orb`,
   `shang_chi`, `gift`. Cards without an entry are "blank" (never cast), and the run prints a note listing them.
3. Cards that don't fit a template need code in `engine/src/game.rs` (and in `engine/src/solver.rs` if they affect
   combos), plus their kind in `engine/src/cards.rs`.
