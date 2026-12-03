"""Options for a simulation run (sent to the Rust engine; see engine/src/game.rs Opts)."""
from __future__ import annotations

from dataclasses import dataclass


@dataclass
class Opts:
    max_turns: int = 12
    draw_first_turn: bool = True        # multiplayer commander: nobody skips the first draw
    hierarch_connect: float = 1.0       # chance each Honored Hierarch attack connects (retried every turn until renowned)
    keeper_early: bool = False          # cast Keeper of Progenitus as plain ramp
    mulligan: bool = True
    mc: bool = False                    # Monte Carlo decisions (engine/src/search.rs)
    mc_rollouts: int = 64               # max rollouts per option
    mc_mulligan: bool = True            # with mc: also decide mulligans by rollouts
    plan: bool = True                   # one-turn-ahead setup planner (Game::maybe_plan)
    plan_samples: int = 48              # sampled draws per plan (12 is 4x faster for the planner pilot, ~0.02 turns worse)
    plan_horizon: int = 2               # plans are scored by "infinite within this many turns" (incl. this one)
    keeper_combo_only: bool = False     # Keeper may only enter the battlefield on the turn we go infinite
    mull_pilot: int = 0                 # mulligan rollouts' pilot: 0 rule, 1 planner, 2 planner + Monte Carlo
    mull_table: dict | None = None      # expected turn after mulliganing to depth n (mulligan.calibrate_cached)
