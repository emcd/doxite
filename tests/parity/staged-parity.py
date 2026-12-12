#!/usr/bin/env python3
"""Staged parity comparison harness: emcdproj 1.62.3 vs doxite."""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

STRIPPED_GIT_ENV = (
    "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX", "GIT_COMMON_DIR"
)


def run(cmd: list[str], cwd: Path, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    merged = {k: v for k, v in os.environ.items() if k not in STRIPPED_GIT_ENV}
    if env:
        merged.update(env)
    return subprocess.run(cmd, cwd=cwd, env=merged, text=True, capture_output=True)


def extract_archive_files(archive: Path, dest: Path) -> dict[str, bytes]:
    dest.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, "r:xz") as tf:
        tf.extractall(dest, filter="data")
    return {
        p.relative_to(dest).as_posix(): p.read_bytes()
        for p in sorted(dest.rglob("*"))
        if p.is_file()
    }


def parse_lfs_pointer(data: bytes) -> tuple[str, int] | None:
    if len(data) > 1024:
        return None
    try:
        lines = [line.rstrip("\r") for line in data.decode("utf-8").splitlines()]
    except UnicodeDecodeError:
        return None
    if "version https://git-lfs.github.com/spec/v1" not in lines:
        return None
    oid = next((l[11:] for l in lines if l.startswith("oid sha256:") and len(l) == 75), None)
    size_s = next((l[5:] for l in lines if l.startswith("size ")), None)
    if oid is None or size_s is None or not size_s.isdigit():
        return None
    return (oid, int(size_s))


def materialize_repo_archive(repo: Path, ref: str, dest: Path) -> str:
    commit = subprocess.run(
        ["git", "-C", str(repo), "rev-parse", "--verify", ref],
        check=True, text=True, capture_output=True,
    ).stdout.strip()
    blob = subprocess.run(
        ["git", "-C", str(repo), "show", f"{commit}:.auxiliary/publications/website.tar.xz"],
        check=True, capture_output=True,
    ).stdout
    pointer = parse_lfs_pointer(blob)
    if pointer is None:
        digest = hashlib.sha256(blob).hexdigest()
        dest.write_bytes(blob)
        return f"commit={commit} kind=raw-blob sha256={digest} size={len(blob)}"

    expected_oid, expected_size = pointer
    smudge = subprocess.run(
        ["git", "-C", str(repo), "lfs", "smudge"], input=blob, capture_output=True
    )
    if smudge.returncode != 0:
        raise RuntimeError(
            f"{ref} ({commit}) LFS pointer sha256:{expected_oid} smudge failed: "
            f"{smudge.stderr.decode(errors='replace')}"
        )
    payload = smudge.stdout
    if parse_lfs_pointer(payload) is not None:
        raise RuntimeError(
            f"{ref} ({commit}) LFS object sha256:{expected_oid} is not materialized "
            f"in local cache (run `git -C {repo} lfs fetch origin {ref}`)"
        )
    actual_oid = hashlib.sha256(payload).hexdigest()
    if actual_oid != expected_oid or len(payload) != expected_size:
        raise RuntimeError(
            f"LFS mismatch: expected sha256:{expected_oid} ({expected_size}B), "
            f"got sha256:{actual_oid} ({len(payload)}B)"
        )
    dest.write_bytes(payload)
    return f"commit={commit} kind=lfs-pointer(smudged) sha256={actual_oid} size={len(payload)}"


def normalize_html(text: str) -> str:
    return "\n".join(line.strip() for line in text.splitlines() if line.strip())


def compare_case(
    name: str,
    seed_archive: Path,
    version: str,
    doxite_bin: Path,
    emcdproj_cmd: list[str],
    artifacts_setup: dict[str, bytes],
    website_toml: str | None = None,
) -> list[str]:
    drifts: list[str] = []
    with tempfile.TemporaryDirectory(prefix=f"doxite-parity-{name}-") as tmp:
        root = Path(tmp)
        env_xdg = {
            "XDG_CONFIG_HOME": str(root / "xdg-config"),
            "XDG_DATA_HOME": str(root / "xdg-data"),
        }
        results: dict[str, dict[str, bytes]] = {}
        for tool in ("emcdproj", "doxite"):
            proj = root / tool
            (proj / ".auxiliary/publications").mkdir(parents=True)
            (proj / ".auxiliary/artifacts/website").mkdir(parents=True)
            shutil.copy2(seed_archive, proj / ".auxiliary/publications/website.tar.xz")
            if website_toml is not None:
                cfg = proj / ".auxiliary/configuration/website.toml"
                cfg.parent.mkdir(parents=True, exist_ok=True)
                cfg.write_text(website_toml, encoding="utf-8")
            for rel, payload in artifacts_setup.items():
                target = proj / ".auxiliary/artifacts" / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(payload)

            cmd = (
                [*emcdproj_cmd, "website", "update", version]
                if tool == "emcdproj"
                else [str(doxite_bin), "update", version, "--project-anchor", str(proj)]
            )
            proc = run(cmd, cwd=proj, env=env_xdg)
            if proc.returncode != 0:
                return [f"[{name}] {tool} failed (rc={proc.returncode}): {proc.stderr}"]
            results[tool] = extract_archive_files(
                proj / ".auxiliary/publications/website.tar.xz", root / f"extracted-{tool}"
            )

        em_files, dx_files = results["emcdproj"], results["doxite"]
        if sorted(em_files) != sorted(dx_files):
            drifts.append(
                f"[{name}] file set mismatch: only-emcdproj={sorted(set(em_files) - set(dx_files))} "
                f"only-doxite={sorted(set(dx_files) - set(em_files))}"
            )

        for rel in sorted(set(em_files) & set(dx_files)):
            if rel == "provenance.json":
                em_p, dx_p = json.loads(em_files[rel]), json.loads(dx_files[rel])
                if set(em_p) != set(dx_p) or any(
                    em_p[k].get("aliases") != dx_p[k].get("aliases")
                    or em_p[k].get("commit") != dx_p[k].get("commit")
                    for k in em_p
                ):
                    drifts.append(f"[{name}] provenance.json structure/aliases/commit drift")
            elif rel == "versions.json":
                em_j, dx_j = json.loads(em_files[rel]), json.loads(dx_files[rel])
                if em_j != dx_j or list(em_j.get("versions", {})) != list(dx_j.get("versions", {})):
                    drifts.append(f"[{name}] versions.json drift")
            elif rel == "index.html":
                em_h, dx_h = normalize_html(em_files[rel].decode()), normalize_html(dx_files[rel].decode())
                if em_h != dx_h:
                    diff = "\n".join(difflib.unified_diff(em_h.splitlines(), dx_h.splitlines(), lineterm=""))
                    drifts.append(f"[{name}] index.html drift:\n{diff}")
            elif rel.endswith("coverage.svg"):
                if em_files[rel].decode().strip() != dx_files[rel].decode().strip():
                    drifts.append(f"[{name}] {rel} drift")
            elif em_files[rel] != dx_files[rel]:
                drifts.append(f"[{name}] content drift on {rel}")
    return drifts


def check_dual_config_ci_fixture(doxite_bin: Path) -> list[str]:
    drifts: list[str] = []
    with tempfile.TemporaryDirectory(prefix="doxite-parity-dualcfg-") as tmp:
        root = Path(tmp)
        env_xdg = {"XDG_CONFIG_HOME": str(root / "cfg"), "XDG_DATA_HOME": str(root / "data")}
        proj = root / "proj"
        (proj / ".auxiliary/artifacts/sphinx-html").mkdir(parents=True)
        (proj / ".auxiliary/artifacts/sphinx-html/index.html").write_text("<html>dual</html>")
        canon = proj / ".auxiliary/configuration/doxite/general.toml"
        legacy = proj / ".auxiliary/configuration/website.toml"
        canon.parent.mkdir(parents=True, exist_ok=True)
        canon.write_text('[tracks.canon]\ntag-namespace = "v*"\nselector = "latest-final"\nalias = "canon"\n')
        legacy.write_text('[tracks.legacy]\ntag-namespace = "v*"\nselector = "latest-final"\nalias = "legacy"\n')

        proc = run([str(doxite_bin), "update", "v1.0.0", "--project-anchor", str(proj)], cwd=proj, env=env_xdg)
        if proc.returncode != 0:
            drifts.append(f"[dual-config] failed: {proc.stderr}")
        elif str(canon.resolve()) not in proc.stderr or str(legacy.resolve()) not in proc.stderr:
            drifts.append(f"[dual-config] stderr missing both resolved paths: {proc.stderr}")
        elif not (proj / ".auxiliary/artifacts/website/canon").is_dir():
            drifts.append("[dual-config] canonical alias missing")

        explicit = root / "explicit.toml"
        explicit.write_text('[tracks.exp]\ntag-namespace = "v*"\nselector = "latest-final"\nalias = "exp"\n')
        proc_exp = run(
            [str(doxite_bin), "update", "v1.1.0", "--project-anchor", str(proj), "--configuration", str(explicit)],
            cwd=proj, env=env_xdg,
        )
        if proc_exp.returncode != 0 or not (proj / ".auxiliary/artifacts/website/exp").is_dir():
            drifts.append(f"[dual-config] explicit override failed: {proc_exp.stderr}")

        canon.unlink()
        canon.symlink_to(root / "missing.toml")
        if run([str(doxite_bin), "update", "v1.2.0", "--project-anchor", str(proj)], cwd=proj, env=env_xdg).returncode == 0:
            drifts.append("[dual-config] broken canonical symlink unexpectedly succeeded")
    return drifts


def main() -> int:
    parser = argparse.ArgumentParser(description="Compare emcdproj 1.62.3 and doxite staged outputs.")
    parser.add_argument("--doxite", type=Path, required=True)
    parser.add_argument("--default-archive", type=Path, required=True)
    parser.add_argument("--docs-common-repo", type=Path, required=True)
    parser.add_argument("--docs-common-ref", default="origin/publication")
    parser.add_argument("--emcdproj-cmd", nargs="+", default=["uvx", "--from", "emcd-projects==1.62.3", "emcdproj"])
    args = parser.parse_args()
    doxite_bin, default_archive, docs_repo = (
        args.doxite.resolve(), args.default_archive.resolve(), args.docs_common_repo.resolve()
    )

    default_bytes = default_archive.read_bytes()
    if parse_lfs_pointer(default_bytes) is not None:
        print(f"ERROR: --default-archive ({default_archive}) is an unmaterialized LFS pointer.", file=sys.stderr)
        return 1
    print(
        f"1/3 Default-track Python archive parity "
        f"(archive={default_archive} sha256={hashlib.sha256(default_bytes).hexdigest()} size={len(default_bytes)})..."
    )
    drifts = compare_case(
        "python-default-tracks",
        default_archive,
        "1.3.0",
        doxite_bin,
        args.emcdproj_cmd,
        {
            "sphinx-html/index.html": b"<html><body><h1>Docs 1.3.0</h1></body></html>",
            "coverage-pytest/index.html": b"<html><body>Coverage 1.3.0</body></html>",
            "coverage-pytest/coverage.xml": b'<?xml version="1.0" ?><coverage line-rate="0.864"></coverage>',
        },
    )

    with tempfile.TemporaryDirectory(prefix="doxite-parity-docscommon-") as tmp:
        seed = Path(tmp) / "website.tar.xz"
        seed_info = materialize_repo_archive(docs_repo, args.docs_common_ref, seed)
        print(f"2/3 documentation-common [tracks.v1] parity ({seed_info})...")
        website_toml = (docs_repo / ".auxiliary/configuration/website.toml").read_text(encoding="utf-8")
        drifts.extend(
            compare_case(
                "documentation-common-v1",
                seed,
                "v1.9.0",
                doxite_bin,
                args.emcdproj_cmd,
                {"sphinx-html/index.html": b"<html><body><h1>Common Docs v1.9.0</h1></body></html>"},
                website_toml=website_toml,
            )
        )

    print("3/3 CI-shaped dual-config fixture checks...")
    drifts.extend(check_dual_config_ci_fixture(doxite_bin))

    print("\nIntended recorded deltas: deterministic tar.xz metadata, single-write versions.json,")
    print("minimal-tree publication commits (archive + preserved ancestor .gitattributes), RFC 3339 provenance timestamps.")
    if drifts:
        print("\nUNEXPECTED PARITY DRIFT DETECTED:", file=sys.stderr)
        for drift in drifts:
            print(drift, file=sys.stderr)
        return 1
    print("\nPARITY PASSED: zero unexpected drift across all staged fixtures.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
