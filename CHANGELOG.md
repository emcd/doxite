# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.1] - 2026-12-15

### Added

- First-party composite GitHub Action (`.github/actions/setup-doxite`) for
  downloading pinned `doxite` release binaries on Linux and macOS (`x86_64` and
  `arm64`) with mandatory SHA-256 checksum (`SHA256SUMS.txt`) and scoped
  Sigstore build-provenance (`gh attestation verify`) verification before
  atomic installation and `PATH` exposure.
- Hermetic integration test suite for `setup-doxite` and GitHub Actions
  installation documentation in `README.md`.

## [0.1.0] - 2026-12-14

### Added

- Initial release: library crate and `doxite` CLI (`survey` and `update`) for
  assembling versioned static documentation and coverage sites.
- Explicit tag-driven publication tracks (`stable`, `development`, floating
  majors, and `exact-tag` tracks) with PEP 440 and SemVer 2.0.0 version
  ordering, deterministic display tie-breaking, and `fnmatchcase` namespace
  matching.
- Built-in artifact species for Python (`sphinx-html`, Cobertura XML
  `coverage-pytest`) and Rust (`rustdoc`, LCOV `coverage-llvm-cov`, including
  report-only LCOV without HTML), plus custom `[species.<id>]` TOML
  declarations and SVG coverage badge generation.
- Embedded default Jinja2 templates (`website.html.jinja` and
  `coverage.svg.jinja`) rendered via MiniJinja, with layered overrides via
  `approots` (`--templates`, project `.auxiliary/data/doxite/templates/`, and
  user platform data directories).
- `approots`-backed VCS project discovery and layered configuration resolution
  (`--configuration`, canonical `.auxiliary/configuration/doxite/general.toml`,
  read-only legacy `.auxiliary/configuration/website.toml` fallback with
  deprecation warning when both exist, and user platform defaults).
- Plan, Gate, Apply publication lifecycle with exclusive local advisory
  locking, baseline-drift re-validation, safe pre-extraction archive checks,
  deterministic `.tar.xz` packing, retained-history SHA-256 verification,
  optional legacy-link and HTML5 anchor validation, and rollback-safe local
  checkpoints.
- Isolated, rewrite-free Git transport context carrying configured Git LFS
  endpoints (`remote.origin.lfsurl`, `lfs.url`, and `.lfsconfig` with
  worktree/index/`HEAD` fallback), source-bound `.gitattributes` preservation,
  explicit `git lfs push --object-id` verification before ref advance, and
  compare-and-swap (`--force-with-lease`) `publication` branch pushes.
