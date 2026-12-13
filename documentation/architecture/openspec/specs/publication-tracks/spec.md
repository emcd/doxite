# Publication Tracks Specification

## Purpose

Defines tag-driven publication tracks (`stable`, `development`, floating majors, and `exact-tag` tracks), kebab-case TOML configuration validation, and explicit per-project version scheme parsing, ordering, tie-breaking, and `fnmatchcase` namespace matching.

## Requirements

### Requirement: Explicit publication tracks
The publisher SHALL support explicit tag-driven publication tracks (`stable`, `development`, floating majors such as `v1`, and exact-tag tracks) configured with kebab-case TOML keys under `[tracks.<name>]`, declaring `tag-namespace`, `selector` (`latest-final`, `latest-prerelease`, or `exact-tag`), and `alias`. When no track configuration file is present, the publisher SHALL default to `stable` (`tag-namespace = "v*"`, `selector = "latest-final"`, `alias = "stable"`) and `development` (`tag-namespace = "v*"`, `selector = "latest-prerelease"`, `alias = "development"`). Floating majors SHALL resolve over final releases only, never prereleases.

This capability normatively references `documentation-common`'s `docs-url-migration` specification (`aa30c21` / `v1.0.9`) for shared-docs URL policy (including `stable` = newest final, `development` = newest prerelease, floating majors over finals only, and no `docs-*` tag family for canonical shared docs). Until cutover, `documentation-common` retains canonical frozen ownership of `publication-tracks`; upon cutover, `documentation-common` archives its copy with a pointer naming this specification and its pinned version.

#### Scenario: Default tracks pin legacy stable and development behavior
- **WHEN** package versions publish without an explicit track configuration file
- **THEN** `stable` resolves to the newest final release and `development` resolves to the newest prerelease

#### Scenario: Floating major tracks newest final in its major line
- **WHEN** `[tracks.v1]` declares `tag-namespace = "v1.*"`, `selector = "latest-final"`, and `alias = "v1"`, and releases `v1.0.0`, `v1.1.0`, and `v1.2.0a1` exist
- **THEN** the `v1` alias resolves to `v1.1.0` and ignores prerelease `v1.2.0a1`

#### Scenario: Out-of-order publish never downgrades an alias
- **WHEN** `v1.2.0` is already published and older patch `v1.1.1` publishes later
- **THEN** `stable` and `v1` remain resolved to `v1.2.0`

#### Scenario: Overlapping latest-selector aliases are permitted
- **WHEN** `stable` (`v*`, `latest-final`) and `v1` (`v1.*`, `latest-final`) both resolve to `v1.1.0`
- **THEN** track validation accepts the configuration as legitimate shared pointers

### Requirement: Track configuration and alias validation
The publisher SHALL validate every track entry before any filesystem mutation, rejecting missing required keys (`tag-namespace`, `selector`, `alias`), unknown selectors, empty/absolute/traversal/non-kebab-case aliases, duplicate canonical aliases, colliding `exact-tag` namespaces, and known tags claimed by multiple `exact-tag` tracks. Trailing slashes on an otherwise valid alias SHALL be canonicalized to a single kebab-case component.

#### Scenario: Traversal or absolute alias is rejected
- **WHEN** a track declares `alias = "../escape"` or `alias = "/stable"`
- **THEN** configuration validation fails with a typed track-configuration error without mutating the site tree

#### Scenario: Colliding exact-tag tracks are rejected
- **WHEN** two `exact-tag` tracks can claim the same tag (including wildcard `*` overlap or known-tag multi-claim)
- **THEN** publication fails with a typed track-configuration error before promoting any output

#### Scenario: Trailing slash alias is canonicalized
- **WHEN** a track declares `alias = "v1/"`
- **THEN** the canonical alias resolves to `"v1"`

### Requirement: Version scheme policy, validation, namespace matching, and ordering
The publisher SHALL resolve an explicit per-project `version-scheme` configuration key (`"pep440"` or `"semver"`, defaulting to `"pep440"` when omitted, and failing closed on unknown values) before validating or comparing any version labels.

- **Incoming version validation:** Before any destructive or network operation, the publisher SHALL reject empty labels, absolute paths, path separators, leading dots, traversal segments (`..`), and labels that fail to parse strictly under the active `version-scheme` after stripping an optional leading `v` (never silently falling back to the other scheme).
- **`pep440` semantics:** Parses and compares strictly per PEP 440 (`pep440_rs`), including compound pre/post/dev/local releases (`1.0.0.dev0 < 1.0.0a1.dev0 < 1.0.0a1 < 1.0.0a1.post1.dev0 < 1.0.0a1.post1 < 1.0.0 < 1.0.0+a < 1.0.0+b < 1.0.0.post1.dev0 < 1.0.0.post1`, and `1.0.0-1` as post-release above `1.0.0`), with `is_any_prerelease()` classification.
- **`semver` semantics:** Parses and compares strictly per SemVer 2.0.0 (`semver`), including numeric and alphanumeric prereleases (`1.0.0-1 < 1.0.0-alpha < 1.0.0-alpha.1 < 1.0.0-nightly.2 < 1.0.0-nightly.10 < 1.0.0`) and ignoring build metadata (`+build`) for precedence, with non-empty prerelease classifying as prerelease.
- **Mixed retained history:** Existing retained labels in `versions.json` that do not parse under the active `version-scheme` (such as legacy `docs-1.9` or a 2-part label in `semver` mode) SHALL be preserved untouched, excluded from `latest-final`/`latest-prerelease` selection, and sorted lexicographically after scheme-valid package versions.
- **Deterministic tie handling:** When distinct package labels tie in active-scheme precedence (such as `v1.0.0+a` vs `v1.0.0+b` in `semver` mode, or `v1.0` vs `1.0.0` in `pep440` mode), `versions.json` display order SHALL break ties deterministically by descending raw label string, while `latest-final` / `latest-prerelease` alias selection SHALL refuse with a typed `AmbiguousVersionTie` error if two or more distinct labels tie at maximum precedence.
- **Namespace matching:** SHALL use case-sensitive `fnmatchcase` semantics (`*`, `?`, `[seq]`, `[!seq]`) with `v`-prefixed fallback for bare active-scheme package version labels only.

#### Scenario: Ambiguous 1.0.0-1 label follows declared version scheme
- **WHEN** `v1.0.0` and `v1.0.0-1` are published under default `version-scheme = "pep440"`
- **THEN** `v1.0.0-1` classifies as a final post-release sorting above `v1.0.0` (`stable` selects `v1.0.0-1`); when published under `version-scheme = "semver"`, `v1.0.0-1` classifies as a prerelease sorting below `v1.0.0` (`stable` selects `v1.0.0` and `development` selects `v1.0.0-1`)

#### Scenario: Compound PEP 440 pre, post, dev, and local ordering holds
- **WHEN** `1.0.0.dev0`, `1.0.0a1.dev0`, `1.0.0a1`, `1.0.0a1.post1.dev0`, `1.0.0a1.post1`, `1.0.0`, `1.0.0+a`, `1.0.0+b`, `1.0.0.post1.dev0`, and `1.0.0.post1` exist under `version-scheme = "pep440"`
- **THEN** `versions.json` sorts them strictly descending in exact PEP 440 order with `1.0.0.post1` first and `1.0.0.dev0` last

#### Scenario: SemVer build metadata ties break deterministically for display and refuse ambiguous alias selection
- **WHEN** `v1.0.0+build.1` and `v1.0.0+build.2` exist under `version-scheme = "semver"` and compete for the top of `stable`
- **THEN** display tie-breaking orders them deterministically by raw label string, and `stable` alias resolution refuses with a typed `AmbiguousVersionTie` error rather than arbitrarily choosing one

#### Scenario: Mixed retained history is preserved while non-scheme incoming labels fail fast
- **WHEN** a `version-scheme = "semver"` archive retains legacy label `docs-1.9` and a new `v1.2.0` publishes
- **THEN** `v1.2.0` sorts before `docs-1.9` and `docs-1.9` is retained; if `update` is invoked with non-SemVer incoming label `1.2` or `../1.0`, publication fails immediately with a typed invalid-version error before fetching or writing any files

#### Scenario: Bare version label matches v-prefixed namespace
- **WHEN** a package version is labeled `1.2.0` and a track declares `tag-namespace = "v*"`
- **THEN** namespace matching accepts `1.2.0` as matching `v*`, while non-package label `docs-1` does not match `v*` via `v`-prefix fallback
