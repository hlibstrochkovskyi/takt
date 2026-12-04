"""Zero-dependency masked policy-gradient (REINFORCE + baseline) trainer for UrbanTransitEnv.

Trains a 2-layer MLP policy (48 -> 32 -> 29) directly against the Rust Fast BPR+RAPTOR
environment and exports valid `.onnx` and `.json` policy files for Hybrid RL + ALNS optimization.

Usage:
    python3 python/urban_rl/train_policy.py --episodes 25 --out-onnx policy.onnx --out-json policy.json
"""

from __future__ import annotations

import argparse
import math
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from urban_rl.env import ACTION_DIM, OBS_DIM, UrbanTransitEnv
from urban_rl.onnx_export import export_mlp_to_json, export_mlp_to_onnx


class SimpleMlpPolicy:
    def __init__(self, in_dim: int, hidden_dim: int, out_dim: int, seed: int = 42) -> None:
        rng = random.Random(seed)
        self.in_dim = in_dim
        self.hidden_dim = hidden_dim
        self.out_dim = out_dim
        s1 = math.sqrt(2.0 / in_dim) * 0.4
        s2 = math.sqrt(2.0 / hidden_dim) * 0.3
        self.w1 = [rng.gauss(0.0, s1) for _ in range(hidden_dim * in_dim)]
        self.b1 = [0.05] * hidden_dim
        self.w2 = [rng.gauss(0.0, s2) for _ in range(out_dim * hidden_dim)]
        self.b2 = [0.0] * out_dim

    def forward(self, obs: list[float]) -> tuple[list[float], list[float]]:
        h = [0.0] * self.hidden_dim
        for j in range(self.hidden_dim):
            acc = self.b1[j]
            row = j * self.in_dim
            for i in range(self.in_dim):
                acc += self.w1[row + i] * obs[i]
            h[j] = acc if acc > 0.0 else 0.0

        logits = [0.0] * self.out_dim
        for k in range(self.out_dim):
            acc = self.b2[k]
            row = k * self.hidden_dim
            for j in range(self.hidden_dim):
                acc += self.w2[row + j] * h[j]
            logits[k] = acc
        return h, logits

    def masked_probs(self, logits: list[float], mask: list[bool]) -> list[float]:
        best = max(logits[a] for a, ok in enumerate(mask) if ok)
        exps = [
            math.exp(max(-40.0, min(0.0, logits[a] - best))) if ok else 0.0
            for a, ok in enumerate(mask)
        ]
        s = sum(exps)
        if s <= 1e-12:
            valid_cnt = max(1, sum(1 for ok in mask if ok))
            return [1.0 / valid_cnt if ok else 0.0 for ok in mask]
        return [v / s for v in exps]

    def sample_action(
        self, obs: list[float], mask: list[bool], rng: random.Random
    ) -> tuple[int, list[float], list[float]]:
        h, logits = self.forward(obs)
        probs = self.masked_probs(logits, mask)
        r = rng.random()
        acc = 0.0
        chosen = 0
        for a, p in enumerate(probs):
            if p > 0.0:
                acc += p
                chosen = a
                if r <= acc:
                    break
        return chosen, h, probs

    def reinforce_update(
        self,
        trajectory: list[tuple[list[float], list[float], list[float], int, float]],
        lr: float = 0.008,
        gamma: float = 0.96,
    ) -> None:
        # Compute discounted returns G_t
        returns = [0.0] * len(trajectory)
        g = 0.0
        for t in range(len(trajectory) - 1, -1, -1):
            g = trajectory[t][4] + gamma * g
            returns[t] = g
        mean_r = sum(returns) / max(1, len(returns))

        for (obs, h, probs, action, _), ret in zip(trajectory, returns):
            adv = max(-10.0, min(10.0, ret - mean_r))
            # d log pi(a|s) / d logits_k = 1_{k==a} - probs[k]
            d_logits = [((1.0 if k == action else 0.0) - probs[k]) * adv for k in range(self.out_dim)]

            # Backprop into hidden layer
            d_h = [0.0] * self.hidden_dim
            for k in range(self.out_dim):
                dl = d_logits[k]
                self.b2[k] += lr * dl
                row = k * self.hidden_dim
                for j in range(self.hidden_dim):
                    d_h[j] += dl * self.w2[row + j]
                    self.w2[row + j] += lr * dl * h[j]

            for j in range(self.hidden_dim):
                if h[j] <= 0.0:
                    continue
                dh = d_h[j]
                self.b1[j] += lr * dh
                row = j * self.in_dim
                for i in range(self.in_dim):
                    self.w1[row + i] += lr * dh * obs[i]

    def to_layer_dicts(self) -> list[dict]:
        return [
            {
                "in_dim": self.in_dim,
                "out_dim": self.hidden_dim,
                "weights": self.w1,
                "bias": self.b1,
                "activation": "Relu",
            },
            {
                "in_dim": self.hidden_dim,
                "out_dim": self.out_dim,
                "weights": self.w2,
                "bias": self.b2,
                "activation": "Linear",
            },
        ]


def main() -> None:
    parser = argparse.ArgumentParser(description="Train masked RL MLP policy for UrbanTransitEnv")
    parser.add_argument("--city-id", type=str, default=None)
    parser.add_argument("--population", type=int, default=12_000)
    parser.add_argument("--episodes", type=int, default=15)
    parser.add_argument("--hidden", type=int, default=32)
    parser.add_argument("--max-steps", type=int, default=6)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--out-onnx", type=str, default="urban_policy.onnx")
    parser.add_argument("--out-json", type=str, default="urban_policy.json")
    args = parser.parse_args()

    rng = random.Random(args.seed)
    policy = SimpleMlpPolicy(OBS_DIM, args.hidden, ACTION_DIM, seed=args.seed)

    with UrbanTransitEnv(
        city_id=args.city_id,
        population=args.population,
        max_steps=args.max_steps,
        seed=args.seed,
    ) as env:
        best_ep_score = float("-inf")
        for ep in range(1, args.episodes + 1):
            obs, info = env.reset()
            mask = info["action_mask"]
            traj = []
            ep_reward = 0.0
            final_score = info["baseline_score"]
            for _ in range(args.max_steps):
                action, h, probs = policy.sample_action(obs, mask, rng)
                next_obs, reward, terminated, truncated, step_info = env.step(action)
                traj.append((obs, h, probs, action, reward))
                ep_reward += reward
                final_score = step_info["score"]
                obs = next_obs
                mask = step_info["action_mask"]
                if terminated or truncated:
                    break
            policy.reinforce_update(traj, lr=0.006)
            best_ep_score = max(best_ep_score, final_score)
            if ep == 1 or ep % 5 == 0 or ep == args.episodes:
                print(
                    f"[Ep {ep:>3}/{args.episodes}] steps={len(traj)} "
                    f"ep_reward={ep_reward:+.2f} score={final_score:.2f} best={best_ep_score:.2f}"
                )

    layers = policy.to_layer_dicts()
    onnx_p = export_mlp_to_onnx(layers, args.out_onnx, model_name="urban_rl_mlp")
    json_p = export_mlp_to_json(layers, args.out_json, model_name="urban_rl_mlp")
    print(f"Exported ONNX policy -> {onnx_p} ({onnx_p.stat().st_size} bytes)")
    print(f"Exported JSON policy -> {json_p} ({json_p.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
