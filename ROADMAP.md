# PRTS-MCP Roadmap

[简体中文](ROADMAP.zh-CN.md)

The current public stable release is `3.4.0`, a single native Rust implementation that preserves the frozen TS/v2.8.1 tool contract. Active development continues on `develop` (`3.4.0-dev.0`).

## 3.4.0 — Architecture Hardening, Release Signing & v2 Probe Retirement

Shipped internal architecture, concurrency, and reliability hardening together with cross-repo release signing and `images2-*` probe retirement, while preserving 3.x zero-configuration upgrades and keeping the tool surface unchanged at **26 tools** (`25` when `IMAGES_ENABLED=false`) (#421–#435):

- **Internal architecture, concurrency & reliability foundation**: decoupled cross-layer/circular module dependencies via `src/contracts/`, unified production SHA-256 on `ring`, hardened JSON-backend cancellation/blocking isolation and async local artwork reads, optimized story cache identity and SQLite query predicates, and closed deferred `3.3.3` review follow-ups.
- **Cross-repo algorithm-agile release signing ([ADR-0031](docs/dev/adr/ADR-0031-release-signing-and-agile-keyring.md))**: introduced algorithm-neutral detached `<asset>.sig` signatures (`manifest.json.sig` and `index.json.sig`, Minisign prehashed `ED` in phase 1) backed by an algorithm-agile keyring (`contracts/trusted-keys.json`) with dual-key custody (`ci-auto-1` + `maintainer-cold-1`); enforced fail-closed verification on the default source (closing the legacy non-`datarev-*` manifest 404 bypass) while keeping custom sources (`PRTS_DATA_SOURCE_REPO`) keyless by default with optional `PRTS_DATA_SOURCE_PUBKEY` enforcement.
- **Retire `images2-*` production activation & auto-discovery probe ([ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md))**: formally cancelled `akdp-images/v2` (`images2-*`) production activation, kept signed `akdp-images/v1` (`images-*`) as the production baseline through `lts/2.8` EOL (`2027-07-02`), and disabled the `images2-*` auto-discovery probe in `src/sync/images_sync.rs` while retaining read-only parsing compatibility.

## 3.5.0 (Planned) — Unified Multi-Group Artwork Channel (`artwork-*`)

Planned next minor release building directly on the `3.4.0` release-signing foundation:

- **Unified multi-group artwork architecture (`artwork-*`)**: design and deliver a new multi-group artwork channel covering both operator and non-operator visual assets (story CGs, NPC/story portraits, and related groups) with tiered WebP + optional original PNG assets, immutable `STORE` ZIP archives, content-addressed storage (CAS), and optional on-demand HTTP `206` cold reads, reusing the [ADR-0031](docs/dev/adr/ADR-0031-release-signing-and-agile-keyring.md) signing keyring from genesis without disrupting legacy `images-*` consumers.

## 3.3.3 — Native Regex, Transport, Sync & Input-Boundary Security Hardening

Completed comprehensive security and crash-safety hardening across the 3.x native Rust server (#410–#416) while preserving `HOST=0.0.0.0` defaults, SQLite schema compatibility, and the frozen v2.8.1 tool contract: hardened the native C FFI regex capture/register buffer (765 slots + `lre_get_alloc_count` + `c_int::MAX / 2` UTF-16 cap) and vendored `libunicode.c` OOM cleanup, enforced `MAX_SAFE_INTEGER` tool bounds and overflow-safe pagination, fixed MediaWiki artwork LRU eviction indexing and hardened Wiki redirects/body limits/XML depth/title matching, hardened sync activation leases (`LeaseGuard`), mirror validation with redacted warnings, stalled-body mirror fallback, fail-closed discovery on untrusted or missing `datarev-*` assets, manifest-before-ZIP verification, 128 MiB game-data ZIP/SQLite decompression bounds, and canonical generation containment, bounded HTTP `/mcp` request bodies (2 MiB), JSON-RPC batches (64 items / 32 MiB batch response budget), and Legacy sessions (1,024 LRU, even when idle timeout is disabled) with an RFC 6454 `/mcp` `Origin` guard (requiring `Host`/`X-Forwarded-Host` and `X-Forwarded-Proto` forwarding on HTTPS browser reverse proxies; see `docs/admin/deployment.md`) and resilient control-plane listeners, and pinned release workflow Actions/installers alongside `native-v6-*` C/FFI cache invalidation.

## 3.3.2 — Stronghold Protocol Historical Season Archive, Legacy SSE/Ping & Rerun Hardening

Completed cross-repo Stronghold Protocol historical season and version archival (`zh_CN/gamedata/excel/_akdp/stronghold_protocol.json`, `prts-mcp-stronghold-archive/v1`, [ADR-0029](docs/dev/adr/ADR-0029-stronghold-historical-archive.md)) across AKDP and PRTS-MCP (JSON unpacked, bundled ZIP, and SQLite) with zero SQLite schema changes and full compatibility across `3.3.1`, `lts/2.8`, `lts/1.7`, and projection repos. Also delivered legacy Streamable HTTP SSE stream cleanup and legacy HTTP/stdio `ping` compatibility, hardened CI/release failed-job reruns with attempt-isolated pre-collect artifacts and same-attempt collection in `collect.mjs`, expanded Integrated Strategies monthly-squad and search-snippet regression tests, and updated Legacy protocol version docs (`2025-11-25`).

## 3.3.1 — Stronghold Protocol Multi-Version VFS, Archived Bundled Data & Release Hardening

Delivered multi-version Stronghold Protocol (`AUTOCHESS`) VFS views (`/stronghold_protocol/<season_id>/versions/<version_id>/...`) with view-scoped links and explicit `path_prefix` search ([ADR-0027](docs/dev/adr/ADR-0027-stronghold-multiversion-vfs.md)), keeping upstream historical season archival as a follow-up track. Migrated bundled read-only fallback data to `prts-mcp-bundle/v2` (`layout: "archives"`, [ADR-0028](docs/dev/adr/ADR-0028-bundled-archive-data-storage.md)) across npm (`@3akhp/prts-mcp-data`), native archives, and Docker images (reducing `@3akhp/prts-mcp-data` from 4,011 files / ~522 MB unpacked to 8 files / ~60.6 MB unpacked), hardened PyPI license notice verification and GHCR publication readback retries, and accelerated CI/CD via `main` native cache warming, OS-family MSRV deduplication, and two-wave npm publishing with per-package telemetry.

## 3.3.0 — Gamemode VFS Architecture, Sync Hardening & MITNC-1.0

Shipped the Linux VFS-style mount tree (`ModeProvider` plugin layer) and two general-purpose tools (`list_modes`, `get_mode_entry`) alongside `search(scope="modes", path_prefix=...)`, bringing the tool surface to **26 tools** (`25` when `IMAGES_ENABLED=false`) without per-mode tool proliferation. Phase 1 covers **Integrated Strategies** (`rogue_1`–`rogue_6` shared categories + theme-specific modules gated by `moduleTypes`, plus note-title and member lookup) and **Stronghold Protocol** (formal seasons available in the snapshot, including versioned `AUTOCHESS` and legacy `AUTOCHESS_SEASON`, per-mode boss HP, base/elite operator comparisons, garrison traits, bonds, and equipment recipes) with zero SQLite schema changes (`user_version=1`) and verified cross-tool links to `read_story`, `get_operator_basic_info`, `get_enemy_info`, and `get_stage_info` ([ADR-0024](docs/dev/adr/ADR-0024-gamemode-vfs-architecture.md)). Also scoped `GITHUB_TOKEN` strictly to direct Release list requests, added `issue-seal` encrypted diagnostic support ([ADR-0025](docs/dev/adr/ADR-0025-issue-seal-encrypted-diagnostics.md)), and relicensed project-owned source and docs to `MITNC-1.0` ([ADR-0026](docs/dev/adr/ADR-0026-mitnc-source-license.md)). Follow-up `3.3.x` work will evaluate Stronghold Protocol multi-version browsing and upstream historical season archival.

## 3.2.5 — Stabilization, Five-Channel Verification & Milestone Release

Closed out the `3.2.x` line across all five native distribution channels (`Blade Signifier`), adding `prtsctl doctor` disk-space diagnostics, `spawn_blocking` + `ring` v1 artwork verification, five-channel release notes, layered npm publication verification, and a full-repository public documentation audit.

## 3.2.4 — Artwork Fix and Dependency Maintenance

Wiki artwork downloads default to an 8 MiB limit (configurable via `PRTS_MAX_IMAGE_BYTES` in the environment or TOML) while preserving original image bytes. The `zip` crate was upgraded to `9.0.5`, and locked dependency license inventory generation and CI verification were added.

## 3.2.3 — Unified Application Configuration

Unified TOML configuration covers network proxies, extra Wiki CA certificates, and local management settings across both server and `prtsctl` entry points, while remaining compatible with existing environment-variable deployments.

## 3.2 — SQLite Default and v2 Artwork

- **SQLite default**: Game data uses SQLite by default, serving from JSON fallback until a validated database is ready and switching new requests automatically.
- **v2 artwork**: Local artwork sync added v2 multipart release parsing with incremental updates and verified cross-baseline reuse. AKDP production remained on v1 with zero `images2-*` releases; under [ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md), production activation of `akdp-images/v2` (`images2-*`) has been formally cancelled, and `3.4.0` disables the automatic `images2-*` discovery probe in favor of the future unified `artwork-*` channel (`3.5.0`).

## 3.1.3 — Custom GitHub Data Source

Added `PRTS_DATA_SOURCE_REPO` to synchronize game data and local artwork from a compatible GitHub repository in isolated per-source directories. Object-storage sources and publication signing remain independent tracks; see [ADR-0017](docs/dev/adr/ADR-0017-custom-github-data-source.md).

## 3.1 — Optional SQLite Data Backend

Introduced an opt-in SQLite backend with full source retention, bounded story scans, and independent atomic sync while keeping JSON/ZIP as the 3.1 default. SQLite became the default in 3.2, with JSON supported throughout 3.x.

## 3.0 Rust Migration

| Milestone | Scope | Status |
| --- | --- | --- |
| **M0** | Freeze 3.0 scope, entry defaults, repository root layout, LTS policy, and distribution architecture. | Complete |
| **M1A** | Establish `lts/2.8` and isolate legacy maintenance publishing from stable `latest`. | Complete |
| **M1B** | Import the Rust implementation to the repository root, remove legacy source trees from `develop`, and set up Rust CI and source packaging. | Complete (PR #228) |
| **M2A** | Build, audit ABI baselines, and run standalone native archives across all 5 target platforms ([NATIVE-PLATFORMS.md](docs/dev/NATIVE-PLATFORMS.md)). | Complete (PR #229) |
| **M2B** | Package `prts-mcp`, `prts-mcp-ts`, shared runtime/fallback data, and 5 platform packages for npm ([NPM-DISTRIBUTION.md](docs/dev/NPM-DISTRIBUTION.md)). | Complete |
| **M2C** | Build and verify Linux `x64`/`arm64` Docker images and legacy volume compatibility ([DOCKER-DISTRIBUTION.md](docs/dev/DOCKER-DISTRIBUTION.md)). | Complete |
| **M3** | Release candidate packaging, single-version enforcement, and isolated CD workflows ([RELEASE-CANDIDATES.md](docs/dev/RELEASE-CANDIDATES.md)). | Complete ([`3.0.0-alpha.3`](https://github.com/3aKHP/prts-mcp/releases/tag/v3.0.0-alpha.3)) |
| **M4** | Real-client E2E validation, data/image sync verification, and upgrade/rollback checks against 2.8.1 volumes ([E2E.md](docs/dev/E2E.md)). | Complete |
| **M5** | RC production lifecycle observation and targeted stress testing, stable `3.0.0` release, promotion of `latest` channel tags, and back-merge to `develop`. | Complete ([`3.0.0`](https://github.com/3aKHP/prts-mcp/releases/tag/v3.0.0)) |

## Post-3.0 Backlog

After completing the 3.0 Rust runtime migration, post-3.0 themes have been prioritized and shipped one at a time:

- **Shipped — Cargo (`crates.io`) distribution (3.2.1)**: Source installation and guarded OIDC publication are live; see [release candidates](docs/dev/RELEASE-CANDIDATES.md#5-cargo-源码发行).
- **Shipped — Native PyPI distribution (3.2.2)**: Five-platform native Rust wheels (`Python >= 3.11`, without bundled fallback data) are published via OIDC.
- **Shipped — Management CLI (3.2.2)**: `prtsctl` covers configuration, diagnostics, one-shot data operations, `systemd` lifecycle control, local runtime queries, online sync jobs, and allowlisted configuration reload; see the [CLI guide](docs/admin/cli.md). A separate daemon remains deferred.
- **Backlog — New tools and data domains**: Recruitment tag reverse-lookup, operator module (模组) data, skill upgrade material costs, and attack-range visualizations.
- **Shipped — Cross-repo release signing (3.4.0)**: Detached release signature verification (`manifest.json.sig` and `index.json.sig`), embedded dual-key keyring, and optional custom-source `PRTS_DATA_SOURCE_PUBKEY` enforcement are live ([ADR-0031](docs/dev/adr/ADR-0031-release-signing-and-agile-keyring.md)).
- **Backlog — Data resilience & AKDP integration**: Backup object-storage mirrors ([ADR-0016](docs/dev/adr/ADR-0016-self-hosted-object-storage-data-source.md)) and the unified `artwork-*` multi-group artwork pipeline (`3.5.0`, [ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md)) remain tracked as follow-up work.

## Maintenance Policy

Both `lts/2.8` (24 tools) and `lts/1.7` (32 tools) are maintained through **2027-07-02**. They accept only compatibility, security, data-sync, and critical bug fixes, and never advance stable `latest` tags. Applicable fixes from LTS branches are ported individually to Rust on `develop` rather than merged across branch trees. Full versioning and LTS rules are documented in [VERSIONING.md](docs/dev/VERSIONING.md) and [LTS.md](docs/dev/LTS.md).

---

## Delivered Milestones and Historical Design Records

The sections below preserve the design records of major 1.x and 2.x milestones at the time they shipped. For the complete version-by-version changelog, see [CHANGELOG.md](CHANGELOG.md) and [STATUS.md](STATUS.md).

### 1.6.0 — Stage Cross-Source Fusion + Item/Material Domain

Shipped 2026-05-28. See the [project CHANGELOG](CHANGELOG.md) for release details.

**Stage cross-source fusion**
- `get_stage_enemies(stage_id)` — enemies in that stage with **stage-specific** stats (not the level-0 default exposed by `get_enemy_info`).
- `get_enemy_appearances(name)` — reverse lookup: which stages feature this enemy.
- `get_enemy_info(name)` gains an optional `stage_id` parameter that returns stats for that stage's level variant.

**Main theme: item data domain**
- `list_items(category?)` — items grouped by category (materials, devices, chips, etc.).
- `get_item_info(name)` — item details: usage, obtain methods.
- `search_items(pattern)` — regex search.

### 1.7.0 — Story Character Tracking (LTS)

**Story character tracking (no new data source — indexes existing story JSON)**
- `find_character_appearances(name, scope?, max_events?)` — chapters / events where the character speaks (dialog role exact match) or is mentioned (name substring in any line text). Shipped in 1.7.0.
- `find_speakers_in(event_id)` — every speaker who appears in an event, with dialog line counts. Shipped in 1.7.0.

1.7.0 is the final 1.x feature release. The previously planned operator-depth items are deferred to the 2.0 tool-surface redesign instead of being added as more 1.x tools.

### 2.0 Boundary Changes

Three structural shifts that warrant a major bump.

#### Tool surface consolidation (context budget)

The 1.x tool surface reached 32 tools by the 1.7.0 LTS release. For long-context flagship models this is fine; for 128K-class models, every additional tool schema eats into the prompt budget and hurts tool-selection accuracy. 2.0 consolidates server-side by *schema shape* — merging tools that share parameter structure and output shape, keeping tools whose semantics genuinely differ — and drops the 32 → **23 tools** without losing capability.

**Background**: MCP currently has no protocol-level support for deferred tool loading. Closed proposals: lazy hydration (#1978), lazyRegistration (#2376). Open drafts: tool-search query (#1821), token-bloat mitigations (#1576). Claude Code's ToolSearch is an Anthropic-API-level feature (`tool_reference` blocks), not portable to Cursor/Cline/Chatbox.

**Delivered in 2.0**:

- `search(scope, pattern, max_results)` consolidates `search_data`, `search_enemies`, `search_stages`, `search_items`, and `list_search_scopes` into one tool keyed on a `scope` enum (`operators` / `enemies` / `stages` / `items`). Story dialogue search remains the separate `search_stories` tool, because its filters (character, line type, context lines) differ in shape.
- `prts_page(page_title, action, ...)` consolidates `read_prts_page`, `list_prts_sections`, `get_prts_categories`, `get_prts_links`, and `get_prts_template` into one tool keyed on an `action` enum.
- `list_stories(event_id, include_summaries=true)` now prepends the event-level LLM overview, absorbing the former `get_event_summary`. The single-chapter deep summary tool `get_story_summary` is unchanged.
- The deprecated legacy aliases behind these three consolidations are dropped from the 2.0 tool surface. The 1.7 LTS line keeps the existing 32-tool surface.

**What was explicitly NOT consolidated**:

- Operator triplet (`get_operator_archives` / `voicelines` / `basic_info`): outputs differ in shape and length; merging hurts LLM selection accuracy more than it saves context.
- Enemy pair (`list_enemies` / `get_enemy_info`): same reason. (The enemy search tool `search_enemies` was folded into the cross-domain `search(scope="enemies")` as described above.)
- Story tools (`read_story` / `read_activity` / `get_story_summary`): genuinely distinct actions on related-but-different data.

The bar for consolidation: same parameter shape, similar output length and structure, an LLM choosing between them today is choosing between near-synonyms.

#### Output channel (structuredContent)

2.0 adds structured output via MCP's native `structuredContent` field. The control plane is a single **connection-level** `output_channel` knob (`content` (default) / `structured` / `both`), set via the `PRTS_OUTPUT_CHANNEL` env var on Python and via query string / header / env on TypeScript. Structural tools (17) carry real structured payloads with chainable IDs and raw/label field pairs; narrative tools (6) stay content-only. The default `content` channel preserves the 1.x human-readable markdown output, so incapable clients (e.g. Chatbox) are unaffected without configuration.

**Design choice — channel, not a per-call format parameter.** The original roadmap proposed a per-call `output_format=markdown|json` parameter with 2.0 flipping the default to `json`. **That shape was rejected during design.** The primary consumer is an LLM agent, and JSON inflates prompt tokens ~15–30% versus markdown — which would negate the context-budget savings the tool-surface consolidation was built to deliver. Instead, markdown stays the always-on `content` text and structured data rides a separate channel; the two axes are orthogonal. The default is **not** flipped to JSON.

See [the 2.0 migration guide](docs/migration-1.x-to-2.0.md) for the per-tool channel mapping and client configuration.

#### Implementation parity (Python ↔ TypeScript)

2.0 narrows, but does not remove, the de-facto role split between the two implementations. Delivered in 2.0:

- npm and PyPI packages have an equivalent **capability surface** — the same 23 tool names, parameters, structuredContent payloads, and parity fixtures shared across both implementations.
- Environment variable names and defaults are unified (`PRTS_OUTPUT_CHANNEL`, `GAMEDATA_PATH`, `STORYJSON_PATH`, `GITHUB_TOKEN`, `GITHUB_MIRRORS`).

**Cross-transport parity — delivered in 2.3.0.** The original goal that both implementations support stdio **and** Streamable HTTP (Python gaining HTTP, TypeScript gaining stdio) was deferred beyond 2.0 and shipped in 2.3.0. Python selects transport via `PRTS_TRANSPORT` (stdio default | http); TypeScript selects via bin (`prts-mcp-ts`[-bun] = HTTP, `prts-mcp-ts-stdio` = stdio). Since 2.3.0 the deployment guidance is "choose by use case, not by language."

#### Cleanup

- Drop any 0.x-compat shims that survive into late 1.x.
- Drop the deprecated tool aliases introduced by the 2.0 migration plan (see consolidation section above).

#### 2.0 Non-Goals

- Not rewriting the MCP protocol layer.
- Not introducing new transports beyond stdio + HTTP.
- Not breaking data-sync semantics.
- **Not implementing a custom deferred-tool-loading scheme.** If MCP spec standardizes one (e.g. SEP-1821 merges), we adopt it; otherwise consolidation + description optimization is our answer.

---

### 2.7.0 — Shipped 2026-08-15

The former draft items for operator base skills (`get_operator_basic_info` carrying a bounded `building_skills` section, plus a `building_skills` scope on `search`) and skin/artwork metadata shipped in 2.7.0 — see the [project CHANGELOG](CHANGELOG.md) for details. The `operator_artwork(action="list")` skin-metadata enrichment under `LOCAL_IMAGE=true` was pulled forward from the former 2.8.0 candidate; that 2.8.0 placeholder was a target version only and never carried a theme.

### 2.8.0 — Shipped 2026-10-10

Theme: closed the three gaps in operator numeric queries — level-specific panels, per-level skill effects, and per-tier talent effects. See the [project CHANGELOG](CHANGELOG.md) for the shipped details.

- `get_operator_basic_info(name, action="skills")`: per-level effects of an operator's combat skills (Lv1-7 plus each mastery rank). `skill_table.json` is promoted to a validated dataset-contract entry.
- `get_operator_basic_info(name, action="stats", phase?, level?)`: an operator's panel at a specific elite phase and level, linearly interpolated between keyframes and calibrated against published PRTS Wiki panel values. Omitting phase/level returns every elite phase's Lv1/max panels plus trust/potential bonus summaries.
- `get_operator_basic_info` talent section additive extension: each talent slot gains per-tier candidates (unlock phase/level, potential rank); the existing top-tier `name`/`description` fields keep their semantics.
- `search` gains a `skills` scope: cross-operator keyword lookup over skill effects.
- The tool surface stays at 24. Skills and panels use an optional action on `get_operator_basic_info`; default `basic` retains the existing short profile, and each call returns only the selected content.
- This release excluded skill upgrade material costs, modules, and attack-range shapes; the 1.7 LTS tool surface did not change. Implementation-level details (data paths, placeholder syntax, interpolation and calibration specifics) live in the feature PRs' CHANGELOG entries.

### 2.8.1 — Shipped 2026-10-11

Roguelike story supplement catalogs now expose six events through existing story tools, including discovery, chapter reading, search, and character tracking. Older packs without the optional catalog remain supported; the tool count stays at 24.
