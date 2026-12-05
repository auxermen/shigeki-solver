# Developer notes (for Claude sessions)

Goldfish simulator for the Shigeki, Jukai Visionary EDH deck in `decklist.txt` (plan: `primer.txt`). Goal: the
average turn the deck makes infinite mana, so decklists can be compared. User-facing docs: `README.md`.

## Layout
The engine is Rust (`engine/`); Python (`shigeki_sim/`) is the card data, CLI, viewer server and tools, and talks to
the engine through `shigeki_sim/engine.py` (JSON over stdin/stdout; it runs `cargo build --release` itself when
`engine/src` is newer than the binary). cargo isn't on the bash PATH: run it via PowerShell with
`$env:USERPROFILE\.cargo\bin` added. (A Python reference engine existed until 2026-12-03 and was removed; the
Rust one was checked game-for-game against it, viewer snapshots included.)
- `shigeki_sim/cards.py`: card kinds (`KINDS` name -> kind + params), `load_decklist`. New card? Add it to `KINDS`
  (or `KNOWN_BLANK`) and run `python3 tools/fetch_oracle.py decklist.txt` for its oracle data and image URLs. A new
  kind also needs `engine/src/cards.rs`.
- `engine/src/solver.rs`: `find_combo` (is an infinite loop startable right now?). Exact; cached on `state_hash`.
  `find_combo_diag` gives the blocker / closest loop (viewer snapshots).
- `engine/src/game.rs`: the pilot. `main_loop` is a priority list of `a_*` actions; `check()` runs the solver plus
  tutor / setup-Channel / Molt Tender what-ifs; the lookahead planner is `plan_moves`/`maybe_plan`;
  `decide()` is a Monte Carlo decision point; `snapshot()` is the viewer's state per log line; `run_position`
  builds hand-made positions for the tests.
- `engine/src/search.rs`: Monte Carlo (determinized rollouts, common random numbers, pruning) and the mulligan
  calibration; no mulligan limit (`MAX_DEPTH` 8 = 0 cards; 4 cards before, neutral: 96% of 4-card hands are kept,
  0.1% of games go lower; the rule pilot still always keeps 5). `shigeki_sim/mulligan.py` caches the table on disk (`data/mulligan_tables.json`).
- `engine/src/lib.rs`: the tasks (`sim`, `trace` [+snapshots], `traces`, `calibrate`, `position`) in `handle`;
  `main.rs` is the stdin/stdout wrapper. `lib.rs`'s `mod wasm` is the WebAssembly interface (alloc / run /
  out_ptr, no wasm-bindgen) for the static site: `tools/build_site.py` -> `site/` (viz.html with
  `window.STATIC_SITE`, `shigeki_sim/viz_worker.js`, engine.wasm, site.json with the decks and mulligan tables);
  `.github/workflows/pages.yml` publishes it on every push to master. `handle` clears the solver / what-if caches
  (one wasm instance serves many requests and decks; card ids would collide). The wasm build was checked
  game-for-game against native (rule, planner, MC, snapshots).
- `engine/src/rng.rs` emulates CPython's MT19937/`shuffle`, and search.rs CPython's Neumaier float `sum()`: no longer
  needed for parity, but changing them changes every seed's game (the user's reported seeds would stop matching).
- `shigeki_sim/viz.py` + `viz.html`: step-through viewer. The user runs `python3 -m shigeki_sim.viz decklist.txt
  --reload` (auto-restart on .py changes; the engine rebuilds itself on the next request) and views it on a phone
  through a cloudflared tunnel to port 8765.
- Speed work on the Rust engine: `python3 tools/profile_engine.py mc 150` (probes `crate::prof!(i)`, self time per
  probe; no sampling profiler is installed). Cache keys are 128-bit hashes (`H128`, `state_hash`). Tried and
  reverted: a pool-monotone failure cache (correct, but slower than re-solving).
- Measured and reverted: a Monte Carlo recast-vs-hold-Shigeki decision (neutral, +20% rollouts) and dropping the
  planner's hold move (planner pilot 0.03 worse). 48 planner samples instead of 12 did help (both pilots).
- Mill before a planned tutor (`mill_before_tutor`): only when the plan keeps exactly the same mana after the mill.
  Without that check it lost Keeper's doubling of unspent Forests (+0.003 turns over 60k paired games); with it,
  neutral (421 games faster, 414 slower). Paired games differ mostly by luck: the tutor's shuffle changes what's milled.
- Mill first (`mill_first`, every main-loop step): if the next plays are `PLAIN_ACTS` followed by a mill
  (`MILL_ACTS`: mill spells/creatures, Shriekhorn, Grapple, Molt Tender), mill now when a copy playing the usual
  order (combo checks included) and a copy with an empty library playing the mill then the same plays end with the
  same mana. Paired: rule 23 faster / 4 slower, planner 52 / 32, MC 10k 118 / 77.
- The planner can cast The Huntsman's Redemption (`MoveFn::Cast`, saga tutor; only the rule action at priority 14
  existed, after ramp and the spin had spent the mana; user's seed 197805059: chapter II -> Keeper, a sure turn 4).
  Planner 6.096 -> 6.079, MC 5.838 -> 5.832 (2000) and 5.853 -> 5.846 (10k).
- Land drop unused and no land in hand: `land_regrow_check` (in `check()`) tries a regrowth on a graveyard land, plays
  it, and solves (user's seed 998805484: Recollect a Forest, Keeper + Early Harvest frankenstein, turn 5 -> 4). Keeper
  from hand is cast before the regrowth, so `whatif_pool_g` counts the regrowth's Forest mana as doubled.
  Rule 6.476 -> 6.470, planner 6.079 -> 6.073, MC 5.832 -> 5.813 (2000), 5.846 -> 5.843 (10k).
- Mill regrowths (Grapple, Say Its Name) are Channel-for-value diggers too, can return Shigeki from the graveyard
  (`a_grapple`; default when Shigeki is there), and mill when they regrow Shigeki (`a_regrow_shigeki`). User's seed
  189273459: X=2 for Skateboard + Say Its Name. Planner 6.073 -> 6.065, MC 5.813 -> 5.804, 5.843 -> 5.837 (10k).
- Haste equipment on the battlefield: the Shigeki reserve covers cast + equip + spin from hand / command zone, and
  equip + spin for a summoning-sick Shigeki (`reserve()`), so mills don't take the spin's mana (user's seed
  826948396, turn 3: Town Greeter had left too little to equip Ring of Valkas and spin). Paired: rule 474 faster /
  416 slower (20k), planner 161 / 141, MC 106 / 95 (2000) and 470 / 490 (10k: neutral).
- Analyze the Pollen's evidence (`evidence_sets`): minimal sets of graveyard cards with mana value >= 8, cheapest
  first by what they do (non-combo 0, mill 1, regrowth 2, tutor / equipment 3, untapper / Druid 4, Keeper 5; +100
  for the last Shigeki regrowth or last untapper). Nothing is off limits; `tutor_whatif` tries up to 12 sets.
  User's seed 295333575 (exile Elk + Season of Renewal, Keeper, turn 6 -> 5). Only non-combo cards before: rule
  6.462 -> 6.453, planner 6.063 -> 6.039, MC 5.795 -> 5.765 (2000), 5.837 -> 5.807 (10k).
- The planner's "keep Shigeki in hand" goes to Monte Carlo when it is on (`maybe_plan`; the planner's choice is the
  default): holding gives up next turn's spin, whose payoff is past the 2-turn horizon (user's seed 280176800, held
  with no haste piece: turn 10 -> 6). Paired MC: 78 faster / 43 slower (2000), 352 / 223 (10k), -0.016 turns.
  Asking MC at *every* recast was neutral; asking only when the planner wants to hold is not.
- Keeper setup (`a_setup_keeper`: cast Keeper, or tutor it onto the battlefield) in the real game too, not just in
  rollouts / planner samples (user's seed 571833549: never infinite -> turn 6). Paired: rule 130 faster / 17
  slower (10k), planner 92 / 7, MC 19 / 2 (2000). Rule 6.453 -> 6.444, planner 6.039 -> 6.030, MC 5.765 -> 5.758.
- Channel for value (`channel_value_sets`): options are the setup pieces plus the mills castable this turn, and
  also as many mills as the Channel itself pays for (cast next turn; user's seed 90655451: X=2 for Rumble +
  Something Worth Saving, turn 10 -> 8). Mills are ordered by net cost (Malevolent Rumble's Spawn pays 1 back).
  An untapper is a piece too, sets come once per distinct tutor in the graveyard (Traverse vs Analyze the Pollen),
  and with MC an untapper in hand may first be cast as a ritual (`m_ritual`) to pay for a bigger Channel (user's
  seed 155695408: Early Harvest, then X=3 for Grapple, Traverse, Early Harvest; turn 6 -> 5). Paired: planner
  79 faster / 44 slower, MC 40 / 10 (2000) and 166 / 64 (10k), about -0.013 turns.
  Before the Channel decision a mill spell in hand goes first if every choice still works as well after it (paid
  for, as many of its returned spells cast this turn; seed 754050045: Rumble before Channel). MC 67 / 37 (10k).
- `tools/replay.py SEED [--no-mc] [--diag TURN]`: replay a viewer game in the terminal. Use it to reproduce the
  user's screenshots (seed is shown in the viewer; default checkboxes = Monte Carlo + planner + mulligans).
- `tools/slow_games.py`: find slow games and classify the blocker at the start of each turn.
- `tools/card_value.py`: each card's worth: one copy replaced by a blank (or `--with Forest`) at the same deck
  position, same seeds (identical shuffles), paired difference per card. Goldfish-blank cards come out ~+0.001.
- Added support for Emerald Medallion (green-spell generic discounts), Heartbeat of Spring (additive land-tap mana),
  Mesmeric Orb (actual untaps), Rofellos's Gift (reveal other green cards, return enchantments), Shang-Chi
  (activation haste and restricted `pool_a`), Shared Summons (two differently named creatures), and Summoner's Pact
  (`pact_due`, mandatory upkeep payment / loss). `pool_a` only pays creature-source abilities, never spells, equip
  or Pact upkeep; empty-library draws lose. Monte Carlo can hold the four support permanents rather than cast them.
  With a Pact due, each main-loop play is tried on a copy first (`guarded_play`) and skipped unless it wins now or
  next upkeep can still pay (`pact_safe`; seed 7001015 on a test deck: Molt Tender exiled the last spare card for
  Honored Hierarch, then 3 Forests couldn't pay 2GG). Mana left after the upkeep payment empties (and its ledger
  taps can't wait for later plays); Arbor Elf untaps a tapped Forest there. Rofellos's Gift returns Shigeki from
  the graveyard first.
  Autumn's Veil, Fog and Seedtime remain intentionally blank.
- Lightning Greaves (`haste_equip`, equip 0). cards.rs rejects 0-valued params (Python truthiness parity) except
  `equip`; a 0 equip used to panic the engine.
- Suspend (Search for Tomorrow) before a 1-mana land aura in `a_ramp1` when the land drop is used and a land waits in
  hand, unless a mana creature is also a candidate: the suspended land comes a turn sooner and the aura cast next
  turn pays for itself (user's seed 258080630). Rule -0.0014 +- 0.0006 turns (200k paired, 884 faster / 671 slower),
  planner -0.0010 +- 0.0014 (40k), MC 5.771 -> 5.767. Suspend first in every case, dorks included, was +0.01 worse.

## Checking a change
- Tests: `python3 tests/test_solver.py` (pytest isn't installed). Add the user's worked lines as tests (`Pos` /
  `state()` build a position; ops: find_combo, check, tutor_whatif, setup_channel_whatif, can_behold, cast_land_aura,
  main_loop, float_all, set).
- Baselines (same seeds every time, so differences are paired):

  | command | current mean turn |
  |---|---|
  | `python3 -m shigeki_sim decklist.txt -n 10000 --seed 1 --no-mc --no-plan` (< 1 s) | 6.447 |
  | `python3 -m shigeki_sim decklist.txt -n 10000 --seed 1 --no-mc` (~25 s) | 6.034 |
  | `python3 -m shigeki_sim decklist.txt -n 2000 --seed 11` (Monte Carlo, ~10 s + calibration) | 5.767 |

  Update this table and README's table when they move.
- Speed-ups must not change any game: compare per-game results (turn, line) for a few thousand seeds before and
  after (`engine.simulate` on a list of seeds). Every speed-up so far that wasn't exact had a real bug (see pitfalls).
- Paired A/B of a rule: put it behind a temporary env var check, run `engine.simulate` both ways on the same seeds
  and count games faster / slower (remove the switch afterwards).
- After a change, replay the user's reported seed with `tools/replay.py` and say what the game does now.

## Pitfalls hit so far
- All lands are tapped up front ("tap everything"). Plays that pay off only if a land is tapped *after* them (a
  land aura on it, Arbor Elf untapping it after the aura, Keeper doubling Forests tapped after it enters) go
  through the turn's `Ledger` (game.rs): every land tap with its output, and per such play the pool left after
  paying for it. A tap can move after a play only if every play it moves past can spare its mana (in total and in
  green). Each play used to check only its own land against the pool, so two plays could count the same mana as
  unspent: seeds 183038531 (one Forest paid for Utopia Sprawl, Wild Growth and Llanowar Elves), 774206554 (Arbor
  Elf), 630369719 (Wild Growth then Overgrowth both "tapped after": 3 green where 1 is right; Keeper "+4" for the
  Forests that paid for Celestial Reunion). Keeper's credit = Forest taps that can wait, cheapest first
  (`keeper_enters`; the solver's what-ifs use `keeper_credit`). What-if snapshots keep only the ledger's lengths
  (a what-if may add taps, never change them; `mods` guards it). Ledger in place: planner 6.032 -> 6.034,
  MC 5.769 -> 5.771, ~4% slower (a full ledger copy per what-if snapshot cost 10%).
- Lands that enter tapped (Shigeki's spin, Far Wanderings, Flare of Cultivation) used to enter *untapped*
  (`add_land` ignored its flag), and a later `float_all` (land-regrowth check) tapped them for mana: user's seed
  517463744 cast Early Harvest with 2 green, turn 3 -> 4. They are now tapped, with no ledger tap (no aura mana
  on them that turn). Rule 6.444 -> 6.447, planner 6.030 -> 6.032, MC 5.758 -> 5.769 (2000).
  So a land aura that pays for itself at once goes before any other spending (`aura_first`; seed 63394034:
  Rift Sower suspended first left too little plain mana to keep Arbor Elf for the Overgrowth Forest). Rarely
  matters (17 of 10k MC games), neutral on the baselines. `mill_first` also pulls a land aura forward when that
  adds mana.
- `decklist.txt` has CRLF line endings (sed edits of variants break).
- Caches (`CACHE` in solver, `WHATIF_NONE` in game) must key on *everything* the result depends on (floating
  colorless vs Spawns, the whole graveyard when delirium/Traverse matter, library contents for tutors).
- `clone_game()` gives the copy its own RNG; copies must never consume the real game's random stream.
- Mulligan calibration runs with `planning = False` (same pilot as the playouts); otherwise it is 100x slower and
  biased. Calibration decides and values each hand on separate rollouts (no max-of-noisy-estimates bias).
- Mana reserve for Shigeki must keep *green* (`leaves_reserve`), not just a mana count.
- Monte Carlo playouts use the rule pilot (no planner, no Channel-for-value), so MC can only see what that pilot can
  play out. The 2-turn planner can't see slow payoffs (engines); those decisions belong in `decide()`.
- Changing code while the viewer calibrates used to orphan pool workers holding the port; `--reload` now kills the
  whole process group.
- Probes must play like the game they copy. `clone_game` turns `planning` off; the rollout pilot's Keeper setup
  used to key on that, so Molt Tender's mana probe saw Keeper cast where the real game never casts it. A
  `setup_keeper` flag then kept the setup (`a_setup_keeper`) to rollouts, planner samples and calibration, which
  let the planner pick plans whose payoff was a play the real game never makes (user's seed 571833549: "hold
  Shigeki" scored 48/48 because every sample then tutored Keeper with Celestial Reunion beholding Shigeki + Elves;
  the real game held Shigeki for 7 turns and never went infinite). The flag is gone: every game does the setup.
- Joraga's level-up is free when it can tap at once; the reserve check missed the GG back (fixed 2026-12-03:
  -0.044 turns for both non-MC pilots).
- Shang-Chi's `pool_a` pays abilities only: check a spell (Shigeki's recast) with `can_pay(shigeki_gen(), 1)`,
  never `can_pay_ability`, and keep the spin thresholds at their full cost (equip + spin + recast). PR #1 had
  them 1-2 mana low (rule 6.447 -> 6.473 on a deck without any of its cards) and crashed with Shang-Chi. Pay an
  ability before a generic cost in the same play: `pay()` spends green before Spawns.
- The solver's fixed order of setup payments can hide a line: a Llanowar Druid on the battlefield must untap the
  Forests right after Keeper, before equipment from hand and Shigeki (user's seed 924420813). `prefix_ok` mirrors
  that order and must change with it.

## The user's preferences
- Wants the genuinely best play, measured. Don't add "sensible-looking" heuristics or tie-breaks that cost turns
  (a "close mulligan -> rules decide" tie-break was rejected and reverted). Measure every change on the baselines.
- Hierarch connects 100% of the time (goldfish). No opponents / interaction.
- Reports misplays as viewer screenshots; explain the cause, fix the engine generally, and report the seed's new
  result plus the baseline change.

## Open ideas (not done)
- Turn patterns Monte Carlo keeps overriding into rules for the base pilot (improves `--no-mc` and MC playouts).
- Search more decisions: what to spend spare mana on (dig vs ramp; reserve-vs-spend and hold-Shigeki are done:
  `maybe_spend_reserve`; haste spin without recast measured better as a rule than as a search), fetch target,
  Molt Tender exile choice, cleanup discards.
- A perfect-information "ceiling" run didn't work: it still uses the rule pilot in playouts and compares an exact
  keep value against an averaged mulligan value. A real ceiling needs deep search.
- Remaining slow games (turn 9+, ~1.3%) are mostly deck-limited: no untapper found, or Llanowar Druid without any
  of the 5 haste equipment.
