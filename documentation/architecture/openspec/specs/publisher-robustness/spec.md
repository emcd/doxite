# Publisher Robustness Specification

## Purpose

Defines the Plan-Gate-Apply publication lifecycle, safe archive extraction and symlink confinement, retained-history and alias-collision verification, legacy-link inventory and HTML5 anchor verification, and strict provenance, Git LFS, and compare-and-swap Git publication mechanics.

## Requirements

### Requirement: Plan, Gate, Apply publication lifecycle
The publisher SHALL execute every site update in three phases per `home:procedures/design/1`, supporting deterministic rebuild and replay from retained inputs:
1. **Plan (pure, zero live mutation, per-plan isolation):** Validates inputs, resolves configuration (capturing config digest) and species, and ALWAYS binds `local_checkpoint_baseline` (the SHA-256 of live `.auxiliary/publications/website.tar.xz`, or `None` if absent) — even when remote content supplies the staging baseline. When `--use-extant` or `--production` is set, fetches `origin refs/heads/publication` via `git fetch --no-tags --no-write-fetch-head --refmap=` into a per-plan ref (`refs/doxite/fetch/<plan-nonce>`, never modifying `FETCH_HEAD`, `refs/remotes/origin/publication`, or `refs/heads/publication`) and materializes any remote archive into a plan-owned `TempDir` (or binds `ConfirmedAbsent`) WITHOUT deleting or mutating live `.auxiliary/publications/website.tar.xz`, live `.auxiliary/artifacts/website`, or any local/tracking branch. Plan-scoped resources (`refs/doxite/fetch/<plan-nonce>` and plan `TempDir`) are owned exclusively by that plan's drop guard and MUST NEVER be swept by another process acquiring `.doxite.lock`.
2. **Gate (exclusive lock and re-validation):** Acquires an exclusive local advisory lock on `.auxiliary/publications/.doxite.lock`. Inside the lock, sweeps only Apply-scoped orphaned temporaries (`.website-staging-*`, `.website-prev-*`, `.website.tar.xz.staging-*`, `.website.tar.xz.prev-*`, which are only ever created under the lock), re-validates live `.auxiliary/publications/website.tar.xz` against `plan.local_checkpoint_baseline` (for local-only, `--use-extant`, AND `--production` runs), re-validates the plan-owned staged remote baseline (when present) and resolved config digest (refusing with `BaselineDrift` on any mismatch), and copies species inputs into staging inside the lock so all validation runs on the exact bytes to be committed.
3. **Apply (staged build, authoritative checkpoints, rollback, bounded recovery, and read-back):** Builds and validates the full tree in an isolated Apply staging directory and packs the deterministic staged archive. For local-only runs, `.auxiliary/publications/website.tar.xz` SHALL be the single authoritative local checkpoint and `.auxiliary/artifacts/website` its materialized view; for `--production` runs, once remote `origin/publication` accepts `<prepared_commit_sha>`, remote `origin/publication` SHALL be the authoritative durable state. During local commit, the publisher SHALL back up prior live `website.tar.xz`, atomically rename the staged archive onto `website.tar.xz`, then swap the staged tree onto `.auxiliary/artifacts/website`; if the second rename (tree swap) fails, the publisher SHALL roll back both `website.tar.xz` and `.auxiliary/artifacts/website` to their pre-update state and return a typed rollback error. If interrupted/crashed between the two local steps, subsequent locked runs SHALL treat `website.tar.xz` as authoritative and clean up orphaned Apply temporaries. On failed remote push, `doxite` SHALL classify confirmed rejection (`RemoteLeaseRejected` / `RemotePushRejected`) ONLY when `git push --porcelain` emits a `!` record for `<prepared_commit_sha>:refs/heads/publication` with explicit `[rejected]` or `[remote rejected]` status; `[remote failure]`, missing, or unrecognized status SHALL follow the observation/indeterminate path where follow-up `ls-remote` observing `<prepared_commit_sha>` is positive proof of acceptance, while `ls-remote` failure OR observing any different SHA (including a later publisher advancing over a lost-reply acceptance) SHALL return `RemotePushIndeterminate` with live local state unchanged. If remote push succeeded and local finalization fails, `doxite` SHALL return a typed `LocalFinalizationAfterRemotePush` error identifying `<prepared_commit_sha>` and local state; supported recovery is read-only inspection (`doxite survey --use-extant`, requiring no retained build inputs) plus manual archive restore (or waiting for the next release), never promising automated reconciliation via `update <version>` and never republishing or overwriting any later remote advance. Returned outcomes SHALL read back post-commit digests, manifest state, and Git commit SHAs.

Workflow-owned concurrency and credential controls from `documentation-common`'s `publisher-robustness` (destination-scoped CI concurrency `publication-${{ github.repository }}`, `cancel-in-progress: false`, and restricting deployment credentials to the trusted publication job after staged validation) remain explicitly assigned to the template CI workflow contract (`cli-and-discovery`), while rebuild/replay from retained inputs is owned by the `doxite` binary. Until cutover, `documentation-common` retains canonical frozen ownership of `publisher-robustness`; upon cutover, `documentation-common` archives its copy with a pointer naming this specification and its pinned version.

#### Scenario: Two interleaved --use-extant plans refuse local overwrite via BaselineDrift
- **WHEN** Plan A and Plan B both run with `--use-extant` against the same remote `origin/publication` SHA and initial live local archive `L0`, Plan A commits new local archive `L1`, and then Plan B enters the lock
- **THEN** Plan B detects `L1 != L0` against its bound `local_checkpoint_baseline` and refuses with `BaselineDrift` without overwriting Plan A's local site or deleting any waiting plan's temp files

#### Scenario: Confirmed remote absence followed by validation failure leaves live local state untouched
- **WHEN** `--use-extant` or `--production` confirms remote `origin/publication` is absent while a local `website.tar.xz`, `.auxiliary/artifacts/website`, and local `refs/heads/publication` exist, and staging validation subsequently fails (e.g., invalid inventory or symlink)
- **THEN** live local `website.tar.xz`, `.auxiliary/artifacts/website`, and local `refs/heads/publication` remain byte-identical to their pre-update state

#### Scenario: Failure between archive rename and website tree swap rolls back both
- **WHEN** atomic rename of staged `website.tar.xz` succeeds but swapping the staged tree onto `.auxiliary/artifacts/website` fails
- **THEN** the publisher restores the prior `website.tar.xz` and prior `.auxiliary/artifacts/website` from backups and returns a typed rollback error leaving no split archive/tree state

#### Scenario: Accepted remote push followed by local finalization failure supports inspection without retained build inputs
- **WHEN** `--production` pushes `<prepared_commit_sha>` to `origin/publication`, local checkpoint finalization fails, a later release advances `origin/publication`, and the original version's build inputs under `.auxiliary/artifacts/` are no longer retained
- **THEN** the failed run returns `LocalFinalizationAfterRemotePush` with `<prepared_commit_sha>` (distinct from confirmed `RemoteLeaseRejected` and `RemotePushIndeterminate`), remote `origin/publication` retains the accepted commit and later advance, and read-only `doxite survey --use-extant` inspects the authoritative remote manifest with zero local or remote mutation and no retained build inputs

#### Scenario: Porcelain remote failure with later different ls-remote SHA is indeterminate
- **WHEN** `git push --porcelain` exits non-zero emitting `!\t<prepared_commit_sha>:refs/heads/publication\t[remote failure]` (or missing/unrecognized status, rather than `[rejected]`/`[remote rejected]`) and follow-up `ls-remote` fails or observes a different SHA from a second publisher who advanced `origin/publication`
- **THEN** `doxite` returns `RemotePushIndeterminate` with `<prepared_commit_sha>` (never `RemoteLeaseRejected`) and leaves live local state unchanged

#### Scenario: Concurrent local modification triggers baseline drift refusal
- **WHEN** `.auxiliary/publications/website.tar.xz` or the resolved configuration file changes between plan computation and acquiring `.doxite.lock`
- **THEN** apply refuses with a typed `BaselineDrift` error without overwriting the archive or website tree

### Requirement: Safe archive restoration and symlink confinement
Before extracting any archive member from `website.tar.xz`, the publisher SHALL inspect every member and reject absolute paths (leading `/` or `\`), traversal components (`..`), symlinks, hardlinks, character/block devices, FIFOs, and any non-regular/non-directory entry. Before committing any staged publication tree, the publisher SHALL verify that the version directory, `index.html`, `versions.json`, and every resolved alias directory exist, and SHALL recursively reject any symlink anywhere under the staged website root.

#### Scenario: Malicious archive member is rejected before extraction
- **WHEN** an input `website.tar.xz` contains a symlink member or a path containing `../escape`
- **THEN** restoration fails with a typed archive-invalidity error and writes no files outside or inside the staging tree

#### Scenario: Symlink in copied documentation artifacts blocks promotion
- **WHEN** an artifact directory under `.auxiliary/artifacts/` introduces a symlink into the staged tree
- **THEN** pre-commit tree validation rejects the symlink and retains the previous good output

### Requirement: Retained-history and alias-collision verification
Before promoting aliases, the publisher SHALL reject any alias colliding with a different retained release and any version colliding with a different alias (permitting only deliberate identity where an alias equals its own selected version). Before committing the staged tree, the publisher SHALL compare every file in the pre-build archive snapshot against the staged tree: every snapshotted file outside configured track aliases (other than the published version) and top-level mutable outputs (`index.html`, `versions.json`, `provenance.json`, `coverage.svg`, `.nojekyll`) MUST exist with identical SHA-256 digest. Same-version republishing MUST reproduce all retained files byte-identically except volatile build outputs (`coverage.xml`, `lcov.info`, `.buildinfo`).

#### Scenario: Alias colliding with retained release is rejected
- **WHEN** a track alias resolves to a newer version while sharing the name of an older retained release directory
- **THEN** publication fails with a typed alias-collision error without overwriting retained history

#### Scenario: Idempotent republish passes while changed republish is refused
- **WHEN** an existing version is republished with identical content (differing only in `coverage.xml` or `lcov.info`), it succeeds; when any non-volatile file in that version changes
- **THEN** the changed republish is refused with a typed history-drift error and prior output is retained

### Requirement: Legacy-link inventory and HTML anchor verification
When `--legacy-inventory` is supplied, the publisher SHALL parse the TOML inventory (rejecting missing, unreadable, unparseable, malformed, or empty inventories), validate every entry path against absolute paths and `..` traversal, verify every entry file exists in the staged tree, verify SHA-256 digests for `frozen` entries (requiring a digest on `frozen`) and any entry specifying `sha256`, reject unknown semantics outside `frozen`/`follow`, and verify every listed fragment against element `id` attributes extracted by a spec-compliant HTML5 tokenizer (ignoring HTML comments and rejecting non-list string `fragments`).

This requirement normatively references `documentation-common`'s `docs-url-migration` specification (`aa30c21` / `v1.0.9`) for the canonical legacy-link inventory content, frozen-baseline semantics, explicit additions/removals, and fragment-level anchor stability rules.

#### Scenario: Commented-out HTML anchor does not satisfy fragment check
- **WHEN** a legacy inventory requires fragment `my-section` and the target HTML only contains `<!-- <a id="my-section"> -->`
- **THEN** inventory validation fails with a typed missing-fragment error and blocks promotion

#### Scenario: Frozen entry digest drift blocks promotion
- **WHEN** a `frozen` legacy-inventory entry's file SHA-256 differs from the recorded digest
- **THEN** publication fails with a typed content-drift error and retains the previous good tree

### Requirement: Strict provenance, LFS handling, and compare-and-swap Git publication
All Git commands SHALL run via the `git` CLI in the project root with ambient repository-redirection variables (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_PREFIX`, `GIT_COMMON_DIR`) stripped, branching on exit codes, documented machine-readable `--porcelain` output, and explicit state queries rather than prose matching stderr. `doxite` SHALL NEVER read or mutate shared `FETCH_HEAD` or local `refs/heads/publication`. During Plan, `survey`, and any Apply that fails before `git push` succeeds, `doxite` SHALL NOT create or modify `refs/remotes/origin/publication` (enforced via `--refmap=` on fetch); once a `--production` `git push` to `origin` succeeds (even if subsequent local finalization fails), Git's standard remote-tracking update to `refs/remotes/origin/publication` is expected and permitted. In `--production` mode (which implies `--use-extant`):
- **Fetch and LFS materialization (pure plan, per-plan ref with `--refmap=`):** Fetch MUST retrieve `origin refs/heads/publication` via `git fetch --no-tags --no-write-fetch-head --refmap= origin +refs/heads/publication:refs/doxite/fetch/<plan-nonce>` into a per-plan ref `refs/doxite/fetch/<plan-nonce>` (suppressing configured tracking-ref updates and cleaned up on plan drop, never mutating `FETCH_HEAD`, `refs/remotes/origin/publication`, `refs/heads/publication`, or live `website.tar.xz`). When present, read `<expected_sha>:.auxiliary/publications/website.tar.xz` via `git cat-file blob`; if the blob is a Git LFS pointer, materialize it via `git-lfs` into the plan-owned `TempDir` and verify the materialized bytes are not a pointer and match the pointer's `oid sha256` and `size` (failing closed with a typed LFS materialization error if `git-lfs` is unavailable, smudge fails, or an unmaterialized pointer remains). When absent, confirm absence via `git remote get-url` and `git ls-remote --heads` (failing closed on probe failure) and bind `ConfirmedAbsent` without mutating live local state.
- **Source identity:** MUST resolve `source_sha = HEAD` and verify that the exact release tag (`refs/tags/<version>^{commit}` or `refs/tags/v<version>^{commit}` for bare versions, peeling annotated/signed tags and never matching branches) equals `source_sha`.
- **Source-bound attributes, nested `.gitattributes`, and LFS clean verification:** Determine LFS policy strictly from `<source_sha>` via `git check-attr --source <source_sha> filter -- .auxiliary/publications/website.tar.xz`, failing closed with `UnsupportedAttributesLayout` if an out-of-tree attribute source (e.g., `.git/info/attributes` or `core.attributesFile`) alters the effective `filter` attribute relative to `<source_sha>`'s in-tree rules. Preserve ALL existing `.gitattributes` blobs from `<source_sha>` along the ancestor chain of `.auxiliary/publications/website.tar.xz` (`.gitattributes`, `.auxiliary/.gitattributes`, `.auxiliary/publications/.gitattributes`) in the isolated commit tree. When `filter: lfs` applies, compute `expected_oid = sha256(staged_bytes)` and `expected_size = staged_bytes.len()` in Rust, run `git lfs clean`, verify the returned pointer matches `version https://git-lfs.github.com/spec/v1`, `oid sha256:<expected_oid>`, and `size <expected_size>` (failing closed on mismatch or tool error — never committing a raw blob when LFS is required), and write the pointer blob; otherwise write the raw archive blob. Build the commit tree via an isolated temporary `GIT_INDEX_FILE` containing **only** `.auxiliary/publications/website.tar.xz` plus the preserved ancestor-chain `.gitattributes` blobs from `<source_sha>`. Set commit parent ancestry to `-p <expected_sha>` when `RemoteBaseline::Present`, or no parent (root commit) when `RemoteBaseline::ConfirmedAbsent`.
- **Fail-closed explicit LFS upload and remote-first CAS push of exact prepared commit:** When `filter: lfs` applies, MUST explicitly execute `git lfs push --object-id origin <expected_oid>` BEFORE pushing the Git ref (never relying on an implicit `pre-push` hook); if upload fails, MUST abort with `LfsUploadFailed` leaving remote `origin/publication`, `refs/remotes/origin/publication`, and live local state untouched. Only after verified LFS upload (or when LFS is not active), push the exact `<prepared_commit_sha>` directly via `git push --porcelain --force-with-lease=publication:<expected_sha> origin <prepared_commit_sha>:refs/heads/publication` (or `publication:` when absence was confirmed) BEFORE committing staged files onto live local paths, never refetching inside push. Once `git push` succeeds (even if subsequent local finalization fails), Git's standard remote-tracking update to `refs/remotes/origin/publication` is expected; on failed push, classify confirmed rejection ONLY on a `!` porcelain record for `<prepared_commit_sha>:refs/heads/publication` with explicit `[rejected]` or `[remote rejected]` status (sending `[remote failure]`, missing, or unrecognized status through follow-up `ls-remote`, treating any non-`<prepared_commit_sha>` or failed `ls-remote` as `RemotePushIndeterminate`), and leave live local `website.tar.xz`, `.auxiliary/artifacts/website`, and any pre-existing local `refs/heads/publication` byte-identical to pre-update state.
- **Verification (I8):** Integration tests MUST verify exact staged tree paths (archive + preserved ancestor-chain `.gitattributes` from `<source_sha>`, including nested rules), raw-blob history, legacy multi-file parent-commit compatibility, unmaterialized LFS pointer refusal, LFS upload failure leaving remote `origin/publication` untouched, and a real `git-lfs` round trip (publisher without `git lfs install` hook pushing to a local bare remote, read back by a **clean separate consumer clone with an empty LFS cache**, wired into consumer custom CI gates under `live-lfs`).

#### Scenario: Per-plan fetch leaves configured tracking refs and FETCH_HEAD untouched
- **WHEN** `doxite` fetches `origin/publication` in a repository with a normal `+refs/heads/*:refs/remotes/origin/*` refspec
- **THEN** only `refs/doxite/fetch/<plan-nonce>` is created (and deleted on drop), `refs/remotes/origin/publication` is neither created nor updated, and `FETCH_HEAD` is untouched

#### Scenario: Stale remote compare-and-swap lease fails without losing concurrent updates or mutating local state
- **WHEN** another publisher advances remote `origin/publication` between fetch and push
- **THEN** `--force-with-lease` against `<prepared_commit_sha>` fails without overwriting remote history and leaves live local `website.tar.xz`, `.auxiliary/artifacts/website`, and any local `refs/heads/publication` unchanged

#### Scenario: Independent local publication ref mutation does not corrupt or redirect remote push
- **WHEN** another local process mutates local `refs/heads/publication` while remote `origin/publication` remains at `<expected_sha>`
- **THEN** `--production` pushes `<prepared_commit_sha>` (parented on `<expected_sha>`) cleanly to `origin/publication` without reading or overwriting the local `refs/heads/publication` ref

#### Scenario: LFS upload failure aborts before advancing remote publication ref
- **WHEN** `filter: lfs` applies and `git lfs push --object-id origin <expected_oid>` fails
- **THEN** `doxite` returns `LfsUploadFailed`, does not execute `git push`, and leaves both remote `origin/publication` and live local state unchanged

#### Scenario: Annotated release tag peels to HEAD commit in production mode
- **WHEN** `--production` publishes `v1.2.0` and an annotated tag `refs/tags/v1.2.0` points to `HEAD`
- **THEN** provenance records the peeled commit SHA and validation passes; if `HEAD` differs from the tag commit, publication fails before pushing

#### Scenario: Confirmed remote absence pushes a root commit with empty lease and ignores stale local branch
- **WHEN** remote `origin` has no `publication` branch while a stale local `refs/heads/publication` exists
- **THEN** production push commits `<prepared_commit_sha>` with no parent (not inheriting stale local ancestry or deleting the local branch) and pushes with `--force-with-lease=publication:` so concurrent remote creation fails cleanly

#### Scenario: Unmaterialized LFS pointer fails closed
- **WHEN** `<expected_sha>:.auxiliary/publications/website.tar.xz` is a Git LFS pointer and `git-lfs` materialization fails or yields pointer text
- **THEN** publication fails with a typed LFS materialization error without modifying live local state or pushing
