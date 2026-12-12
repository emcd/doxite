## Why

Static releases page maintenance currently lives inside `python-project-common`'s `emcdproj.website` Python package, coupling documentation and coverage publication to a single Python project template and hardcoding `sphinx-html` and `coverage-pytest` inputs (`python-project-common:todos/handbook/38`). Rewriting it as a standalone Rust crate and executable (`doxite`) provides a single, toolchain-free releases-pages publisher for Python, Rust, and package-free documentation repositories, unblocks the dissolution of `emcd-projects`, and lets each project template own its language-specific documentation and coverage layouts while `doxite` owns site assembly and publication mechanics.

## What Changes

- Introduce the `doxite` Rust library and CLI (`doxite survey` and `doxite update`) implementing full behavioral parity with `emcdproj.website` (`emcd-projects==1.62.3`) while reading and extending existing `website.tar.xz` publication archives, `versions.json`, and `provenance.json` without breaking compatibility.
- Generalize artifact ingestion from hardcoded `sphinx-html`/`coverage-pytest` to a declared species contract supporting both Python (`sphinx-html`, Cobertura XML `coverage-pytest`) and Rust (`rustdoc`, lcov `coverage-llvm-cov`) out of the box, with custom species declarable in TOML configuration.
- Adopt the fleet Plan, Gate, Apply mutation discipline (`home:procedures/design/1`): pure planning against a bound archive/ref baseline with zero live mutation (including on confirmed remote absence), staged tree construction with single-write `versions.json`, deterministic `website.tar.xz` archive packing, advisory local locking with post-lock re-validation, rollback-safe local commit with `website.tar.xz` as the authoritative local checkpoint, and compare-and-swap (`--force-with-lease`) push of the exact prepared commit SHA.
- Embed default templates from `data/templates/` via `include_dir!` and support layered project/user template and configuration discovery via `approots` (`0.4.1`) with direct `VcsDiscovererGit` project-root discovery (`Ok(None)`-only fallback), canonical `doxite/general.toml` configuration (always the write target), an isolated backwards-compatible read-only fallback for legacy `.auxiliary/configuration/website.toml` (emitting a warning and proceeding with `doxite/general.toml` when both exist), and `symlink_metadata`-based fail-closed handling for dangling symlinks and broken entries.
- Establish `doxite` as the future canonical home for `publication-tracks` and `publisher-robustness` while normatively referencing `documentation-common`'s `docs-url-migration` (`aa30c21` / `v1.0.9`) by pinned version for shared-docs URL policy and legacy-link inventory content. `documentation-common` keeps its `publication-tracks` and `publisher-robustness` specs canonical and frozen until `doxite` is approved and cut over, then archives them in the same batch with a pointer and version pin to `doxite`.
- Define the `xrepo--documenter` caller contract, staged parity comparison gate against `emcdproj` `1.62.3`, and per-move operator-gated cutover sequence (cutover before or atomically with `emcd-projects` dissolution, rollback by re-pinning `emcd-projects`).
- **BREAKING (CLI surface at template cutover only):** drops the `emcdproj website` command prefix in favor of top-level `doxite survey` and `doxite update`, while preserving flag names (`--use-extant`, `--production`, `--configuration`, `--legacy-inventory`). Existing `emcdproj` callers are unaffected until each template explicitly cuts over.

## Capabilities

### New Capabilities

- `publication-tracks`: Explicit tag-driven track configuration, explicit per-project `version-scheme` (`pep440` default or `semver`) for deterministic version validation, ordering, and tie handling, case-sensitive glob namespace matching, alias selection (`stable`, `development`, floating majors, exact-tag), and collision/ambiguity rejection.
- `site-assembly`: Multi-language artifact species model (`sphinx-html`, `coverage-pytest`, `rustdoc`, `coverage-llvm-cov`, and custom config species), Cobertura XML and lcov coverage extraction, embedded and layered Jinja2 rendering (`index.html`, top-level and versioned `coverage.svg`), single-write `versions.json`, per-release `provenance.json`, and deterministic `website.tar.xz` archives.
- `publisher-robustness`: Plan-Gate-Apply publication lifecycle, local advisory locking, safe archive extraction and symlink confinement, retained-history verification, legacy-link inventory and HTML anchor ID validation (normatively referencing `documentation-common`'s `docs-url-migration`), strict release-tag provenance verification, and compare-and-swap Git publication.
- `cli-and-discovery`: `doxite` CLI (`survey` and `update`), `approots`-backed VCS project-root, configuration, and template-override discovery with legacy `website.toml` compatibility, and the `xrepo--documenter` migration and cutover contract.

### Modified Capabilities

<!-- None: initial capabilities for doxite. -->

## Impact

- **Repository (`doxite`):** New library modules under `src/`, CLI entrypoint in `src/bin/doxite.rs`, embedded templates under `data/templates/`, hermetic unit/integration/property test suites under `tests/`, and consumer custom CI gates in `.github/workflows/local--tester.yaml` and `.github/workflows/local--releaser.yaml`.
- **Dependencies:** Adds crates including `minijinja` + `minijinja-contrib`, `approots` (`0.4.1`), `include_dir`, `clap`, `serde`, `serde_json` (`preserve_order`), `indexmap`, `toml`, `pep440_rs`, `semver`, `tar`, pure-Rust `lzma-rust2`, `sha2`, `quick-xml`, `html5gum`, `time`, `tempfile`, `thiserror` (using Rust 1.98 `std::fs::File::lock` for advisory file locking).
- **Downstream templates and documentation:**
  - `python-project-common`: `emcdproj.website` behavior stays frozen during the port; `xrepo--documenter.yaml` cutover happens in a separate operator-gated change after staged parity verification against `emcdproj` `1.62.3`, sequenced before or atomically with `emcd-projects` dissolution.
  - `rust-project-common`: consumes `doxite` in a follow-up Rust documentation/coverage publication workflow using `rustdoc` and `cargo-llvm-cov` `lcov.info` artifacts.
  - `documentation-common`: remains canonical for `docs-url-migration` (`aa30c21` / `v1.0.9`) and keeps `publication-tracks`/`publisher-robustness` canonical and frozen until `doxite` cutover, when they are archived with a pointer/pin to `doxite`.
- **Notebook backlog addressed by this change:** Resolves `doxite:todos/publication/1` (VCS anchor discovery), `doxite:todos/publication/2` (local concurrency lock), `doxite:issues/publication/1` (template render error context), `doxite:issues/publication/2` (single-write `versions.json`), and `doxite:issues/publication/3` (reproducible archive packing); advances `python-project-common:todos/handbook/38`.
- **Governance:** Cutover itself is flagged as a likely Tier-2 (Advisor) escalation trigger (new publishing authority and shared-state migration) after Tier-1 review.
