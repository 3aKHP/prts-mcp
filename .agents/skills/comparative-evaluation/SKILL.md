---
name: comparative-evaluation
description: Plan and run reproducible A/B or A/B/C benchmark comparisons of code, services, functions, tool descriptions, or configurations in an isolated environment, preserving quantitative evidence and private topology boundaries.
---

# Comparative evaluation

Use the repository's [comparative evaluation guide](../../../docs/dev/COMPARATIVE-EVALUATION.md) as the public SOP and `tools/experiments/experiment.py` as the executor, relative to the repository root. This applies to quality and correctness metrics as well as performance.

## Experiment Design & Evidence Integrity

- Select the benchmark and measurement unit from the actual question, and fix compared artifact identities, inputs, runtime versions, metrics, guardrails, schedule, and budgets before collecting measurements.
- Use output equivalence only when the benchmark requires it. Do not treat the offline description coverage demo as an Agent evaluation or an upstream research benchmark.
- Preserve frozen inputs and append-only attempts. Resume valid measurements without repeating them; explicit retries retain failed attempts and obey registered limits. Any method or runtime change requires a new linked experiment.
- Inspect complete results, failures, and guardrails before drawing conclusions, and report only the scope and uncertainty supported by the data.

## Private Environment & Workspace Boundaries

- Resolve the private environment via `--profile`, `EXPERIMENT_PROFILE`, or the plan's `environment` (in that order). Read the selected `operations` manual via `preview` and run `doctor` before execution.
- On a fork without private configuration, `init` generates an offline local demo and operations manual; remote templates require the contributor's own topology. Never infer a maintainer host, commit private topology into tracked files, or treat `ready=true` as authorization.
- Keep local experiment files inside an ignored repository directory (such as `dev/`) or the profile's configured `work_root`. Never create sibling directories under `../` or arbitrary host paths without explicit owner/maintainer approval, and never run `chmod +w` to bypass read-only or frozen input mounts.

## Disk & Network Budgets

- Do not treat `df -h /` inside WSL2, containers, or thin-provisioned `.vhdx` disks as physical host free space. Before GB-scale runs, estimate peak disk growth, reuse a single canonical read-only dataset copy (via checksum reference or hardlinks) across variants, and confirm the budget against `operations`.
- Before downloading or transferring large payloads (multi-GB image packs, archives, container images, or remote bundles) over metered networks, paid proxies, or cross-host links, check `operations` for routing and traffic limits, reuse local caches or direct routes where allowed, avoid repeated downloads across variants or retries, and confirm large transfers with the environment owner or maintainer.

## Sharing & Cleanup

- Use the allowlisted export for sharing, check its public identifiers, and keep raw logs and full archives private.
- Archive and verify evidence before owned cleanup. Once verified, separate non-reproducible evidence (plans, scripts, metrics, raw logs, input checksums) from rebuildable payloads (images, archives, derived SQLite databases, build trees, isolated installs) and remove rebuildable payloads.
- Promote changes through the repository's normal PR and review workflow.
