use std::process::Command;

fn find_python() -> &'static str {
    for cand in ["python3", "python"] {
        if Command::new(cand)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return cand;
        }
    }
    panic!("python3/python required for CLI verification regression test");
}

#[test]
fn test_cli_help_and_version_embeds_git_sha_and_source_hash() {
    let bin = env!("CARGO_BIN_EXE_revancex");
    let help = Command::new(bin)
        .arg("--help")
        .output()
        .expect("run revancex --help");
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("validate"));
    assert!(stdout.contains("build"));

    let ver = Command::new(bin)
        .arg("--version")
        .output()
        .expect("run revancex --version");
    assert!(ver.status.success());
    let ver_str = String::from_utf8_lossy(&ver.stdout);
    assert!(
        ver_str.contains(env!("CARGO_PKG_VERSION")),
        "expected crate version in '{ver_str}'"
    );
    assert!(
        ver_str.contains("src:"),
        "expected embedded source hash in '{ver_str}'"
    );

    if let Ok(git_out) = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
    {
        if git_out.status.success() {
            let head_sha = String::from_utf8_lossy(&git_out.stdout).trim().to_string();
            if !head_sha.is_empty() {
                assert!(
                    ver_str.contains(&head_sha),
                    "expected HEAD SHA {head_sha} in --version output '{ver_str}'"
                );
            }
        }
    }
}

#[test]
fn test_ci_verify_cli_binary_rejects_stale_and_accepts_matching() {
    let py = find_python();
    let bin = env!("CARGO_BIN_EXE_revancex");

    let ok = Command::new(py)
        .args(["scripts/verify_cli_binary.py", bin, "."])
        .output()
        .expect("run verify_cli_binary.py on current binary");
    assert!(
        ok.status.success(),
        "current binary failed verify_cli_binary.py:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let fake_stale = if cfg!(windows) {
        let p = tmp.path().join("revancex_stale.bat");
        std::fs::write(&p, "@echo off\r\necho revancex 1.2.0\r\n").unwrap();
        p
    } else {
        let p = tmp.path().join("revancex_stale");
        std::fs::write(&p, "#!/usr/bin/env sh\necho 'revancex 1.2.0'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    };

    let stale_res = Command::new(py)
        .args([
            "scripts/verify_cli_binary.py",
            fake_stale.to_str().unwrap(),
            ".",
        ])
        .output()
        .expect("run verify_cli_binary.py on stale binary");
    assert!(
        !stale_res.status.success(),
        "stale binary without source hash must be rejected!"
    );
    let stale_err = String::from_utf8_lossy(&stale_res.stderr);
    assert!(
        stale_err.contains("stale relative to checked-out source"),
        "expected stale error message, got: {stale_err}"
    );

    let action_yml = std::fs::read_to_string(".github/actions/download-cli/action.yml")
        .expect("read download-cli/action.yml");
    assert!(
        action_yml.contains("scripts/verify_cli_binary.py"),
        "download-cli/action.yml must verify pre-built binary against checked-out source"
    );

    let wf_yml = std::fs::read_to_string(".github/workflows/check-updates.yml")
        .expect("read check-updates.yml");
    assert!(
        wf_yml.contains("scripts/verify_cli_binary.py"),
        "check-updates.yml must verify cached CLI binary"
    );
    assert!(
        wf_yml.contains("check-updates --json --out"),
        "check-updates.yml must use --out instead of sed log scraping"
    );
    assert!(
        !wf_yml.contains("CHANGED_APPS=\"all\"\n          fi"),
        "check-updates.yml must not coerce empty changed_apps into 'all'"
    );
}

struct RecordStateFixturePaths {
    report: std::path::PathBuf,
    test_report: std::path::PathBuf,
    registry: std::path::PathBuf,
    cache: std::path::PathBuf,
}

fn write_record_build_state_fixtures(
    dir: &std::path::Path,
    rush_new: &str,
    anddea_new: &str,
) -> RecordStateFixturePaths {
    let report = dir.join("BUILD_REPORT.json");
    let test_report = dir.join("TEST_REPORT.json");
    let registry = dir.join("releases_registry.json");
    let cache = dir.join("version_cache.json");

    std::fs::write(
        &cache,
        serde_json::to_string_pretty(&serde_json::json!({
            "patch_source_tags": {
                "rushiranpise": "v1.23.1",
                "anddea@dev": "v4.4.0-dev.9"
            },
            "app_versions": { "drama_box": "5.8.1" }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        &registry,
        serde_json::to_string_pretty(&serde_json::json!({
            "stock_apps": {
                "microg": { "version": "7.3.2" },
                "drama_box": { "filename": "drama_box-patched.apk" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let build_report = serde_json::json!({
        "schema_version": "2.1.0",
        "build_timestamp": "2026-11-30T00:00:00Z",
        "revancex_version": "1.2.0",
        "summary": {
            "total": 5,
            "success": 3,
            "failed": 1,
            "skipped": 0,
            "failures_by_category": {}
        },
        "apps": {
            "adguard": {
                "status": "success",
                "resolved_version": "4.15.0",
                "patch_source_key": "rushiranpise",
                "patch_bundle_id": rush_new,
                "patch_bundle_tag": "v1.24.0",
                "patch_digest": "sha_adguard"
            },
            "camscanner": {
                "status": "degraded",
                "resolved_version": "7.25.0",
                "patch_source_key": "rushiranpise",
                "patch_bundle_id": rush_new,
                "patch_bundle_tag": "v1.24.0"
            },
            "drama_box": {
                "status": "failed",
                "target_version": "5.9.0",
                "patch_source_key": "rushiranpise",
                "patch_bundle_id": rush_new,
                "patch_bundle_tag": "v1.24.0"
            },
            "youtube": {
                "status": "success",
                "resolved_version": "21.14.100",
                "patch_source_key": "anddea@dev",
                "patch_bundle_id": anddea_new,
                "patch_bundle_tag": "v4.4.0-dev.10"
            },
            "youtube_music": {
                "status": "success",
                "resolved_version": "9.16.0",
                "patch_source_key": "anddea@dev",
                "patch_bundle_id": anddea_new,
                "patch_bundle_tag": "v4.4.0-dev.10"
            }
        }
    });
    std::fs::write(
        &report,
        serde_json::to_string_pretty(&build_report).unwrap(),
    )
    .unwrap();

    let test_rep = serde_json::json!({
        "items": [{
            "app": "camscanner",
            "package": "com.intsig.camscanner",
            "status": "failed",
            "install_ms": null,
            "launch_ms": null,
            "reason": "crash on launch"
        }],
        "passed": 0,
        "failed": 1,
        "skipped": 0
    });
    std::fs::write(
        &test_report,
        serde_json::to_string_pretty(&test_rep).unwrap(),
    )
    .unwrap();

    RecordStateFixturePaths {
        report,
        test_report,
        registry,
        cache,
    }
}

#[test]
fn test_cli_record_build_state_updates_cache_and_handles_partial_and_test_failures() {
    let bin = env!("CARGO_BIN_EXE_revancex");
    let dir = tempfile::tempdir().expect("tempdir");
    let rush_new = "rushiranpise/morphe-patches/patches-1.24.0.mpp";
    let anddea_new = "anddea/revanced-patches/patches-4.4.0-dev.10.mpp";
    let repo_cache_before = std::fs::read("config/version_cache.json").expect("read repo cache");
    let fx = write_record_build_state_fixtures(dir.path(), rush_new, anddea_new);

    let out = Command::new(bin)
        .args([
            "record-build-state",
            "--report",
            fx.report.to_str().unwrap(),
            "--registry",
            fx.registry.to_str().unwrap(),
            "--test-report",
            fx.test_report.to_str().unwrap(),
            "--cache",
            fx.cache.to_str().unwrap(),
        ])
        .output()
        .expect("run revancex record-build-state");

    assert!(
        out.status.success(),
        "record-build-state failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let saved_raw = std::fs::read_to_string(&fx.cache).expect("read saved cache");
    assert!(!saved_raw.contains("negative_cache"));
    let saved: serde_json::Value = serde_json::from_str(&saved_raw).expect("parse saved cache");

    assert_eq!(saved["app_versions"]["adguard"], "4.15.0");
    assert_eq!(saved["app_versions"]["microg"], "7.3.2");
    assert_eq!(saved["app_versions"]["drama_box"], "5.8.1");
    assert!(saved["app_versions"].get("camscanner").is_none());
    assert_eq!(saved["app_patch_bundles"]["adguard"], rush_new);
    assert_eq!(saved["app_patch_bundles"]["drama_box"], "v1.23.1");
    assert_eq!(saved["app_patch_bundles"]["camscanner"], "v1.23.1");
    assert_eq!(saved["app_patch_digests"]["adguard"], "sha_adguard");
    assert_eq!(saved["patch_source_tags"]["rushiranpise"], "v1.23.1");
    assert_eq!(saved["patch_source_tags"]["anddea@dev"], anddea_new);
    assert_eq!(
        std::fs::read("config/version_cache.json").unwrap(),
        repo_cache_before,
        "repo config/version_cache.json must remain untouched when --cache overrides path"
    );

    let bad = Command::new(bin)
        .args([
            "record-build-state",
            "--report",
            dir.path().join("missing.json").to_str().unwrap(),
            "--registry",
            fx.registry.to_str().unwrap(),
            "--cache",
            fx.cache.to_str().unwrap(),
        ])
        .output()
        .expect("run revancex record-build-state with missing report");
    assert!(!bad.status.success(), "missing --report must exit non-zero");
}

#[test]
fn test_workflows_enforce_check_updates_and_record_build_state_contracts() {
    let cu_raw = std::fs::read_to_string(".github/workflows/check-updates.yml")
        .expect("read check-updates.yml");
    let cu_yaml: serde_yaml::Value =
        serde_yaml::from_str(&cu_raw).expect("parse check-updates.yml");

    assert_eq!(
        cu_yaml["permissions"]["contents"].as_str(),
        Some("read"),
        "check-updates.yml top-level permissions must keep contents: read"
    );
    let cu_steps = cu_yaml["jobs"]["check"]["steps"]
        .as_sequence()
        .expect("check job steps");
    assert!(
        cu_steps
            .iter()
            .any(|s| s["uses"].as_str() == Some("actions/setup-java@v5")),
        "check-updates.yml must configure actions/setup-java@v5"
    );
    let has_tools_cache = cu_steps.iter().any(|s| {
        let uses_cache = s["uses"]
            .as_str()
            .is_some_and(|u| u.starts_with("actions/cache@"));
        let path_str = s["with"]["path"].as_str().unwrap_or("");
        uses_cache
            && path_str.contains("tools/morphe-cli.jar*")
            && path_str.contains("tools/*.mpp*")
    });
    assert!(
        has_tools_cache,
        "check-updates.yml must cache tools/morphe-cli.jar* and tools/*.mpp*"
    );

    let br_raw = std::fs::read_to_string(".github/workflows/build-and-release.yml")
        .expect("read build-and-release.yml");
    let _br_yaml: serde_yaml::Value =
        serde_yaml::from_str(&br_raw).expect("parse build-and-release.yml");
    assert!(
        br_raw.contains("revancex record-build-state"),
        "build-and-release.yml must invoke revancex record-build-state"
    );
    assert!(
        !br_raw.contains("check-updates --json"),
        "build-and-release.yml must no longer invoke check-updates --json"
    );
    assert!(
        !br_raw.contains("negative_cache"),
        "build-and-release.yml must no longer strip or reference negative_cache"
    );
}
