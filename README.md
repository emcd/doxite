# doxite

[![Tests Status](https://github.com/emcd/doxite/actions/workflows/tester.yaml/badge.svg?branch=master&event=push)](https://github.com/emcd/doxite/actions/workflows/tester.yaml)
[![Project License](https://img.shields.io/github/license/emcd/doxite)](https://github.com/emcd/doxite/blob/master/LICENSE.txt)
[![Package Version](https://img.shields.io/crates/v/doxite)](https://crates.io/crates/doxite/)
[![Documentation](https://docs.rs/doxite/badge.svg)](https://docs.rs/doxite/)

📰 **Static releases page generator for versioned documentation and coverage reports.**

> **Note:** Unaffiliated with any commercial product of the same name.

When you publish project documentation or coverage reports to a static host
such as GitHub Pages, each build typically overwrites the previous one.
`doxite` turns build outputs into a **multi-version static releases site**: it
retains historical releases in a portable archive, maintains floating version
aliases (`stable`, `development`, floating majors such as `v1`, or exact-tag
tracks), generates a landing page and SVG coverage badges, and can publish the
archive safely to a dedicated Git `publication` branch (with Git LFS support).

It works out of the box for Python (Sphinx + Cobertura XML), Rust (`rustdoc` +
LCOV), and standalone documentation repositories, and can be extended with
custom artifact definitions and Jinja2 templates.

## Key Features ⭐

- **Multi-version retention & floating tracks:** Keep past releases browsable
  alongside floating aliases (`stable`, `development`, `v1`, exact tags) using
  PEP 440 or SemVer 2.0.0 version ordering.
- **Multi-language & extensible artifacts:** Built-in defaults for Python
  (`sphinx-html`, `coverage-pytest`) and Rust (`rustdoc`, `coverage-llvm-cov`,
  including report-only LCOV without HTML), plus custom TOML declarations.
- **Customizable templates:** Embedded Jinja2 templates (`website.html.jinja`
  and `coverage.svg.jinja`) with per-project, per-user, or CLI directory
  overrides.
- **Safe, reproducible publishing:** Deterministic `.tar.xz` archives,
  retained-history integrity checks, optional legacy-link and HTML5 anchor
  verification, local locking, explicit Git LFS upload verification, and
  compare-and-swap Git branch pushes.

## Installation 📦

Install the CLI from crates.io:

```sh
cargo install doxite
```

Prebuilt release binaries for Linux (`x86_64`, `arm64`), Apple Silicon macOS
(`arm64`), and Windows (`x86_64`, `arm64`) are also attached to
[GitHub Releases](https://github.com/emcd/doxite/releases) (`v0.2.0` is the
last release carrying `x86_64` Intel macOS binaries). `doxite` also exposes a
Rust library API for programmatic embedding; see the
[API documentation on docs.rs](https://docs.rs/doxite/).

### GitHub Actions

Use the first-party `setup-doxite` composite action to download a pinned release
binary, verify both its SHA-256 checksum (`SHA256SUMS.txt`) and Sigstore build
provenance (`gh attestation verify`), and place `doxite` on `PATH` without a
Rust toolchain (Linux `x86_64`/`arm64`, Apple Silicon macOS `arm64`, and
Windows `x86_64`/`arm64`; Intel macOS `x86_64` remains supported when pinned to
`0.2.0` or earlier):

```yaml
- id: doxite
  uses: emcd/doxite/.github/actions/setup-doxite@gha-1
  with:
    version: '0.2.1'
```

- **Action pinning:** `@gha-1` tracks the latest compatible v1 action release;
  security-sensitive workflows can pin an immutable action tag (such as
  `@gha-1.1`) or a full commit SHA. Action `gha-*` tags are independent of
  crate `v*` release tags.
- **Inputs:** `version` (required exact SemVer 2.0.0 with optional leading `v`;
  floating values such as `latest` are rejected) and `github-token` (optional,
  defaults to `${{ github.token }}`).
- **Outputs:** `location` (canonical absolute native path to the installed
  `doxite` or `doxite.exe` executable) and `version` (normalized bare SemVer
  without leading `v`).

## Usage 💡

1. Build your documentation and/or coverage reports into the expected artifact
   directories under your repository root (for example,
   `.auxiliary/artifacts/sphinx-html/` or `.auxiliary/artifacts/rustdoc/`).
2. Assemble or update the local releases site for a version:

   ```sh
   doxite update v1.2.0
   ```

   This generates the static site tree (ready to upload to GitHub Pages or any
   static host) and writes a reproducible archive containing all retained
   versions.

3. Inspect published versions without modifying any files (locally or against
   the remote `publication` branch):

   ```sh
   doxite survey
   doxite survey --use-extant
   ```

4. Restore remote history, stage, validate, and update locally without pushing
   (dry-run publication check):

   ```sh
   doxite update v1.2.0 --use-extant
   ```

5. Run full production publication from CI — verifying that the release tag
   matches `HEAD`, uploading Git LFS payloads when configured, and pushing the
   updated archive to `publication` with compare-and-swap protection:

   ```sh
   doxite update v1.2.0 --production
   ```

6. Override configuration, legacy-link inventory, or template directories
   explicitly when needed:

   ```sh
   doxite update v1.2.0 \
     --configuration path/to/general.toml \
     --legacy-inventory path/to/inventory.toml \
     --templates path/to/templates
   ```

### Directory Layout

`doxite` locates the repository root automatically (via Git, or `--project-anchor`)
and uses `.auxiliary/` beneath it for inputs, configuration, and outputs:

| Path | Purpose |
|------|---------|
| `.auxiliary/artifacts/<species>/` | Input build artifacts (e.g., `sphinx-html`, `coverage-pytest`, `rustdoc`, `coverage-llvm-cov`) |
| `.auxiliary/artifacts/website/` | Generated static site tree (`index.html`, `versions.json`, `provenance.json`, versioned trees, and aliases) |
| `.auxiliary/publications/website.tar.xz` | Deterministic archive of the full site (also stored on the `publication` branch in `--production` mode) |
| `.auxiliary/configuration/doxite/general.toml` | Optional project configuration |
| `.auxiliary/data/doxite/templates/` | Optional project template overrides |

### Configuration

With no configuration file, `doxite` defaults to `version-scheme = "pep440"`,
`stable` (`latest-final`) and `development` (`latest-prerelease`) tracks, and
the built-in Python and Rust artifact species.

Configuration is resolved in precedence order (failing closed on broken or
unreadable files rather than silently falling back):

1. Explicit `--configuration <PATH>`
2. Project `.auxiliary/configuration/doxite/general.toml`
3. Legacy `.auxiliary/configuration/website.toml` (read-only compatibility
   fallback when `doxite/general.toml` is absent; ignored with a warning if
   both exist)
4. User configuration `<user-config>/doxite/general.toml`
5. Built-in defaults

Example `.auxiliary/configuration/doxite/general.toml` selecting SemVer
ordering (`"pep440"` is the default, `"semver"` is also supported) with Rust
documentation and LCOV coverage artifacts:

```toml
version-scheme = "semver"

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

### Template Customization

Default `website.html.jinja` and `coverage.svg.jinja` templates are embedded at
compile time. Override either file individually in precedence order:

1. Explicit `--templates <DIR>`
2. Project `.auxiliary/data/doxite/templates/`
3. User `<user-data>/doxite/templates/`
4. Embedded defaults

## Documentation 📚

- [Project documentation](https://emcd.github.io/doxite/)
- [API documentation (docs.rs)](https://docs.rs/doxite/)
- [Changelog](https://github.com/emcd/doxite/blob/master/CHANGELOG.md)
- [Specifications](https://github.com/emcd/doxite/tree/master/documentation/architecture/openspec/specs)

## Contribution 🤝

Contribution to this project is welcome! However, it must follow the [code of
conduct](https://emcd.github.io/documentation-common/v1/sphinx-html/common/conduct.html)
for the project.

Please file bug reports and feature requests in the [issue
tracker](https://github.com/emcd/doxite/issues) or submit
[pull requests](https://github.com/emcd/doxite/pulls) to
improve the source code or documentation.

For development guidance and standards, please see the [development
guide](https://emcd.github.io/documentation-common/v1/sphinx-html/common/contribution.html).

## Additional Indicia

[![Last Commit](https://img.shields.io/github/last-commit/emcd/doxite)](https://github.com/emcd/doxite/)
[![Copier](https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/copier-org/copier/master/img/badge/badge-grayscale-inverted-border-orange.json)](https://github.com/copier-org/copier)
[![pre-commit](https://img.shields.io/badge/pre--commit-enabled-brightgreen?logo=pre-commit)](https://github.com/pre-commit/pre-commit)
[![Rust](https://img.shields.io/badge/language-Rust-orange?logo=rust)](https://www.rust-lang.org/)
[![Downloads](https://img.shields.io/crates/d/doxite)](https://crates.io/crates/doxite/)

## Other Projects by This Author 🌟

* [agentmux](https://github.com/emcd/agentmux/) ([agentmux](https://crates.io/crates/agentmux/) on crates.io)

  📡 Provides **relays for inter-agent communication** and a single pane of glass for managing multiple agent harness sessions.

* [cistella](https://github.com/emcd/cistella/) ([cistella](https://crates.io/crates/cistella/) on crates.io)

  🧺 A **sandboxing application** which **isolates agent sessions** via various technologies.

* [nb-mcp-server](https://github.com/emcd/nb-mcp-server/) ([nb-mcp-server](https://crates.io/crates/nb-mcp-server/) on crates.io)

  📓 An MCP server for `nb` notebooks offering **LLM-friendly note-taking**.

* [python-accretive](https://github.com/emcd/python-accretive/) ([accretive](https://pypi.org/project/accretive/) on PyPI)

  🌌 A Python library package which provides **accretive data structures** - collections which can grow but never shrink.

* [python-classcore](https://github.com/emcd/python-classcore/) ([classcore](https://pypi.org/project/classcore/) on PyPI)

  🏭 A Python library package which provides **foundational class factories and decorators** for providing classes with attributes immutability and concealment and other custom behaviors.

* [python-detextive](https://github.com/emcd/python-detextive/) ([detextive](https://pypi.org/project/detextive/) on PyPI)

  🕵️ A Python library which provides consolidated text detection capabilities for reliable content analysis. Offers MIME type detection, character set detection, and line separator processing.

* [python-dynadoc](https://github.com/emcd/python-dynadoc/) ([dynadoc](https://pypi.org/project/dynadoc/) on PyPI)

  📝 A Python library package which bridges the gap between **rich annotations** and **automatic documentation generation** with configurable renderers and support for reusable fragments.

* [python-falsifier](https://github.com/emcd/python-falsifier/) ([falsifier](https://pypi.org/project/falsifier/) on PyPI)

  🎭 A very simple Python library package which provides a **base class for falsey objects** - objects that evaluate to `False` in boolean contexts.

* [python-frigid](https://github.com/emcd/python-frigid/) ([frigid](https://pypi.org/project/frigid/) on PyPI)

  🔒 A Python library package which provides **immutable data structures** - collections which cannot be modified after creation.

* [python-ictr](https://github.com/emcd/python-ictr/) ([ictr](https://pypi.org/project/ictr/) on PyPI)

  🪶 **Non-Intrusive Debugging** - A Python library which provides flavored traces, configuration hierarchies, customized outputs, and ready-made recipes for logging and debug printing.

## License 📄

This project is licensed under the terms of the Apache-2.0 license.
