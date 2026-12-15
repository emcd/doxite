# Setup Action Specification

## Purpose

Defines the first-party composite GitHub Action (`.github/actions/setup-doxite`) for downloading, verifying (SHA-256 checksum and scoped Sigstore build provenance), and installing pinned `doxite` release binaries on Linux and macOS GitHub Actions runners.

## Requirements

### Requirement: Composite GitHub Action interface and versioning
The repository SHALL provide a composite GitHub Action at `.github/actions/setup-doxite/action.yaml` backed by `.github/actions/setup-doxite/install.sh`, versioned via immutable `gha-1.X` tags and a floating `gha-1` major tag independent of `v*` crate releases:
- **Inputs:**
  - `version` (required): exact SemVer 2.0.0 release version with optional single leading `v` (e.g., `0.1.1`, `v0.1.1`, `1.2.3-rc.1`, `1.2.3+001`); MUST enforce SemVer §9 numeric-prerelease rules (rejecting leading zeros in numeric prerelease identifiers such as `v1.2.3-01` or `1.2.3-alpha.00`, while permitting valid numeric prereleases like `1.2.3-0`, alphanumeric prereleases like `1.2.3-01a`, and numeric build metadata like `1.2.3+001`) and MUST reject empty values, whitespace, floating tags (`latest`, `gha-*`), 2-part versions, path separators, traversal, or leading `-` flags before any network or filesystem action.
  - `github-token` (optional, default `${{ github.token }}`): passed via `GH_TOKEN` in `env:` to authenticate `gh` without echoing secrets.
- **Outputs:**
  - `location`: canonical absolute path (`/*`) to the installed, verified `doxite` regular executable file (resolving relative `RUNNER_TOOL_CACHE` / `RUNNER_TEMP` roots to an absolute directory before use).
  - `version`: normalized bare SemVer version (without leading `v`).
- **Injection hardening:** `action.yaml` SHALL pass all inputs and `github.action_path` into `install.sh` exclusively via `env:` and SHALL NOT interpolate `${{ inputs.* }}` inside `run:`. `install.sh` SHALL pass `--` before the release tag in `gh release download` and SHALL refuse any target install directory containing `\n` or `\r` before writing `$GITHUB_PATH` or `$GITHUB_OUTPUT`.

#### Scenario: Invalid, leading-zero numeric prerelease, or floating version input fails closed before network calls
- **WHEN** `setup-doxite` is invoked with `version` set to `v1.2.3-01`, `1.2.3-alpha.00`, `latest`, `gha-1`, `0.1`, `--help`, `0.1.1 `, or an empty string
- **THEN** the action exits non-zero before invoking `gh` and leaves `$GITHUB_PATH`, `$GITHUB_OUTPUT`, and the install directory untouched

#### Scenario: Valid SemVer prerelease and build metadata normalize cleanly and emit absolute location
- **WHEN** `setup-doxite` succeeds for `version` set to `v0.1.1`, `1.2.3-0`, `1.2.3-01a`, or `1.2.3+001` (including when `RUNNER_TOOL_CACHE` or `RUNNER_TEMP` is supplied as a relative path)
- **THEN** the action installs the verified executable at canonical absolute `<install-dir>/doxite`, appends absolute `<install-dir>` to `$GITHUB_PATH`, and sets `location=<install-dir>/doxite` (starting with `/`) and bare `version` in `$GITHUB_OUTPUT`

### Requirement: Runner target detection and fail-closed release asset download
`setup-doxite` SHALL map `(RUNNER_OS, RUNNER_ARCH)` strictly to the four published `doxite` release targets (`Linux`/`X64` → `x86_64-unknown-linux-gnu`, `Linux`/`ARM64` → `aarch64-unknown-linux-gnu`, `macOS`/`X64` → `x86_64-apple-darwin`, `macOS`/`ARM64` → `aarch64-apple-darwin`) and fail closed on any other OS or architecture before invoking `gh`. It SHALL download `doxite-<target>`, `SHA256SUMS.txt`, and `doxite-provenance.sigstore.json` from exact release tag `v<version>` of `emcd/doxite` into an isolated private temporary staging directory cleaned up on exit, and verify all three exist as regular non-symlink files.

#### Scenario: Unsupported runner OS or architecture fails closed before download
- **WHEN** `setup-doxite` runs with `RUNNER_OS=Windows` or an unknown `RUNNER_ARCH`
- **THEN** the action fails closed with a clear diagnostic before invoking `gh`

#### Scenario: Supported Linux and macOS architectures resolve exact asset names
- **WHEN** `setup-doxite` runs on Linux `X64`, Linux `ARM64`, macOS `X64`, or macOS `ARM64`
- **THEN** it requests the matching `doxite-<target>`, `SHA256SUMS.txt`, and `doxite-provenance.sigstore.json` assets from exact tag `v<version>` on `emcd/doxite`

### Requirement: Mandatory SHA-256 checksum and Sigstore provenance verification
Before installing, executing, or exposing any binary on `$GITHUB_PATH`, `setup-doxite` SHALL enforce both integrity and provenance checks (never short-circuiting on pre-existing tool-cache files):
- **Checksum verification:** Parse `SHA256SUMS.txt` strictly for exact filename `doxite-<target>` (accepting `<64-hex>  <filename>` or `<64-hex> *<filename>` with optional trailing `\r` and no path prefixes), require **exactly one** matching entry (refusing zero or duplicate entries), compute the actual SHA-256 of the downloaded binary (`sha256sum` or `shasum -a 256`, failing closed if neither is available), and require an exact case-insensitive hex match.
- **Provenance verification:** Run `gh attestation verify` against **both** `SHA256SUMS.txt` and `doxite-<target>` using `--bundle <staging>/doxite-provenance.sigstore.json`, `--repo emcd/doxite`, `--signer-workflow emcd/doxite/.github/workflows/releaser.yaml`, `--source-ref refs/tags/v<version>`, and `--deny-self-hosted-runners`.
- **Atomic install and smoke check:** Only after both checksum and provenance verification pass, resolve `<install-dir>` to an absolute newline-free path, refuse fail-closed if `<install-dir>/doxite` is an existing directory or symlink to a directory (preserving the existing target and workflow files untouched), stage the binary to a sibling temp file in `<install-dir>`, set mode `0755`, verify `"${TMP_BIN}" update --help` exits 0 and advertises `--configuration` and `--legacy-inventory`, re-verify `<install-dir>/doxite` is not a directory, atomically move the staged file onto `<install-dir>/doxite`, verify `<install-dir>/doxite` is a regular non-symlink file, and then update `$GITHUB_PATH` and `$GITHUB_OUTPUT`. Any verification, destination-type, or smoke-check failure SHALL leave `<install-dir>/doxite`, `$GITHUB_PATH`, and `$GITHUB_OUTPUT` unchanged.

#### Scenario: Checksum mismatch, missing entry, or duplicate entry refuses installation
- **WHEN** the downloaded binary does not match `SHA256SUMS.txt`, or `SHA256SUMS.txt` omits or duplicates `doxite-<target>`
- **THEN** `setup-doxite` fails closed before executing or installing the binary and leaves `$GITHUB_PATH`, `$GITHUB_OUTPUT`, and `<install-dir>/doxite` untouched

#### Scenario: Failed provenance attestation refuses installation
- **WHEN** `gh attestation verify` fails for either `SHA256SUMS.txt` or `doxite-<target>` (e.g., wrong signer workflow, wrong tag `--source-ref`, or tampered bundle)
- **THEN** `setup-doxite` fails closed before executing or installing the binary and leaves `$GITHUB_PATH`, `$GITHUB_OUTPUT`, and `<install-dir>/doxite` untouched

#### Scenario: Existing directory or directory symlink at install target refuses installation
- **WHEN** `<install-dir>/doxite` already exists as a directory (or symlink to a directory)
- **THEN** `setup-doxite` fails closed without moving the binary inside that directory, cleans up its temporary staged file, preserves the existing directory untouched, and leaves `$GITHUB_PATH` and `$GITHUB_OUTPUT` unchanged

#### Scenario: Post-install smoke check failure prevents PATH and output exposure
- **WHEN** the verified binary fails `update --help` or omits `--configuration` / `--legacy-inventory`
- **THEN** `setup-doxite` removes the staged binary, exits non-zero, and leaves `<install-dir>/doxite`, `$GITHUB_PATH`, and `$GITHUB_OUTPUT` unchanged
