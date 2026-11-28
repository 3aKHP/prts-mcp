---
name: comparative-evaluation
description: Plan and run reproducible A/B or A/B/C benchmark comparisons of code, services, functions, tool descriptions, or configurations in an isolated environment, preserving quantitative evidence and private topology boundaries.
---

# Comparative evaluation

Use the repository's [comparative evaluation guide](../../../docs/dev/COMPARATIVE-EVALUATION.md) as the public SOP and `tools/experiments/experiment.py` as the executor, relative to the repository root. This applies to quality and correctness metrics as well as performance.

Select the benchmark and measurement unit from the actual question. Fix the compared artifact identities, inputs, evaluator/runtime versions, metrics, guardrails, schedule and budgets before collecting measurements. Use output equivalence only when the benchmark requires it. Do not treat the offline description coverage demo as an Agent evaluation or an implementation of an upstream research benchmark.

Resolve the private environment via `--profile`, `EXPERIMENT_PROFILE`, or the plan's `environment`, in that order. Read the selected `operations` document with `preview`; use `doctor` before execution. For a fork without private configuration, `init` produces an offline local demo plus an operations manual. Remote templates require the contributor's own completed topology. Never infer a maintainer host, copy a private topology into tracked files, or treat `ready=true` as authorization.

Preserve frozen inputs and append-only attempts. Resume valid measurements without repeating them; explicit retries retain failed attempts and obey registered limits. Changes to the method or runtime need a new linked experiment. Inspect complete results, failures and guardrails before drawing a conclusion; report the scope and uncertainty supported by the data.

Respect workspace and disk boundaries. Keep local experiment files inside an ignored workspace directory within the repository (such as under `dev/`) or the profile's explicitly configured `work_root`. Never create ad-hoc sibling directories under `../` or arbitrary host paths without explicit approval from the environment owner or maintainer, and never run `chmod +w` to bypass read-only directories or frozen input mounts. Do not treat `df -h /` inside WSL2, containers, or thin-provisioned virtual disks (`.vhdx`) as physical host free space; before running GB-scale experiments, estimate total peak disk growth, reuse a single canonical read-only copy (via checksum reference or hardlinks) instead of duplicating large datasets per variant, and confirm the budget against `operations`.

Respect network and proxy traffic budgets. Before transferring or downloading large payloads (multi-GB image packs, archives, container images, or remote bundles) over metered networks, paid proxies, or cross-host links, check `operations` for routing and traffic limits, reuse local caches or direct routes where permitted, avoid repeated downloads across variants or retries, and confirm large transfers with the environment owner or maintainer.

Use the allowlisted export for sharing, inspect its public identifiers, and keep raw logs and full archives private. Archive and verify evidence before owned cleanup. After the experiment is verified, separate non-reproducible evidence (plans, scripts, metrics, raw logs, input checksums) from rebuildable payloads (images, archives, derived SQLite databases, build trees, isolated installs) and remove rebuildable payloads. Follow the repository's normal PR and review workflow when promoting a change; this skill grants no additional execution, spending or merge authority.
