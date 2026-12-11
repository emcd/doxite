# Project Guidance

Project-owned knowledge the generated `AGENTS.md` entrypoint must not own.
Structured tracking stays in `nb`.

## Purpose

`doxite` is a static releases page generator for documentation and coverage
reports, rewritten in Rust from `python-project-common`'s `emcdproj.website`
module. It serves both Python and Rust repositories (as well as package-free
documentation repositories), maintaining versioned site trees, track aliases,
coverage badges, provenance manifests, retained-history verification,
legacy-link inventory validation, and serialized compare-and-swap Git
publication.

Unaffiliated with any commercial product of the same name.

## Tech Stack

- **Language:** Rust (edition 2024, MSRV 1.98), library + executable crate
- **Project template:** `gh:emcd/rust-project-common` (`0.11.0`)
- **Planned core dependencies:** `minijinja` (templating, embedded from `data/`), `approots` (0.4.1, configuration/data/VCS discovery), `proptest` (property tests)
- **Test/quality tooling:** `cargo-nextest`, `clippy` (`-D warnings`), `rustfmt`, `linecheck`, `pre-commit`

## Notes

- **Team org, signoff policy, and merge workflow:** `home:coordination/general/4`
- **Plan, Gate, Apply shared-state mutation discipline:** `home:procedures/design/1`
- **Doxite Owner rolling handoff:** `doxite:coordination/general/1`
- **Notebook component folders:** `general` (cross-cutting project/template/infra work), `publication` (static site generation, tracks, archives, git publication, inventory).
- **Spec ownership:** `documentation-common` remains canonical for `docs-url-migration` (referenced by pinned version from `doxite`); `publication-tracks` and `publisher-robustness` stay canonical in `documentation-common` until `doxite`'s specs are approved and cut over, then transition to `doxite` with a pointer/pin in `documentation-common`.
- **Template notes:** `rust-project-common` `0.11.0` predates `enable_cargo_deny` and `package.include`; when updating past the template hardening release, enable `enable_cargo_deny` and confirm `data/**` is included in `package.include`. Fuzzing is deferred (`doxite:todos/general/2`) pending Rust nightly provisioning in Cistella images.
