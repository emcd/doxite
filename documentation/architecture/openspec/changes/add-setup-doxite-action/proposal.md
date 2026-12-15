## Why

Downstream CI callers (`python-project-common`, `rust-project-common`, and future package-free documentation repositories) need a consistent, zero-toolchain way to install a verified `doxite` binary in GitHub Actions without duplicating release download, SHA-256 verification, and Sigstore attestation logic across templates. Providing a first-party `setup-doxite` composite GitHub Action before cutting `v0.1.1` lets every lane consume the same fail-closed binary installer while decoupling action maintenance (`gha-1.X` / `gha-1`) from crate releases (`v*`).

## What Changes

- Add a composite GitHub Action at `.github/actions/setup-doxite/action.yaml` backed by `.github/actions/setup-doxite/install.sh`.
- Accept a required exact SemVer `version` input (rejecting floating tags such as `latest` or `gha-*`) and an optional `github-token` input (defaulting to `${{ github.token }}`), and emit `location` (absolute path to the installed `doxite` binary) and `version` (normalized bare SemVer) outputs.
- Enforce fail-closed supply-chain verification before installation or `$GITHUB_PATH` mutation: auto-detect supported Linux/macOS (`x86_64`/`arm64`) runner triples, download the release binary, `SHA256SUMS.txt`, and `doxite-provenance.sigstore.json` from exact tag `v<version>` on `emcd/doxite`, verify exact SHA-256 digest and `gh attestation verify` build provenance (scoped to `emcd/doxite`, `releaser.yaml`, `refs/tags/v<version>`, and GitHub-hosted runners), install atomically, and smoke-check `doxite update --help`.
- Adopt the fleet `gha-1.X` (immutable) + `gha-1` (floating) tag convention for consumers of `setup-doxite`, independent of `v*` crate releases.
- Add hermetic integration tests exercising `.github/actions/setup-doxite/install.sh` against stubbed `gh` fixtures covering all target mappings, input rejections, checksum failures, attestation failures, smoke-check failures, and clean installation, and document `setup-doxite` in `README.md`.

## Non-goals

- Supporting Windows runners in v1 (matching `doxite`'s Linux + macOS release matrix).
- Installing `doxite` from `crates.io` or invoking `cargo` inside the action.
- Running `doxite update` or performing site publication inside `setup-doxite` (that stays in caller workflows).
- Replacing or modifying `releaser.yaml` release asset names or signing mechanics.

## Capabilities

### New Capabilities
- `setup-action`: Composite GitHub Action (`emcd/doxite/.github/actions/setup-doxite`) for downloading, verifying (SHA-256 + Sigstore provenance), and installing pinned `doxite` release binaries on Linux and macOS GitHub Actions runners.

### Modified Capabilities
<!-- None: existing CLI, track, robustness, and site-assembly contracts are unchanged. -->

## Impact

- New files: `.github/actions/setup-doxite/action.yaml`, `.github/actions/setup-doxite/install.sh`, and hermetic integration tests in `tests/integration/setup_doxite_action.rs` (wired into `tests/integration/main.rs`).
- Updated documentation: `README.md` (adding GitHub Actions installation snippet alongside crates.io / GitHub Releases).
- No changes to the `doxite` Rust library API, CLI flags, `Cargo.toml` dependencies, or published `.crate` contents (`.github/**` is excluded by `package.include`).
- Unblocks `python-project-common`'s `xrepo--documenter.yaml` cutover and provides a verified fast-path installer for `rust-project-common` and `documentation-common` once `v0.1.1` and `gha-1.0` / `gha-1` are tagged by the operator.
