"""
Offline smoke test for scripts/update_readme_and_notify.py.
Run: python scripts/tests/test_update_readme.py
Exit 0 = pass, non-zero = fail.
"""
import os
import sys
import json
import shutil
import zipfile
import tempfile
import subprocess

SCRIPT = os.path.join(os.path.dirname(__file__), "..", "update_readme_and_notify.py")
REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))

FIXTURE_APPS_YAML = """\
apps:
  youtube:
    name: YouTube
    enabled: true
    package: com.google.android.youtube
    module:
      single: true
  strava:
    name: Strava
    enabled: true
    package: com.strava
    module:
      single: false
      bundle: true
"""

FIXTURE_MODULES_YAML = """\
modules:
  core:
    apps:
      - youtube
      - microg
"""

FIXTURE_README = """\
# ReVanceX

<!-- AUTO-APP-LIST-START -->
old content
<!-- AUTO-APP-LIST-END -->
"""

FIXTURE_REGISTRY = {
    "stock_apps": {
        "soundcloud": {
            "filename": "soundcloud-patched.apk",
            "url": "https://example.com/soundcloud.apk",
            "tag": "auto-1",
            "updated_at": "2026-01-01 00:00:00 UTC"
        },
        "strava": {
            "filename": "strava-patched.apk",
            "url": "#strava-patched.apk",
            "tag": "auto-0",
            "updated_at": "2026-01-01 00:00:00 UTC"
        }
    },
    "root_apps": {},
    "single_modules": {},
    "bundles": {},
    "custom_bundles": {}
}


def run():
    tmp = tempfile.mkdtemp(prefix="revancex_test_")
    try:
        # Minimal repo layout the script expects
        config_dir = os.path.join(tmp, "config")
        scripts_dir = os.path.join(tmp, "scripts")
        output_dir = os.path.join(tmp, "output")
        os.makedirs(config_dir)
        os.makedirs(scripts_dir)
        os.makedirs(output_dir)
        os.makedirs(os.path.join(tmp, "tmp"))

        # Fixture files
        with open(os.path.join(config_dir, "apps.yaml"), "w") as f:
            f.write(FIXTURE_APPS_YAML)
        with open(os.path.join(config_dir, "modules.yaml"), "w") as f:
            f.write(FIXTURE_MODULES_YAML)
        with open(os.path.join(config_dir, "releases_registry.json"), "w") as f:
            json.dump(FIXTURE_REGISTRY, f)
        with open(os.path.join(tmp, "README.md"), "w") as f:
            f.write(FIXTURE_README)

        open(os.path.join(output_dir, "YouTube-19.16.39.apk"), "w").close()
        open(os.path.join(output_dir, "YouTube-19.16.39-module.zip"), "w").close()

        dest_script = os.path.join(scripts_dir, "update_readme_and_notify.py")
        shutil.copy(SCRIPT, dest_script)
        shutil.copy(os.path.join(os.path.dirname(SCRIPT), "ulog.py"), os.path.join(scripts_dir, "ulog.py"))

        env = os.environ.copy()
        env.update({
            "GITHUB_REPOSITORY": "test/revancex",
            "GITHUB_RUN_NUMBER": "1",
            "GITHUB_RUN_ID": "1",
            "RELEASE_TAG": "test-v0.0.1",
            "OUTPUT_DIR": output_dir,
            "TG_TOKEN": "",
            "TG_CHAT": "",
        })

        result = subprocess.run(
            [sys.executable, dest_script],
            cwd=tmp,
            env=env,
            capture_output=True,
            text=True,
        )

        if result.returncode != 0:
            print("FAIL: script exited non-zero")
            print(result.stdout)
            print(result.stderr)
            sys.exit(1)

        readme = open(os.path.join(tmp, "README.md")).read()
        assert "<!-- AUTO-APP-LIST-START -->" in readme, "Missing START marker"
        assert "<!-- AUTO-APP-LIST-END -->" in readme, "Missing END marker"
        assert "| App | Patched APK | Single Root Module | Last Updated |" in readme, "Missing Patched APK column header"
        assert "**YouTube**" in readme or "**Youtube**" in readme, "Expected '**YouTube**' in README table"
        assert "YouTube-19.16.39.apk" in readme, "Expected YouTube-19.16.39.apk link in README"
        assert "YouTube-19.16.39-module.zip" in readme, "Expected YouTube-19.16.39-module.zip link in README"
        assert "old content" not in readme, "Old content not replaced"
        assert "soundcloud" not in readme, "Stale app should be pruned"
        assert "**Strava** | - | - | -" in readme, "Dead #anchor entry should render '-'"
        assert "#strava-patched.apk" not in readme, "Dead #anchor link must not appear in README"

        reg = json.load(open(os.path.join(config_dir, "releases_registry.json")))
        assert "soundcloud" not in reg.get("stock_apps", {}), "Expected soundcloud pruned from stock_apps"
        assert "youtube" in reg.get("stock_apps", {}), "Expected youtube in stock_apps registry"
        assert "sha256" in reg["stock_apps"]["youtube"], "Expected sha256 in stock_apps entry"
        assert "size_bytes" in reg["stock_apps"]["youtube"], "Expected size_bytes in stock_apps entry"
        assert reg["stock_apps"]["youtube"]["updated_at"].endswith("Z"), "Expected ISO-8601 UTC updated_at"
        assert "root_apps" not in reg, "root_apps should not be present in releases_registry.json"
        assert "standalone_modules" in reg, "Expected standalone_modules key in releases_registry.json"
        assert "### Standalone Modules (KernelSU / Magisk)" in readme, "Missing Standalone Modules heading"
        assert readme.index("### Bundle Modules (Multi-App)") < readme.index("### Standalone Modules (KernelSU / Magisk)") < readme.index("### Custom Bundle Modules"), "Standalone Modules table should sit between Bundle Modules and Custom Bundle Modules"

        # 1. MiXplorer KSU zip is saved to standalone_modules and rendered in README
        mix_out_1 = os.path.join(tmp, "output_mix_1")
        os.makedirs(mix_out_1)
        mix_zip_1 = os.path.join(mix_out_1, "MiXplorer-Suite-v6.72.0-arm64-KSU.zip")
        with zipfile.ZipFile(mix_zip_1, "w") as zf:
            zf.writestr(
                "module.prop",
                "id=mixplorer_suite\n"
                "name=MiXplorer + Add-ons Suite (arm64)\n"
                "version=v6.72.0\n"
                "versionCode=6720000\n",
            )
            zf.writestr("apks.list", "MiXplorer:com.mixplorer\n")
            zf.writestr("apks/MiXplorer.apk", b"fake-apk-bytes")
        with open(os.path.join(mix_out_1, "mixplorer-release-notes.md"), "w", encoding="utf-8") as f:
            f.write("# notes\n")

        mix_env_1 = env.copy()
        mix_env_1.update({
            "RELEASE_TAG": "mixplorer-v6.72.0",
            "VERSION_CODE": "6720000",
            "OUTPUT_DIR": mix_out_1,
        })
        mix_res_1 = subprocess.run(
            [sys.executable, dest_script],
            cwd=tmp,
            env=mix_env_1,
            capture_output=True,
            text=True,
        )
        assert mix_res_1.returncode == 0, f"MiXplorer run 1 failed: {mix_res_1.stderr}"

        reg_mix_1 = json.load(open(os.path.join(config_dir, "releases_registry.json")))
        assert "mixplorer_suite_arm64" in reg_mix_1.get("standalone_modules", {}), (
            "Expected mixplorer_suite_arm64 in standalone_modules"
        )
        assert "mixplorer_suite_arm64" not in reg_mix_1.get("single_modules", {}), (
            "Standalone module must not fall through to single_modules"
        )
        entry_1 = reg_mix_1["standalone_modules"]["mixplorer_suite_arm64"]
        assert entry_1["module_id"] == "mixplorer_suite", f"Unexpected module_id: {entry_1}"
        assert entry_1["name"] == "MiXplorer + Add-ons Suite (arm64)", f"Unexpected name: {entry_1}"
        assert entry_1["version"] == "6.72.0", f"Unexpected version: {entry_1}"
        assert entry_1["version_code"] == 6720000, f"Unexpected version_code: {entry_1}"
        assert entry_1["arch"] == "arm64", f"Unexpected arch: {entry_1}"
        assert entry_1["filename"] == "MiXplorer-Suite-v6.72.0-arm64-KSU.zip"
        assert entry_1["tag"] == "mixplorer-v6.72.0"
        assert entry_1["payload"] == [
            {"app": "MiXplorer", "package": "com.mixplorer", "path": "apks/MiXplorer.apk"}
        ], f"Unexpected payload: {entry_1.get('payload')}"

        readme_mix_1 = open(os.path.join(tmp, "README.md")).read()
        assert "### Standalone Modules (KernelSU / Magisk)" in readme_mix_1
        assert "MiXplorer-Suite-v6.72.0-arm64-KSU.zip" in readme_mix_1
        assert "mixplorer-v6.72.0" in readme_mix_1
        assert "apks/MiXplorer.apk" in readme_mix_1

        # 2. Subsequent regular auto-v... build preserves standalone_modules (not pruned by apps.yaml)
        auto_env = env.copy()
        auto_env.update({
            "RELEASE_TAG": "auto-v1.2.0-2026.12.14-b200",
            "OUTPUT_DIR": output_dir,
        })
        auto_res = subprocess.run(
            [sys.executable, dest_script],
            cwd=tmp,
            env=auto_env,
            capture_output=True,
            text=True,
        )
        assert auto_res.returncode == 0, f"Regular auto-v run failed: {auto_res.stderr}"

        reg_after_auto = json.load(open(os.path.join(config_dir, "releases_registry.json")))
        assert "mixplorer_suite_arm64" in reg_after_auto.get("standalone_modules", {}), (
            "Regular auto-v build must preserve standalone_modules"
        )
        assert reg_after_auto["standalone_modules"]["mixplorer_suite_arm64"]["version"] == "6.72.0"
        readme_after_auto = open(os.path.join(tmp, "README.md")).read()
        assert "MiXplorer-Suite-v6.72.0-arm64-KSU.zip" in readme_after_auto, (
            "Regular auto-v build must preserve standalone module in README.md"
        )

        # 3. Newer MiXplorer update replaces 6.72.0 cleanly without duplicating rows
        mix_out_2 = os.path.join(tmp, "output_mix_2")
        os.makedirs(mix_out_2)
        mix_zip_2 = os.path.join(mix_out_2, "MiXplorer-Suite-v6.73.0-arm64-KSU.zip")
        with zipfile.ZipFile(mix_zip_2, "w") as zf:
            zf.writestr(
                "module.prop",
                "id=mixplorer_suite\n"
                "name=MiXplorer + Add-ons Suite (arm64)\n"
                "version=v6.73.0\n"
                "versionCode=6730000\n",
            )
            zf.writestr("apks.list", "MiXplorer:com.mixplorer\n")
            zf.writestr("apks/MiXplorer.apk", b"fake-apk-bytes-v2")

        mix_env_2 = env.copy()
        mix_env_2.update({
            "RELEASE_TAG": "mixplorer-v6.73.0",
            "VERSION_CODE": "6730000",
            "OUTPUT_DIR": mix_out_2,
        })
        mix_res_2 = subprocess.run(
            [sys.executable, dest_script],
            cwd=tmp,
            env=mix_env_2,
            capture_output=True,
            text=True,
        )
        assert mix_res_2.returncode == 0, f"MiXplorer run 2 failed: {mix_res_2.stderr}"

        reg_mix_2 = json.load(open(os.path.join(config_dir, "releases_registry.json")))
        assert list(reg_mix_2["standalone_modules"].keys()) == ["mixplorer_suite_arm64"], (
            f"Expected single replaced key, got: {list(reg_mix_2['standalone_modules'].keys())}"
        )
        entry_2 = reg_mix_2["standalone_modules"]["mixplorer_suite_arm64"]
        assert entry_2["version"] == "6.73.0"
        assert entry_2["version_code"] == 6730000
        assert entry_2["tag"] == "mixplorer-v6.73.0"
        assert entry_2["filename"] == "MiXplorer-Suite-v6.73.0-arm64-KSU.zip"

        readme_mix_2 = open(os.path.join(tmp, "README.md")).read()
        assert "MiXplorer-Suite-v6.73.0-arm64-KSU.zip" in readme_mix_2
        assert "mixplorer-v6.73.0" in readme_mix_2
        assert "MiXplorer-Suite-v6.72.0-arm64-KSU.zip" not in readme_mix_2, (
            "Old MiXplorer 6.72.0 row should be replaced, not duplicated"
        )
        assert readme_mix_2.count("MiXplorer + Add-ons Suite (arm64)") == 1, (
            "Expected exactly one MiXplorer Suite row in README.md"
        )

        # 4. Pipe / newline / backslash / backtick in standalone module metadata must not break GFM table rows
        mix_out_3 = os.path.join(tmp, "output_mix_3")
        os.makedirs(mix_out_3)
        mix_zip_3 = os.path.join(mix_out_3, "MiXplorer-Suite-v6.74.0-arm64-KSU.zip")
        with zipfile.ZipFile(mix_zip_3, "w") as zf:
            zf.writestr(
                "module.prop",
                "id=mixplorer_suite\n"
                "name=MiXplorer | Add-ons \\1 Suite (arm64)\n"
                "version=v6.74.0\n"
                "versionCode=6740000\n",
            )
            zf.writestr("apks.list", "MiXplorer|Pro:com.mixplorer\n")
            zf.writestr("apks/MiXplorer.apk", b"fake-apk-bytes-v3")

        mix_env_3 = env.copy()
        mix_env_3.update({
            "RELEASE_TAG": "mixplorer-v6.74.0",
            "VERSION_CODE": "6740000",
            "OUTPUT_DIR": mix_out_3,
        })
        mix_res_3 = subprocess.run(
            [sys.executable, dest_script],
            cwd=tmp,
            env=mix_env_3,
            capture_output=True,
            text=True,
        )
        assert mix_res_3.returncode == 0, f"MiXplorer run 3 failed: {mix_res_3.stderr}"

        readme_mix_3 = open(os.path.join(tmp, "README.md")).read()
        mix_rows_3 = [
            line for line in readme_mix_3.splitlines()
            if "MiXplorer-Suite-v6.74.0-arm64-KSU.zip" in line
        ]
        assert len(mix_rows_3) == 1, f"Expected 1 rendered row for v6.74.0, got: {mix_rows_3}"
        assert "MiXplorer &#124; Add-ons \\1 Suite (arm64)" in mix_rows_3[0], (
            f"Expected escaped pipe and preserved backslash in row: {mix_rows_3[0]}"
        )
        assert "MiXplorer&#124;Pro" in mix_rows_3[0], (
            f"Expected escaped pipe in payload label: {mix_rows_3[0]}"
        )
        assert mix_rows_3[0].count("|") == 6, (
            f"GFM table row broken (expected 6 pipes for 5 columns): {mix_rows_3[0]}"
        )

        # Also verify embedded newlines / pipes / backticks persisted in registry do not split GFM rows
        reg_path = os.path.join(config_dir, "releases_registry.json")
        reg_mix_3 = json.load(open(reg_path))
        reg_mix_3["standalone_modules"]["mixplorer_suite_arm64"]["name"] = "MiXplorer | Line1\nLine2\r\nSuite"
        reg_mix_3["standalone_modules"]["mixplorer_suite_arm64"]["tag"] = "mixplorer-v6.74.0`bad\n|tag"
        with open(reg_path, "w", encoding="utf-8") as f:
            json.dump(reg_mix_3, f)

        empty_out = os.path.join(tmp, "output_empty")
        os.makedirs(empty_out)
        mix_env_4 = env.copy()
        mix_env_4.update({
            "RELEASE_TAG": "test-v0.0.2",
            "OUTPUT_DIR": empty_out,
        })
        mix_res_4 = subprocess.run(
            [sys.executable, dest_script],
            cwd=tmp,
            env=mix_env_4,
            capture_output=True,
            text=True,
        )
        assert mix_res_4.returncode == 0, f"MiXplorer newline sanitization run failed: {mix_res_4.stderr}"

        readme_mix_4 = open(os.path.join(tmp, "README.md")).read()
        mix_rows_4 = [
            line for line in readme_mix_4.splitlines()
            if "MiXplorer-Suite-v6.74.0-arm64-KSU.zip" in line
        ]
        assert len(mix_rows_4) == 1, f"Expected single-line GFM row after newline sanitization: {mix_rows_4}"
        assert "MiXplorer &#124; Line1 Line2 Suite" in mix_rows_4[0], (
            f"Expected newline collapsed and pipe escaped in row: {mix_rows_4[0]}"
        )
        assert "`mixplorer-v6.74.0bad &#124;tag`" in mix_rows_4[0], (
            f"Expected backtick stripped and newline/pipe sanitized in tag cell: {mix_rows_4[0]}"
        )
        assert mix_rows_4[0].count("|") == 6, (
            f"GFM table row broken after newline sanitization (expected 6 pipes): {mix_rows_4[0]}"
        )

        # Verify corrupt releases_registry.json fails hard instead of resetting to empty
        with open(os.path.join(config_dir, "releases_registry.json"), "w") as f:
            f.write("{corrupt json")
        corrupt_res = subprocess.run(
            [sys.executable, dest_script],
            cwd=tmp,
            env=env,
            capture_output=True,
            text=True,
        )
        assert corrupt_res.returncode != 0, "Expected non-zero exit on corrupt releases_registry.json"

        print("PASS: update_readme_and_notify.py smoke test OK")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    run()
