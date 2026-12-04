"""Zero-dependency batched masked REINFORCE + EMA-baseline + entropy trainer for UrbanTransitEnv.

Trains a 2-layer MLP policy directly against the Rust Fast BPR+RAPTOR environment
and exports valid `.onnx` and `.json` policy files for Hybrid RL + ALNS optimization.

Usage:
    python3 python/urban_rl/train_policy.py --episodes 24 --out-onnx policy.onnx --out-json policy.json
"""

from __future__ import annotations

import argparse
import math
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from urban_rl.env import UrbanTransitEnv
from urban_rl.onnx_export import MAX_LAYER_WIDTH, export_mlp_to_json, export_mlp_to_onnx


class SimpleMlpPolicy:
    def __init__(self, in_dim: int, hidden_dim: int, out_dim: int, seed: int = 42) -> None:
        if hidden_dim <= 0 or hidden_dim > MAX_LAYER_WIDTH:
            raise ValueError(f"hidden_dim must be in 1..={MAX_LAYER_WIDTH}, got {hidden_dim}")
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
        valid_logits = [logits[a] for a, ok in enumerate(mask) if ok]
        if not valid_logits:
            raise RuntimeError("No valid actions in action_mask")
        best = max(valid_logits)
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

    def reinforce_batch_update(
        self,
        batch: list[list[tuple[list[float], list[float], list[float], list[bool], int, float]]],
        baseline: float,
        lr: float = 0.008,
        gamma: float = 1.0,
        entropy_coef: float = 0.01,
    ) -> float:
        """Unbiased batched REINFORCE update using a prior-episode EMA baseline, synchronized
        gradient accumulation across all episodes/timesteps, gamma**t weighting, and entropy bonus.
        Returns the mean episode return of the batch so the caller can update the EMA baseline.
        """
        if not batch:
            return baseline

        grad_w1 = [0.0] * len(self.w1)
        grad_b1 = [0.0] * len(self.b1)
        grad_w2 = [0.0] * len(self.w2)
        grad_b2 = [0.0] * len(self.b2)

        ep_returns: list[float] = []
        inv_batch = 1.0 / len(batch)

        for trajectory in batch:
            if not trajectory:
                continue
            returns = [0.0] * len(trajectory)
            g = 0.0
            for t in range(len(trajectory) - 1, -1, -1):
                g = trajectory[t][5] + gamma * g
                returns[t] = g
            ep_returns.append(returns[0])

            discount = 1.0
            for (obs, h, probs, mask, action, _), ret in zip(trajectory, returns):
                # Advantage against prior-rollout EMA baseline (unbiased even for 1-step episodes!)
                adv = max(-10.0, min(10.0, ret - baseline)) * discount

                # Masked policy entropy H(pi) = -sum_k p_k log(p_k)
                # dH / dlogits_k = -p_k * (log(p_k) + H) for unmasked actions
                ent = 0.0
                for k, ok in enumerate(mask):
                    if ok and probs[k] > 1e-12:
                        ent -= probs[k] * math.log(probs[k])

                d_logits = [0.0] * self.out_dim
                for k in range(self.out_dim):
                    if not mask[k]:
                        continue
                    pg = ((1.0 if k == action else 0.0) - probs[k]) * adv
                    ent_g = 0.0
                    if entropy_coef > 0.0 and probs[k] > 1e-12:
                        ent_g = entropy_coef * (-probs[k] * (math.log(probs[k]) + ent))
                    d_logits[k] = (pg + ent_g) * inv_batch

                # Accumulate output-layer gradients using FIXED current weights
                d_h = [0.0] * self.hidden_dim
                for k in range(self.out_dim):
                    dl = d_logits[k]
                    if dl == 0.0:
                        continue
                    grad_b2[k] += dl
                    row = k * self.hidden_dim
                    for j in range(self.hidden_dim):
                        d_h[j] += dl * self.w2[row + j]
                        grad_w2[row + j] += dl * h[j]

                # Accumulate hidden-layer gradients
                for j in range(self.hidden_dim):
                    if h[j] <= 0.0:
                        continue
                    dh = d_h[j]
                    if dh == 0.0:
                        continue
                    grad_b1[j] += dh
                    row = j * self.in_dim
                    for i in range(self.in_dim):
                        grad_w1[row + i] += dh * obs[i]

                discount *= gamma

        # Global L2 gradient clipping for numerical stability
        sq_norm = (
            sum(x * x for x in grad_w1)
            + sum(x * x for x in grad_b1)
            + sum(x * x for x in grad_w2)
            + sum(x * x for x in grad_b2)
        )
        norm = math.sqrt(sq_norm)
        scale = (5.0 / norm) if norm > 5.0 else 1.0
        step = lr * scale

        for idx in range(len(self.w1)):
            self.w1[idx] += step * grad_w1[idx]
        for idx in range(len(self.b1)):
            self.b1[idx] += step * grad_b1[idx]
        for idx in range(len(self.w2)):
            self.w2[idx] += step * grad_w2[idx]
        for idx in range(len(self.b2)):
            self.b2[idx] += step * grad_b2[idx]

        return sum(ep_returns) / max(1, len(ep_returns))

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
    parser.add_argument("--episodes", type=int, default=16)
    parser.add_argument("--batch-size", type=int, default=4)
    parser.add_argument("--hidden", type=int, default=32)
    parser.add_argument("--max-new-lines", type=int, default=4)
    parser.add_argument("--max-steps", type=int, default=6)
    parser.add_argument("--max-capex-m", type=float, default=None)
    parser.add_argument("--max-opex-m", type=float, default=None)
    parser.add_argument("--allowed-modes", type=str, default=None)
    parser.add_argument("--gamma", type=float, default=1.0)
    parser.add_argument("--lr", type=float, default=0.01)
    parser.add_argument("--entropy-coef", type=float, default=0.01)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--out-onnx", type=str, default="urban_policy.onnx")
    parser.add_argument("--out-json", type=str, default="urban_policy.json")
    args = parser.parse_args()

    if args.hidden <= 0 or args.hidden > MAX_LAYER_WIDTH:
        parser.error(f"--hidden must be in 1..={MAX_LAYER_WIDTH}")
    if args.batch_size <= 0:
        parser.error("--batch-size must be >= 1")

    modes = (
        [m.strip() for m in args.allowed_modes.split(",") if m.strip()]
        if args.allowed_modes
        else None
    )

    rng = random.Random(args.seed)
    with UrbanTransitEnv(
        city_id=args.city_id,
        population=args.population,
        max_new_lines=args.max_new_lines,
        max_steps=args.max_steps,
        seed=args.seed,
        max_capex_m=args.max_capex_m,
        max_opex_m=args.max_opex_m,
        allowed_modes=modes,
        gamma=args.gamma,
    ) as env:
        # Run an initial reset to confirm live obs_dim & action_dim from the backend
        first_obs, first_info = env.reset(seed=args.seed)
        policy = SimpleMlpPolicy(env.obs_dim, args.hidden, env.action_dim, seed=args.seed)

        ema_baseline = 0.0
        baseline_init = False
        best_ep_score = float("-inf")
        batch = []

        for ep in range(1, args.episodes + 1):
            if ep == 1:
                obs_raw, info = first_obs, first_info
            else:
                obs_raw, info = env.reset()
            obs = [float(x) for x in obs_raw]
            mask = list(info["action_mask"])
            traj = []
            ep_reward = 0.0
            final_score = float(info["baseline_score"])

            for _ in range(args.max_steps):
                action, h, probs = policy.sample_action(obs, mask, rng)
                next_obs_raw, reward, terminated, truncated, step_info = env.step(action)
                traj.append((obs, h, probs, mask, action, reward))
                ep_reward += reward
                final_score = float(step_info["score"])
                obs = [float(x) for x in next_obs_raw]
                mask = list(step_info["action_mask"])
                if terminated or truncated:
                    break

            batch.append(traj)
            best_ep_score = max(best_ep_score, final_score)

            if len(batch) >= args.batch_size or ep == args.episodes:
                mean_ret = policy.reinforce_batch_update(
                    batch,
                    baseline=ema_baseline if baseline_init else 0.0,
                    lr=args.lr,
                    gamma=args.gamma,
                    entropy_coef=args.entropy_coef,
                )
                ema_baseline = mean_ret if not baseline_init else (0.7 * ema_baseline + 0.3 * mean_ret)
                baseline_init = True
                batch.clear()

            if ep == 1 or ep % 5 == 0 or ep == args.episodes:
                print(
                    f"[Ep {ep:>3}/{args.episodes}] steps={len(traj)} "
                    f"ep_reward={ep_reward:+.3f} score={final_score:.2f} "
                    f"best={best_ep_score:.2f} ema_base={ema_baseline:+.3f}"
                )

    layers = policy.to_layer_dicts()
    onnx_p = export_mlp_to_onnx(layers, args.out_onnx, model_name="urban_rl_mlp")
    json_p = export_mlp_to_json(layers, args.out_json, model_name="urban_rl_mlp")
    print(f"Exported ONNX policy -> {onnx_p} ({onnx_p.stat().st_size} bytes)")
    print(f"Exported JSON policy -> {json_p} ({json_p.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
