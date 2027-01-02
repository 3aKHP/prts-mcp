# PRTS-MCP Status

[简体中文](STATUS.zh-CN.md)

## Branch and Release Lines

| Line / Branch | Current State |
| --- | --- |
| Public stable (`main`) | [`3.4.0`](https://github.com/3aKHP/prts-mcp/releases/tag/v3.4.0) (native Rust), published on npm (`latest`), PyPI, crates.io, GitHub Releases, and GHCR (`:latest`, `:3`). |
| Active development (`develop`) | `3.4.1-dev.0` (native Rust Cargo project at the repository root). |
| `lts/2.8` | Python and TypeScript 2.8.x maintenance branch (latest patch `2.8.2`, `2.8.1` feature baseline, 24 tools). |
| `lts/1.7` | Python and TypeScript 1.7.x maintenance branch (latest patch `1.7.3`, `1.7.0` feature baseline, 32 tools). |
| LTS End of Life | Both `lts/2.8` and `lts/1.7` are supported through **2027-07-02**. |

## 3.x Architecture and Repository Layout

- **Runtime**: Native Rust server at the repository root with a statically linked C regular-expression engine (`vendor/quickjs-regexp/`), requiring no JavaScript or Python business runtime.
- **Capabilities**: 26 MCP tools (`25` when `IMAGES_ENABLED=false`), supporting both legacy session-based and modern stateless (`2026-07-28`) MCP protocol eras over Streamable HTTP and stdio, with generation-aware background sync for game tables, levels, stories, and artwork.
- **Entry Point Defaults**:
  - `prts-mcp` (native binary, Cargo install, and npm main package) defaults to Streamable HTTP (`:3000/mcp`); set `PRTS_TRANSPORT=stdio` for stdio mode.
  - `prts-mcp-ts`, `prts-mcp-ts-bun` (HTTP), and `prts-mcp-ts-stdio` (stdio) preserve fixed 2.x transport modes on top of the Rust binary.
  - `prts-mcp-ghcr` (Docker image entrypoint, also used by the 3.2.2+ PyPI wheel bridge) preserves default `stdio`; set `PRTS_TRANSPORT=http` for HTTP mode.
  - `prtsctl` (added on the 3.2.2 line) provides management subcommands (`config`, `doctor`, `data`, `service`, `runtime`, `serve`, `completion`) without starting the server when invoked with no arguments.
- **Repository Structure**: The root directory holds `Cargo.toml`, `src/`, `native/`, `vendor/`, `tests/`, `contracts/`, `tools/`, `packaging/`, and `Dockerfile`. Legacy Python and TypeScript implementations are maintained on `lts/2.8` and `lts/1.7` (see [LTS Policy](docs/dev/LTS.md)). Code and third-party content licensing are documented in [LICENSE](LICENSE) and [NOTICE](NOTICE).

## 3.4.0 — Architecture Hardening, Release Signing & v2 Probe Retirement

Combines internal architecture, concurrency, and storage hardening with cross-repo algorithm-agile release signing and `images2-*` auto-discovery probe retirement while keeping zero-config 3.x upgrades, SQLite `user_version=1`, and the **26-tool** surface unchanged (#421–#435): enforces fail-closed detached release signature verification (`manifest.json.sig` for game data and `index.json.sig` for `images-*` artwork, Minisign prehashed `ED`, [ADR-0031](docs/dev/adr/ADR-0031-release-signing-and-agile-keyring.md)) against the embedded dual-key official keyring (`contracts/trusted-keys.json`) on the default source with strict `tag`/`file` binding, per-source paired fetching, and closure of the legacy non-`datarev-*` HTTP 404 manifest bypass; adds optional `PRTS_DATA_SOURCE_PUBKEY` enforcement for custom `PRTS_DATA_SOURCE_REPO` sources and reports effective signature policy in `prtsctl config show` and `prtsctl doctor`; retires the automatic `images2-*` discovery probe in `src/sync/images_sync.rs` while retaining read-only v2 parsing compatibility ([ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md)); decouples module boundaries via `src/contracts/`, isolates blocking SQLite/JSON/local-artwork queries and `/debug/*` snapshots onto bounded workers with 30s deadlines and cooperative cancellation, caps native regex execution at 16 MiB per call, and hardens storage path validation, SQLite admission/inspection, local PNG verification, modern MCP envelope/header validation, sync diagnostic redaction, unified `GITHUB_MIRRORS` validation, Wiki XML/entity parsing, and `issue-seal` CI script integrity.

## 3.3.3 — Native Regex, Transport, Sync & Input-Boundary Security Hardening

Delivers comprehensive security and stability hardening across the 3.x Rust server while preserving `HOST=0.0.0.0` defaults, SQLite schema compatibility, and the frozen v2.8.1 tool contract (#410–#416): sizes `native/regexp.c` capture/register slots to QuickJS `libregexp`'s 765-slot maximum with pre-exec `lre_get_alloc_count` and `c_int::MAX / 2` UTF-16 checks and fixes `vendor/quickjs-regexp/libunicode.c` OOM cleanup (`SOURCE.json` updated); enforces JavaScript `MAX_SAFE_INTEGER` bounds, non-nullable `read_activity.page`, and overflow-safe pagination slicing; fixes MediaWiki artwork LRU cache eviction indexing and hardens Wiki redirects, body limits, 128-level XML nesting depth, and `get_imageinfo` title matching; hardens sync activation leases (RAII `LeaseGuard`), mirror filtering with redacted warnings, stalled-body mirror fallback with isolated `.part` atomic commits, fail-closed discovery on untrusted or missing `datarev-*` assets, manifest-before-ZIP verification, 128 MiB game-data ZIP/SQLite decompression bounds, and canonical image-generation containment; caps HTTP `/mcp` request bodies (2 MiB), JSON-RPC batches (64 items / 32 MiB batch response budget), and Legacy sessions (1,024 LRU, even when idle timeout is disabled) with an RFC 6454 `/mcp` `Origin` guard (requiring public `Host`/`X-Forwarded-Host` and `X-Forwarded-Proto` forwarding on HTTPS reverse proxies serving browser clients) and resilient Unix/Windows control-plane accept loops; and hardens release workflows with 40-char Action SHA pins, verified `rustup-init` `1.29.4` and `npm@11.21.0` installers, `native-v6-*` C/FFI cache invalidation, and Linux npm `libc: ['glibc']` array metadata.

## 3.3.2 — Stronghold Protocol Historical Season Archive, Legacy SSE/Ping & Rerun Hardening

Adds consumer support for optional retired Stronghold Protocol season and version archives (`zh_CN/gamedata/excel/_akdp/stronghold_protocol.json`, `prts-mcp-stronghold-archive/v1`, [ADR-0029](docs/dev/adr/ADR-0029-stronghold-historical-archive.md)) across unpacked JSON, bundled ZIP (`prts-mcp-bundle/v2`), and SQLite backends with zero SQLite schema changes, allowing archived `act1autochess` and `act2autochess` seasons and retired `AUTOCHESS` versions to mount cleanly alongside live `activity_table.json` without cross-version metadata splicing. Fixes legacy Streamable HTTP idle SSE stream cleanup and restores legacy HTTP/stdio `ping` handling, hardens CI/release failed-job reruns via attempt-isolated pre-collect artifacts and deterministic per-platform same-attempt selection in `collect.mjs` (keeping final release candidates immutable), strengthens Integrated Strategies duplicate-name monthly-squad and search-snippet regression tests, and aligns Legacy MCP protocol version documentation (`2025-11-25`).

## 3.3.1 — Stronghold Protocol Multi-Version VFS, Archived Bundled Data & Release Hardening

Adds full per-version Stronghold Protocol (`AUTOCHESS`) VFS views under `/stronghold_protocol/<season_id>/versions/<version_id>/...` with view-scoped links and explicit `path_prefix` search ([ADR-0027](docs/dev/adr/ADR-0027-stronghold-multiversion-vfs.md)). Switches bundled read-only fallback data across npm (`@3akhp/prts-mcp-data`), native archives, and Docker images to three unextracted ZIP archives under `prts-mcp-bundle/v2` (`layout: "archives"`, [ADR-0028](docs/dev/adr/ADR-0028-bundled-archive-data-storage.md)), shrinking `@3akhp/prts-mcp-data` from 4,011 files / ~522 MB unpacked to 8 files / ~60.6 MB unpacked while keeping full build-time validation, generation-cached read-only ZIP access, and `prtsctl data verify` support. Restores nested third-party license notices in PyPI wheels with end-to-end PEP 639 verification, hardens GHCR publication with fail-closed preflight and bounded readback retries, and accelerates CI and npm release publication via `main` native cache warming, OS-family MSRV deduplication, and two-wave npm publishing.

## 3.3.0 — Gamemode VFS Architecture, Sync Hardening & MITNC-1.0

Introduces the Linux VFS-style gamemode mount tree (`list_modes`, `get_mode_entry`, and `search(scope="modes", path_prefix=...)`) bringing the tool surface to **26 tools** (`25` when `IMAGES_ENABLED=false`) across Integrated Strategies (`rogue_1`–`rogue_6` core categories, theme modules, note-title ending lookup, and member monthly-squad lookup) and Stronghold Protocol (versioned `AUTOCHESS` and legacy `AUTOCHESS_SEASON` seasons, per-mode boss HP, strategy owners/restrictions, base vs. elite operator comparison, garrison traits, bonds, and equipment recipes) with zero SQLite schema changes (`user_version=1`). Also restricts `GITHUB_TOKEN` strictly to direct GitHub Release list requests, adds post-quantum encrypted diagnostic context support (`issue-seal` / `private-context:v1`), refreshes locked Rust/PyPI packaging dependencies, and relicenses project-owned source code and documentation to `MITNC-1.0` (`LicenseRef-MITNC-1.0`, [ADR-0026](docs/dev/adr/ADR-0026-mitnc-source-license.md)).

## 3.2.5 — Stabilization, Five-Channel Verification & Milestone Release

The `3.2.x` milestone closing release (`Blade Signifier`): adds read-only disk-space headroom diagnostics to `prtsctl doctor`, offloads v1 local artwork SHA-256 verification to `spawn_blocking` with streaming `ring` hashing, lists all five distribution channels in generated GitHub Release notes, speeds up npm publication via layered dependency-wave verification, and completes a full-repository public documentation audit.

## 3.2.4 — Artwork Fix and Dependency Maintenance

Wiki artwork downloads default to an 8 MiB limit (configurable via `PRTS_MAX_IMAGE_BYTES` in the environment or TOML) while preserving original image bytes. The `zip` crate was upgraded to `9.0.5`, and locked dependency license inventory generation and CI verification were added.

## 3.2.3 — Unified Application Configuration

Unified TOML configuration now covers network proxies, extra Wiki CA certificates, and local management settings alongside existing runtime options. Both server and `prtsctl` entry points share this startup configuration with environment overrides taking precedence; changes to network or control-channel settings take effect after a restart. See the [CLI guide](docs/admin/cli.md).

## 3.2.2 — Management CLI and Native PyPI Distribution

- **Management CLI (`prtsctl`)**: Adds local configuration management, diagnostics, one-shot data sync, `systemd` lifecycle commands, and opt-in local runtime administration.
- **Distribution**: PyPI distributes five-platform native Rust wheels (`Python >= 3.11`, without bundled fallback data), while Cargo installation provides all six public binaries. See the [CLI guide](docs/admin/cli.md) and [release candidates](docs/dev/RELEASE-CANDIDATES.md).

## 3.2.1 — Cargo Source Distribution

The `crates.io` channel installs the native Rust server from source (requiring `Rust >= 1.89` and a C compiler) without bundled fallback game data. See [release candidates](docs/dev/RELEASE-CANDIDATES.md#5-cargo-源码发行) for verification and publishing details.

## 3.2 — SQLite Default and v2 Artwork

- **SQLite default**: Game data uses the SQLite backend by default. When none of `PRTS_DATA_BACKEND`, `PRTS_DATA_DB`, or custom JSON paths are set, JSON fallback serves requests until a validated database is ready, after which new requests switch automatically. Explicitly selecting SQLite or `PRTS_DATA_DB` disables JSON fallback, while `PRTS_DATA_BACKEND=json` continues using existing JSON volumes.
- **v2 artwork**: Local artwork synchronization added v2 multipart release parsing alongside v1. Under [ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md), AKDP production activation of `akdp-images/v2` (`images2-*`) was formally cancelled (remaining on signed v1), and `3.4.0` disables the automatic `images2-*` discovery probe while retaining read-only parsing compatibility. See [data and sync](docs/admin/data-and-sync.md).

## 3.1.3 — Custom GitHub Data Source

Setting `PRTS_DATA_SOURCE_REPO=owner/repo` selects a compatible GitHub repository for data and local artwork synchronization using isolated directories, while default-source deployments keep their existing paths and volumes. See [data and sync](docs/admin/data-and-sync.md#发布签名与自定义-github-数据源).

## 3.1 — Optional SQLite Backend

Version 3.1 introduced opt-in SQLite support via `PRTS_DATA_BACKEND=sqlite` or `PRTS_DATA_DB` while keeping JSON as the default and preserving all tool contracts and existing JSON volumes.

## 3.0 Migration Progress

- **M0–M1 (Scope & Root Import — Complete)**: Froze the TS/v2.8.1 behavioral baseline (`contracts/`), isolated `lts/2.8` maintenance publishing, imported the Rust implementation to the repository root, and established Rust CI and source-package verification.
- **M2 (Multi-Platform Native, npm & Docker Packaging — Complete)**:
  - **M2A**: Verified native builds, ABI baselines (Linux `glibc 2.28`, Windows static CRT, macOS `14.0`), and standalone archive execution across all 5 target platforms (`linux-x64`, `linux-arm64`, `windows-x64`, `darwin-arm64`, `darwin-x64`; see [NATIVE-PLATFORMS.md](docs/dev/NATIVE-PLATFORMS.md)).
  - **M2B**: Verified the 9-package npm layout (`prts-mcp`, `prts-mcp-ts`, `@3akhp/prts-mcp-runtime`, `@3akhp/prts-mcp-data`, and 5 platform packages) with bundled read-only fallback data across all 5 platforms (see [NPM-DISTRIBUTION.md](docs/dev/NPM-DISTRIBUTION.md)).
  - **M2C**: Verified Linux `x64`/`arm64` Docker images and backward-compatible volume layouts (see [DOCKER-DISTRIBUTION.md](docs/dev/DOCKER-DISTRIBUTION.md)).
- **M3 (Candidate Release Automation — Complete)**: Published [`3.0.0-alpha.3`](https://github.com/3aKHP/prts-mcp/releases/tag/v3.0.0-alpha.3) via `.github/workflows/release-rust.yml` with npm OIDC provenance across all 9 packages, 44 GitHub Release assets, and dual-architecture GHCR manifests, while keeping `latest` and LTS channels untouched (see [RELEASE-CANDIDATES.md](docs/dev/RELEASE-CANDIDATES.md)).
- **M4 (Candidate E2E, Upgrade & Rollback — Complete)**: Verified `3.0.0-alpha.3` on WSL across the full 24-tool harness, real MCP client operator/artwork workflows, game-data and artwork baseline/delta sync, and live upgrade/rollback against npm `2.8.1` user volumes (see [E2E.md](docs/dev/E2E.md)).
- **M5 (Stable 3.0.0 Release — Complete)**: `3.0.0-rc.3` passed production lifecycle observation, including a natural data and image generation update, and same-load memory comparison against 2.8.1. `3.0.0` was released from `main` with `latest` promoted on npm, GHCR, and GitHub Releases, then back-merged to `develop`. Standalone `crates.io` publication, management CLI, and new feature work are scheduled after 3.0.0.

## Release History (Python / TypeScript)

The table below summarizes all published 1.x and 2.x releases (including 1.7 LTS maintenance patches). For complete release notes and per-version change lists, see [CHANGELOG.md](CHANGELOG.md).

| Version | Date | Highlights |
|------|------|------|
| 2.8.2 | 2026-10-22 | LTS: distrust compromised eMudhra CA roots (backport of the 3.1.2 security response) |
| 2.8.1 | 2026-10-11 | Supplementary roguelike story catalog: discovery, reading, search, and character tracking for six events; backward compatibility with older data packs |
| 2.8.0 | 2026-10-10 | Detailed operator stats: interpolated attributes, per-level skill effects, per-tier talent effects, and the `skills` search scope; sync compatibility with hyphenated `versionId` values |
| 2.7.4 | 2026-09-15 | Consistent idle HTTP session eviction across both implementations: Python support for `SESSION_IDLE_TIMEOUT_MS`; TS rescheduling based on remaining timeout and strict decimal parsing |
| 2.7.3 | 2026-09-05 | Data revision discovery (`datarev-`) and validation; downgrade prevention during cache recovery; consistent chapter summaries |
| 2.7.2 | 2026-08-22 | Consistent quoting of echoed IDs in both implementations; code-point ordering for artwork and item lists |
| 2.7.1 | 2026-08-18 | Image sync applies the complete AKDP delta chain (#179); consistent fallback for malformed `building_data` across both implementations (#178) |
| 2.7.0 | 2026-08-15 | Operator base skills (`basic_info` section and `building_skills` search scope); skin metadata for local artwork; completion of the 2.7 module refactoring |
| 2.6.2 | 2026-08-12 | GameData pair idempotency fix: unchanged sync cycles no longer replace activation metadata or clear caches (#152) |
| 2.6.1 | 2026-08-10 | Safe rendering of nested template fields and malformed-response handling; event-story page validation and out-of-range messages |
| 2.6.0 | 2026-08-09 | MCP SDK v2 support for both protocol eras; artwork support for Amiya forms; aggregate metrics, six-session memory benchmark, and canary comparison |
| 2.5.2 | 2026-08-09 | Security updates to npm production dependencies; direct AKDP enemy database support; scalar story `Decision` values; artwork token ownership validation |
| 2.5.1 | 2026-08-07 | GameData pair retry fix; fail-open behavior for manifest 404 responses; image SHA-256 validation; Node 24 in CI |
| 2.5.0 | 2026-08-07 | Operator artwork tool `operator_artwork`; data source switched to `arknights-data-pipeline`; TS stdio HTTP leak fix |
| 2.4.0 | 2026-07-29 | Auto-sync for long-running services; atomic paired publication of GameData excel/levels; cross-process coordination and lock renewal on shared volumes |
| 2.3.1 | 2026-07-10 | Security updates to TypeScript production dependencies; synchronized npm lockfile bin metadata for `prts-mcp-ts-stdio` |
| 2.3.0 | 2026-07-08 | Transport parity: Streamable HTTP added to Python and stdio to TypeScript; both implementations support both transports |
| 2.2.0 | 2026-07-08 | Bun becomes the default TypeScript production runtime in Dockerfile/CI/scripts; Node retained as an optional path |
| 2.1.0 | 2026-07-07 | Bun officially supported as an optional TypeScript runtime; new `prts-mcp-ts-bun` command and Bun Dockerfile |
| 2.0.2 | 2026-07-07 | TS HTTP MCP smoke harness; candidate Bun runtime path; fixes to `search_prts` redirect resolution and technical-page filtering |
| 2.0.1 | 2026-07-03 | Fixed output-channel wrapping in `list_story_events` when story data is missing; unified TS text-result helper; additional MCP example configuration |
| 2.0.0 | 2026-07-03 | Tool consolidation from 32 to 23 tools and connection-level output channel (`structuredContent`) |
| 1.7.3 | 2026-10-22 | LTS: distrust compromised eMudhra CA roots (backport of the 3.1.2 security response) |
| 1.7.2 | 2026-09-26 | LTS: shared sync metadata compatibility and atomic writes; mirror normalization; fixes to pagination, Unicode ordering/regex, story decisions, and enemy databases; dependency security updates |
| 1.7.1 | 2026-07-10 | LTS: PRTS search redirects and technical-page filtering; Docker offline fallback data; security updates to TS production dependencies |
| 1.7.0 | 2026-07-02 | 1.7 LTS baseline: story character tracking and module separation (32 tools) |
| 1.6.1 | 2026-06-03 | Operator Record discovery and search-cache improvements (30 tools) |
| 1.6.0 | 2026-05-28 | Integrated stage enemy data and item/material data (29 tools) |
| 1.5.0 | 2026-05-25 | Stage data domain: `list_stages`, `get_stage_info`, and `search_stages` (24 tools) |
| 1.4.2 | 2026-05-25 | Fixed Streamable HTTP session-pool 400 errors |
| 1.4.1 | 2026-05-19 | Production fixes: ZipStore caching, session leaks, `httpx` reuse, and cross-implementation parity fixes |
| 1.4.0 | 2026-05-19 | Template extraction tool and enemy catalog with combat attributes |
| 1.3.1 | 2026-05-19 | Fixed operator ID collisions with same-name trap/token entities |
| 1.3.0 | 2026-05-18 | Deeper PRTS integration: chapter lists, category tags, and link traversal |
| 1.2.0 | 2026-05-14 | Story summary tool and LLM pipeline |
| 1.1.1 | 2026-05-14 | PRTS API fix: `action=parse` replaces `prop=extracts` |
| 1.1.0 | 2026-05-14 | Full-text search tool |
| 1.0.0 | 2026-05-13 | Initial stable release with frozen 1.x tool interface |
