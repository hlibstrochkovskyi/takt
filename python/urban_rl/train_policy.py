"""Trains a policy that designs transit networks, by policy gradients (REINFORCE).

Usage:
    python3 python/urban_rl/train_policy.py --episodes 600 --out-onnx policy.onnx

At the end the policy is compared with random actions. It only helps the search if it is better,
and it is trained on a single city: without --city-id on a synthetic grid.
"""

from __future__ import annotations

import argparse
import math
import random
import sys
from dataclasses import dataclass, field
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from urban_rl.env import UrbanTransitEnv
from urban_rl.onnx_export import MAX_LAYER_WIDTH, export_mlp_to_json, export_mlp_to_onnx


class Policy:
    """Perceptron with one hidden layer. The weights are stored row by row."""

    def __init__(self, in_dim: int, hidden: int, out_dim: int, rng: random.Random) -> None:
        self.in_dim, self.hidden, self.out_dim = in_dim, hidden, out_dim
        scale_in, scale_out = math.sqrt(2.0 / in_dim), 0.01
        self.params = {
            "w1": [rng.gauss(0.0, scale_in) for _ in range(hidden * in_dim)],
            "b1": [0.0] * hidden,
            "w2": [rng.gauss(0.0, scale_out) for _ in range(out_dim * hidden)],
            "b2": [0.0] * out_dim,
        }

    def forward(self, obs: list[float]) -> tuple[list[float], list[float]]:
        """Activations of the hidden layer and preference for each action."""
        w1, b1, w2, b2 = (self.params[name] for name in ("w1", "b1", "w2", "b2"))
        n, m = self.in_dim, self.hidden
        dot = lambda weights, start, x: sum(w * v for w, v in zip(weights[start : start + len(x)], x))
        hidden = [max(0.0, b1[j] + dot(w1, j * n, obs)) for j in range(m)]
        return hidden, [b2[k] + dot(w2, k * m, hidden) for k in range(self.out_dim)]

    def layers(self) -> list[dict]:
        first = {"in_dim": self.in_dim, "out_dim": self.hidden, "activation": "Relu"}
        last = {"in_dim": self.hidden, "out_dim": self.out_dim, "activation": "Linear"}
        return [
            first | {"weights": self.params["w1"], "bias": self.params["b1"]},
            last | {"weights": self.params["w2"], "bias": self.params["b2"]},
        ]


def probabilities(logits: list[float], mask: list[bool]) -> list[float]:
    best = max(logit for logit, possible in zip(logits, mask) if possible)
    weights = [math.exp(x - best) if possible else 0.0 for x, possible in zip(logits, mask)]
    total = sum(weights)
    return [w / total for w in weights]


@dataclass
class Step:
    obs: list[float]
    hidden: list[float]
    probs: list[float]
    action: int
    reward: float


@dataclass
class Adam:
    """Step sizes adapted to each weight (Kingma & Ba 2015)."""

    rate: float
    steps: int = 0
    mean: dict = field(default_factory=dict)
    square: dict = field(default_factory=dict)

    def ascend(self, params: dict, grads: dict) -> None:
        self.steps += 1
        fix1, fix2 = 1.0 - 0.9**self.steps, 1.0 - 0.999**self.steps
        for name, grad in grads.items():
            mean = self.mean.setdefault(name, [0.0] * len(grad))
            square = self.square.setdefault(name, [0.0] * len(grad))
            values = params[name]
            for i, g in enumerate(grad):
                mean[i] = 0.9 * mean[i] + 0.1 * g
                square[i] = 0.999 * square[i] + 0.001 * g * g
                values[i] += self.rate * (mean[i] / fix1) / (math.sqrt(square[i] / fix2) + 1e-8)


def play(env: UrbanTransitEnv, choose) -> tuple[list[Step], float]:
    """One episode, and the gain of the final network over the city without new lines."""
    obs, info = env.reset()
    baseline = float(info["baseline_score"])
    steps: list[Step] = []
    while True:
        obs = [float(x) for x in obs]
        hidden, probs, action = choose(obs, list(info["action_mask"]))
        next_obs, reward, terminated, truncated, info = env.step(action)
        steps.append(Step(obs, hidden, probs, action, reward))
        if terminated or truncated:
            valid = info["is_feasible"] and info["within_budget"]
            return steps, float(info["score"]) - baseline if valid else float("-inf")
        obs = next_obs


def gradients(
    policy: Policy, episodes: list[list[Step]], baseline: list[float], gamma: float, entropy: float
) -> dict:
    """Gradient of the expected return, plus a bonus for undecided policies.

    `baseline` holds the usual return after each step. It is updated with the new episodes only
    after its use, so that the gradient stays unbiased.
    """
    grads = {name: [0.0] * len(values) for name, values in policy.params.items()}
    w2 = policy.params["w2"]
    n, m = policy.in_dim, policy.hidden
    returns_at: list[list[float]] = [[] for _ in baseline]
    for steps in episodes:
        future = 0.0
        for t in reversed(range(len(steps))):
            step = steps[t]
            future = step.reward + gamma * future
            returns_at[t].append(future)
            advantage = future - baseline[t]
            disorder = -sum(p * math.log(p) for p in step.probs if p > 1e-12)
            back = [0.0] * m
            for k, p in enumerate(step.probs):
                if p <= 0.0:
                    continue
                d = ((k == step.action) - p) * advantage
                d -= entropy * p * (math.log(max(p, 1e-12)) + disorder)
                d /= len(episodes)
                grads["b2"][k] += d
                for j, h in enumerate(step.hidden):
                    grads["w2"][k * m + j] += d * h
                    back[j] += d * w2[k * m + j]
            for j, h in enumerate(step.hidden):
                if h > 0.0:
                    grads["b1"][j] += back[j]
                    for i, x in enumerate(step.obs):
                        grads["w1"][j * n + i] += back[j] * x
    for t, returns in enumerate(returns_at):
        if returns:
            baseline[t] += 0.3 * (sum(returns) / len(returns) - baseline[t])
    return grads


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--city-id")
    parser.add_argument("--population", type=int, default=30_000)
    parser.add_argument("--episodes", type=int, default=600)
    parser.add_argument("--batch-size", type=int, default=12)
    parser.add_argument("--hidden", type=int, default=32)
    parser.add_argument("--max-new-lines", type=int, default=6)
    parser.add_argument("--max-steps", type=int, default=16)
    parser.add_argument("--max-capex-m", type=float)
    parser.add_argument("--max-opex-m", type=float)
    parser.add_argument("--allowed-modes", help="for example bus,brt,tram")
    parser.add_argument("--gamma", type=float, default=1.0)
    parser.add_argument("--lr", type=float, default=0.01)
    parser.add_argument("--entropy-coef", type=float, default=0.1)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--out-onnx", default="urban_policy.onnx")
    parser.add_argument("--out-json", default="urban_policy.json")
    args = parser.parse_args()
    if not 0 < args.hidden <= MAX_LAYER_WIDTH:
        parser.error(f"--hidden must be in 1..={MAX_LAYER_WIDTH}")
    if min(args.batch_size, args.episodes) <= 0:
        parser.error("--batch-size and --episodes must be positive")
    return args


def main() -> None:
    args = parse_args()
    rng = random.Random(args.seed)
    with UrbanTransitEnv(
        city_id=args.city_id,
        population=args.population,
        max_new_lines=args.max_new_lines,
        max_steps=args.max_steps,
        seed=args.seed,
        max_capex_m=args.max_capex_m,
        max_opex_m=args.max_opex_m,
        allowed_modes=args.allowed_modes.split(",") if args.allowed_modes else None,
        gamma=args.gamma,
    ) as env:
        policy = Policy(env.obs_dim, args.hidden, env.action_dim, rng)

        def sample(obs, mask):
            hidden, logits = policy.forward(obs)
            probs = probabilities(logits, mask)
            return hidden, probs, rng.choices(range(len(probs)), probs)[0]

        def prefer(obs, mask):
            hidden, logits = policy.forward(obs)
            probs = probabilities(logits, mask)
            return hidden, probs, max(range(len(probs)), key=probs.__getitem__)

        def anything(_obs, mask):
            return [], [], rng.choice([a for a, possible in enumerate(mask) if possible])

        def mean(gains):
            valid = [g for g in gains if math.isfinite(g)]
            return sum(valid) / len(valid) if valid else float("nan")

        random_gains = [play(env, anything)[1] for _ in range(32)]
        optimizer = Adam(args.lr)
        baseline = [0.0] * args.max_steps
        done = 0
        while done < args.episodes:
            batch = [play(env, sample) for _ in range(min(args.batch_size, args.episodes - done))]
            done += len(batch)
            episodes = [steps for steps, _ in batch]
            # Less and less exploration.
            entropy = args.entropy_coef * (1.0 - done / args.episodes)
            grads = gradients(policy, episodes, baseline, args.gamma, entropy)
            optimizer.ascend(policy.params, grads)
            print(f"{done:>5} episodes, mean gain {mean([gain for _, gain in batch]):+.2f}")

        print(f"\nRandom networks: mean gain {mean(random_gains):+.2f}, best {max(random_gains):+.2f}")
        print(f"Trained policy: gain {play(env, prefer)[1]:+.2f}")

    layers = policy.layers()
    print(f"Saved {export_mlp_to_onnx(layers, args.out_onnx, model_name='urban_rl_mlp')}")
    print(f"Saved {export_mlp_to_json(layers, args.out_json, model_name='urban_rl_mlp')}")


if __name__ == "__main__":
    main()
