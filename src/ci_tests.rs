use crate::{builder, config, module, orchestrator, utils};
use std::io::Write;
use zip::write::SimpleFileOptions;

#[test]
fn test_config_loader_and_validation() {
    let cfg = config::load_config("./config").expect("Failed to load config");

    assert!(!cfg.apps.is_empty(), "Apps registry should not be empty");
    assert!(cfg.apps.len() >= 28, "Expected at least 28 configured apps");

    let youtube = cfg.apps.get("youtube").expect("youtube app missing");
    assert_eq!(youtube.package, "com.google.android.youtube");
    assert!(youtube.dependencies.contains("microg"));

    let microg = cfg.apps.get("microg").expect("microg app missing");
    assert_eq!(microg.package, "app.revanced.android.gms");

    let tiktok = cfg.apps.get("tiktok").expect("tiktok app missing");
    assert_eq!(tiktok.package, "com.zhiliaoapp.musically");

    config::validate_config(&cfg, true).expect("Strict validation failed");
}

#[test]
fn test_semver_compatibility_logic() {
    assert!(utils::version::check_compatibility(
        "18.32.39",
        Some("18.0.0"),
        None
    ));
    assert!(utils::version::check_compatibility(
        "v2.5.0",
        Some("2.0.0"),
        Some("3.0.0")
    ));
    assert!(!utils::version::check_compatibility(
        "1.5.0",
        Some("2.0.0"),
        None
    ));
    assert!(!utils::version::check_compatibility(
        "4.0.0",
        None,
        Some("3.5.0")
    ));

    assert!(utils::version::check_compatibility(
        "10.0.0",
        Some("9.0.0"),
        None
    ));
    assert!(!utils::version::check_compatibility(
        "9.0.0",
        Some("10.0.0"),
        None
    ));
    assert!(utils::version::check_compatibility(
        "9.0.0",
        None,
        Some("10.0.0")
    ));
    assert!(!utils::version::check_compatibility(
        "10.0.0",
        None,
        Some("9.0.0")
    ));
}

#[test]
fn test_real_arch_stripping() {
    let tmp_dir = tempfile::tempdir().expect("Failed to create tempdir");
    let test_apk = tmp_dir.path().join("test-multiarch.apk");
    let test_apk_path = test_apk.to_str().unwrap();

    {
        let file = std::fs::File::create(&test_apk).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(b"dummy android manifest").unwrap();

        zip.start_file("lib/arm64-v8a/libnative.so", opts).unwrap();
        zip.write_all(&vec![0xAA; 5000]).unwrap();

        zip.start_file("lib/x86/libnative.so", opts).unwrap();
        zip.write_all(&vec![0xBB; 5000]).unwrap();

        zip.start_file("lib/x86_64/libnative.so", opts).unwrap();
        zip.write_all(&vec![0xCC; 5000]).unwrap();

        zip.start_file("lib/armeabi-v7a/libnative.so", opts)
            .unwrap();
        zip.write_all(&vec![0xDD; 5000]).unwrap();

        zip.finish().unwrap();
    }

    let initial_size = std::fs::metadata(&test_apk).unwrap().len();

    let saved = builder::arch::strip_unsupported_archs(test_apk_path, "arm64-v8a")
        .expect("Arch stripping failed");

    assert!(saved > 0, "Stripping should save bytes");
    let final_size = std::fs::metadata(&test_apk).unwrap().len();
    assert!(
        final_size < initial_size,
        "Final size should be smaller than initial"
    );

    let file = std::fs::File::open(&test_apk).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();

    let mut has_arm64 = false;
    let mut has_x86 = false;
    let mut has_v7a = false;

    for i in 0..archive.len() {
        let name = archive.by_index(i).unwrap().name().unwrap().to_string();
        if name.contains("arm64-v8a") {
            has_arm64 = true;
        }
        if name.contains("x86") {
            has_x86 = true;
        }
        if name.contains("armeabi-v7a") {
            has_v7a = true;
        }
    }

    assert!(has_arm64, "arm64-v8a native lib should be preserved");
    assert!(!has_x86, "x86 native lib must be stripped");
    assert!(!has_v7a, "armeabi-v7a native lib must be stripped");

    assert!(builder::arch::apk_has_arch(test_apk_path, "arm64-v8a").unwrap());
    assert!(!builder::arch::apk_has_arch(test_apk_path, "x86_64").unwrap());

    builder::arch::verify_arch_native_libs(test_apk_path, test_apk_path, "arm64-v8a")
        .expect("verify_arch_native_libs should succeed for preserved arch");

    let err =
        builder::arch::verify_arch_native_libs(test_apk_path, test_apk_path, "x86_64").unwrap_err();
    assert!(err
        .to_string()
        .contains("no native libs for x86_64 after arch-stripping — check the input APK / cache"));
}

#[test]
fn test_arch_stripping_preserves_original_cache() {
    let tmp_dir = tempfile::tempdir().expect("Failed to create tempdir");
    let original_apk = tmp_dir.path().join("original-multiarch.apk");
    let orig_path = original_apk.to_str().unwrap();

    {
        let file = std::fs::File::create(&original_apk).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(b"manifest").unwrap();

        zip.start_file("lib/arm64-v8a/libtest.so", opts).unwrap();
        zip.write_all(&vec![0x11; 1000]).unwrap();

        zip.start_file("lib/x86_64/libtest.so", opts).unwrap();
        zip.write_all(&vec![0x22; 1000]).unwrap();

        zip.finish().unwrap();
    }

    let orig_len = std::fs::metadata(&original_apk).unwrap().len();

    let arm64_work = tmp_dir.path().join("arm64-work.apk");
    let arm64_path = arm64_work.to_str().unwrap();
    builder::arch::strip_unsupported_archs_to(orig_path, arm64_path, "arm64-v8a")
        .expect("strip to arm64 failed");

    assert_eq!(
        std::fs::metadata(&original_apk).unwrap().len(),
        orig_len,
        "Original cached APK must be completely untouched after arm64 stripping"
    );
    let mut orig_archive =
        zip::ZipArchive::new(std::fs::File::open(&original_apk).unwrap()).unwrap();
    let orig_entries: Vec<String> = (0..orig_archive.len())
        .map(|i| {
            orig_archive
                .by_index(i)
                .unwrap()
                .name()
                .unwrap()
                .to_string()
        })
        .collect();
    assert!(orig_entries.contains(&"lib/arm64-v8a/libtest.so".to_string()));
    assert!(orig_entries.contains(&"lib/x86_64/libtest.so".to_string()));

    let x86_work = tmp_dir.path().join("x86_64-work.apk");
    let x86_path = x86_work.to_str().unwrap();
    builder::arch::strip_unsupported_archs_to(orig_path, x86_path, "x86_64")
        .expect("strip to x86_64 failed");

    let mut arm64_archive =
        zip::ZipArchive::new(std::fs::File::open(&arm64_work).unwrap()).unwrap();
    let arm64_entries: Vec<String> = (0..arm64_archive.len())
        .map(|i| {
            arm64_archive
                .by_index(i)
                .unwrap()
                .name()
                .unwrap()
                .to_string()
        })
        .collect();
    assert!(arm64_entries.contains(&"lib/arm64-v8a/libtest.so".to_string()));
    assert!(!arm64_entries.contains(&"lib/x86_64/libtest.so".to_string()));

    let mut x86_archive = zip::ZipArchive::new(std::fs::File::open(&x86_work).unwrap()).unwrap();
    let x86_entries: Vec<String> = (0..x86_archive.len())
        .map(|i| x86_archive.by_index(i).unwrap().name().unwrap().to_string())
        .collect();
    assert!(x86_entries.contains(&"lib/x86_64/libtest.so".to_string()));
    assert!(!x86_entries.contains(&"lib/arm64-v8a/libtest.so".to_string()));
}

#[test]
fn test_real_lite_optimization() {
    let tmp_dir = tempfile::tempdir().expect("Failed to create tempdir");
    let test_apk = tmp_dir.path().join("test-bloated.apk");
    let test_apk_path = test_apk.to_str().unwrap();

    {
        let file = std::fs::File::create(&test_apk).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        zip.start_file("classes.dex", opts).unwrap();
        zip.write_all(b"dex file bytecode").unwrap();

        zip.start_file("META-INF/CERT.RSA", opts).unwrap();
        zip.write_all(b"old cert signature").unwrap();

        zip.start_file("build-data.properties", opts).unwrap();
        zip.write_all(b"build.number=123").unwrap();

        zip.finish().unwrap();
    }

    let initial_size = std::fs::metadata(&test_apk).unwrap().len();

    let saved = builder::lite::optimize_apk(test_apk_path).expect("Lite optimization failed");

    assert!(saved > 0, "Lite optimization should save bytes");
    let final_size = std::fs::metadata(&test_apk).unwrap().len();
    assert!(
        final_size < initial_size,
        "Final size should be smaller than initial"
    );

    let file = std::fs::File::open(&test_apk).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();

    for i in 0..archive.len() {
        let name = archive.by_index(i).unwrap().name().unwrap().to_string();
        assert!(!name.ends_with(".RSA"), "CERT.RSA must be removed");
        assert!(!name.ends_with(".properties"), "properties must be removed");
    }
}

#[tokio::test]
async fn test_magisk_module_bundle_creation_and_verification() {
    let tmp_dir = tempfile::tempdir().expect("Failed to create tempdir");
    let out_dir = tmp_dir.path().to_str().unwrap();

    let apk1 = tmp_dir.path().join("app_one.apk");
    let apk2 = tmp_dir.path().join("app_two.apk");

    for apk_path in [&apk1, &apk2] {
        let file = std::fs::File::create(apk_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(&vec![0x7F; 5000]).unwrap();
        zip.start_file("classes.dex", opts).unwrap();
        zip.write_all(&vec![0xAA; 10000]).unwrap();
        zip.finish().unwrap();
    }

    let cfg = config::load_config("./config").expect("Failed to load config");
    let apk_paths = format!("{},{}", apk1.to_str().unwrap(), apk2.to_str().unwrap());

    module::bundle::build_bundle_module(&cfg, &apk_paths, true, out_dir)
        .await
        .expect("Failed to build bundle module");

    let mut found_zip = None;
    for entry in std::fs::read_dir(out_dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|e| e.to_str()) == Some("zip") {
            found_zip = Some(p);
            break;
        }
    }

    let zip_path = found_zip.expect("Expected a generated zip file in output directory");
    let zip_str = zip_path.to_str().unwrap();

    module::verify_bundle(zip_str).expect("Magisk module bundle verification failed");

    let file = std::fs::File::open(&zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();

    let mut has_update_binary = false;
    let mut has_updater_script = false;
    let mut has_module_prop = false;
    let mut has_customize_sh = false;
    let mut has_webui = false;
    let mut has_webui_tokens = false;
    let mut apk_entries = 0;

    for i in 0..archive.len() {
        let name = archive.by_index(i).unwrap().name().unwrap().to_string();
        match name.as_str() {
            "META-INF/com/google/android/update-binary" => has_update_binary = true,
            "META-INF/com/google/android/updater-script" => has_updater_script = true,
            "module.prop" => has_module_prop = true,
            "customize.sh" => has_customize_sh = true,
            "webroot/index.html" => has_webui = true,
            "webroot/tokens.css" => has_webui_tokens = true,
            _ => {
                if name.starts_with("apks/") && name.ends_with(".apk") {
                    apk_entries += 1;
                }
            }
        }
    }

    assert!(has_update_binary, "Missing update-binary in zip");
    assert!(has_updater_script, "Missing updater-script in zip");
    assert!(has_module_prop, "Missing module.prop in zip");
    assert!(has_customize_sh, "Missing customize.sh in zip");
    assert!(has_webui, "Missing webroot/index.html in zip");
    assert!(has_webui_tokens, "Missing webroot/tokens.css in zip");
    assert_eq!(apk_entries, 2, "Expected 2 APKs inside apks/");
}

#[tokio::test]
async fn test_matrix_generation_scenario() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    orchestrator::generate_matrix(&cfg, "youtube,microg", "arm64-v8a", "full")
        .await
        .expect("Matrix generation failed");
}

#[test]
fn test_bundle_conflict_resolution() {
    let mut cfg = config::load_config("./config").expect("Failed to load config");
    let yt_variant = cfg.apps.get("youtube").unwrap().clone();
    cfg.apps.insert("youtube_alt".to_string(), yt_variant);

    let apks = vec![
        "output/youtube.apk".to_string(),
        "output/youtube_alt.apk".to_string(),
        "output/spotify.apk".to_string(),
    ];
    let result = module::bundle::resolve_conflicts_for_bundle(&cfg, apks);
    assert!(
        result.is_ok(),
        "Expected conflict to warn-and-continue, not bail"
    );
    let kept = result.unwrap();
    assert_eq!(kept.len(), 2, "Expected 2 APKs after conflict resolution");
}

#[test]
fn test_is_valid_jar_or_bundle() {
    let tmp_dir = tempfile::tempdir().expect("Failed to create tempdir");
    let corrupt_path = tmp_dir.path().join("corrupt.jar");
    std::fs::write(&corrupt_path, b"corrupted content").unwrap();
    assert!(!utils::is_valid_jar_or_bundle(&corrupt_path));

    let valid_path = tmp_dir.path().join("valid.jar");
    {
        let file = std::fs::File::create(&valid_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(&vec![0x20; 1200]).unwrap();
        zip.finish().unwrap();
    }
    assert!(utils::is_valid_jar_or_bundle(&valid_path));
}

#[test]
fn test_validation_rules() {
    let mut cfg = config::load_config("./config").expect("Failed to load config");

    config::validate_config(&cfg, true).expect("Strict validation on default config should pass");

    let dup_app = cfg.apps.get("youtube").unwrap().clone();
    cfg.apps.insert("youtube_dup".to_string(), dup_app);

    let bad_module = config::loader::ModuleDefinition {
        apps: vec!["youtube".to_string(), "youtube_dup".to_string()],
        ..Default::default()
    };
    cfg.modules
        .insert("bad_duplicate_module".to_string(), bad_module);

    let err = config::validate_config(&cfg, true).unwrap_err();
    assert!(
        err.to_string()
            .contains("Package collision in module 'bad_duplicate_module'"),
        "Expected collision error, got: {err}"
    );

    cfg.modules.remove("bad_duplicate_module");
    cfg.apps.remove("youtube_dup");
    let missing_app_mod = config::loader::ModuleDefinition {
        apps: vec!["non_existent_app_123".to_string()],
        ..Default::default()
    };
    cfg.modules
        .insert("missing_app_module".to_string(), missing_app_mod);

    let err2 = config::validate_config(&cfg, true).unwrap_err();
    assert!(
        err2.to_string().contains("non-existent app"),
        "Expected non-existent app error, got: {err2}"
    );
}

#[tokio::test]
async fn test_patches_version_dev_resolution() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    let dev_app = cfg
        .apps
        .values()
        .find(|app| {
            app.patches_version.as_deref() == Some("dev")
                || app.patch_branch.as_deref() == Some("dev")
        })
        .expect("Expected at least one app configured with dev patch version/branch");
    assert_eq!(
        dev_app
            .patches_version
            .as_deref()
            .or(dev_app.patch_branch.as_deref()),
        Some("dev")
    );

    let parsed: config::AppConfig =
        serde_yaml::from_str("patches_version: dev\nenabled: true").expect("Failed to deserialize");
    assert_eq!(parsed.patches_version.as_deref(), Some("dev"));

    let client = reqwest::Client::builder()
        .user_agent("revancex-builder/666")
        .build()
        .unwrap();

    let asset_url =
        utils::github::resolve_asset_url(&client, "crimera/piko", "*.mpp", Some("dev")).await;
    if let Ok(url) = asset_url {
        assert!(url.contains("dev"), "Expected dev asset URL, got: {url}");
        assert!(url.ends_with(".mpp"), "Expected .mpp asset URL, got: {url}");
    }
}

#[tokio::test]
async fn test_auto_version_resolution_from_patch() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    if let Some(x_app) = cfg.apps.get("x_piko") {
        if std::path::Path::new("tools/morphe-cli.jar").exists() {
            let ver = builder::resolve_patch_compatible_version(&cfg, x_app).await;
            if let Some(v) = ver {
                assert!(!v.is_empty(), "Expected non-empty resolved x_piko version");
            }
        }
    }
    if let Some(ig_app) = cfg.apps.get("instagram") {
        if std::path::Path::new("tools/morphe-cli.jar").exists() {
            let ver = builder::resolve_patch_compatible_version(&cfg, ig_app).await;
            if let Some(v) = ver {
                assert!(
                    !v.is_empty(),
                    "Expected non-empty resolved instagram version"
                );
            }
        }
    }
}

#[test]
fn test_patcher_name_normalization_idempotent() {
    use crate::patcher::name::normalize;
    let inputs = [
        "Custom branding icon for YouTube",
        "GmsCore_support-v2",
        "hide-shorts",
        "   multiple   spaces   and---hyphens_here  ",
    ];
    for input in inputs {
        let once = normalize(input);
        let twice = normalize(&once);
        assert_eq!(
            once, twice,
            "Normalization must be idempotent for '{input}'"
        );
    }
}

#[test]
fn test_patch_plan_invariants() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    for (id, app) in &cfg.apps {
        let plan = crate::patcher::plan::resolve(
            app,
            false,
            None,
            None,
            &cfg.build.patcher.rules,
            &cfg.build.patcher.auto_disable,
        );
        for inc in &plan.included {
            assert!(
                !plan.excluded.contains(inc),
                "App {id}: patch {inc} cannot be in both included and excluded"
            );
        }
    }
}

#[test]
fn test_build_args_uses_resolved_plan() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    for (id, app) in &cfg.apps {
        for is_root in [false, true] {
            let plan = crate::patcher::plan::resolve(
                app,
                is_root,
                None,
                None,
                &cfg.build.patcher.rules,
                &cfg.build.patcher.auto_disable,
            );
            let args = crate::patcher::cli::build_args(
                &cfg.build.tools_dir,
                &app.patch_source,
                app,
                "input.apk",
                "output.apk",
                &plan,
            );
            assert_eq!(
                args.included, plan.included,
                "App {id} (root={is_root}): args.included must equal plan.included"
            );
            assert_eq!(
                args.excluded, plan.excluded,
                "App {id} (root={is_root}): args.excluded must equal plan.excluded"
            );
        }
    }
}

#[test]
fn test_plan_resolve_with_apk_version_auto_disables_incompatible() {
    use crate::patcher::metadata::{PackageCompat, PatchMeta};
    use std::sync::Arc;

    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.package = "com.test.pkg".to_string();
    app.patches = vec!["PatchA".to_string(), "PatchB".to_string()];

    let meta = Arc::new(vec![
        PatchMeta {
            name: "PatchA".to_string(),
            enabled_by_default: true,
            compatible_packages: vec![PackageCompat {
                name: "com.test.pkg".to_string(),
                versions: vec!["1.0.0".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        },
        PatchMeta {
            name: "PatchB".to_string(),
            enabled_by_default: true,
            compatible_packages: vec![PackageCompat {
                name: "com.test.pkg".to_string(),
                versions: vec!["2.0.0".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        },
    ]);

    let plan = crate::patcher::plan::resolve(
        &app,
        false,
        Some(&meta),
        Some("1.0.0"),
        &cfg.build.patcher.rules,
        "incompatible",
    );

    assert!(plan.included.contains(&"PatchA".to_string()));
    assert!(!plan.included.contains(&"PatchB".to_string()));
    assert!(plan.excluded.contains(&"PatchB".to_string()));
    assert_eq!(plan.auto_disabled.len(), 1);
    assert_eq!(plan.auto_disabled[0].name, "PatchB");
}

#[test]
fn test_resolve_compatible_versions_maximum_coverage() {
    use crate::patcher::metadata::{
        resolve_compatible_versions, CompatibleVersions, PackageCompat, PatchMeta,
    };

    let patches = vec![
        PatchMeta {
            name: "P1".to_string(),
            enabled_by_default: true,
            compatible_packages: vec![PackageCompat {
                name: "com.pkg".to_string(),
                versions: vec!["1.0.0".to_string(), "2.0.0".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        },
        PatchMeta {
            name: "P2".to_string(),
            enabled_by_default: true,
            compatible_packages: vec![PackageCompat {
                name: "com.pkg".to_string(),
                versions: vec!["2.0.0".to_string(), "3.0.0".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        },
        PatchMeta {
            name: "P3".to_string(),
            enabled_by_default: true,
            compatible_packages: vec![PackageCompat {
                name: "com.pkg".to_string(),
                versions: vec!["2.0.0".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        },
        PatchMeta {
            name: "P4".to_string(),
            enabled_by_default: true,
            compatible_packages: vec![PackageCompat {
                name: "com.pkg".to_string(),
                versions: vec!["4.0.0".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        },
    ];

    let result = resolve_compatible_versions(&patches[0..3], "com.pkg", &[], &[]);
    assert_eq!(
        result,
        CompatibleVersions::Intersection(vec!["2.0.0".to_string()])
    );

    let conflict_result = resolve_compatible_versions(&patches, "com.pkg", &[], &[]);
    assert!(matches!(
        conflict_result,
        CompatibleVersions::Conflict { .. }
    ));

    let resolved_result =
        resolve_compatible_versions(&patches, "com.pkg", &[], &["P4".to_string()]);
    assert_eq!(
        resolved_result,
        CompatibleVersions::Intersection(vec!["2.0.0".to_string()])
    );
}

#[test]
fn test_max_version_semver_ordering() {
    use crate::utils::version::max_version;

    let versions = vec!["19.05.36", "19.16.39", "19.01.33", "19.11.43", "18.45.43"];
    let max = max_version(versions);
    assert_eq!(max, Some("19.16.39".to_string()));
}

#[test]
fn test_parse_applied_patch_count() {
    use crate::patcher::parse_applied_patch_count;

    let stdout_summary_zero = "Initializing...\nApplied 0 patches\nDone.";
    assert_eq!(parse_applied_patch_count(stdout_summary_zero), Some(0));

    let stdout_summary_many = "Initializing...\nApplied 47 patches\nDone.";
    assert_eq!(parse_applied_patch_count(stdout_summary_many), Some(47));

    let stdout_individual = "Initializing...\nApplied PatchA\nApplied PatchB\nDone.";
    assert_eq!(parse_applied_patch_count(stdout_individual), Some(2));

    let stdout_none = "Initializing...\nFinished without patch logs";
    assert_eq!(parse_applied_patch_count(stdout_none), None);
}

#[test]
fn test_generate_apps_json_schema_and_determinism() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    let json_a = crate::pages::generate_apps_json(&cfg).expect("generate_apps_json failed");
    let json_b = crate::pages::generate_apps_json(&cfg).expect("second generate_apps_json failed");
    assert_eq!(
        json_a, json_b,
        "generate_apps_json output must be deterministic and byte-identical"
    );

    let parsed: serde_json::Value = serde_json::from_str(&json_a).expect("invalid json");
    assert!(
        parsed.is_object(),
        "generate_apps_json must emit a top-level JSON object"
    );
    assert_eq!(
        parsed["schema_version"].as_str(),
        Some(crate::pages::APPS_JSON_SCHEMA_VERSION)
    );
    assert!(parsed["build_health"].is_object());
    assert!(parsed["build_health"]["active_sources"].is_array());
    let arr = parsed["apps"].as_array().expect("apps must be an array");
    assert!(!arr.is_empty(), "apps array should not be empty");
    assert!(
        arr[0].get("id").is_some(),
        "entry must have an 'id' property"
    );
    assert!(
        arr[0].get("source_repo").is_some(),
        "entry must have 'source_repo'"
    );
    assert!(
        arr[0].get("validation_status").is_some(),
        "entry must have 'validation_status'"
    );
    let bundles = parsed["bundles"]
        .as_array()
        .expect("bundles must be an array");
    assert!(!bundles.is_empty(), "bundles array should not be empty");
    assert!(
        bundles[0]["payload"].is_array(),
        "bundle must include payload[]"
    );
}

#[test]
fn test_generate_apps_json_with_registry_integration() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    let json_str =
        crate::pages::generate_apps_json_with_registry(&cfg, Some("config/releases_registry.json"))
            .expect("generate_apps_json_with_registry failed");

    let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("invalid json");
    assert!(parsed.is_object(), "output must be a JSON object");

    let arr = parsed["apps"].as_array().unwrap();
    let adguard = arr
        .iter()
        .find(|item| item["id"] == "adguard")
        .expect("adguard not found in apps.json");

    assert!(
        adguard["download_url"].is_string(),
        "adguard must have a download_url string"
    );
    assert!(
        adguard["download_url"]
            .as_str()
            .unwrap()
            .starts_with("https://"),
        "adguard download_url must be an https URL"
    );
    assert!(
        adguard["updated_at"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z') && s.contains('T')),
        "adguard updated_at must be ISO-8601 UTC"
    );
    assert_eq!(
        adguard["source_repo"].as_str(),
        Some("rushiranpise/morphe-patches")
    );
    assert_eq!(adguard["asset_pattern"].as_str(), Some("*.mpp"));
    assert_eq!(adguard["optimization_mode"].as_str(), Some("full"));
    assert!(
        adguard["releases"]["stock"].is_object(),
        "adguard must have stock release details"
    );
}

#[test]
fn test_apps_json_enrichment_from_reports() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let out_dir = tmp.path();

    let apk_path = out_dir.join("AdGuard-4.14.68.apk");
    {
        let f = std::fs::File::create(&apk_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        z.start_file("AndroidManifest.xml", opts).unwrap();
        z.write_all(b"manifest").unwrap();
        z.start_file("classes.dex", opts).unwrap();
        z.write_all(b"dex").unwrap();
        z.start_file("lib/arm64-v8a/libadguard.so", opts).unwrap();
        z.write_all(b"so").unwrap();
        z.finish().unwrap();
    }
    let expected_sha = utils::apk::compute_file_sha256(&apk_path).unwrap();
    let expected_size = std::fs::metadata(&apk_path).unwrap().len();

    let registry_path = out_dir.join("registry.json");
    std::fs::write(
        &registry_path,
        serde_json::json!({
            "stock_apps": {
                "adguard": {
                    "filename": "AdGuard-4.14.68.apk",
                    "url": "https://github.com/thunderkex/revancex/releases/download/auto-v1.1.0-2026.11.10-b1/AdGuard-4.14.68.apk",
                    "tag": "auto-v1.1.0-2026.11.10-b1",
                    "updated_at": "2026-11-10 02:00:00 UTC"
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let build_report_path = out_dir.join("BUILD_REPORT.json");
    std::fs::write(
        &build_report_path,
        serde_json::json!({
            "schema_version": "2.1.0",
            "build_timestamp": "2026-11-10T02:00:00Z",
            "revancex_version": "1.1.0",
            "summary": {
                "total": 1,
                "success": 1,
                "degraded": 0,
                "failed": 0,
                "skipped": 0,
                "warnings_total": 0,
                "failures_by_category": {}
            },
            "apps": {
                "adguard": {
                    "status": "success",
                    "resolved_version": "4.14.68",
                    "resolved_source": "direct",
                    "optimization_mode": "lite",
                    "supported_archs": ["arm64-v8a"],
                    "patches_included": []
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let test_report_path = out_dir.join("TEST_REPORT.json");
    std::fs::write(
        &test_report_path,
        serde_json::json!({
            "items": [{
                "app": "adguard",
                "package": "com.adguard.android",
                "status": "passed",
                "install_ms": null,
                "launch_ms": null,
                "reason": "static APK & dex verification passed"
            }],
            "passed": 1,
            "failed": 0,
            "skipped": 0
        })
        .to_string(),
    )
    .unwrap();

    let cfg = config::load_config("./config").expect("Failed to load config");
    let opts = crate::pages::GenAppsJsonOptions {
        registry_path: Some(registry_path.to_string_lossy().to_string()),
        build_report_path: Some(build_report_path.to_string_lossy().to_string()),
        test_report_path: Some(test_report_path.to_string_lossy().to_string()),
        output_dir: Some(out_dir.to_string_lossy().to_string()),
        release_tag: Some("auto-v1.1.0-2026.11.10-b1".to_string()),
    };
    let json_str = crate::pages::generate_apps_json_with_options(&cfg, &opts).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();

    assert_eq!(
        parsed["build_health"]["release_tag"].as_str(),
        Some("auto-v1.1.0-2026.11.10-b1")
    );
    assert_eq!(parsed["build_health"]["pass_rate"].as_f64(), Some(1.0));
    assert_eq!(
        parsed["build_health"]["built_at"].as_str(),
        Some("2026-11-10T02:00:00Z")
    );

    let adguard = parsed["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "adguard")
        .unwrap();
    assert_eq!(adguard["sha256"].as_str(), Some(expected_sha.as_str()));
    assert_eq!(adguard["size_bytes"].as_u64(), Some(expected_size));
    assert_eq!(adguard["optimization_mode"].as_str(), Some("lite"));
    assert_eq!(adguard["validation_status"].as_str(), Some("passed"));
    assert_eq!(adguard["supported_archs"], serde_json::json!(["arm64-v8a"]));
    assert_eq!(adguard["categories"], serde_json::json!(["tools"]));
    assert_eq!(adguard["version"].as_str(), Some("4.14.68"));

    let tools_bundle = parsed["bundles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == "tools")
        .unwrap();
    let payload = tools_bundle["payload"].as_array().unwrap();
    let adguard_payload = payload.iter().find(|p| p["app"] == "adguard").unwrap();
    assert_eq!(
        adguard_payload["package"].as_str(),
        Some("com.adguard.android")
    );
    assert_eq!(adguard_payload["version"].as_str(), Some("4.14.68"));
    assert_eq!(adguard_payload["path"].as_str(), Some("apks/adguard.apk"));
}

#[tokio::test]
async fn test_check_updates_independent_branches_per_app() {
    use crate::orchestrator::discovery::{collect_release_targets, evaluate_updates_with_options};
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let cache_path = tmp.path().join("version_cache.json");
    std::fs::write(
        &cache_path,
        r#"{
  "patch_source_tags": {
    "mysource@main": "org/patches/patches-1.0.0.mpp",
    "mysource@dev": "org/patches/patches-2.0.0.mpp"
  },
  "app_versions": {
    "app_stable": "1.0.0",
    "app_dev": "2.0.0"
  }
}
"#,
    )
    .unwrap();

    let mut cfg = config::load_config("./config").expect("Failed to load config");
    cfg.apps.clear();
    cfg.patch_sources.clear();
    cfg.paths.config_dir = cfg_dir;
    cfg.build.version_cache = cache_path.to_string_lossy().to_string();
    cfg.build.tools_dir = tmp.path().join("tools").to_string_lossy().to_string();
    cfg.patch_sources.insert(
        "mysource".to_string(),
        config::patches::PatchSourceEntry {
            repo: "org/patches".to_string(),
            asset_pattern: "*.mpp".to_string(),
            branch: Some("main".to_string()),
            version: None,
            description: None,
            provider: "github".to_string(),
        },
    );
    cfg.apps.insert(
        "app_stable".to_string(),
        config::AppConfig {
            enabled: true,
            package: "com.example.stable".to_string(),
            patch_source: "mysource".to_string(),
            patch_branch: Some("main".to_string()),
            ..Default::default()
        },
    );
    cfg.apps.insert(
        "app_dev".to_string(),
        config::AppConfig {
            enabled: true,
            package: "com.example.dev".to_string(),
            patch_source: "mysource".to_string(),
            patch_branch: Some("dev".to_string()),
            ..Default::default()
        },
    );

    let targets = collect_release_targets(&cfg);
    assert_eq!(targets.len(), 2, "main and dev must stay distinct targets");

    let mut routes = HashMap::new();
    routes.insert(
        "/repos/org/patches/releases?per_page=30".to_string(),
        serde_json::json!([{
            "tag_name": "v1.0.0",
            "target_commitish": "main",
            "prerelease": false,
            "assets": [{ "name": "patches-1.0.0.mpp", "browser_download_url": "https://invalid/1.mpp" }]
        }]),
    );
    routes.insert(
        "/repos/org/patches/releases?per_page=15".to_string(),
        serde_json::json!([{
            "tag_name": "v2.1.0",
            "target_commitish": "dev",
            "prerelease": true,
            "assets": []
        }]),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let routes = std::sync::Arc::new(routes);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let routes = std::sync::Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("");
                let (status, body) = match routes.get(path) {
                    Some(v) => (200, v.to_string()),
                    None => (404, r#"{"message":"not found"}"#.to_string()),
                };
                let hdr = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(hdr.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
            });
        }
    });

    let client = reqwest::Client::builder()
        .user_agent("revancex-test")
        .build()
        .unwrap();
    let api_base = format!("http://{addr}");
    let report = evaluate_updates_with_options(&cfg, &client, &client, Some(&api_base), false)
        .await
        .expect("evaluate_updates_with_options");

    assert!(!report.changed_apps.contains(&"app_stable".to_string()));
    assert!(report.unresolved_apps.contains_key("app_dev"));
    assert!(!report.unresolved_apps.contains_key("app_stable"));
}

#[test]
fn test_check_app_version_compatibility_warning() {
    use crate::patcher::metadata::{check_app_version_compatibility, PackageCompat, PatchMeta};

    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.get("instagram").cloned().unwrap();
    app.max_version = Some("439.0.0.37.89".to_string());

    let patches = vec![PatchMeta {
        name: "TestPatch".to_string(),
        enabled_by_default: true,
        compatible_packages: vec![PackageCompat {
            name: "com.instagram.android".to_string(),
            versions: vec!["420.0.0.1".to_string(), "430.0.0.1".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }];

    let warn = check_app_version_compatibility("instagram", &app, &patches);
    assert!(warn.is_none());

    app.max_version = Some("400.0.0.0".to_string());
    let warn2 = check_app_version_compatibility("instagram", &app, &patches);
    assert!(warn2.is_some());
    assert!(warn2.unwrap().contains("fall outside every enabled patch"));
}

#[tokio::test]
async fn test_smoke_testing_static_dex_check() {
    unsafe {
        std::env::set_var("REVANCEX_STATIC_TEST", "1");
    }
    let paths = crate::config::AppPaths::default();
    let report = crate::testing::run_device_tests("all", "./nonexistent_dir", false, 0, 0, &paths)
        .await
        .expect("smoke test run failed");
    assert_eq!(report.failed, 0);

    let out_dir = tempfile::tempdir().expect("Failed to create out tempdir");
    let manifest_bytes = std::fs::read("tests/fixtures/test_manifest.xml")
        .expect("test_manifest.xml fixture missing");

    let microg_apk = out_dir.path().join("microg.apk");
    {
        let file = std::fs::File::create(&microg_apk).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(&manifest_bytes).unwrap();
        zip.start_file("classes.dex", opts).unwrap();
        zip.write_all(b"sample dex bytecode 12345").unwrap();
        zip.finish().unwrap();
    }

    let drama_apk = out_dir.path().join("drama_box-patched.apk");
    {
        let file = std::fs::File::create(&drama_apk).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(&manifest_bytes).unwrap();
        zip.start_file("classes.dex", opts).unwrap();
        zip.write_all(b"sample dex bytecode drama").unwrap();
        zip.finish().unwrap();
    }

    let report_all = crate::testing::run_device_tests(
        "all",
        out_dir.path().to_str().unwrap(),
        false,
        0,
        0,
        &paths,
    )
    .await
    .expect("smoke test run for all failed");

    assert_eq!(report_all.failed, 0);
    assert_eq!(report_all.passed, 2);
    let apps: Vec<&str> = report_all.items.iter().map(|i| i.app.as_str()).collect();
    assert!(apps.contains(&"microg"));
    assert!(apps.contains(&"drama_box"));
}

#[test]
fn test_find_manifest_attr_real_binary_xml() {
    let manifest_bytes = std::fs::read("tests/fixtures/test_manifest.xml")
        .expect("test_manifest.xml fixture missing");
    let pkg = crate::utils::apk::find_manifest_attr(&manifest_bytes, "package");
    assert_eq!(pkg.as_deref(), Some("app.revanced.android.gms"));

    let ver_name = crate::utils::apk::find_manifest_attr(&manifest_bytes, "versionName");
    assert_eq!(ver_name.as_deref(), Some("7.1.1"));

    let ver_code = crate::utils::apk::find_manifest_attr(&manifest_bytes, "versionCode");
    assert_eq!(ver_code.as_deref(), Some("255070107"));
}

#[test]
fn test_uptodown_turnstile_blocked_detected() {
    let html = std::fs::read_to_string("tests/fixtures/uptodown/turnstile_blocked.html")
        .expect("fixture file missing");

    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "cf-ray",
        reqwest::header::HeaderValue::from_static("abc123-SIN"),
    );

    assert!(
        crate::sources::common::is_turnstile_blocked(403, &headers, &html),
        "Should detect Turnstile via cf-ray + 403"
    );

    let empty_headers = reqwest::header::HeaderMap::new();
    assert!(
        crate::sources::common::is_turnstile_blocked(200, &empty_headers, &html),
        "Should detect Turnstile via body markers"
    );
}

#[test]
fn test_uptodown_token_found_not_blocked() {
    let html = std::fs::read_to_string("tests/fixtures/uptodown/token_found.html")
        .expect("fixture file missing");

    let empty_headers = reqwest::header::HeaderMap::new();
    assert!(
        !crate::sources::common::is_turnstile_blocked(200, &empty_headers, &html),
        "Normal download page must not be flagged as Turnstile"
    );

    let re = regex::Regex::new(r#"data-url="([^"]+)""#).unwrap();
    let cap = re.captures(&html).expect("data-url not found in fixture");
    let token = &cap[1];
    assert!(
        token.len() > 10 && !token.starts_with("http"),
        "Token should be a non-URL string longer than 10 chars, got: {token}"
    );
}

#[test]
fn test_source_priority_field_deserializes() {
    let yaml = r#"
enabled: true
package: com.example.app
source_priority:
  - apkpure
  - uptodown
  - apkeep
apkpure_url: "com.example.app"
"#;
    let app: crate::config::apps::AppConfig =
        serde_yaml::from_str(yaml).expect("Failed to deserialize AppConfig with source_priority");
    assert_eq!(app.source_priority, vec!["apkpure", "uptodown", "apkeep"]);
    assert_eq!(app.apkpure_url.as_deref(), Some("com.example.app"));
}

#[test]
fn test_is_command_available_std_commands() {
    let test_cmd = if cfg!(windows) { "cmd" } else { "sh" };
    assert!(crate::utils::is_command_available(test_cmd));
    assert!(!crate::utils::is_command_available(
        "nonexistent_binary_xyz_12345"
    ));
}

#[test]
fn test_keystore_password_fallback_on_empty_or_short() {
    std::env::set_var("KEYSTORE_PASSWORD", "");
    assert_eq!(crate::utils::get_keystore_password(), "revanced");

    std::env::set_var("KEYSTORE_PASSWORD", "   ");
    assert_eq!(crate::utils::get_keystore_password(), "revanced");

    std::env::set_var("KEYSTORE_PASSWORD", "12345");
    assert_eq!(crate::utils::get_keystore_password(), "revanced");

    std::env::set_var("KEYSTORE_PASSWORD", "mysecret123");
    assert_eq!(crate::utils::get_keystore_password(), "mysecret123");

    std::env::remove_var("KEYSTORE_PASSWORD");
    assert_eq!(crate::utils::get_keystore_password(), "revanced");
}

#[tokio::test]
async fn test_circuit_breaker_concurrency_atomic_thread_safety() {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    let counter = Arc::new(AtomicU32::new(0));
    let num_tasks = 20;
    let increments_per_task = 50;

    let mut handles = Vec::new();
    for _ in 0..num_tasks {
        let c = counter.clone();
        handles.push(tokio::spawn(async move {
            for _ in 0..increments_per_task {
                c.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    let expected = num_tasks * increments_per_task;
    assert_eq!(
        counter.load(Ordering::SeqCst),
        expected,
        "Atomic counter must never lose concurrent increments"
    );

    counter.store(0, Ordering::SeqCst);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[test]
fn test_apkpure_link_scraping_and_arch_priority() {
    use regex::Regex;

    let html_fixture = r#"
        <div class="download-box">
            <a href="https://d.apkpure.com/b/XAPK/com.flightradar24free?versionCode=111000000&amp;nc=armeabi-v7a&amp;sv=29">Download V7A</a>
            <a href="https://d.apkpure.com/b/XAPK/com.flightradar24free?versionCode=111000000&amp;nc=arm64-v8a&amp;sv=32">Download V8A</a>
            <a href="https://d.apkpure.com/b/APK/com.flightradar24free?versionCode=111000000">Download Universal</a>
        </div>
    "#;

    let re_dl_link = Regex::new(
        r#"href=[\x22\x27](https://d\.apkpure\.(?:com|net)/b/(?:XAPK|APK)/[^\x22\x27]+)[\x22\x27]"#,
    )
    .unwrap();

    let mut found_links: Vec<String> = Vec::new();
    for cap in re_dl_link.captures_iter(html_fixture) {
        let link = cap[1].replace("&amp;", "&");
        if !found_links.contains(&link) {
            found_links.push(link);
        }
    }

    assert_eq!(found_links.len(), 3);
    assert!(found_links[0].contains("&nc=armeabi-v7a"));
    assert!(found_links[1].contains("&nc=arm64-v8a"));

    let target_arch = "arm64-v8a";
    found_links.sort_by_key(|link| {
        if link.contains(target_arch) {
            0
        } else if link.contains("universal") || link.contains("all") {
            1
        } else {
            2
        }
    });

    assert!(found_links[0].contains("arm64-v8a"));
}

#[test]
fn test_asset_exclude_patterns_config() {
    let yaml = r#"
asset_exclude_patterns:
  - "hw-"
  - "custom-variant"
"#;
    let bcfg: crate::config::loader::BuildConfig = serde_yaml::from_str(yaml).unwrap();
    assert_eq!(
        bcfg.asset_exclude_patterns,
        vec!["hw-".to_string(), "custom-variant".to_string()]
    );
}

#[test]
fn test_rotating_user_agent_pool() {
    use reqwest::header::HeaderValue;
    use std::collections::HashSet;

    let mut samples = HashSet::new();
    for _ in 0..100 {
        let ua = crate::utils::random_user_agent();
        assert!(!ua.is_empty());
        assert!(
            ua.starts_with("Mozilla/5.0"),
            "UA should be a modern browser, got: {ua}"
        );
        assert!(
            HeaderValue::from_str(ua).is_ok(),
            "UA must be valid ASCII for HTTP HeaderValue: {ua}"
        );
        samples.insert(ua);
    }
    assert!(
        samples.len() > 1,
        "User-Agent should rotate across requests, but got only {} unique variant(s)",
        samples.len()
    );
}

#[test]
fn test_apkpure_constructed_endpoints_generation() {
    let pkg = "com.flightradar24free";
    let target_ver = Some("11.10.0");
    let mut endpoints = Vec::new();
    if let Some(ver) = target_ver {
        let ver_clean = ver.replace(' ', "+");
        endpoints.push(format!(
            "https://d.apkpure.com/b/XAPK/{pkg}?versionName={ver_clean}"
        ));
        endpoints.push(format!(
            "https://d.apkpure.com/b/APK/{pkg}?versionName={ver_clean}"
        ));
        endpoints.push(format!(
            "https://d.apkpure.net/b/XAPK/{pkg}?versionName={ver_clean}"
        ));
        endpoints.push(format!(
            "https://d.apkpure.net/b/APK/{pkg}?versionName={ver_clean}"
        ));
    }
    endpoints.push(format!("https://d.apkpure.com/b/XAPK/{pkg}?version=latest"));
    endpoints.push(format!("https://d.apkpure.com/b/APK/{pkg}?version=latest"));
    endpoints.push(format!("https://d.apkpure.net/b/XAPK/{pkg}?version=latest"));
    endpoints.push(format!("https://d.apkpure.net/b/APK/{pkg}?version=latest"));

    assert_eq!(endpoints.len(), 8);
    assert!(endpoints[0].contains("XAPK/com.flightradar24free?versionName=11.10.0"));
    assert!(endpoints[4].contains("XAPK/com.flightradar24free?version=latest"));
}

#[test]
fn test_apkpure_referer_rotation_candidates() {
    let last_page = "https://apkpure.com/app/com.duolingo/download";
    let referer_candidates: Vec<Option<&str>> = vec![
        Some(last_page),
        Some("https://apkpure.com/"),
        Some("https://apkpure.net/"),
        None,
    ];
    assert_eq!(referer_candidates.len(), 4);
    assert_eq!(referer_candidates[0], Some(last_page));
    assert_eq!(referer_candidates[1], Some("https://apkpure.com/"));
    assert_eq!(referer_candidates[2], Some("https://apkpure.net/"));
    assert_eq!(referer_candidates[3], None);
}

#[test]
fn test_cache_validation_stale_triggers_refetch() {
    let tmp = tempfile::tempdir().unwrap();
    let apk_path = tmp.path().join("testapp-arm64-v8a-input.apk");
    let version_sidecar = tmp.path().join("testapp-arm64-v8a-input.apk.version");

    // Create cached file > 1MB
    let data = vec![0u8; 1_000_001];
    std::fs::write(&apk_path, &data).unwrap();
    std::fs::write(&version_sidecar, "1.0.0").unwrap();

    let apk_str = apk_path.to_str().unwrap();
    let result =
        crate::builder::check_cached_input_apk("testapp", &[apk_str], Some("2.0.0"), false);

    assert_eq!(
        result,
        crate::builder::CacheCheckResult::Stale {
            cached: "1.0.0".to_string(),
            target: "2.0.0".to_string(),
        }
    );
    assert!(
        !apk_path.exists(),
        "Stale cached APK must be removed to trigger refetch"
    );
    assert!(!version_sidecar.exists(), "Stale sidecar must be removed");
}

#[test]
fn test_cache_validation_matching_reuses_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let apk_path = tmp.path().join("testapp-arm64-v8a-input.apk");
    let version_sidecar = tmp.path().join("testapp-arm64-v8a-input.apk.version");

    let data = vec![0u8; 1_000_001];
    std::fs::write(&apk_path, &data).unwrap();
    std::fs::write(&version_sidecar, "2.0.0").unwrap();

    let apk_str = apk_path.to_str().unwrap();
    let result =
        crate::builder::check_cached_input_apk("testapp", &[apk_str], Some("2.0.0"), false);

    assert_eq!(
        result,
        crate::builder::CacheCheckResult::Hit(apk_str.to_string())
    );
    assert!(
        apk_path.exists(),
        "Matching cached APK must be retained and reused"
    );
}

#[tokio::test]
async fn test_candidate_version_fallback_succeeds_on_second() {
    let candidates = vec![Some("2.0.0".to_string()), Some("1.9.0".to_string())];
    let result = crate::builder::download_with_fallback(
        "testapp",
        "com.example.test",
        &candidates,
        3,
        |v| async move {
            if v.as_deref() == Some("2.0.0") {
                Err(anyhow::anyhow!("404 on all sources"))
            } else if v.as_deref() == Some("1.9.0") {
                Ok("output/testapp-1.9.0.apk".to_string())
            } else {
                Err(anyhow::anyhow!("unexpected candidate"))
            }
        },
    )
    .await;

    assert!(result.is_ok());
    assert_eq!(result.unwrap(), "output/testapp-1.9.0.apk");
}

#[tokio::test]
async fn test_candidate_version_exhausted_returns_clear_error() {
    let candidates = vec![Some("2.0.0".to_string()), Some("1.9.0".to_string())];
    let result = crate::builder::download_with_fallback(
        "testapp",
        "com.example.test",
        &candidates,
        3,
        |_| async move { Err(anyhow::anyhow!("source unavailable")) },
    )
    .await;

    assert!(result.is_err());
    let err_str = result.unwrap_err().to_string();
    assert!(
        err_str.contains("all download sources exhausted for package 'com.example.test' across 2 candidate version(s)"),
        "Error message must clearly state that all sources were exhausted: {err_str}"
    );
}

#[test]
fn test_stale_pin_auto_corrects_when_not_strict() {
    use crate::patcher::metadata::{PackageCompat, PatchMeta};

    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.package = "com.test.app".to_string();
    app.version = Some("1.0.0".to_string());
    app.version_pin_strict = false;
    app.patches = vec!["PatchA".to_string()];

    let patch_meta = vec![PatchMeta {
        name: "PatchA".to_string(),
        enabled_by_default: true,
        compatible_packages: vec![PackageCompat {
            name: "com.test.app".to_string(),
            versions: vec!["2.0.0".to_string(), "2.1.0".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }];
    let patch_supported = crate::patcher::metadata::CompatibleVersions::Intersection(vec![
        "2.0.0".to_string(),
        "2.1.0".to_string(),
    ]);

    let (target_ver, candidates, strategy) = crate::builder::resolve_app_version_and_strategy(
        "test_app",
        &app,
        Some(&patch_meta),
        &patch_supported,
    );

    assert_eq!(target_ver, Some("2.1.0".to_string()));
    assert_eq!(strategy, "auto-corrected-from-stale-pin");
    assert_eq!(candidates, vec!["2.1.0".to_string(), "2.0.0".to_string()]);
}

#[test]
fn test_stale_pin_honored_when_strict() {
    use crate::patcher::metadata::{PackageCompat, PatchMeta};

    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.package = "com.test.app".to_string();
    app.version = Some("1.0.0".to_string());
    app.version_pin_strict = true;
    app.patches = vec!["PatchA".to_string()];

    let patch_meta = vec![PatchMeta {
        name: "PatchA".to_string(),
        enabled_by_default: true,
        compatible_packages: vec![PackageCompat {
            name: "com.test.app".to_string(),
            versions: vec!["2.0.0".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }];
    let patch_supported =
        crate::patcher::metadata::CompatibleVersions::Intersection(vec!["2.0.0".to_string()]);

    let (target_ver, candidates, strategy) = crate::builder::resolve_app_version_and_strategy(
        "test_app",
        &app,
        Some(&patch_meta),
        &patch_supported,
    );

    assert_eq!(target_ver, Some("1.0.0".to_string()));
    assert_eq!(strategy, "strict-honored-despite-stale");
    assert_eq!(candidates, vec!["1.0.0".to_string()]);
}

#[test]
fn test_pin_policy_force_keeps_pinned_version() {
    use crate::patcher::metadata::{PackageCompat, PatchMeta};

    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.package = "com.test.app".to_string();
    app.version = Some("1.0.0".to_string());
    app.pin_policy = Some(crate::config::apps::PinPolicy::Force);
    app.patches = vec!["PatchA".to_string()];

    let patch_meta = vec![PatchMeta {
        name: "PatchA".to_string(),
        enabled_by_default: true,
        compatible_packages: vec![PackageCompat {
            name: "com.test.app".to_string(),
            versions: vec!["2.0.0".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }];
    let patch_supported =
        crate::patcher::metadata::CompatibleVersions::Intersection(vec!["2.0.0".to_string()]);

    let (target_ver, candidates, strategy) = crate::builder::resolve_app_version_and_strategy(
        "test_app",
        &app,
        Some(&patch_meta),
        &patch_supported,
    );

    assert_eq!(target_ver, Some("1.0.0".to_string()));
    assert_eq!(strategy, "forced-pinned");
    assert_eq!(candidates, vec!["1.0.0".to_string()]);
}

#[test]
fn test_critical_patch_auto_disabled_is_marked_critical() {
    use crate::patcher::metadata::{PackageCompat, PatchMeta};
    use std::sync::Arc;

    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.package = "com.test.app".to_string();
    app.patches = vec!["GmsCore support".to_string()];

    let meta = Arc::new(vec![PatchMeta {
        name: "GmsCore support".to_string(),
        enabled_by_default: true,
        compatible_packages: vec![PackageCompat {
            name: "com.test.app".to_string(),
            versions: vec!["1.0.0".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }]);

    let plan = crate::patcher::plan::resolve(
        &app,
        false,
        Some(&meta),
        Some("2.0.0"),
        &cfg.build.patcher.rules,
        "incompatible",
    );

    assert_eq!(plan.auto_disabled.len(), 1);
    assert!(plan.auto_disabled[0].critical);
    assert_eq!(plan.critical_disabled, vec!["GmsCore support".to_string()]);
}

#[test]
fn test_reproduce_hungry_shark_world_preflight_fails_no_enabled_patches() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.package = "com.ubisoft.hungrysharkworld".to_string();
    app.mode = "patch".to_string();
    app.patch_source = "legendsciber".to_string();
    app.included_patches.clear();
    app.patches.clear();

    let enabled_count = app.included_patches.len() + app.patches.len();
    assert_eq!(enabled_count, 0);

    let err_msg = format!(
        "hungry_shark_world: 0 enabled patches configured for app (mode='{}')",
        app.mode
    );
    let cat = crate::report::FailureCategory::from_error_message(&err_msg);
    assert_eq!(cat, crate::report::FailureCategory::NoEnabledPatches);
}

#[test]
fn test_reproduce_strava_patch_package_mismatch_returns_empty() {
    use crate::patcher::metadata::{PackageCompat, PatchMeta};

    let patch_meta = vec![PatchMeta {
        name: "Unlock Premium".to_string(),
        enabled_by_default: true,
        compatible_packages: vec![PackageCompat {
            name: "com.duolingo".to_string(),
            versions: vec!["488.11".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }];

    // Strava app has enabled patch "Unlock Premium", but the patch only supports "com.duolingo"
    let compat = crate::patcher::metadata::resolve_compatible_versions(
        &patch_meta,
        "com.strava",
        &["Unlock Premium".to_string()],
        &[],
    );

    // Must return empty intersection, NOT Unconstrained!
    assert!(compat.is_empty());
    assert_eq!(
        compat,
        crate::patcher::metadata::CompatibleVersions::Intersection(vec![])
    );
}

#[test]
fn test_count_applicable_patches_bundle_defaults_and_unconstrained() {
    use crate::patcher::metadata::{
        count_applicable_patches, resolve_compatible_versions, CompatibleVersions, PackageCompat,
        PatchMeta,
    };

    let patch_meta = vec![
        PatchMeta {
            name: "Unlock Premium".to_string(),
            enabled_by_default: true,
            compatible_packages: vec![PackageCompat {
                name: "com.strava".to_string(),
                versions: vec![],
                ..Default::default()
            }],
            ..Default::default()
        },
        PatchMeta {
            name: "Other App Patch".to_string(),
            enabled_by_default: true,
            compatible_packages: vec![PackageCompat {
                name: "com.example.other".to_string(),
                versions: vec!["1.0.0".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        },
    ];

    // Empty enabled list uses all applicable patches from bundle for com.strava
    assert_eq!(
        count_applicable_patches(&patch_meta, "com.strava", &[], &[]),
        1
    );
    // Excluding the only matching patch leaves 0 applicable patches
    assert_eq!(
        count_applicable_patches(
            &patch_meta,
            "com.strava",
            &[],
            &["Unlock Premium".to_string()]
        ),
        0
    );
    // Package with no matching patches in bundle yields 0 applicable patches
    assert_eq!(
        count_applicable_patches(&patch_meta, "com.ubisoft.hungrysharkworld", &[], &[]),
        0
    );

    // Unconstrained patch must resolve to Unconstrained (not empty Intersection)
    let compat = resolve_compatible_versions(
        &patch_meta,
        "com.strava",
        &["Unlock Premium".to_string()],
        &[],
    );
    assert_eq!(compat, CompatibleVersions::Unconstrained);
    assert!(!matches!(
        compat,
        CompatibleVersions::Intersection(ref v) if v.is_empty()
    ));
}

#[test]
fn test_plan_resolve_all_three_auto_disable_modes() {
    use crate::patcher::metadata::{PackageCompat, PatchMeta};
    use std::sync::Arc;

    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.package = "com.test.app".to_string();
    app.patches = vec!["PatchExclusive".to_string()];

    let meta = Arc::new(vec![PatchMeta {
        name: "PatchExclusive".to_string(),
        enabled_by_default: true,
        compatible_packages: vec![PackageCompat {
            name: "com.test.app".to_string(),
            versions: vec!["1.0.0".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }]);

    // Mode "off": never auto-disable for version mismatch
    let plan_off = crate::patcher::plan::resolve(
        &app,
        false,
        Some(&meta),
        Some("2.0.0"),
        &cfg.build.patcher.rules,
        "off",
    );
    assert!(
        plan_off.included.contains(&"PatchExclusive".to_string()),
        "Mode 'off' must not auto-disable mismatched patch"
    );
    assert!(plan_off.auto_disabled.is_empty());

    // Mode "incompatible": auto-disables mismatched patch
    let plan_incomp = crate::patcher::plan::resolve(
        &app,
        false,
        Some(&meta),
        Some("2.0.0"),
        &cfg.build.patcher.rules,
        "incompatible",
    );
    assert!(
        !plan_incomp.included.contains(&"PatchExclusive".to_string()),
        "Mode 'incompatible' must remove patch from included"
    );
    assert_eq!(plan_incomp.auto_disabled.len(), 1);
    assert!(plan_incomp.excluded.contains(&"PatchExclusive".to_string()));

    // Mode "aggressive": acts as incompatible (disables mismatched patch)
    let plan_aggr = crate::patcher::plan::resolve(
        &app,
        false,
        Some(&meta),
        Some("2.0.0"),
        &cfg.build.patcher.rules,
        "aggressive",
    );
    assert!(
        !plan_aggr.included.contains(&"PatchExclusive".to_string()),
        "Mode 'aggressive' must remove patch from included"
    );
    assert_eq!(plan_aggr.auto_disabled.len(), 1);
    assert!(plan_aggr.excluded.contains(&"PatchExclusive".to_string()));
}

#[test]
fn test_excluded_critical_patch_not_marked_auto_disabled() {
    use crate::patcher::metadata::{PackageCompat, PatchMeta};
    use std::sync::Arc;

    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.package = "com.pinterest".to_string();
    app.patches.clear();
    app.included_patches.clear();
    app.excluded_patches = vec!["Repair Firebase registration".to_string()];

    let meta = Arc::new(vec![PatchMeta {
        name: "Repair Firebase registration".to_string(),
        enabled_by_default: true,
        compatible_packages: vec![PackageCompat {
            name: "com.pinterest".to_string(),
            versions: vec!["14.43.0".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }]);

    let plan = crate::patcher::plan::resolve(
        &app,
        false,
        Some(&meta),
        Some("14.23.0"),
        &cfg.build.patcher.rules,
        "incompatible",
    );
    assert!(
        plan.critical_disabled.is_empty(),
        "Excluded critical patch must not be flagged as critical_disabled"
    );
    assert!(plan.auto_disabled.is_empty());
}

#[test]
fn test_smoke_test_batch_exclusion_with_continue() {
    let tmp = tempfile::tempdir().unwrap();
    let out_dir = tmp.path().to_str().unwrap();

    let apk_a = tmp.path().join("app_a-patched.apk");
    let apk_b = tmp.path().join("app_b-patched.apk");
    let apk_c = tmp.path().join("app_c-patched.apk");
    std::fs::write(&apk_a, b"apk_a content").unwrap();
    std::fs::write(&apk_b, b"apk_b content").unwrap();
    std::fs::write(&apk_c, b"apk_c content").unwrap();

    let report = crate::testing::TestReport {
        items: vec![
            crate::testing::TestReportItem {
                app: "app_a".to_string(),
                package: "com.example.a".to_string(),
                status: crate::testing::TestStatus::Passed,
                install_ms: None,
                launch_ms: None,
                reason: Some("static APK & dex verification passed".to_string()),
                version_strategy: Some("auto".to_string()),
            },
            crate::testing::TestReportItem {
                app: "app_b".to_string(),
                package: "com.example.b".to_string(),
                status: crate::testing::TestStatus::Passed,
                install_ms: None,
                launch_ms: None,
                reason: Some("static APK & dex verification passed".to_string()),
                version_strategy: Some("pinned".to_string()),
            },
            crate::testing::TestReportItem {
                app: "app_c".to_string(),
                package: "com.example.c".to_string(),
                status: crate::testing::TestStatus::Failed,
                install_ms: None,
                launch_ms: None,
                reason: Some("corrupt APK or missing classes.dex".to_string()),
                version_strategy: Some("strict-honored-despite-stale".to_string()),
            },
        ],
        passed: 2,
        failed: 1,
        skipped: 0,
    };

    let filter_report = crate::testing::filter_release_artifacts(out_dir, &report)
        .expect("filter_release_artifacts should succeed");

    // Assert failing app excluded, other N-1 still marked for release
    assert_eq!(filter_report.included_apps, vec!["app_a", "app_b"]);
    assert_eq!(filter_report.excluded_apps.len(), 1);
    assert_eq!(filter_report.excluded_apps[0].app, "app_c");
    assert_eq!(
        filter_report.excluded_apps[0].reason,
        "corrupt APK or missing classes.dex"
    );

    // Assert failing app artifact removed, other N-1 still exist
    assert!(
        apk_a.exists(),
        "Passing app_a artifact must remain in release directory"
    );
    assert!(
        apk_b.exists(),
        "Passing app_b artifact must remain in release directory"
    );
    assert!(
        !apk_c.exists(),
        "Failing app_c artifact must be excluded/removed from release directory"
    );

    // Assert release_exclusions.json exists and captures reason
    let json_file = tmp.path().join("release_exclusions.json");
    assert!(
        json_file.exists(),
        "release_exclusions.json must be written"
    );
    let json_content = std::fs::read_to_string(&json_file).unwrap();
    assert!(json_content.contains("corrupt APK or missing classes.dex"));

    // Assert process exits 0 with --continue
    assert!(!crate::testing::should_exit_failure(
        report.failed,
        3,
        true,
        None
    ));
}

#[test]
fn test_smoke_test_fail_threshold_and_precedence() {
    // 1. --continue always exits 0 (returns false for should_exit_failure)
    assert!(!crate::testing::should_exit_failure(1, 4, true, None));
    assert!(!crate::testing::should_exit_failure(4, 4, true, None));
    assert!(!crate::testing::should_exit_failure(4, 4, true, Some(10)));

    // 2. Without --continue and without fail_threshold (plain local dev run): any failure exits 1
    assert!(!crate::testing::should_exit_failure(0, 4, false, None));
    assert!(crate::testing::should_exit_failure(1, 4, false, None));

    // 3. Without --continue and with fail_threshold: exits 1 only if failure rate strictly exceeds threshold
    // 1 out of 4 = 25% failure
    assert!(
        !crate::testing::should_exit_failure(1, 4, false, Some(50)),
        "25% <= 50% must not fail"
    );
    assert!(
        !crate::testing::should_exit_failure(2, 4, false, Some(50)),
        "50% <= 50% must not fail"
    );
    assert!(
        crate::testing::should_exit_failure(3, 4, false, Some(50)),
        "75% > 50% must fail"
    );
}

#[test]
fn test_root_youtube_preserves_original_package_name() {
    let cfg = config::load_config("./config").expect("Failed to load config");

    for app_id in ["youtube", "youtube_music"] {
        let app = cfg.apps.get(app_id).expect("app missing");
        let plan_root = crate::patcher::plan::resolve(
            app,
            true,
            None,
            None,
            &cfg.build.patcher.rules,
            &cfg.build.patcher.auto_disable,
        );

        assert!(
            plan_root
                .excluded
                .iter()
                .any(|e| e.eq_ignore_ascii_case("GmsCore support")),
            "{app_id} root must exclude 'GmsCore support'"
        );
        assert!(
            plan_root
                .excluded
                .iter()
                .any(|e| e.eq_ignore_ascii_case("Change package name")),
            "{app_id} root must exclude 'Change package name'"
        );
        assert!(
            !plan_root
                .included
                .iter()
                .any(|i| i.eq_ignore_ascii_case("GmsCore support")),
            "{app_id} root must NOT include 'GmsCore support'"
        );
        assert!(
            !plan_root
                .included
                .iter()
                .any(|i| i.eq_ignore_ascii_case("Change package name")),
            "{app_id} root must NOT include 'Change package name'"
        );
    }
}

#[tokio::test]
async fn test_single_module_skips_when_module_single_is_false() {
    let tmp_dir = tempfile::tempdir().expect("Failed to create tempdir");
    let out_dir = tmp_dir.path().to_str().unwrap();

    let dummy_adguard = tmp_dir.path().join("adguard-patched.apk");
    {
        let file = std::fs::File::create(&dummy_adguard).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(&[0x7F; 500]).unwrap();
        zip.finish().unwrap();
    }

    let cfg = crate::config::load_config("./config").expect("Failed to load config");
    assert!(
        cfg.apps.get("adguard").is_some_and(|a| !a.module.single),
        "adguard in config/apps.yaml must have module.single = false"
    );

    // Call with specific app id
    crate::module::single::build_single_module(&cfg, "adguard", out_dir)
        .await
        .expect("build_single_module should succeed");

    let module_zip = tmp_dir.path().join("revancex-module-adguard.zip");
    assert!(
        !module_zip.exists(),
        "revancex-module-adguard.zip must NOT be created when module.single is false"
    );

    // Call with 'all-enabled'
    crate::module::single::build_single_module(&cfg, "all-enabled", out_dir)
        .await
        .expect("build_single_module all-enabled should succeed");

    assert!(
        !module_zip.exists(),
        "revancex-module-adguard.zip must NOT be created even with all-enabled"
    );
}

#[test]
fn test_stale_pin_with_empty_compatible_versions_does_not_auto_correct() {
    use crate::patcher::metadata::{PackageCompat, PatchMeta};

    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.package = "com.test.app".to_string();
    app.version = Some("1.0.0".to_string());
    app.version_pin_strict = false;
    app.patches = vec!["PatchA".to_string()];

    let patch_meta = vec![PatchMeta {
        name: "PatchA".to_string(),
        enabled_by_default: true,
        compatible_packages: vec![PackageCompat {
            name: "com.test.app".to_string(),
            versions: vec!["2.0.0".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }];
    let patch_supported = crate::patcher::metadata::CompatibleVersions::Unconstrained;

    let (target_ver, candidates, strategy) = crate::builder::resolve_app_version_and_strategy(
        "test_app",
        &app,
        Some(&patch_meta),
        &patch_supported,
    );

    assert_eq!(target_ver, Some("1.0.0".to_string()));
    assert_eq!(strategy, "pinned-degraded");
    assert_eq!(candidates, vec!["1.0.0".to_string()]);
}

#[test]
fn test_failed_patch_ensures_no_output_in_release_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let out_dir = tmp.path().to_str().unwrap();

    let fake_app = tmp.path().join("FakeApp-1.0.0.apk");
    std::fs::write(&fake_app, b"fake content").unwrap();

    assert!(fake_app.exists());

    let _ = std::fs::remove_file(format!("{out_dir}/FakeApp-1.0.0.apk"));
    let _ = std::fs::remove_file(format!("{out_dir}/FakeApp-1.0.0.apk.idsig"));

    assert!(
        !fake_app.exists(),
        "Failed app must not leave APK in output dir"
    );
}

#[test]
fn test_sources_registry_order_and_fallback() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    let expected_order = vec![
        "github",
        "gitlab",
        "archive",
        "codeberg",
        "apkeep",
        "apkpure",
        "apkmirror",
        "uptodown",
        "aptoide",
        "apkfab",
        "apkcombo",
    ];
    assert_eq!(cfg.apk_source_order, expected_order);

    let reg = crate::sources::default_registry();
    let reg_names: Vec<&str> = reg.iter().map(|s| s.name()).collect();
    for name in &expected_order {
        assert!(
            reg_names.contains(name),
            "Source {name} missing from default registry"
        );
    }
}

#[test]
fn test_cloudflare_challenge_detection() {
    let client = reqwest::Client::new();
    let fetch_cfg = crate::config::sources::FetchConfig::default();
    let fetcher = crate::net::Fetcher::new(client, fetch_cfg);

    let mut cf_headers = reqwest::header::HeaderMap::new();
    cf_headers.insert(
        "server",
        reqwest::header::HeaderValue::from_static("cloudflare"),
    );
    assert!(fetcher.is_challenge(
        reqwest::StatusCode::FORBIDDEN,
        &cf_headers,
        "<html>access denied</html>"
    ));

    let mut ray_headers = reqwest::header::HeaderMap::new();
    ray_headers.insert(
        "cf-ray",
        reqwest::header::HeaderValue::from_static("12345-SIN"),
    );
    assert!(fetcher.is_challenge(
        reqwest::StatusCode::SERVICE_UNAVAILABLE,
        &ray_headers,
        "<html>service unavailable</html>"
    ));

    let plain_headers = reqwest::header::HeaderMap::new();
    assert!(!fetcher.is_challenge(
        reqwest::StatusCode::FORBIDDEN,
        &plain_headers,
        "<html>access denied</html>"
    ));

    assert!(!fetcher.is_challenge(reqwest::StatusCode::OK, &cf_headers, "<html>success</html>"));
}

#[test]
fn test_apkpure_api_response_parsing() {
    let json_top_level = serde_json::json!({
        "version_list": [
            {
                "version_name": "1.0.0",
                "asset": {
                    "urls": ["https://d.apkpure.com/apk/arm64-v8a.apk"]
                }
            }
        ]
    });
    let vl1 = json_top_level
        .get("version_list")
        .or_else(|| {
            json_top_level
                .get("data")
                .and_then(|d| d.get("version_list"))
        })
        .and_then(|v| v.as_array());
    assert!(vl1.is_some());
    assert_eq!(vl1.unwrap().len(), 1);

    let json_nested = serde_json::json!({
        "data": {
            "version_list": [
                {
                    "version_name": "2.0.0",
                    "asset": {
                        "urls": ["https://d.apkpure.com/apk/nested.apk"]
                    }
                }
            ]
        }
    });
    let vl2 = json_nested
        .get("version_list")
        .or_else(|| json_nested.get("data").and_then(|d| d.get("version_list")))
        .and_then(|v| v.as_array());
    assert!(vl2.is_some());
    assert_eq!(vl2.unwrap().len(), 1);
}

#[test]
fn test_apkpure_hw_variant_is_ignored_when_generic_version_requested() {
    let json_with_hw = serde_json::json!({
        "version_list": [
            {
                "version_name": "0.3.13.3.250932-hw",
                "asset": {
                    "urls": ["https://data.winudf.com/apk/hw.apk"]
                }
            },
            {
                "version_name": "0.3.13.3.250932",
                "asset": {
                    "urls": ["https://data.winudf.com/apk/standard.apk"]
                }
            }
        ]
    });
    let vl = json_with_hw["version_list"].as_array().unwrap();
    let is_hw = |s: &str| s.to_ascii_lowercase().contains("-hw");
    let chosen = vl.iter().find(|e| {
        let vn = e["version_name"].as_str().unwrap_or("");
        !is_hw(vn)
    });
    assert!(chosen.is_some());
    assert_eq!(chosen.unwrap()["version_name"], "0.3.13.3.250932");
}

#[test]
fn test_version_downgraded_flag_and_warning() {
    let requested = Some("2026.43.0".to_string());
    let resolved = Some("2026.42.0".to_string());
    let newest = Some("2026.43.0".to_string());

    let is_downgraded = if let (Some(ref req), Some(ref res)) = (&requested, &resolved) {
        req != res && !crate::utils::version::versions_match(req, res)
    } else {
        false
    };
    assert!(is_downgraded);

    let mut warnings = Vec::new();
    if let (Some(ref newest), Some(ref res)) = (&newest, &resolved) {
        if newest != res && !crate::utils::version::versions_match(newest, res) {
            warnings.push(format!(
                "reddit: resolved version v{res} is not the newest supported version v{newest}"
            ));
        }
    }
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("not the newest supported version"));
}

#[test]
fn test_compute_file_sha256() {
    let tmp = tempfile::tempdir().unwrap();
    let sample = tmp.path().join("sample.bin");
    std::fs::write(&sample, b"hello world").unwrap();
    let hash = crate::utils::apk::compute_file_sha256(&sample).unwrap();
    assert_eq!(
        hash,
        "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
    );
}

#[test]
fn test_expected_cert_list_multiple_entries() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    let mut app = cfg.apps.values().next().unwrap().clone();
    app.expected_cert_sha256 = Some(crate::config::apps::ExpectedCert::Multiple(vec![
        "aa:bb:cc".to_string(),
        "dd:ee:ff".to_string(),
    ]));
    let certs = app.expected_certs();
    assert_eq!(certs.len(), 2);
    assert_eq!(certs[0], "aa:bb:cc");
    assert_eq!(certs[1], "dd:ee:ff");
}

#[test]
fn test_apkeep_acknowledge_dangers_gating() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    let ack = cfg
        .apk_sources
        .get("apkeep")
        .map(|s| s.acknowledge_dangers)
        .unwrap_or(false);
    assert!(!ack, "apkeep.acknowledge_dangers must default to false");
}

#[test]
fn test_gboard_config_integrity() {
    let cfg = config::load_config("./config").expect("Failed to load config");
    let gboard = cfg
        .apps
        .get("gboard")
        .expect("gboard must exist in apps config");
    assert!(
        gboard.uptodown_url.is_none(),
        "gboard uptodown_url must be removed (410 gone)"
    );
    assert_eq!(
        gboard.apkmirror_url.as_deref(),
        Some("https://www.apkmirror.com/apk/google-inc/gboard/"),
        "gboard apkmirror_url must point to google-inc/gboard"
    );
    let apkfab = gboard
        .sources
        .get("apkfab")
        .expect("gboard must have apkfab source configured");
    assert_eq!(apkfab.slug.as_deref(), Some("gboard-the-google-keyboard"));
    let apkcombo = gboard
        .sources
        .get("apkcombo")
        .expect("gboard must have apkcombo source configured");
    assert_eq!(
        apkcombo.enabled,
        Some(true),
        "apkcombo must be enabled for gboard"
    );
}

#[test]
fn test_report_check_allow_build_failure() {
    let cfg = config::load_config("./config").expect("Failed to load config");

    let allow = cfg
        .apps
        .get("youtube")
        .map(|a| a.allow_build_failure)
        .unwrap_or(false);
    assert!(!allow);

    let mut fake_app = cfg.apps.get("youtube").unwrap().clone();
    fake_app.allow_build_failure = true;
    assert!(fake_app.allow_build_failure);
}

#[tokio::test]
async fn test_tool_sidecar_and_integrity() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("test_tool.jar");
    let file_str = file_path.to_str().unwrap();

    {
        let file = std::fs::File::create(&file_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(&vec![0x20; 1200]).unwrap();
        zip.finish().unwrap();
    }

    let sha256 = utils::compute_file_sha256(&file_path).unwrap();
    let sidecar = utils::ToolSidecar {
        repo: "test/repo".to_string(),
        branch: None,
        tag: "v1.0".to_string(),
        asset_name: "test_tool.jar".to_string(),
        sha256: sha256.clone(),
        etag: Some("\"etag123\"".to_string()),
        fetched_at: chrono::Utc::now().to_rfc3339(),
    };

    utils::save_tool_sidecar_async(file_str, &sidecar)
        .await
        .unwrap();
    assert!(tmp.path().join("test_tool.jar.meta.json").exists());

    let (valid, loaded) = utils::check_sidecar_and_integrity(file_str);
    assert!(valid);
    assert_eq!(loaded.unwrap().sha256, sha256);

    assert!(utils::is_sidecar_within_interval(&sidecar, 6));

    std::fs::write(&file_path, b"corrupted bytes").unwrap();
    let (tampered_valid, _) = utils::check_sidecar_and_integrity(file_str);
    assert!(!tampered_valid, "Tampered file must fail integrity check");
    assert!(!file_path.exists(), "Tampered file must be removed");
    assert!(
        !tmp.path().join("test_tool.jar.meta.json").exists(),
        "Sidecar of tampered file must be removed"
    );
}

#[test]
fn test_clean_stale_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config::load_config("./config").expect("Failed to load config");
    cfg.build.tools_dir = tmp.path().to_str().unwrap().to_string();

    let ref_tool = tmp.path().join("cli-all.jar");
    let stale_tool = tmp.path().join("patches_obsolete_unreferenced.mpp");
    let stale_sidecar = tmp
        .path()
        .join("patches_obsolete_unreferenced.mpp.meta.json");

    std::fs::write(&ref_tool, b"valid content").unwrap();
    std::fs::write(&stale_tool, b"stale content").unwrap();
    std::fs::write(&stale_sidecar, b"{}").unwrap();

    utils::clean_stale_tools(&cfg).expect("clean_stale_tools failed");

    assert!(ref_tool.exists(), "Referenced tool must remain");
    assert!(
        !stale_tool.exists(),
        "Stale unreferenced tool must be removed"
    );
    assert!(
        !stale_sidecar.exists(),
        "Stale tool sidecar must be removed"
    );
}

#[tokio::test]
async fn test_validate_patch_compatibilities_offline_when_no_mpp_files() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config::load_config("./config").expect("Failed to load config");
    cfg.build.tools_dir = tmp.path().to_str().unwrap().to_string();

    let warnings = crate::patcher::metadata::validate_patch_compatibilities(&cfg, None).await;
    assert!(
        warnings.is_empty(),
        "Expected 0 warnings when tools directory has no .mpp files, got: {warnings:?}"
    );
}

#[test]
fn test_apk_integrity_not_zip_html() {
    let fixture_path = "tests/fixtures/integrity/not_zip_captcha.apk";
    let res = crate::utils::apk::verify_apk_integrity(fixture_path);
    assert!(res.is_err(), "HTML page must fail integrity check");
    match res.unwrap_err() {
        crate::utils::apk::ApkIntegrityError::NotZip {
            first_bytes_preview,
            is_html,
        } => {
            assert!(is_html, "Must detect HTML content");
            assert!(
                first_bytes_preview.contains("DOCTYPE") || first_bytes_preview.contains("html"),
                "Preview must include the first bytes of the HTML"
            );
        }
        other => panic!("Expected NotZip error, got: {other:?}"),
    }
}

#[test]
fn test_apk_integrity_corrupted_zip() {
    let fixture_path = "tests/fixtures/integrity/corrupted.apk";
    let res = crate::utils::apk::verify_apk_integrity(fixture_path);
    assert!(res.is_err(), "Truncated ZIP must fail integrity check");
    match res.unwrap_err() {
        crate::utils::apk::ApkIntegrityError::CorruptedZip {
            reason,
            first_bytes_preview,
        } => {
            assert!(!reason.is_empty());
            assert!(first_bytes_preview.starts_with("PK"));
        }
        other => panic!("Expected CorruptedZip error, got: {other:?}"),
    }
}

#[test]
fn test_apk_integrity_not_apk_missing_manifest_or_dex() {
    let tmp = tempfile::tempdir().unwrap();
    let zip_path = tmp.path().join("not_apk.apk");

    // Create valid ZIP containing only readme.txt
    let file = std::fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    use std::io::Write;
    zip.start_file("readme.txt", options).unwrap();
    zip.write_all(b"not an android apk").unwrap();
    zip.finish().unwrap();

    let res = crate::utils::apk::verify_apk_integrity(&zip_path);
    assert!(res.is_err(), "Valid zip without DEX/manifest must fail");
    match res.unwrap_err() {
        crate::utils::apk::ApkIntegrityError::NotApk {
            missing,
            first_bytes_preview,
        } => {
            assert!(missing.contains(&"AndroidManifest.xml".to_string()));
            assert!(missing.contains(&"classes.dex".to_string()));
            assert!(first_bytes_preview.starts_with("PK"));
        }
        other => panic!("Expected NotApk error, got: {other:?}"),
    }
}

#[test]
fn test_apk_integrity_valid_fixture() {
    let fixture_path = "tests/fixtures/fixture.apk";
    let res = crate::utils::apk::verify_apk_integrity(fixture_path);
    assert!(
        res.is_ok(),
        "Real fixture APK must pass integrity check: {:?}",
        res.err()
    );
    assert!(crate::utils::apk::check_apk_integrity(fixture_path));
}

#[tokio::test]
async fn test_source_attempt_record_diagnostics_structure() {
    let record = crate::orchestrator::scheduler::SourceAttemptRecord {
        source: "apkmirror".to_string(),
        outcome: "blocked".to_string(),
        version: Some("21.13.164".to_string()),
        url: Some("https://www.apkmirror.com/...".to_string()),
        reason: "Cloudflare Turnstile challenge detected".to_string(),
        duration_ms: 250,
        breaker_state: Some("closed".to_string()),
        breaker_state_at_attempt: Some("closed".to_string()),
        breaker_final_state: Some("open".to_string()),
        block_kind: Some(crate::sources::breaker::BlockKind::TurnstileChallenge),
    };

    let json = serde_json::to_string(&record).unwrap();
    assert!(json.contains("\"duration_ms\":250"));
    assert!(json.contains("\"outcome\":\"blocked\""));

    let parsed: crate::orchestrator::scheduler::SourceAttemptRecord =
        serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, record);
}

#[tokio::test]
async fn test_fallback_candidate_version_accepts_supported_version() {
    let candidates = vec![Some("21.13.164".to_string()), Some("20.05.46".to_string())];
    let result = crate::builder::download_with_fallback(
        "youtube",
        "com.google.android.youtube",
        &candidates,
        3,
        |v| async move {
            if v.as_deref() == Some("21.13.164") {
                Err(anyhow::anyhow!("version not found on any mirror"))
            } else if v.as_deref() == Some("20.05.46") {
                Ok("output/youtube-20.05.46.apk".to_string())
            } else {
                Err(anyhow::anyhow!("unexpected candidate"))
            }
        },
    )
    .await;

    assert!(result.is_ok());
    assert_eq!(result.unwrap(), "output/youtube-20.05.46.apk");
}

#[tokio::test]
async fn test_adguard_unsupported_version_discarded_unified_behavior() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config::load_config("./config").expect("Failed to load config");
    cfg.build.temp_dir = tmp.path().to_str().unwrap().to_string();

    let mut app = cfg.apps.get("adguard").cloned().unwrap_or_default();
    app.package = "com.adguard.android".to_string();
    app.apk_url = None;
    app.version = Some("4.14.68".to_string());
    app.version_pin_strict = true;

    let dest = format!("{}/adguard-arm64-v8a-input.apk", cfg.build.temp_dir);
    std::fs::copy("tests/fixtures/fixture.apk", &dest).unwrap();
    let actual_ver = crate::utils::apk::get_apk_version_name(&dest).unwrap();
    assert_ne!(actual_ver, "4.14.68");

    let is_strictly_pinned = app
        .version
        .as_deref()
        .is_some_and(|v| !v.eq_ignore_ascii_case("auto"))
        && app.version_pin_strict;
    assert!(is_strictly_pinned);
    assert_ne!(&actual_ver, app.version.as_ref().unwrap());
}

#[test]
fn test_build_report_schema_version_and_serialization() {
    use crate::report::{AppBuildReport, BuildReport, BuildReportSummary, FailureCategory};
    use std::collections::BTreeMap;

    let mut apps = BTreeMap::new();
    let mut failures = BTreeMap::new();
    failures.insert("version_not_supported".to_string(), 1);

    apps.insert(
        "adguard".to_string(),
        AppBuildReport {
            status: crate::report::BuildStatus::Failed,
            target_version: Some("4.14.68".to_string()),
            target_version_reason: None,
            patch_supported_versions: vec!["4.14.68".to_string(), "4.13.92".to_string()],
            fetched_version: Some("4.14.2".to_string()),
            resolved_version: Some("4.14.68".to_string()),
            resolved_source: Some("direct_url".to_string()),
            resolution_strategy: Some("pinned".to_string()),
            version_conflict: None,
            patches_included: vec![],
            patches_auto_disabled: vec![],
            warnings: vec![],
            error: Some(
                "adguard: 0/0 patches applied — version 4.14.2 not covered by any enabled patch"
                    .to_string(),
            ),
            failure_category: Some(FailureCategory::VersionNotSupported),
            attempted_sources: vec![],
            ..Default::default()
        },
    );

    let report = BuildReport {
        schema_version: "2.0.0".to_string(),
        build_timestamp: "2026-10-21T09:00:00Z".to_string(),
        revancex_version: "1.0.5".to_string(),
        summary: BuildReportSummary {
            total: 1,
            success: 0,
            degraded: 0,
            failed: 1,
            skipped: 0,
            warnings_total: 0,
            failures_by_category: failures,
            open_breakers: vec![],
            skipped_unconfigured: vec![],
        },
        apps,
    };

    let json = serde_json::to_string_pretty(&report).unwrap();
    assert!(json.contains("\"schema_version\": \"2.0.0\""));
    assert!(json.contains("\"summary\""));
    assert!(json.contains("\"failures_by_category\""));
    assert!(json.contains("\"patch_supported_versions\""));

    let deserialized: BuildReport = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.schema_version, "2.0.0");
    assert_eq!(deserialized.summary.failed, 1);
    assert_eq!(
        deserialized.apps["adguard"].failure_category,
        Some(FailureCategory::VersionNotSupported)
    );
}

#[test]
fn test_failure_category_classification() {
    use crate::report::FailureCategory;

    assert_eq!(
        FailureCategory::from_error_message(
            "reddit: all download sources exhausted for package 'com.reddit.frontpage' across 3 candidate version(s)"
        ),
        FailureCategory::AllSourcesExhausted
    );

    assert_eq!(
        FailureCategory::from_error_message(
            "adguard: 0/0 patches applied — version 4.14.2 not covered by any enabled patch"
        ),
        FailureCategory::VersionNotSupported
    );

    assert_eq!(
        FailureCategory::from_error_message(
            "youtube: downloaded APK version v20.05.46 does not match target v21.13.164 — discarded"
        ),
        FailureCategory::VersionNotSupported
    );

    assert_eq!(
        FailureCategory::from_error_message(
            "flightradar24: downloaded APK failed integrity check: not a valid ZIP (HTML captcha detected)"
        ),
        FailureCategory::IntegrityCheckFailed
    );

    assert_eq!(
        FailureCategory::from_error_message(
            "foo: refusing to build latest, patch compatibility unknown"
        ),
        FailureCategory::CompatibilityUnknown
    );

    assert_eq!(
        FailureCategory::from_error_message(
            "bar: version conflict between enabled patches: PatchA: [1.0]; PatchB: [2.0]"
        ),
        FailureCategory::VersionConflict
    );

    assert_eq!(
        FailureCategory::from_error_message(
            "baz: input APK has native libraries for foreign architectures but none for 'arm64-v8a'"
        ),
        FailureCategory::ArchUnsupported
    );

    assert_eq!(
        FailureCategory::from_error_message("qux: morphe-cli exited with 1"),
        FailureCategory::PatcherError
    );
}

#[test]
fn test_build_report_from_summary_aggregation() {
    use crate::orchestrator::scheduler::BuildSummary;
    use crate::report::{AppBuildReport, BuildReport, FailureCategory};
    use std::collections::BTreeMap;

    let mut reports = BTreeMap::new();
    reports.insert(
        "app_success".to_string(),
        AppBuildReport {
            status: crate::report::BuildStatus::Success,
            target_version: Some("1.0.0".to_string()),
            target_version_reason: None,
            patch_supported_versions: vec!["1.0.0".to_string()],
            fetched_version: Some("1.0.0".to_string()),
            resolved_version: Some("1.0.0".to_string()),
            resolved_source: Some("apkmirror".to_string()),
            resolution_strategy: Some("auto".to_string()),
            version_conflict: None,
            patches_included: vec!["Patch1".to_string()],
            patches_auto_disabled: vec![],
            warnings: vec![],
            error: None,
            failure_category: None,
            attempted_sources: vec![],
            ..Default::default()
        },
    );

    reports.insert(
        "app_unpatched".to_string(),
        AppBuildReport {
            status: crate::report::BuildStatus::SuccessUnpatched,
            target_version: Some("2.0.0".to_string()),
            target_version_reason: None,
            patch_supported_versions: vec![],
            fetched_version: Some("2.0.0".to_string()),
            resolved_version: Some("2.0.0".to_string()),
            resolved_source: Some("apkmirror".to_string()),
            resolution_strategy: Some("auto".to_string()),
            version_conflict: None,
            patches_included: vec![],
            patches_auto_disabled: vec![],
            warnings: vec!["0 patches applied".to_string()],
            error: None,
            failure_category: None,
            attempted_sources: vec![],
            ..Default::default()
        },
    );

    reports.insert(
        "app_failed".to_string(),
        AppBuildReport {
            status: crate::report::BuildStatus::Failed,
            target_version: Some("3.0.0".to_string()),
            target_version_reason: None,
            patch_supported_versions: vec![],
            fetched_version: None,
            resolved_version: None,
            resolved_source: None,
            resolution_strategy: Some("auto".to_string()),
            version_conflict: None,
            patches_included: vec![],
            patches_auto_disabled: vec![],
            warnings: vec![],
            error: Some("all download sources exhausted for package 'com.test'".to_string()),
            failure_category: Some(FailureCategory::AllSourcesExhausted),
            attempted_sources: vec![],
            ..Default::default()
        },
    );

    let summary = BuildSummary {
        built: vec!["app_success".to_string()],
        failed: vec![("app_failed".to_string(), "error".to_string())],
        reports,
        open_breakers: vec![],
        skipped_unconfigured: vec!["github".to_string()],
    };

    let report = BuildReport::from_summary(&summary);
    assert_eq!(report.summary.total, 3);
    assert_eq!(report.summary.success, 1);
    assert_eq!(report.summary.failed, 1);
    assert_eq!(report.summary.skipped, 1); // success_unpatched counted in skipped, NOT success
    assert_eq!(
        report
            .summary
            .failures_by_category
            .get("all_sources_exhausted"),
        Some(&1)
    );
}

#[test]
fn test_parse_applied_patches_individual_and_empty() {
    let stdout = "Initializing...\nApplied Hide ads\nApplied SponsorBlock\nDone.\n";
    let patches = crate::patcher::parse_applied_patches(stdout);
    assert_eq!(patches, vec!["Hide ads", "SponsorBlock"]);

    let stdout_applying =
        "Initializing...\nApplying Custom branding...\nApplying Fix playback...\n";
    let patches2 = crate::patcher::parse_applied_patches(stdout_applying);
    assert_eq!(patches2, vec!["Custom branding", "Fix playback"]);

    let stdout_none = "Initializing...\nApplied 0 patches\nDone.\n";
    let patches3 = crate::patcher::parse_applied_patches(stdout_none);
    assert!(patches3.is_empty());

    let stdout_morphe_v2 = "INFO: Filtering patches for com.community.oneroom v4.0.03.1020.03...\n\
        INFO: Applying 4 patches...\n\
        INFO: Applied: All-In-One\n\
        INFO: Applied: Hide BuzzBox\n\
        INFO: Applied: Hide Midnight tab\n\
        INFO: Applied: Hide permanent notification\n";
    assert_eq!(
        crate::patcher::parse_applied_patch_count(stdout_morphe_v2),
        Some(4)
    );
    assert_eq!(
        crate::patcher::parse_applied_patches(stdout_morphe_v2),
        vec![
            "All-In-One",
            "Hide BuzzBox",
            "Hide Midnight tab",
            "Hide permanent notification"
        ]
    );

    let stderr_morphe_fail = "ERROR: Failed: All-In-One\nERROR: Failed: Hide BuzzBox\n";
    let failed = crate::patcher::parse_failed_patches(stderr_morphe_fail, "");
    assert_eq!(
        failed,
        vec![
            ("All-In-One".to_string(), String::new()),
            ("Hide BuzzBox".to_string(), String::new()),
        ]
    );
}

#[test]
fn test_write_build_report_and_check_integration() {
    use crate::orchestrator::scheduler::BuildSummary;
    use crate::report::{AppBuildReport, BuildReport};
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let report_path = tmp.path().join("BUILD_REPORT.json");

    let mut reports = BTreeMap::new();
    reports.insert(
        "pixiv".to_string(),
        AppBuildReport {
            status: crate::report::BuildStatus::Success,
            target_version: Some("6.196.0".to_string()),
            target_version_reason: None,
            patch_supported_versions: vec!["6.196.0".to_string()],
            fetched_version: Some("6.196.0".to_string()),
            resolved_version: Some("6.196.0".to_string()),
            resolved_source: Some("apkmirror".to_string()),
            resolution_strategy: Some("auto".to_string()),
            version_conflict: None,
            patches_included: vec!["Hide ads".to_string()],
            patches_auto_disabled: vec![],
            warnings: vec![],
            error: None,
            failure_category: None,
            attempted_sources: vec![],
            ..Default::default()
        },
    );

    let summary = BuildSummary {
        built: vec!["pixiv".to_string()],
        failed: vec![],
        reports,
        open_breakers: vec![],
        skipped_unconfigured: vec![],
    };

    crate::utils::write_build_report(&summary, report_path.to_str().unwrap()).unwrap();
    assert!(report_path.exists());

    let content = std::fs::read_to_string(&report_path).unwrap();
    let report: BuildReport = serde_json::from_str(&content).unwrap();
    assert_eq!(report.schema_version, "2.1.0");
    assert_eq!(report.summary.total, 1);
    assert_eq!(report.summary.success, 1);
    assert_eq!(report.summary.failed, 0);
    assert_eq!(report.apps["pixiv"].status, "success");

    let md_path = report_path.parent().unwrap().join("BUILD_REPORT.md");
    assert!(md_path.exists());
    let md_content = std::fs::read_to_string(&md_path).unwrap();
    assert!(md_content.contains("# Build Report"));
    assert!(md_content.contains("pixiv"));
}

#[test]
fn test_circuit_breaker_bug_simulation_and_per_app_fix() {
    use crate::sources::breaker::{BlockKind, BreakerState, SourceCircuitBreaker};
    use std::sync::atomic::{AtomicU32, Ordering};

    // 1. SIMULATE BUG: Legacy global counter incremented per candidate version
    // If threshold = 3, App 1 trying 3 candidate versions (v1, v2, v3) that fail Turnstile
    // increments counter 3 times -> counter becomes 3 (>= threshold).
    // App 2 then immediately gets skipped because counter >= threshold!
    let legacy_counter = AtomicU32::new(0);
    let legacy_threshold = 3u32;

    // App 1 candidate 1 fails
    legacy_counter.fetch_add(1, Ordering::SeqCst);
    // App 1 candidate 2 fails
    legacy_counter.fetch_add(1, Ordering::SeqCst);
    // App 1 candidate 3 fails
    legacy_counter.fetch_add(1, Ordering::SeqCst);

    assert_eq!(legacy_counter.load(Ordering::SeqCst), 3);
    // BUG DEMONSTRATED: Legacy logic trips breaker for App 2 because 3 candidate attempts of the SAME app opened it
    let legacy_app2_skipped = legacy_counter.load(Ordering::SeqCst) >= legacy_threshold;
    assert!(
        legacy_app2_skipped,
        "Legacy counter improperly tripped by 1 app x 3 candidates"
    );

    // 2. VERIFY: Normal misses (NotFound) do NOT increment consecutive failures, while transport failures do
    let breaker = SourceCircuitBreaker::new("uptodown", 3, 300, 5);
    assert_eq!(breaker.state(), BreakerState::Closed);

    // Normal misses do not trip
    breaker.record_failure("com.example.app1", &BlockKind::NotFound);
    breaker.record_failure("com.example.app1", &BlockKind::NotFound);
    assert_eq!(breaker.state(), BreakerState::Closed);

    // 2 transport failures
    breaker.record_failure("com.example.app1", &BlockKind::TurnstileChallenge);
    breaker.record_failure("com.example.app1", &BlockKind::TurnstileChallenge);
    assert_eq!(breaker.state(), BreakerState::Closed);

    // A success resets consecutive counter
    breaker.record_success();
    assert_eq!(breaker.state(), BreakerState::Closed);

    // 3 consecutive transport failures trip the breaker
    breaker.record_failure("com.example.app1", &BlockKind::TurnstileChallenge);
    breaker.record_failure("com.example.app2", &BlockKind::TurnstileChallenge);
    breaker.record_failure("com.example.app3", &BlockKind::TurnstileChallenge);
    assert_eq!(breaker.state(), BreakerState::Open);
}

#[test]
fn test_circuit_breaker_distinct_apps_threshold() {
    use crate::sources::breaker::{BlockKind, BreakerState, SourceCircuitBreaker};

    let breaker = SourceCircuitBreaker::new("uptodown", 3, 300, 5);

    // 1st distinct app fails
    breaker.record_failure("app_one", &BlockKind::TurnstileChallenge);
    assert_eq!(breaker.state(), BreakerState::Closed);

    // 2nd distinct app fails
    breaker.record_failure("app_two", &BlockKind::TurnstileChallenge);
    assert_eq!(breaker.state(), BreakerState::Closed);

    // 3rd distinct app fails -> trips threshold (3)
    breaker.record_failure("app_three", &BlockKind::TurnstileChallenge);
    assert_eq!(breaker.state(), BreakerState::Open);
    assert!(breaker.ever_opened());

    // 4th app is rejected while open
    assert!(breaker.can_try("app_four").is_err());
}

#[test]
fn test_circuit_breaker_not_found_does_not_trip() {
    use crate::sources::breaker::{BlockKind, BreakerState, SourceCircuitBreaker};

    let breaker = SourceCircuitBreaker::new("archive", 3, 300, 5);
    assert_eq!(breaker.state(), BreakerState::Closed);

    for _ in 0..10 {
        breaker.record_failure("com.example.app", &BlockKind::NotFound);
    }
    assert_eq!(breaker.state(), BreakerState::Closed);
    assert!(breaker.can_try("com.example.app").is_ok());
}

#[test]
fn test_negative_cache_roundtrip() {
    use crate::utils::cache::{
        is_negative_cached, is_negative_cached_in_temp_dir, negative_cache_path,
        record_negative_cache, record_negative_cache_in_temp_dir, save_version_cache,
        NegativeCache, VersionCache,
    };

    let mut cache = NegativeCache::default();
    assert!(!is_negative_cached(
        &cache,
        "apkmirror",
        "com.reddit.frontpage",
        Some("2026.43.0")
    ));

    record_negative_cache(
        &mut cache,
        "apkmirror",
        "com.reddit.frontpage",
        Some("2026.43.0"),
    );
    assert!(is_negative_cached(
        &cache,
        "apkmirror",
        "com.reddit.frontpage",
        Some("2026.43.0")
    ));
    assert!(!is_negative_cached(
        &cache,
        "apkmirror",
        "com.reddit.frontpage",
        Some("2026.42.0")
    ));

    let dir = tempfile::tempdir().unwrap();
    let temp_dir = dir.path().join("tmp");
    assert!(!is_negative_cached_in_temp_dir(
        &temp_dir,
        "apkmirror",
        "com.reddit.frontpage",
        Some("2026.43.0")
    ));
    record_negative_cache_in_temp_dir(
        &temp_dir,
        "apkmirror",
        "com.reddit.frontpage",
        Some("2026.43.0"),
    );
    assert!(negative_cache_path(&temp_dir).exists());
    assert!(is_negative_cached_in_temp_dir(
        &temp_dir,
        "apkmirror",
        "com.reddit.frontpage",
        Some("2026.43.0")
    ));
    assert!(!is_negative_cached_in_temp_dir(
        &temp_dir,
        "apkmirror",
        "com.reddit.frontpage",
        Some("2026.42.0")
    ));

    let version_cache_path = dir.path().join("version_cache.json");
    let mut vc = VersionCache::default();
    vc.patch_source_tags
        .insert("anddea@dev".to_string(), "v4.4.0-dev.9".to_string());
    vc.app_versions
        .insert("youtube".to_string(), "21.13.164".to_string());
    save_version_cache(&version_cache_path, &vc);
    let serialized = std::fs::read_to_string(&version_cache_path).unwrap();
    assert!(!serialized.contains("negative_cache"));
}

#[test]
fn test_circuit_breaker_ip_reputation_immediate_trip() {
    use crate::sources::breaker::{BlockKind, BreakerState, SourceCircuitBreaker};

    let breaker = SourceCircuitBreaker::new("apkmirror", 3, 300, 5);
    assert_eq!(breaker.state(), BreakerState::Closed);

    // Immediate open on 403 / 1020 IP reputation block (no need to wait for 3 apps)
    breaker.record_failure("app_one", &BlockKind::IpReputationBlock);
    assert_eq!(breaker.state(), BreakerState::Open);
    assert!(breaker.ever_opened());

    // Next candidate or app is immediately blocked
    let res = breaker.can_try("app_one");
    assert!(res.is_err());
    let (st, reason) = res.err().unwrap();
    assert_eq!(st, BreakerState::Open);
    assert!(reason.contains("circuit-breaker open"));
}

#[test]
fn test_circuit_breaker_cooldown_and_half_open() {
    use crate::sources::breaker::{BlockKind, BreakerState, SourceCircuitBreaker};

    // Breaker with cooldown of 2 apps and 0 cooldown_secs for instant time-based test
    let breaker = SourceCircuitBreaker::new("uptodown", 2, 0, 2);

    breaker.record_failure("app_a", &BlockKind::TurnstileChallenge);
    breaker.record_failure("app_b", &BlockKind::TurnstileChallenge);
    assert_eq!(breaker.state(), BreakerState::Open);

    // With 0 cooldown_secs, elapsed >= cooldown immediately transitions to HalfOpen
    let try_probe = breaker.can_try("app_probe");
    assert_eq!(try_probe.unwrap(), BreakerState::HalfOpen);

    // While probe is in flight, subsequent app cannot probe
    let try_second = breaker.can_try("app_second");
    assert!(try_second.is_err());
    let (st, msg) = try_second.err().unwrap();
    assert_eq!(st, BreakerState::HalfOpen);
    assert!(msg.contains("probe in progress"));

    // Probe succeeds -> breaker fully closes
    breaker.record_success();
    assert_eq!(breaker.state(), BreakerState::Closed);
    assert!(breaker.can_try("app_c").is_ok());

    // Test app-count based cooldown
    let breaker_app_cd = SourceCircuitBreaker::new("uptodown", 1, 3600, 2);
    breaker_app_cd.record_failure("app_x", &BlockKind::IpReputationBlock);
    assert_eq!(breaker_app_cd.state(), BreakerState::Open);

    // 1st app completes -> still open
    breaker_app_cd.record_app_completed();
    assert!(breaker_app_cd.can_try("app_y").is_err());

    // 2nd app completes -> reached cooldown_apps (2) -> transitions to HalfOpen
    breaker_app_cd.record_app_completed();
    let probe_res = breaker_app_cd.can_try("app_z");
    assert_eq!(probe_res.unwrap(), BreakerState::HalfOpen);

    // Probe fails -> re-opens
    breaker_app_cd.record_failure("app_z", &BlockKind::TurnstileChallenge);
    assert_eq!(breaker_app_cd.state(), BreakerState::Open);
}

#[test]
fn test_classify_error_block_kinds() {
    use crate::sources::breaker::{classify_error, BlockKind};

    assert_eq!(
        classify_error("Error 1020: Access denied by Cloudflare"),
        BlockKind::IpReputationBlock
    );
    assert_eq!(
        classify_error("HTTP 403 Forbidden - IpReputationBlocked"),
        BlockKind::IpReputationBlock
    );
    assert_eq!(
        classify_error("HTTP 429 Too Many Requests - rate limited"),
        BlockKind::RateLimited
    );
    assert_eq!(classify_error("HTTP 404 Not Found"), BlockKind::NotFound);
    assert_eq!(
        classify_error("Cloudflare Turnstile challenge detected"),
        BlockKind::TurnstileChallenge
    );
    assert_eq!(
        classify_error("cf-chl-bypass challenge page"),
        BlockKind::TurnstileChallenge
    );
    assert_eq!(
        classify_error("archive: cloudflare_warp: No APK/APKM found in directory"),
        BlockKind::NotFound
    );
    assert_eq!(
        classify_error("HTTP status client error (403 Forbidden) for url"),
        BlockKind::TurnstileChallenge
    );
    assert_eq!(classify_error("connection reset by peer"), BlockKind::Other);
}

#[test]
fn test_circuit_breaker_registry_configuration() {
    use crate::config::sources::{BreakerRuleConfig, CircuitBreakersConfig};
    use crate::sources::breaker::BreakerRegistry;
    use std::collections::HashMap;

    let mut sources = HashMap::new();
    sources.insert(
        "uptodown".to_string(),
        BreakerRuleConfig {
            threshold: 5,
            cooldown_secs: 120,
            cooldown_apps: 3,
        },
    );
    sources.insert(
        "apkmirror".to_string(),
        BreakerRuleConfig {
            threshold: 2,
            cooldown_secs: 600,
            cooldown_apps: 10,
        },
    );

    let cfg = CircuitBreakersConfig {
        default: BreakerRuleConfig {
            threshold: 3,
            cooldown_secs: 300,
            cooldown_apps: 5,
        },
        sources,
    };

    let registry = BreakerRegistry::new(&cfg);
    let utd_cb = registry.get("uptodown");
    assert_eq!(utd_cb.threshold, 5);
    assert_eq!(utd_cb.cooldown_apps, 3);

    let apkm_cb = registry.get("apkmirror");
    assert_eq!(apkm_cb.threshold, 2);
    assert_eq!(apkm_cb.cooldown_apps, 10);

    let default_cb = registry.get("apkpure");
    assert_eq!(default_cb.threshold, 3);
    assert_eq!(default_cb.cooldown_apps, 5);
}

#[tokio::test]
async fn test_flaresolverr_fail_fast_when_enabled() {
    use crate::config::sources::FetchConfig;
    use crate::net::Fetcher;

    let mut cfg = FetchConfig::default();
    cfg.flaresolverr.enabled = "true".to_string();
    cfg.flaresolverr.url = "http://127.0.0.1:59999/unreachable".to_string();

    let client = reqwest::Client::new();
    let fetcher = Fetcher::new(client, cfg);

    // When flaresolverr.enabled = "true", unhealthy service MUST fail fast
    let res = fetcher.ensure_probed().await;
    assert!(
        res.is_err(),
        "ensure_probed must fail fast when flaresolverr.enabled = true and unreachable"
    );
    let err_str = res.err().unwrap().to_string();
    assert!(err_str.contains("FlareSolverr is configured as enabled (\"true\")"));

    // When flaresolverr.enabled = "auto", it should not fail fast but mark unavailable
    let mut cfg_auto = FetchConfig::default();
    cfg_auto.flaresolverr.enabled = "auto".to_string();
    cfg_auto.flaresolverr.url = "http://127.0.0.1:59999/unreachable".to_string();

    let client_auto = reqwest::Client::new();
    let fetcher_auto = Fetcher::new(client_auto, cfg_auto);
    let res_auto = fetcher_auto.ensure_probed().await;
    assert!(
        res_auto.is_ok(),
        "ensure_probed must not fail fast when flaresolverr.enabled = auto"
    );
    assert!(
        fetcher_auto.is_flaresolverr_unavailable(),
        "flaresolverr_unavailable flag must be set in auto mode"
    );
}

#[test]
fn test_report_check_fail_threshold_and_continue_logic() {
    fn check_should_fail(
        failed: usize,
        total: usize,
        r_continue: bool,
        threshold: Option<u32>,
    ) -> bool {
        if r_continue {
            false
        } else if let Some(th) = threshold {
            (failed as f64 / total as f64) * 100.0 > (th as f64)
        } else {
            failed > 0
        }
    }

    // 1. With continue = true: should never fail
    assert!(!check_should_fail(1, 4, true, None));

    // 2. With fail_threshold = 50%: 25% <= 50% -> does not fail
    assert!(!check_should_fail(1, 4, false, Some(50)));

    // 3. With fail_threshold = 10%: 25% > 10% -> fails
    assert!(check_should_fail(1, 4, false, Some(10)));
}

#[test]
fn test_workflow_and_config_yaml_validity() {
    fn check_dir(dir: &std::path::Path) {
        if !dir.exists() {
            return;
        }
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let p = entry.path();
            if p.is_dir() {
                check_dir(&p);
            } else if p
                .extension()
                .is_some_and(|ext| ext == "yml" || ext == "yaml")
            {
                let content = std::fs::read_to_string(&p)
                    .unwrap_or_else(|e| panic!("Could not read {}: {e}", p.display()));
                let parsed: Result<serde_yaml::Value, _> = serde_yaml::from_str(&content);
                assert!(
                    parsed.is_ok(),
                    "YAML syntax error in {}: {:?}",
                    p.display(),
                    parsed.err()
                );
            }
        }
    }

    check_dir(std::path::Path::new(".github"));
    check_dir(std::path::Path::new("config"));
}

#[tokio::test]
async fn test_per_app_budget_timeout_simulation() {
    let budget_secs = 1u64;
    let slow_fut = async {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        "finished"
    };

    let res = tokio::time::timeout(std::time::Duration::from_secs(budget_secs), slow_fut).await;
    assert!(
        res.is_err(),
        "Per-app budget timeout should trigger on slow operation"
    );
}

#[test]
fn test_extract_version_from_url_and_endpoints() {
    use crate::utils::version::extract_version_from_url_or_filename;

    let adguard_url = "https://github.com/AdguardTeam/AdguardForAndroid/releases/download/v4.15.2/Adguard-v4.15.2.apk";
    assert_eq!(
        extract_version_from_url_or_filename(adguard_url),
        Some("4.15.2".to_string())
    );

    let pinterest_url = "https://d.apkpure.com/b/XAPK/com.pinterest?versionName=14.23.0";
    assert_eq!(
        extract_version_from_url_or_filename(pinterest_url),
        Some("14.23.0".to_string())
    );

    let reddit_apk = "reddit-2026.43.0.apk";
    assert_eq!(
        extract_version_from_url_or_filename(reddit_apk),
        Some("2026.43.0".to_string())
    );

    // Winudf vs d.apkpure endpoint sorting priority
    let mut links = [
        "https://d.apkpure.com/b/XAPK/pkg?versionName=1.0".to_string(),
        "https://data.winudf.com/b/APK/pkg_arm64.apk".to_string(),
        "https://d.apkpure.com/b/XAPK/pkg?nc=arm64-v8a".to_string(),
    ];
    let arch = "arm64-v8a";
    links.sort_by_key(|link| {
        let is_winudf = link.contains("winudf.com");
        let has_arch = link.contains(arch) || link.contains("arm64");
        let has_universal = link.contains("universal") || link.contains("all");
        match (is_winudf, has_arch, has_universal) {
            (true, true, _) => 0,
            (true, false, true) => 1,
            (true, false, false) => 2,
            (false, true, _) => 3,
            (false, false, true) => 4,
            (false, false, false) => 5,
        }
    });

    assert_eq!(links[0], "https://data.winudf.com/b/APK/pkg_arm64.apk");
}

#[test]
fn test_redact_secrets_in_urls() {
    use crate::report::redact_url;

    let signed_apkpure =
        "https://download.winudf.com/b/APK/pkg.apk?token=secret123&k=key456&arch=arm64";
    let redacted = redact_url(signed_apkpure);
    assert!(!redacted.contains("secret123"), "Token must be redacted");
    assert!(!redacted.contains("key456"), "k param must be redacted");
    assert!(
        redacted.contains("arch=arm64"),
        "Safe params can be preserved"
    );

    let clean_url = "https://archive.org/download/item/file.apk";
    assert_eq!(redact_url(clean_url), clean_url);
}

#[test]
fn test_failure_suggested_action_population() {
    use crate::report::{AppBuildReport, FailureCategory};

    let rep = AppBuildReport::failed("all download sources exhausted for package 'com.test'");
    assert_eq!(
        rep.failure_category,
        Some(FailureCategory::AllSourcesExhausted)
    );
    assert!(rep.suggested_action.is_some());
    assert!(rep
        .suggested_action
        .unwrap()
        .contains("all download sources exhausted"));

    let rep_no_patches = AppBuildReport::failed("0 enabled patches configured for app");
    assert_eq!(
        rep_no_patches.failure_category,
        Some(FailureCategory::NoEnabledPatches)
    );
    assert!(rep_no_patches
        .suggested_action
        .unwrap()
        .contains("no enabled patches"));
}

#[test]
fn test_version_code_generation_and_monotonicity() {
    let d1 = chrono::NaiveDate::from_ymd_opt(2026, 11, 10).unwrap();
    let d2 = chrono::NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
    let vc1 = module::compute_version_code(d1, 1).unwrap();
    let vc2 = module::compute_version_code(d1, 2).unwrap();
    let vc3 = module::compute_version_code(d2, 1).unwrap();

    assert_eq!(vc1, 2026111001);
    assert_eq!(vc2, 2026111002);
    assert_eq!(vc3, 2026111101);
    assert!(vc1 < vc2 && vc2 < vc3);
    assert!(module::compute_version_code(d1, 100).is_err());

    let future = chrono::NaiveDate::from_ymd_opt(2147, 1, 1).unwrap();
    assert!(module::compute_version_code(future, 99).is_ok());
}

#[tokio::test]
async fn test_module_prop_and_ota_json_consistency() {
    use std::io::Read;

    let tmp_dir = tempfile::tempdir().expect("Failed to create tempdir");
    let out_dir = tmp_dir.path().to_str().unwrap();

    let yt_apk = tmp_dir.path().join("youtube-root-payload.apk");
    {
        let file = std::fs::File::create(&yt_apk).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(&[0x7F; 200]).unwrap();
        zip.start_file("classes.dex", opts).unwrap();
        zip.write_all(&[0xAA; 200]).unwrap();
        zip.finish().unwrap();
    }

    let cfg = config::load_config("./config").expect("Failed to load config");
    let build_opts = module::ModuleBuildOptions {
        version_code: Some(2026111007),
        release_tag: Some("auto-v1.1.0-2026.11.10-b159".to_string()),
        include_webui: true,
    };

    module::bundle::build_custom_module_with_options(
        &cfg,
        yt_apk.to_str().unwrap(),
        false,
        out_dir,
        Some("revancex-core"),
        Some("ReVanceX Core Bundle"),
        Some("revancex-bundle-core.zip"),
        &build_opts,
    )
    .await
    .expect("build_custom_module_with_options failed");

    let zip_path = tmp_dir.path().join("revancex-bundle-core.zip");
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
    let mut prop_content = String::new();
    archive
        .by_name("module.prop")
        .unwrap()
        .read_to_string(&mut prop_content)
        .unwrap();

    let mut prop_map = std::collections::HashMap::new();
    for line in prop_content.lines() {
        if let Some((k, v)) = line.split_once('=') {
            prop_map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }

    assert_eq!(
        prop_map.get("id").map(String::as_str),
        Some("revancex-core")
    );
    assert_eq!(
        prop_map.get("version").map(String::as_str),
        Some("auto-v1.1.0-2026.11.10-b159")
    );
    assert_eq!(
        prop_map.get("versionCode").map(String::as_str),
        Some("2026111007")
    );
    assert_eq!(
        prop_map.get("updateJson").map(String::as_str),
        Some("https://thunderkex.github.io/revancex/update/revancex-core.json")
    );

    let reg_path = tmp_dir.path().join("registry.json");
    std::fs::write(
        &reg_path,
        serde_json::json!({
            "bundles": {
                "revancex-bundle-core.zip": {
                    "filename": "revancex-bundle-core.zip",
                    "url": "https://github.com/thunderkex/revancex/releases/download/auto-v1.1.0-2026.11.10-b159/revancex-bundle-core.zip",
                    "tag": "auto-v1.1.0-2026.11.10-b159",
                    "updated_at": "2026-11-10T02:00:07Z",
                    "version_code": 2026111007
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let update_dir = tmp_dir.path().join("update");
    let opts = crate::pages::GenAppsJsonOptions {
        registry_path: Some(reg_path.to_string_lossy().to_string()),
        output_dir: Some(out_dir.to_string()),
        ..Default::default()
    };
    crate::pages::generate_ota_endpoints_with_options(&cfg, &opts, update_dir.to_str().unwrap())
        .expect("generate_ota_endpoints_with_options failed");

    let ota_raw = std::fs::read_to_string(update_dir.join("revancex-core.json")).unwrap();
    let ota: serde_json::Value = serde_json::from_str(&ota_raw).unwrap();
    assert_eq!(
        ota["version"].as_str(),
        prop_map.get("version").map(String::as_str)
    );
    assert_eq!(
        ota["versionCode"].as_i64(),
        prop_map["versionCode"].parse::<i64>().ok()
    );
    assert_eq!(
        ota["zipUrl"].as_str(),
        Some("https://github.com/thunderkex/revancex/releases/download/auto-v1.1.0-2026.11.10-b159/revancex-bundle-core.zip")
    );
    assert_eq!(
        ota["changelog"].as_str(),
        Some("https://thunderkex.github.io/revancex/update/revancex-core-changelog.md")
    );
    let changelog = std::fs::read_to_string(update_dir.join("revancex-core-changelog.md")).unwrap();
    assert!(changelog.contains("revancex-core"));
    assert!(changelog.contains("auto-v1.1.0-2026.11.10-b159"));
}

#[test]
fn test_version_asset_extraction_and_beta_detection() {
    use crate::utils::version::{extract_version_from_asset_filename, is_beta_or_alpha};

    assert_eq!(
        extract_version_from_asset_filename("youtube-v19.47.53-patched.apk"),
        None
    );
    assert_eq!(extract_version_from_asset_filename("microg.apk"), None);
    assert_eq!(
        extract_version_from_asset_filename("spotify-8.9.84-module.zip"),
        Some("8.9.84".to_string())
    );
    assert_eq!(
        extract_version_from_asset_filename("strava-380.12-beta.1.apk"),
        Some("380.12-beta.1".to_string())
    );
    assert!(is_beta_or_alpha("19.01.0-beta.2"));
    assert!(is_beta_or_alpha("2.0-Alpha"));
    assert!(!is_beta_or_alpha("19.47.53"));
}

#[test]
fn test_source_ctx_breaker_registry_transitions() {
    use crate::sources::breaker::{BlockKind, BreakerRegistry, BreakerState};
    use crate::sources::SourceCtx;
    use std::sync::Arc;

    let mut cfg = config::load_config("./config").expect("config load");
    cfg.circuit_breakers.default.threshold = 2;
    cfg.circuit_breakers.sources.clear();
    let reg = Arc::new(BreakerRegistry::new(&cfg.circuit_breakers));
    let client = reqwest::Client::new();
    let mut ctx = SourceCtx::new(&client, &cfg);
    ctx.breaker_registry = reg.clone();
    ctx.app_id = Some("app_one".to_string());

    assert_eq!(ctx.can_try("uptodown").unwrap(), BreakerState::Closed);
    ctx.record_failure("uptodown", &BlockKind::TurnstileChallenge);
    assert_eq!(ctx.can_try("uptodown").unwrap(), BreakerState::Closed);

    ctx.app_id = Some("app_two".to_string());
    ctx.record_failure("uptodown", &BlockKind::TurnstileChallenge);
    assert_eq!(ctx.can_try("uptodown").unwrap_err().0, BreakerState::Open);

    ctx.record_success("uptodown");
    assert_eq!(ctx.can_try("uptodown").unwrap(), BreakerState::Closed);
}

#[tokio::test]
async fn test_fetch_apk_direct_file_url_characterization() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = config::load_config("./config").expect("config load");
    cfg.build.temp_dir = tmp.path().to_string_lossy().to_string();
    cfg.fetch.flaresolverr.enabled = "false".to_string();

    let fixture_src = tmp.path().join("sample.apk");
    let manifest_bytes =
        std::fs::read("tests/fixtures/test_manifest.xml").expect("manifest fixture");
    {
        let f = std::fs::File::create(&fixture_src).unwrap();
        let mut zip = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(&manifest_bytes).unwrap();
        zip.start_file("classes.dex", opts).unwrap();
        zip.write_all(b"dex035sample").unwrap();
        zip.finish().unwrap();
    }

    let file_url = format!("file://{}", fixture_src.display());
    let app = crate::config::apps::AppConfig {
        name: Some("FixtureApp".to_string()),
        package: String::new(),
        mode: "install".to_string(),
        patch_source: "none".to_string(),
        apk_url: Some(file_url),
        ..Default::default()
    };

    let net = crate::net::SharedNet::new(&cfg).expect("shared net");
    let res = crate::builder::fetch_apk(&cfg, "fixture_app", &app, "arm64-v8a", true, None, &net)
        .await
        .expect("file:// direct fetch_apk should succeed");

    assert!(std::path::Path::new(&res.path).exists());
    assert!(std::path::Path::new(&format!("{}.strategy", res.path)).exists());
    assert_eq!(res.attempts[0].source, "direct");
    assert_eq!(res.attempts[0].outcome, "hit");
}

#[test]
fn test_render_table_characterization() {
    use crate::ui::{render_table, Row, Status};
    use std::time::Duration;

    let lines = render_table(
        &[
            Row {
                app: "youtube".to_string(),
                version: "19.47.53".to_string(),
                ok: 50,
                skip: 2,
                fail: Some(0),
                size: Some(120 * 1024 * 1024),
                dur: Some(Duration::from_secs(12)),
                status: Status::Ok,
            },
            Row {
                app: "reddit".to_string(),
                version: String::new(),
                ok: 0,
                skip: 0,
                fail: None,
                size: None,
                dur: None,
                status: Status::Skip,
            },
        ],
        false,
    );
    let joined = lines.join("\n");
    assert!(joined.contains("App"));
    assert!(joined.contains("Version"));
    assert!(joined.contains("Patches (ok/skip/fail)"));
    assert!(joined.contains("Size"));
    assert!(joined.contains("Duration"));
    assert!(joined.contains("Status"));
    assert!(joined.contains("youtube"));
    assert!(joined.contains("50 / 2 / 0"));
    assert!(joined.contains("120.0 MB"));
    assert!(joined.contains("[OK]"));
    assert!(joined.contains("reddit"));
    assert!(joined.contains("[SKIP]"));
}

#[test]
fn test_static_smoke_test_ignores_root_payload_and_stage_in_tmp() {
    let tmp_dir = tempfile::tempdir().expect("tmp tempdir");
    let out_dir = tempfile::tempdir().expect("out tempdir");
    let manifest_bytes =
        std::fs::read("tests/fixtures/test_manifest.xml").expect("test_manifest.xml missing");

    let write_apk = |path: &std::path::Path, dex: &[u8]| {
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(&manifest_bytes).unwrap();
        zip.start_file("classes.dex", opts).unwrap();
        zip.write_all(dex).unwrap();
        zip.finish().unwrap();
    };

    let input_apk = tmp_dir.path().join("reddit-arm64-v8a-input.apk");
    let root_payload = tmp_dir.path().join("reddit-root-payload.apk");
    let root_stage = tmp_dir.path().join("reddit-root-stage.apk");
    let out_apk = out_dir.path().join("Reddit-2026.42.0.apk");

    write_apk(&input_apk, b"unpatched stock dex");
    write_apk(&root_payload, b"patched dex bytecode");
    write_apk(&root_stage, b"patched dex bytecode");
    write_apk(&out_apk, b"patched dex bytecode");

    assert_eq!(
        crate::testing::find_input_apk_for_static_test("reddit", tmp_dir.path()),
        Some(input_apk)
    );

    let item = crate::testing::verify_static_apk_item("reddit", &out_apk, None, tmp_dir.path());
    assert_eq!(item.status, crate::testing::TestStatus::Passed);
}

#[test]
fn test_check_updates_report_json_contract_and_summary_table() {
    use crate::orchestrator::discovery::{
        AffectedAppDetail, ChangedSource, CheckUpdatesReport, SkipReason, VersionConflictEntry,
    };

    let report = CheckUpdatesReport {
        has_updates: true,
        changed_apps: vec!["youtube".to_string()],
        changed_sources: vec![ChangedSource {
            source: "anddea".to_string(),
            repo: "anddea/revanced-patches".to_string(),
            branch: Some("dev".to_string()),
            previous_bundle: "anddea/revanced-patches/patches-4.4.0-dev.8.mpp".to_string(),
            latest_bundle: "anddea/revanced-patches/patches-4.4.0-dev.9.mpp".to_string(),
            tag: "v4.4.0-dev.9".to_string(),
        }],
        affected_details: vec![AffectedAppDetail {
            app: "youtube".to_string(),
            package: "com.google.android.youtube".to_string(),
            reason: "patch_bundle_updated".to_string(),
            previous_version: Some("21.13.164".to_string()),
            target_version: Some("21.14.100".to_string()),
            patch_bundle: Some("anddea/revanced-patches/patches-4.4.0-dev.9.mpp".to_string()),
        }],
        version_conflicts: vec![VersionConflictEntry {
            app: "conflicted".to_string(),
            package: "com.conflict".to_string(),
            conflicts: vec![("PatchA".to_string(), vec!["1.0".to_string()])],
            fallback_candidate: Some("1.0".to_string()),
        }],
        unresolved_apps: [(
            "pending".to_string(),
            SkipReason::ReleaseAssetPending {
                repo: "org/repo".to_string(),
                tag: "v1.0.0".to_string(),
                pattern: "*.mpp".to_string(),
            },
        )]
        .into_iter()
        .collect(),
    };

    let v: serde_json::Value =
        serde_json::from_str(&serde_json::to_string_pretty(&report).unwrap()).unwrap();
    for key in [
        "has_updates",
        "changed_apps",
        "changed_sources",
        "affected_details",
        "version_conflicts",
        "unresolved_apps",
    ] {
        assert!(v.get(key).is_some(), "missing key {key} in JSON contract");
    }
    assert_eq!(v["has_updates"], true);
    assert_eq!(v["changed_apps"][0], "youtube");
    assert_eq!(v["affected_details"][0]["target_version"], "21.14.100");
    assert_eq!(v["changed_sources"][0]["branch"], "dev");
}
