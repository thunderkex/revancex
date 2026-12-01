#!/usr/bin/env python3
import hashlib
import os
import re
import subprocess
import sys


def compute_source_hash(repo_root: str) -> str:
    files = []
    for fixed in ("Cargo.toml", "Cargo.lock", "build.rs", "docs/tokens.css"):
        p = os.path.join(repo_root, *fixed.split("/"))
        if os.path.isfile(p):
            files.append((fixed, p))
    src_dir = os.path.join(repo_root, "src")
    for cur_root, _dirs, names in os.walk(src_dir):
        for name in names:
            if name.endswith(".rs"):
                full = os.path.join(cur_root, name)
                rel = os.path.relpath(full, repo_root).replace("\\", "/")
                files.append((rel, full))
    tpl_dir = os.path.join(repo_root, "templates")
    if os.path.isdir(tpl_dir):
        for cur_root, _dirs, names in os.walk(tpl_dir):
            for name in names:
                full = os.path.join(cur_root, name)
                if os.path.isfile(full):
                    rel = os.path.relpath(full, repo_root).replace("\\", "/")
                    files.append((rel, full))
    files.sort(key=lambda item: item[0])

    h = hashlib.sha256()
    for rel, full in files:
        h.update(rel.encode("utf-8"))
        h.update(b"\x00")
        with open(full, "rb") as f:
            data = f.read().replace(b"\r\n", b"\n")
        h.update(data)
        h.update(b"\x00")
    return h.hexdigest()[:16]


def read_cargo_version(repo_root: str) -> str:
    cargo_toml = os.path.join(repo_root, "Cargo.toml")
    with open(cargo_toml, "r", encoding="utf-8") as f:
        for line in f:
            m = re.match(r'^version\s*=\s*"([^"]+)"', line.strip())
            if m:
                return m.group(1)
    return ""


def head_git_sha(repo_root: str) -> str:
    try:
        out = subprocess.check_output(
            ["git", "-C", repo_root, "rev-parse", "--short=12", "HEAD"],
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
        if out:
            return out
    except Exception:
        pass
    return os.environ.get("GITHUB_SHA", "")[:12] or "unknown"


def verify_binary(bin_path: str, repo_root: str) -> int:
    if not os.path.isfile(bin_path):
        print(f"CLI verification failed: binary not found at {bin_path}", file=sys.stderr)
        return 1

    expected_ver = read_cargo_version(repo_root)
    expected_hash = compute_source_hash(repo_root)
    checkout_sha = head_git_sha(repo_root)

    try:
        proc = subprocess.run(
            [bin_path, "--version"],
            capture_output=True,
            text=True,
            timeout=15,
        )
    except Exception as exc:
        print(f"CLI verification failed: could not execute {bin_path} --version: {exc}", file=sys.stderr)
        return 1

    ver_out = (proc.stdout or proc.stderr or "").strip()
    if proc.returncode != 0:
        print(
            f"CLI verification failed: {bin_path} --version exited {proc.returncode}: {ver_out}",
            file=sys.stderr,
        )
        return 1

    expected_token = f"src:{expected_hash}"
    if expected_ver and expected_ver not in ver_out:
        print(
            f"CLI binary version mismatch: binary reported '{ver_out}', expected version '{expected_ver}' "
            f"(checkout={checkout_sha}, {expected_token})",
            file=sys.stderr,
        )
        return 1

    if expected_token not in ver_out:
        print(
            f"CLI binary is stale relative to checked-out source: binary reported '{ver_out}', "
            f"expected '{expected_token}' (checkout={checkout_sha})",
            file=sys.stderr,
        )
        return 1

    print(f"Verified CLI binary: {ver_out} [checkout={checkout_sha}]")
    return 0


def main() -> int:
    if len(sys.argv) < 2:
        print("Usage: verify_cli_binary.py <path-to-revancex> [repo-root]", file=sys.stderr)
        return 2
    bin_path = sys.argv[1]
    repo_root = (
        sys.argv[2]
        if len(sys.argv) >= 3
        else os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
    )
    return verify_binary(bin_path, repo_root)


if __name__ == "__main__":
    sys.exit(main())
