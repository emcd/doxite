# Setup Action Specification

## Purpose

Defines the first-party composite GitHub Action (`.github/actions/setup-doxite`) for downloading, verifying (SHA-256 checksum and scoped Sigstore build provenance), and installing pinned `doxite` release binaries on Linux, macOS, and Windows GitHub Actions runners.

## Requirements

### Requirement: Composite GitHub Action interface and versioning
The repository SHALL provide a composite GitHub Action at `.github/actions/setup-doxite/action.yaml` backed by `.github/actions/setup-doxite/install.sh`, versioned via immutable `gha-1.X` tags and a floating `gha-1` major tag independent of `v*` crate releases:
- **Inputs:**
  - `version` (required): exact SemVer 2.0.0 release version with optional single leading `v` (e.g., `0.1.1`, `v0.1.1`, `1.2.3-rc.1`, `1.2.3+001`); MUST enforce SemVer §9 numeric-prerelease rules (rejecting leading zeros in numeric prerelease identifiers such as `v1.2.3-01` or `1.2.3-alpha.00`, while permitting valid numeric prereleases like `1.2.3-0`, alphanumeric prereleases like `1.2.3-01a`, and numeric build metadata like `1.2.3+001`) and MUST reject empty values, whitespace, floating tags (`latest`, `gha-*`), 2-part versions, path separators, traversal, or leading `-` flags before any network or filesystem action.
  - `github-token` (optional, default `${{ github.token }}`): passed via `GH_TOKEN` in `env:` to authenticate `gh` without echoing secrets.
- **Outputs:**
  - `location`: canonical absolute native path to the installed, verified `doxite` regular executable file (`/*` ending in `/doxite` on Linux and macOS; Windows native `C:\...` or UNC `\\...` ending in `\doxite.exe` on Windows, resolving relative `RUNNER_TOOL_CACHE` / `RUNNER_TEMP` roots to an absolute directory before use).
  - `version`: normalized bare SemVer version (without leading `v`).
- **Injection hardening:** `action.yaml` SHALL pass all inputs and `github.action_path` into `install.sh` exclusively via `env:` and SHALL NOT interpolate `${{ inputs.* }}` inside `run:`. `install.sh` SHALL pass `--` before the release tag in `gh release download`, SHALL refuse any target install directory containing `\n` or `\r` (preserving trailing LFs via sentinel capture) before writing `$GITHUB_PATH` or `$GITHUB_OUTPUT`, and SHALL keep error diagnostics single-line without echoing untrusted multiline inputs.

#### Scenario: Invalid, leading-zero numeric prerelease, or floating version input fails closed before network calls
- **WHEN** `setup-doxite` is invoked with `version` set to `v1.2.3-01`, `1.2.3-alpha.00`, `latest`, `gha-1`, `0.1`, `--help`, `0.1.1 `, or an empty string
- **THEN** the action exits non-zero before invoking `gh`, emits a single prefixed diagnostic line without echoing untrusted multiline input, and leaves `$GITHUB_PATH`, `$GITHUB_OUTPUT`, and the install directory untouched

#### Scenario: Valid SemVer prerelease and build metadata normalize cleanly and emit absolute native location
- **WHEN** `setup-doxite` succeeds for `version` set to `v0.1.1`, `1.2.3-0`, `1.2.3-01a`, or `1.2.3+001` (including when `RUNNER_TOOL_CACHE` or `RUNNER_TEMP` is supplied as a relative path)
- **THEN** the action installs the verified executable at canonical absolute `<install-dir>/doxite` (or `<install-dir>\doxite.exe` on Windows), appends canonical native `<install-dir>` to `$GITHUB_PATH`, and sets native absolute `location` and bare `version` in `$GITHUB_OUTPUT`

### Requirement: Runner target detection and fail-closed release asset download
`setup-doxite` SHALL map `(RUNNER_OS, RUNNER_ARCH)` strictly to the six published `doxite` release targets:
- `(Linux, X64)` → target `x86_64-unknown-linux-gnu`, asset `doxite-x86_64-unknown-linux-gnu`, executable `doxite`
- `(Linux, ARM64)` → target `aarch64-unknown-linux-gnu`, asset `doxite-aarch64-unknown-linux-gnu`, executable `doxite`
- `(macOS, X64)` → target `x86_64-apple-darwin`, asset `doxite-x86_64-apple-darwin`, executable `doxite`
- `(macOS, ARM64)` → target `aarch64-apple-darwin`, asset `doxite-aarch64-apple-darwin`, executable `doxite`
- `(Windows, X64)` → target `x86_64-pc-windows-msvc`, asset `doxite-x86_64-pc-windows-msvc.exe`, executable `doxite.exe`
- `(Windows, ARM64)` → target `aarch64-pc-windows-msvc`, asset `doxite-aarch64-pc-windows-msvc.exe`, executable `doxite.exe`

It SHALL fail closed on any other OS or architecture before invoking `gh`. On `RUNNER_OS=Windows`, `install.sh` SHALL require `cygpath` on `PATH` (failing closed if absent) and convert paths passed to `gh.exe` and written to `$GITHUB_PATH`/`$GITHUB_OUTPUT` into verified single-line native Windows paths. It SHALL download the matching binary asset, `SHA256SUMS.txt`, and `doxite-provenance.sigstore.json` from exact release tag `v<version>` of `emcd/doxite` into an isolated private temporary staging directory cleaned up on exit, and verify all three exist as regular non-symlink files.

#### Scenario: Unsupported runner OS or architecture fails closed before download
- **WHEN** `setup-doxite` runs with `RUNNER_OS=FreeBSD`, an unknown `RUNNER_ARCH` (such as `X86`), or empty `RUNNER_OS`/`RUNNER_ARCH`
- **THEN** the action fails closed with a clear diagnostic before invoking `gh`

#### Scenario: Supported Linux, macOS, and Windows architectures resolve exact asset names
- **WHEN** `setup-doxite` runs on Linux `X64`/`ARM64`, macOS `X64`/`ARM64`, or Windows `X64`/`ARM64`
- **THEN** it requests the matching `doxite-<target>` (or `doxite-<target>.exe` on Windows), `SHA256SUMS.txt`, and `doxite-provenance.sigstore.json` assets from exact tag `v<version>` on `emcd/doxite`

#### Scenario: Windows runner missing cygpath fails closed before network or workflow mutations
- **WHEN** `setup-doxite` runs with `RUNNER_OS=Windows` and `cygpath` is unavailable on `PATH`
- **THEN** the action fails closed before invoking `gh` and leaves `$GITHUB_PATH`, `$GITHUB_OUTPUT`, and the install directory untouched

### Requirement: Mandatory SHA-256 checksum and Sigstore provenance verification
Before installing, executing, or exposing any binary on `$GITHUB_PATH`, `setup-doxite` SHALL enforce both integrity and provenance checks (never short-circuiting on pre-existing tool-cache files):
- **Checksum verification:** Parse `SHA256SUMS.txt` strictly for exact binary asset filename (`doxite-<target>` on Unix, `doxite-<target>.exe` on Windows; accepting `<64-hex>  <filename>` or `<64-hex> *<filename>` with optional trailing `\r` and no path prefixes), require **exactly one** matching entry (refusing zero or duplicate entries), compute the actual SHA-256 of the downloaded binary (`sha256sum` or `shasum -a 256`, failing closed on missing tool or non-zero exit status even when stdout looks valid), and require an exact case-insensitive hex match.
- **Provenance verification:** Run `gh attestation verify` against **both** `SHA256SUMS.txt` and the binary asset using `--bundle <staging>/doxite-provenance.sigstore.json`, `--repo emcd/doxite`, `--signer-workflow emcd/doxite/.github/workflows/releaser.yaml`, `--source-ref refs/tags/v<version>`, and `--deny-self-hosted-runners`.
- **Atomic install and smoke check:** Only after both checksum and provenance verification pass, resolve `<install-dir>` to a canonical absolute newline-free path (preserving trailing LFs via sentinel capture, and validating/caching both native Windows output paths for `<install-dir>` and `<install-dir>\doxite.exe` on `RUNNER_OS=Windows` before staging or promotion), refuse fail-closed if `<install-dir>/<bin-name>` (`doxite` on Unix, `doxite.exe` on Windows) is an existing directory, directory symlink, or junction (preserving the existing target and workflow files untouched), stage the binary inside a private sibling temporary directory `<install-dir>/.doxite-stage.XXXXXX/<bin-name>` (so the staged binary retains `.exe` on Windows and is removed on exit), set mode `0755`, verify `"${TMP_BIN}" update --help` exits 0 and advertises `--configuration` and `--legacy-inventory`, re-verify `<install-dir>/<bin-name>` is not a directory, atomically move the staged file onto `<install-dir>/<bin-name>`, verify `<install-dir>/<bin-name>` is a regular non-symlink executable file, and then emit the cached paths to `$GITHUB_PATH` and `$GITHUB_OUTPUT`. Any verification, output-path conversion, destination-type, or smoke-check failure SHALL leave `<install-dir>/<bin-name>`, `$GITHUB_PATH`, and `$GITHUB_OUTPUT` unchanged.

#### Scenario: Checksum mismatch, missing entry, duplicate entry, or failing checksum tool refuses installation
- **WHEN** the downloaded binary does not match `SHA256SUMS.txt`, `SHA256SUMS.txt` omits or duplicates the asset filename, or `sha256sum`/`shasum` exits non-zero
- **THEN** `setup-doxite` fails closed before attestation, execution, or installation and leaves `$GITHUB_PATH`, `$GITHUB_OUTPUT`, and `<install-dir>/<bin-name>` untouched

#### Scenario: Failed provenance attestation refuses installation
- **WHEN** `gh attestation verify` fails for either `SHA256SUMS.txt` or the binary asset (e.g., wrong signer workflow, wrong tag `--source-ref`, or tampered bundle)
- **THEN** `setup-doxite` fails closed before executing or installing the binary and leaves `$GITHUB_PATH`, `$GITHUB_OUTPUT`, and `<install-dir>/<bin-name>` untouched

#### Scenario: Existing directory or directory symlink at install target refuses installation
- **WHEN** `<install-dir>/<bin-name>` already exists as a directory (or symlink/junction to a directory)
- **THEN** `setup-doxite` fails closed without moving the binary inside that directory, cleans up its temporary staging directory, preserves the existing directory untouched, and leaves `$GITHUB_PATH` and `$GITHUB_OUTPUT` unchanged

#### Scenario: Post-install smoke check failure prevents PATH and output exposure
- **WHEN** the verified binary fails `update --help` or omits `--configuration` / `--legacy-inventory`
- **THEN** `setup-doxite` removes the staged binary, exits non-zero, and leaves `<install-dir>/<bin-name>`, `$GITHUB_PATH`, and `$GITHUB_OUTPUT` unchanged
