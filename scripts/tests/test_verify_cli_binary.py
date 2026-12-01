import os
import stat
import shutil
import sys
import tempfile

SCRIPT_DIR = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
REPO_ROOT = os.path.abspath(os.path.join(SCRIPT_DIR, ".."))
sys.path.insert(0, SCRIPT_DIR)

from verify_cli_binary import compute_source_hash, read_cargo_version, verify_binary


def _make_fake_cli(dir_path: str, name: str, output_line: str) -> str:
    if os.name == "nt":
        path = os.path.join(dir_path, f"{name}.bat")
        with open(path, "w", encoding="utf-8") as f:
            f.write(f"@echo off\r\necho {output_line}\r\n")
    else:
        path = os.path.join(dir_path, name)
        with open(path, "w", encoding="utf-8") as f:
            f.write(f"#!/usr/bin/env sh\necho '{output_line}'\n")
        os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


def test_verify_cli_binary():
    tmp = tempfile.mkdtemp(prefix="revancex_verify_cli_")
    try:
        ver = read_cargo_version(REPO_ROOT)
        src_hash = compute_source_hash(REPO_ROOT)
        assert ver, "Cargo.toml version must be non-empty"
        assert len(src_hash) == 16, f"expected 16-hex source hash, got {src_hash}"

        good_bin = _make_fake_cli(tmp, "good_cli", f"revancex {ver} (df794779c85c src:{src_hash})")
        assert verify_binary(good_bin, REPO_ROOT) == 0

        old_bin = _make_fake_cli(tmp, "old_cli", f"revancex {ver}")
        assert verify_binary(old_bin, REPO_ROOT) != 0

        stale_bin = _make_fake_cli(tmp, "stale_cli", f"revancex {ver} (9c29e7b00000 src:0000000000000000)")
        assert verify_binary(stale_bin, REPO_ROOT) != 0

        wrong_ver_bin = _make_fake_cli(tmp, "wrong_ver_cli", f"revancex 0.0.1 (df794779c85c src:{src_hash})")
        assert verify_binary(wrong_ver_bin, REPO_ROOT) != 0

        print("test_verify_cli_binary: PASS")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    test_verify_cli_binary()
