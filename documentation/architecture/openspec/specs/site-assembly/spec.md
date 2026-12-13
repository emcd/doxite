# Site Assembly Specification

## Purpose

Defines multi-language artifact species ingestion (Python and Rust defaults plus custom TOML declarations), Cobertura XML and LCOV coverage extraction and SVG badge generation, embedded and layered Jinja2 template rendering, single-write JSON manifests, and deterministic `emcdproj`-compatible `.tar.xz` archive packing.

## Requirements

### Requirement: Declared multi-language artifact species
The publisher SHALL ingest documentation and coverage artifacts according to declared species (`[species.<id>]` with `role`, `source`, `entry`, `label`, and optional coverage `report` and `report-format`), defaulting when `[species]` is omitted to Python (`sphinx-html`, `coverage-pytest` using Cobertura XML `coverage.xml`) and Rust (`rustdoc`, `coverage-llvm-cov` using lcov `lcov.info`). Each species `id` and relative path MUST be validated against traversal and absolute paths. Only species whose source directory exists under `.auxiliary/artifacts/` SHALL be copied into `<version>/<id>/` and recorded in `versions.json`.

#### Scenario: Zero-config Python repository matches legacy species output
- **WHEN** `.auxiliary/artifacts/` contains `sphinx-html` and `coverage-pytest` and no `[species]` table is configured
- **THEN** the publisher copies both into `<version>/sphinx-html/` and `<version>/coverage-pytest/`, records them in `versions.json`, and generates coverage badges from `coverage-pytest/coverage.xml`

#### Scenario: Zero-config Rust repository ingests rustdoc and llvm-cov lcov
- **WHEN** `.auxiliary/artifacts/` contains `rustdoc` and `coverage-llvm-cov` (with `lcov.info`) and no `[species]` table is configured
- **THEN** the publisher copies them into `<version>/rustdoc/` and `<version>/coverage-llvm-cov/`, records them in `versions.json`, and generates coverage badges from `coverage-llvm-cov/lcov.info`

#### Scenario: Report-only lcov artifact generates badges without broken HTML links
- **WHEN** `coverage-llvm-cov` contains `lcov.info` without an `index.html` entry page
- **THEN** coverage badges render from `lcov.info` and `index.html` displays `N/A` instead of a broken coverage link

### Requirement: Coverage extraction and SVG badge generation
The publisher SHALL extract integer line-coverage percentages (`floor(rate * 100)`, clamped/validated in `0..=100`) from Cobertura XML (`line-rate` attribute on root element, XXE-safe parser) and lcov (`SF:` / numeric `DA:<line>,<hits>` / `end_of_record` records, rejecting empty, unclosed, or zero-line reports). When a configured coverage species is present, the publisher SHALL render color-coded SVG badges (`red` for `< 50%`, `yellow` for `50..=79%`, `green` for `>= 80%`) to both top-level `coverage.svg` and `<version>/coverage.svg`.

#### Scenario: Cobertura XML coverage badge thresholds
- **WHEN** `coverage.xml` reports `line-rate="0.856"`
- **THEN** coverage extracts as `85`, badge color is `green`, and both `coverage.svg` and `<version>/coverage.svg` are written with value `85%`

#### Scenario: Lcov coverage extraction rejects malformed or empty reports
- **WHEN** `lcov.info` is empty, missing `end_of_record`, or contains non-numeric `DA:` entries
- **THEN** publication fails with a typed coverage-extraction error without modifying existing output

### Requirement: Embedded and layered Jinja2 template rendering
The publisher SHALL embed default `website.html.jinja` and `coverage.svg.jinja` templates from `data/templates/` at compile time via `include_dir!`, render them with `minijinja` (HTML auto-escaping enabled for both HTML and SVG templates, Python-compatible dict methods enabled), and wrap all rendering failures in a typed error naming the template and chaining the underlying error. The rendered `index.html` SHALL list current resolved `track_versions` aliases (when present) and all releases in descending version order, linking to each present documentation and coverage entry page.

#### Scenario: Template rendering error reports template context
- **WHEN** a customized `website.html.jinja` contains an invalid template expression
- **THEN** publication fails with a typed `TemplateRender` error identifying `website.html.jinja` and leaves prior output untouched

#### Scenario: Index page renders current track aliases and full release table
- **WHEN** `track_versions` contains `stable -> v1.1.0` and `v1 -> v1.1.0` alongside historical `v1.0.0`
- **THEN** `index.html` renders Current Releases rows for `stable (v1.1.0)` and `v1 (v1.1.0)` and All Releases rows for `v1.1.0` and `v1.0.0` with working relative links

### Requirement: Single-write manifests and deterministic compatible archives
The publisher SHALL compute the complete `versions.json` payload (including `versions`, `latest_version` carrying legacy `emcdproj` newest-overall semantics as the first key of descending `versions` while track aliases govern final vs prerelease pointers, `track_versions`, `stable_dev_versions`, and `stable_version`/`development_version` when present) in memory and write it once with 4-space indentation preserving descending version order. The publisher SHALL maintain per-release records (`commit`, UTC ISO-8601 `timestamp`, sorted `aliases`) in `provenance.json`, write `.nojekyll`, and pack `.auxiliary/publications/website.tar.xz` deterministically (sorted lexical paths, fixed mtime `0`, normalized uid/gid `0`, normalized permissions) while remaining fully readable by Python `tarfile` (`r:xz`) and compatible with existing `emcdproj`-produced archives.

#### Scenario: Deterministic archive packing reproduces byte-identical tar.xz
- **WHEN** identical staged website contents are archived twice at different timestamps
- **THEN** the two resulting `website.tar.xz` files have identical SHA-256 digests and extract cleanly with Python `tarfile`

#### Scenario: Existing emcdproj archive extends without data loss
- **WHEN** `doxite update` runs against a `website.tar.xz` originally created by `emcdproj` `1.62.3`
- **THEN** all retained prior versions, `versions.json` entries, and `provenance.json` records remain intact alongside the newly published version
