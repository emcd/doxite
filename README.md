# doxite

[![Tests Status](https://github.com/emcd/doxite/actions/workflows/tester.yaml/badge.svg?branch=master&event=push)](https://github.com/emcd/doxite/actions/workflows/tester.yaml)
[![Project License](https://img.shields.io/badge/license-Apache--2.0-blue)](https://spdx.org/licenses/Apache-2.0.html)
[![Package Version](https://img.shields.io/crates/v/doxite)](https://crates.io/crates/doxite/)
[![Documentation](https://docs.rs/doxite/badge.svg)](https://docs.rs/doxite/)

Static releases page generator for documentation and coverage reports.

> **Note:** Unaffiliated with any commercial product of the same name.

`doxite` assembles versioned static documentation and coverage sites into a
deterministic `.auxiliary/publications/website.tar.xz` archive and live
`.auxiliary/artifacts/website` tree, supporting Python (`sphinx-html`,
Cobertura `coverage-pytest`), Rust (`rustdoc`, LCOV `coverage-llvm-cov`),
package-free documentation repositories, and custom `[species.<id>]`
declarations.

All updates follow a **Plan, Gate, Apply** lifecycle: pure pre-validation and
isolated per-plan fetches, exclusive local advisory locking with baseline-drift
re-validation, retained-history SHA-256 and HTML5 anchor verification, explicit
Git LFS upload before ref advancement, compare-and-swap Git publication pushes,
and rollback-safe local checkpoints.

## Installation

Add the library crate to your project:

```sh
cargo add doxite
```

Install the executable:

```sh
cargo install doxite
```

## Usage

### Inspect published versions (strictly read-only)

```sh
doxite survey
doxite survey --use-extant
```

Local `survey` reads `versions.json` directly in memory from authoritative
`.auxiliary/publications/website.tar.xz` whenever present (falling back to
`.auxiliary/artifacts/website/versions.json` only if no archive exists).
`survey --use-extant` fetches `origin/publication` into an isolated temporary
ref (`--refmap=`) without touching local files, `FETCH_HEAD`, or tracking refs.

### Update a local or production releases site

```sh
# Local build and archive update
doxite update v1.2.0

# Fetch remote origin/publication baseline, stage, validate, and update locally
doxite update v1.2.0 --use-extant

# Full production publication (implies --use-extant, verifies tag == HEAD,
# uploads verified LFS payloads before compare-and-swap push)
doxite update v1.2.0 --production

# Explicit configuration, legacy-link inventory, or template directory
doxite update v1.2.0 \
  --configuration path/to/general.toml \
  --legacy-inventory path/to/inventory.toml \
  --templates path/to/templates
```

## Configuration

`doxite` discovers configuration through `approots` in strict precedence order
(failing closed on any dangling symlink, non-regular, unreadable, or invalid
entry rather than falling through):

1. Explicit `--configuration <PATH>`
2. Project canonical `.auxiliary/configuration/doxite/general.toml` (sole write
   target; if a legacy `.auxiliary/configuration/website.toml` also exists,
   `doxite` proceeds with `doxite/general.toml` and emits a `stderr` warning
   naming both paths)
3. Read-only legacy compatibility fallback `.auxiliary/configuration/website.toml`
   (probed only when `doxite/general.toml` is genuinely absent)
4. User platform configuration `<user-config>/doxite/general.toml`
5. Built-in defaults (`version-scheme = "pep440"`, `stable` and `development`
   tracks, built-in Python and Rust species)

### Example `.auxiliary/configuration/doxite/general.toml`

```toml
version-scheme = "semver"  # "pep440" (default) or "semver"

[tracks.stable]
tag-namespace = "v*"
selector = "latest-final"
alias = "stable"

[tracks.development]
tag-namespace = "v*"
selector = "latest-prerelease"
alias = "development"

[tracks.v1]
tag-namespace = "v1.*"
selector = "latest-final"
alias = "v1"

[species.rustdoc]
role = "documentation"
source = "rustdoc"
entry = "index.html"
label = "Docs"

[species.coverage-llvm-cov]
role = "coverage"
source = "coverage-llvm-cov"
entry = "index.html"
label = "Coverage"
report = "lcov.info"
report-format = "lcov"
```

## Template Customization

Default `website.html.jinja` and `coverage.svg.jinja` templates are embedded
from `data/templates/` at compile time and rendered with MiniJinja (HTML/SVG
auto-escaping and Python-compatible dict methods enabled).

Override either template per-file in precedence order:

1. Explicit `--templates <DIR>`
2. Project-local `<project>/.auxiliary/data/doxite/templates/`
3. User platform `<user-data>/doxite/templates/`
4. Embedded defaults

## Development and Testing

Default tests are hermetic and require no network or `git-lfs`:

```sh
cargo nextest run --no-default-features --locked
```

Real `git-lfs` round-trip and upload-failure tests run behind the non-default
`live-lfs` feature (requires `git-lfs` installed):

```sh
cargo nextest run --features live-lfs --locked --no-tests=fail -E 'test(live_lfs)'
```

## Additional Badges

[![Last Commit](https://img.shields.io/github/last-commit/emcd/doxite)](https://github.com/emcd/doxite/)
[![Copier](https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/copier-org/copier/master/img/badge/badge-grayscale-inverted-border-orange.json)](https://github.com/copier-org/copier)
[![pre-commit](https://img.shields.io/badge/pre--commit-enabled-brightgreen?logo=pre-commit)](https://github.com/pre-commit/pre-commit)
[![Downloads](https://img.shields.io/crates/d/doxite)](https://crates.io/crates/doxite/)

## Contribution

Contribution to this project is welcome! However, it must follow the [code of
conduct](https://emcd.github.io/documentation-common/v1/sphinx-html/common/conduct.html)
for the project.

Please file bug reports and feature requests in the [issue
tracker](https://github.com/emcd/doxite/issues) or submit
[pull requests](https://github.com/emcd/doxite/pulls) to
improve the source code or documentation.

For development guidance and standards, please see the [development
guide](https://emcd.github.io/documentation-common/v1/sphinx-html/common/contribution.html).

## License

This project is licensed under the terms of the Apache-2.0 license.
