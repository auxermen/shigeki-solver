# Developer notes (for Claude sessions)

Goldfish simulator for the Shigeki, Jukai Visionary EDH deck in `decklist.txt` (plan: `primer.txt`). Goal: the
average turn the deck makes infinite mana, so decklists can be compared. User-facing docs: `README.md`.

## Layout
- `shigeki_sim/cards.py`: card kinds (`KINDS` name -> kind + params), `load_decklist`. New card? Add it to `KINDS`
  (or `KNOWN_BLANK`) and run `python3 tools/fetch_oracle.py decklist.txt` for its oracle data and image URLs.
- `shigeki_sim/solver.py`: `find_combo` (is an infinite loop startable right now?). Exact; cached on `_state_key`.
- `shigeki_sim/game.py`: the pilot. `main_loop` is a priority list of `a_*` actions; `check()` runs the solver plus
  tutor / setup-Channel / Molt Tender what-ifs; the lookahead planner is `plan_moves`/`maybe_plan`;
  `decide()` is a Monte Carlo decision point.
- `shigeki_sim/search.py`: Monte Carlo (determinized rollouts, common random numbers, pruning) and the mulligan
  value table (`calibrate`, cached on disk by `calibrate_cached` in `data/mulligan_tables.json`).
- `shigeki_sim/viz.py` + `viz.html`: step-through viewer. The user runs `python3 -m shigeki_sim.viz decklist.txt
  --reload` (auto-restart on code changes) and views it on a phone through a cloudflared tunnel to port 8765.
- `tools/replay.py SEED [--no-mc] [--diag TURN]`: replay a viewer game in the terminal. Use it to reproduce the
  user's screenshots (seed is shown in the viewer; default checkboxes = Monte Carlo + planner + mulligans).
- `tools/slow_games.py`: find slow games and classify the blocker at the start of each turn.

## Checking a change
- Tests: `python3 tests/test_solver.py` (pytest isn't installed). Add the user's worked lines as tests.
- Baselines (same seeds every time, so differences are paired):

  | command | current mean turn |
  |---|---|
  | `python3 -m shigeki_sim decklist.txt -n 10000 --seed 1 --no-mc --no-plan` (~5 s) | 6.569 |
  | `python3 -m shigeki_sim decklist.txt -n 10000 --seed 1 --no-mc` (~1.5 min) | 6.205 |
  | `python3 -m shigeki_sim decklist.txt -n 2000 --seed 11` (Monte Carlo, ~1.7 min) | 5.989 |

  Update this table and README's table when they move.
- Speed-ups must not change any game: compare per-game results (turn, line) for a few thousand seeds before and
  after. Every speed-up so far that wasn't exact had a real bug (see pitfalls).
- After a change, replay the user's reported seed with `tools/replay.py` and say what the game does now.

## Pitfalls hit so far
- `decklist.txt` has CRLF line endings (sed edits of variants break).
- Caches (`_CACHE` in solver, `_WHATIF_NONE` in game) must key on *everything* the result depends on (floating
  colorless vs Spawns, the whole graveyard when delirium/Traverse matter, library contents for tutors).
- `Game.clone()` gives the copy its own RNG; copies must never consume the real game's random stream.
- Mulligan calibration runs with `planning = False` (same pilot as the playouts); otherwise it is 100x slower and
  biased. Calibration decides and values each hand on separate rollouts (no max-of-noisy-estimates bias).
- Mana reserve for Shigeki must keep *green* (`leaves_reserve`), not just a mana count.
- Monte Carlo playouts use the rule pilot (no planner, no Channel-for-value), so MC can only see what that pilot can
  play out. The 2-turn planner can't see slow payoffs (engines); those decisions belong in `decide()`.
- Changing code while the viewer calibrates used to orphan pool workers holding the port; `--reload` now kills the
  whole process group.

## The user's preferences
- Wants the genuinely best play, measured. Don't add "sensible-looking" heuristics or tie-breaks that cost turns
  (a "close mulligan -> rules decide" tie-break was rejected and reverted). Measure every change on the baselines.
- Hierarch connects 100% of the time (goldfish). No opponents / interaction.
- Reports misplays as viewer screenshots; explain the cause, fix the engine generally, and report the seed's new
  result plus the baseline change.

## Open ideas (not done)
- Turn patterns Monte Carlo keeps overriding into rules for the base pilot (improves `--no-mc` and MC playouts).
- Search more decisions: spare-mana use (dig vs ramp vs hold), spin vs hold, fetch target, mulligan bottoms,
  Molt Tender exile choice, cleanup discards.
- A perfect-information "ceiling" run didn't work: it still uses the rule pilot in playouts and compares an exact
  keep value against an averaged mulligan value. A real ceiling needs deep search (a reason to port to Rust).
- Remaining slow games (turn 9+, ~1.3%) are mostly deck-limited: no untapper found, or Llanowar Druid without any
  of the 5 haste equipment.
