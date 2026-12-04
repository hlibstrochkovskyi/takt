"""Gymnasium-compatible RL environment for the Rust Urban Mobility & Transit Optimizer.

Automatically uses the compiled PyO3 extension (`urban_mobility_py`) when installed,
or falls back seamlessly to a persistent `urban-cli rl-server` stdio bridge.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path
from typing import Any, Optional

OBS_DIM = 48
ACTION_DIM = 29


class UrbanTransitEnv:
    def __init__(
        self,
        city_id: Optional[str] = None,
        population: int = 12_000,
        max_new_lines: int = 4,
        max_steps: int = 8,
        seed: int = 42,
        cli_binary: Optional[str] = None,
    ) -> None:
        self.obs_dim = OBS_DIM
        self.action_dim = ACTION_DIM
        self._py_env: Any = None
        self._proc: Optional[subprocess.Popen[str]] = None

        # Prefer native PyO3 module if installed via `maturin develop --release`
        try:
            import urban_mobility_py  # type: ignore

            self._py_env = urban_mobility_py.PyTransitEnv(
                city_id=city_id,
                population=population,
                max_new_lines=max_new_lines,
                max_steps=max_steps,
                seed=seed,
            )
            self.obs_dim = int(self._py_env.obs_dim)
            self.action_dim = int(self._py_env.action_dim)
            return
        except ImportError:
            pass

        bin_path = self._resolve_cli_binary(cli_binary)
        cmd = [
            bin_path,
            "rl-server",
            "--population",
            str(population),
            "--max-new-lines",
            str(max_new_lines),
            "--max-steps",
            str(max_steps),
            "--seed",
            str(seed),
        ]
        if city_id:
            cmd.extend(["--id", city_id])

        self._proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )

    @staticmethod
    def _resolve_cli_binary(explicit: Optional[str]) -> str:
        if explicit:
            return explicit
        repo_root = Path(__file__).resolve().parents[2]
        for rel in ("target/release/urban-cli", "target/debug/urban-cli"):
            candidate = repo_root / rel
            if candidate.exists() and os.access(candidate, os.X_OK):
                return str(candidate)
        found = shutil.which("urban-cli")
        if found:
            return found
        raise FileNotFoundError(
            "Could not find `urban-cli`. Build it with `cargo build -p urban-cli --release` "
            "or install native PyO3 bindings via `maturin develop --release`."
        )

    def _rpc(self, payload: dict[str, Any]) -> dict[str, Any]:
        if self._proc is None or self._proc.stdin is None or self._proc.stdout is None:
            raise RuntimeError("UrbanTransitEnv subprocess is closed")
        self._proc.stdin.write(json.dumps(payload) + "\n")
        self._proc.stdin.flush()
        line = self._proc.stdout.readline()
        if not line:
            err = self._proc.stderr.read() if self._proc.stderr else ""
            raise RuntimeError(f"urban-cli rl-server exited unexpectedly: {err.strip()}")
        return json.loads(line)

    def reset(self) -> tuple[list[float], dict[str, Any]]:
        if self._py_env is not None:
            return self._py_env.reset()
        resp = self._rpc({"cmd": "reset"})
        return resp["obs"], {
            "action_mask": resp["action_mask"],
            "baseline_score": resp["baseline_score"],
        }

    def step(self, action: int) -> tuple[list[float], float, bool, bool, dict[str, Any]]:
        if self._py_env is not None:
            return self._py_env.step(int(action))
        resp = self._rpc({"cmd": "step", "action": int(action)})
        info = {
            "action_mask": resp["action_mask"],
            "score": resp["score"],
            "is_feasible": resp["is_feasible"],
            "within_budget": resp["within_budget"],
            "transit_share_pct": resp["metrics"]["transit_share_pct"],
            "avg_travel_time_min": resp["metrics"]["avg_travel_time_min"],
            "capex_total_m": resp["economics"]["capex_total_m"],
            "npv_net_cost_m": resp["economics"]["npv_net_cost_m"],
        }
        return (
            resp["obs"],
            float(resp["reward"]),
            bool(resp["terminated"]),
            bool(resp["truncated"]),
            info,
        )

    def close(self) -> None:
        if self._proc is not None:
            try:
                if self._proc.stdin:
                    self._proc.stdin.write(json.dumps({"cmd": "close"}) + "\n")
                    self._proc.stdin.flush()
                self._proc.wait(timeout=3.0)
            except Exception:
                self._proc.kill()
            finally:
                self._proc = None

    def __enter__(self) -> "UrbanTransitEnv":
        return self

    def __exit__(self, *_: Any) -> None:
        self.close()
