# CLI and Discovery Specification

## Purpose

Defines the `doxite` CLI (`survey` and `update`), `approots`-backed project, configuration, and template-override discovery (including fail-closed `symlink_metadata` probes and read-only legacy `website.toml` fallback), and the staged cutover contract for downstream CI callers.

## Requirements

### Requirement: Doxite command-line interface
The `doxite` executable SHALL expose two subcommands:
- `doxite survey [--use-extant] [--project-anchor <PATH>]`: strictly read-only inspection (never acquires `.doxite.lock`, never performs recovery writes, and never mutates `.auxiliary/artifacts/website`, `.auxiliary/publications/website.tar.xz`, `refs/heads/publication`, `refs/remotes/origin/publication`, or `FETCH_HEAD`). Local `survey` reads `versions.json` directly in memory from the authoritative local checkpoint `.auxiliary/publications/website.tar.xz` whenever that archive exists (ensuring authoritative output even in the split window after archive rename and before tree swap when an older `.auxiliary/artifacts/website/versions.json` still exists), falling back to `.auxiliary/artifacts/website/versions.json` only when no `website.tar.xz` exists. `survey --use-extant` fetches `origin/publication` via `git fetch --no-tags --no-write-fetch-head --refmap=` into a per-plan ref `refs/doxite/fetch/<nonce>`, reads `versions.json` in memory from the fetched archive (materializing LFS into a plan-owned `TempDir` if needed), cleans up its per-plan ref and `TempDir`, and prints each version, `(latest)` marker, and comma-separated available species (or clear status when no manifest/versions exist).
- `doxite update <VERSION> [--use-extant] [--production] [--configuration <PATH>] [--legacy-inventory <PATH>] [--templates <PATH>] [--project-anchor <PATH>]`: executes the Plan, Gate, Apply publication pipeline for `<VERSION>`.

Running `doxite update --help` MUST display `--configuration` and `--legacy-inventory` options so CI track-support probes remain verifiable.

#### Scenario: Survey lists published versions read-only from authoritative state and marks latest
- **WHEN** `doxite survey` runs in a split window where a newly committed `.auxiliary/publications/website.tar.xz` coexists with an older `.auxiliary/artifacts/website/versions.json`, or `doxite survey --use-extant` runs against a remote `origin/publication`
- **THEN** local `survey` reports the authoritative `website.tar.xz` manifest (not the stale tree), `survey --use-extant` reports the remote manifest, and neither mutates `.auxiliary/artifacts/website`, `.auxiliary/publications/website.tar.xz`, `refs/heads/publication`, `refs/remotes/origin/publication`, or `FETCH_HEAD`

#### Scenario: Update help advertises track and inventory flags
- **WHEN** CI runs `doxite update --help`
- **THEN** the help output exits 0 and includes `--configuration` and `--legacy-inventory`

### Requirement: Approots-backed project, configuration, and template discovery
The publisher SHALL use `approots` (`0.4.1`) for VCS-based project root discovery and layered configuration and template-override discovery, matching defensively on `Provenance` (and `DirectoryClass`):
- **Project anchor:** Explicit `--project-anchor` takes precedence; otherwise call `approots::VcsDiscovererGit::discover(start, local_scope)` directly (pinning local scope so linked worktrees anchor locally, with no Cargo devfile requirement so Python, Rust, and package-free Git repositories work identically). Fall back to canonicalized CWD **only** on confirmed absence (`Ok(None)`); any discovery error (`Err(...)`, such as bare repository, unsupported topology, or unreadable start) MUST fail closed with a typed error.
- **Absent vs present broken entries (`symlink_metadata`):** Because `approots` `0.4.1` `LayeredRoots::resolve_roots` tolerates `NotFound` and delegates per-file policy to callers, `doxite` MUST inspect every candidate config file, template override directory, and template file with `std::fs::symlink_metadata` (`lstat`) before falling through. Only genuine absence (`NotFound` with no broken/unreadable parent component) MAY advance to a lower-precedence tier. A present dangling symlink, non-regular entry (where a regular file is expected), non-directory (where a template directory is expected), permission error, or malformed file MUST fail closed immediately at that tier without falling through to user config, defaults, or embedded templates.
- **Configuration precedence:**
  1. Explicit `--configuration <PATH>`: short-circuits discovery; any missing, dangling, non-regular, unreadable, or malformed target fails closed immediately.
  2. Project tier — canonical `approots`-managed `<project>/.auxiliary/configuration/doxite/general.toml` (via `approots` `local_root`, also the sole target for any config writes) with an isolated, removable backwards-compatibility **read-only** shim for legacy `<project>/.auxiliary/configuration/website.toml`: inspect `doxite/general.toml` with `symlink_metadata` first. If `doxite/general.toml` exists as a directory entry, it MUST resolve to a readable regular TOML file (any broken/dangling/unreadable/malformed fault aborts immediately without falling back to `website.toml`, user config, or defaults); if valid AND legacy `.auxiliary/configuration/website.toml` also exists (`symlink_metadata`), proceed with `doxite/general.toml` and emit a clear warning on `stderr` noting that the legacy file is ignored and should be removed. Only when `doxite/general.toml` is confirmed genuinely absent (`NotFound`), probe legacy `.auxiliary/configuration/website.toml` with `symlink_metadata` for backwards-compatible reads (failing closed on any broken/dangling/unreadable/malformed entry without falling through to user config or defaults).
  3. User platform tier (`approots` `platform_root(DirectoryClass::Configuration)` → `general.toml`): probed only when both project paths are confirmed genuinely absent; any present broken/dangling/unreadable/malformed entry fails closed without falling through to defaults.
  4. Baked-in defaults: activated only when all higher tiers are confirmed genuinely absent.
- **Template precedence:** Explicit `--templates <DIR>` > `LayeredRoots` (project-local `<project>/.auxiliary/data/doxite/templates`, then user platform `templates`) > compile-time embedded `data/templates/`. Per-file lookup skips genuinely absent layers/files and fails closed on any broken/dangling/unreadable layer directory or template file.

#### Scenario: Subdirectory invocation discovers Git project anchor and refuses discovery errors
- **WHEN** `doxite survey` runs from a nested subdirectory inside a Git repository without `--project-anchor`
- **THEN** `doxite` resolves the local Git worktree root via `VcsDiscovererGit::discover` and locates `.auxiliary/` beneath it; outside any Git repository (`Ok(None)`), it falls back to canonicalized CWD; on a discovery error (`Err(...)`, such as a bare repo), it fails closed with a typed discovery error

#### Scenario: Dangling project config symlink fails closed instead of falling back
- **WHEN** `.auxiliary/configuration/doxite/general.toml` (or `.auxiliary/configuration/website.toml` when `doxite/general.toml` is absent) is a dangling symlink while a valid lower-precedence config or baked-in default exists
- **THEN** `doxite` detects the present broken entry via `symlink_metadata` and fails closed without falling through to legacy `website.toml`, user config, or baked-in defaults

#### Scenario: Canonical general.toml takes precedence with warning while legacy website.toml works as read-only fallback
- **WHEN** a repository contains `.auxiliary/configuration/website.toml` and `doxite/general.toml` is genuinely absent
- **THEN** `doxite` reads `website.toml` as the backwards-compatible project configuration; when both `.auxiliary/configuration/doxite/general.toml` (valid) and `.auxiliary/configuration/website.toml` exist, `doxite` uses `doxite/general.toml`, emits a warning on `stderr` advising removal of legacy `website.toml`, and completes without failing publication

#### Scenario: Project template override takes precedence while dangling override fails closed
- **WHEN** `<project>/.auxiliary/data/doxite/templates/website.html.jinja` exists as a readable regular file
- **THEN** `doxite` renders `index.html` from the project override while loading `coverage.svg.jinja` from the embedded fallback; if `website.html.jinja` is a dangling symlink or unreadable, `doxite` fails closed instead of falling back to user or embedded templates

### Requirement: Caller migration and staged cutover contract
Cutover of `python-project-common`'s `xrepo--documenter.yaml` from `emcd-projects` (`1.62.3`) to `doxite` SHALL satisfy the fleet staged-cutover and software-home-extraction contract:
- Preserve the caller-visible workflow and filesystem contract: optional-with-default `doxite-version` input (replacing `emcd-projects-version`), `.auxiliary/publications/website.tar.xz` archive, `.auxiliary/artifacts/website` output directory for `GITHUB_OUTPUT`, Pages artifact upload on tags, staged-receipts upload (`website-staging--${{ github.run_id }}`) on non-production, `hatch --env develop version` version detection, `needs_tracks` detection including symlink checks, `--help` track-support probing with explicit remediation messaging, and workflow-owned concurrency and credential controls (`concurrency: group: publication-${{ github.repository }}`, `cancel-in-progress: false`, and deployment credentials restricted to the trusted publication job after staged validation).
- Require staged parity comparison running both `emcdproj` `1.62.3` and `doxite` on identical copies of real publication archives and artifacts covering BOTH a default-track Python repository (with coverage) AND `documentation-common`'s live shape (`.auxiliary/configuration/website.toml` with `[tracks.v1]` only, no `stable`/`development`, raw-blob archive), plus a CI-shaped fixture with both `doxite/general.toml` and legacy `website.toml` asserting clean non-hanging completion using `doxite/general.toml` with a `stderr` warning (and verifying explicit `--configuration` short-circuits auto-detection even when both exist, while a broken/dangling `doxite/general.toml` still fails closed). Diff output trees, `versions.json`, `provenance.json`, `index.html`, and `coverage.svg`, with any unexpected drift blocking cutover. Intended deltas (deterministic tar metadata, single-write JSON, and minimal-tree `publication` commits containing only the archive + preserved ancestor-chain `.gitattributes`) MUST be explicitly recorded alongside an assertion that no consumer reads non-tarball files from `publication` branches.
- Sequence cutover before or atomically with `emcd-projects` dissolution (never dissolution-first), gated per move on operator approval with re-pin rollback to `emcd-projects==1.62.3`.

#### Scenario: Staged parity comparison covers default and website.toml shapes and catches drift
- **WHEN** `doxite` and `emcdproj` `1.62.3` run on identical read-only copies of a default-track Python archive and `documentation-common`'s `[tracks.v1]` `website.toml` archive
- **THEN** the staged comparison verifies identical `versions.json`, `provenance.json` structure, HTML links, and rendered coverage badges, records intended deltas explicitly, and blocks cutover on any unrecorded drift
