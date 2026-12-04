"""Gymnasium-compatible RL environment for the Rust Urban Mobility & Transit Optimizer.

Automatically uses the compiled PyO3 extension (`urban_mobility_py`) when installed,
or falls back seamlessly to a deadlock-safe `urban-cli rl-server` stdio JSON-lines bridge.
Subclasses `gymnasium.Env` with `Box`/`Discrete` spaces automatically when Gymnasium is installed.
"""

from __future__ import annotations

import collections
import json
import os
import selectors
import shutil
import subprocess
import threading
import time
from pathlib import Path
from typing import Any, Optional, Sequence

OBS_DIM = 48
ACTION_DIM = 29

try:
    import gymnasium as _gym  # type: ignore
    import numpy as _np  # type: ignore

    _BaseEnv: Any = _gym.Env
    _HAS_GYMNASIUM = True
except ImportError:
    _gym = None
    _np = None
    _BaseEnv = object
    _HAS_GYMNASIUM = False


class _FallbackBox:
    def __init__(self, shape: tuple[int, ...]) -> None:
        self.shape = shape
        self.dtype = "float32"


class _FallbackDiscrete:
    def __init__(self, n: int) -> None:
        self.n = n


class UrbanTransitEnv(_BaseEnv):
    metadata = {"render_modes": []}

    def __init__(
        self,
        city_id: Optional[str] = None,
        population: int = 12_000,
        max_new_lines: int = 4,
        max_steps: int = 8,
        seed: int = 42,
        max_capex_m: Optional[float] = None,
        max_opex_m: Optional[float] = None,
        allowed_modes: Optional[Sequence[str]] = None,
        gamma: float = 1.0,
        cli_binary: Optional[str] = None,
        rpc_timeout_s: float = 60.0,
    ) -> None:
        if _HAS_GYMNASIUM:
            super().__init__()
        self.obs_dim = OBS_DIM
        self.action_dim = ACTION_DIM
        self._rpc_timeout_s = max(1.0, float(rpc_timeout_s))
        self._py_env: Any = None
        self._proc: Optional[subprocess.Popen[str]] = None
        self._stderr_lines: collections.deque[str] = collections.deque(maxlen=64)
        self._stderr_thread: Optional[threading.Thread] = None

        # Prefer native PyO3 module if installed via `maturin develop --release`
        try:
            import urban_mobility_py  # type: ignore

            self._py_env = urban_mobility_py.PyTransitEnv(
                city_id=city_id,
                population=population,
                max_new_lines=max_new_lines,
                max_steps=max_steps,
                seed=seed,
                max_capex_m=max_capex_m,
                max_opex_m=max_opex_m,
                allowed_modes=list(allowed_modes) if allowed_modes is not None else None,
                gamma=gamma,
            )
            self.obs_dim = int(self._py_env.obs_dim)
            self.action_dim = int(self._py_env.action_dim)
            self._init_spaces()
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
            "--gamma",
            str(gamma),
            "--seed",
            str(seed),
        ]
        if city_id:
            cmd.extend(["--id", city_id])
        if max_capex_m is not None:
            cmd.extend(["--max-capex-m", str(max_capex_m)])
        if max_opex_m is not None:
            cmd.extend(["--max-opex-m", str(max_opex_m)])
        if allowed_modes:
            cmd.extend(["--allowed-modes", ",".join(allowed_modes)])

        self._proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        # Drain stderr continuously on a daemon thread so the pipe can NEVER fill and deadlock!
        self._stderr_thread = threading.Thread(
            target=self._drain_stderr,
            args=(self._proc.stderr,),
            daemon=True,
        )
        self._stderr_thread.start()
        self._init_spaces()

    def _init_spaces(self) -> None:
        if _HAS_GYMNASIUM and _gym is not None and _np is not None:
            self.observation_space = _gym.spaces.Box(
                low=-_np.inf,
                high=_np.inf,
                shape=(self.obs_dim,),
                dtype=_np.float32,
            )
            self.action_space = _gym.spaces.Discrete(self.action_dim)
        else:
            self.observation_space = _FallbackBox((self.obs_dim,))
            self.action_space = _FallbackDiscrete(self.action_dim)

    def _drain_stderr(self, pipe: Any) -> None:
        if pipe is None:
            return
        try:
            for line in pipe:
                self._stderr_lines.append(line.rstrip("\n"))
        except Exception:
            pass

    def _stderr_tail(self) -> str:
        return "\n".join(self._stderr_lines).strip()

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

        deadline = time.monotonic() + self._rpc_timeout_s
        sel = selectors.DefaultSelector()
        try:
            sel.register(self._proc.stdout, selectors.EVENT_READ)
            rem = max(0.0, deadline - time.monotonic())
            events = sel.select(timeout=rem)
            if not events:
                raise TimeoutError(
                    f"urban-cli rl-server timed out after {self._rpc_timeout_s:.1f}s "
                    f"(stderr: {self._stderr_tail()})"
                )
        finally:
            sel.close()

        line = self._proc.stdout.readline()
        if not line:
            raise RuntimeError(
                f"urban-cli rl-server exited unexpectedly: {self._stderr_tail()}"
            )
        resp = json.loads(line)
        if isinstance(resp, dict) and "error" in resp:
            raise RuntimeError(f"urban-cli rl-server error: {resp['error']}")
        return resp

    def _format_obs(self, obs: list[float]) -> Any:
        if _HAS_GYMNASIUM and _np is not None:
            return _np.asarray(obs, dtype=_np.float32)
        return obs

    def reset(
        self,
        *,
        seed: Optional[int] = None,
        options: Optional[dict[str, Any]] = None,
    ) -> tuple[Any, dict[str, Any]]:
        if _HAS_GYMNASIUM:
            super().reset(seed=seed)
        _ = options
        if self._py_env is not None:
            obs, info = self._py_env.reset(seed=seed)
            return self._format_obs(obs), info
        resp = self._rpc({"cmd": "reset"})
        if "obs_dim" in resp and "action_dim" in resp:
            new_obs = int(resp["obs_dim"])
            new_act = int(resp["action_dim"])
            if new_obs != self.obs_dim or new_act != self.action_dim:
                self.obs_dim = new_obs
                self.action_dim = new_act
                self._init_spaces()
        return self._format_obs(resp["obs"]), {
            "action_mask": resp["action_mask"],
            "baseline_score": resp["baseline_score"],
        }

    def step(self, action: int) -> tuple[Any, float, bool, bool, dict[str, Any]]:
        act_int = int(action)
        if self._py_env is not None:
            obs, rew, term, trunc, info = self._py_env.step(act_int)
            return self._format_obs(obs), float(rew), bool(term), bool(trunc), info
        resp = self._rpc({"cmd": "step", "action": act_int})
        info = {
            "action_mask": resp["action_mask"],
            "score": resp["score"],
            "is_feasible": resp["is_feasible"],
            "within_budget": resp["within_budget"],
            "transit_share_pct": resp["transit_share_pct"],
            "avg_travel_time_min": resp["avg_travel_time_min"],
            "capex_total_m": resp["capex_total_m"],
            "npv_net_cost_m": resp["npv_net_cost_m"],
        }
        return (
            self._format_obs(resp["obs"]),
            float(resp["reward"]),
            bool(resp["terminated"]),
            bool(resp["truncated"]),
            info,
        )

    def close(self) -> None:
        proc = self._proc
        self._proc = None
        if proc is not None:
            try:
                if proc.stdin and not proc.stdin.closed:
                    proc.stdin.write(json.dumps({"cmd": "close"}) + "\n")
                    proc.stdin.flush()
                    proc.stdin.close()
                proc.wait(timeout=3.0)
            except Exception:
                try:
                    proc.kill()
                    proc.wait(timeout=3.0)
                except Exception:
                    pass
            finally:
                for stream in (proc.stdout, proc.stderr):
                    if stream and not stream.closed:
                        try:
                            stream.close()
                        except Exception:
                            pass

    def __del__(self) -> None:
        try:
            self.close()
        except Exception:
            pass

    def __enter__(self) -> "UrbanTransitEnv":
        return self

    def __exit__(self, *_: Any) -> None:
        self.close()
