use base64::Engine;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use zip::write::SimpleFileOptions;

/// Minimal Java 8 bytecode (`FakeMorpheCli`) that reads `META-INF/patches-metadata.txt`
/// (or `META-INF/patches-metadata-experimental.txt` when `-x` is passed) from the zip
/// given by `--patches=<path>`. Exits non-zero if `META-INF/fail.txt` exists.
const FAKE_MORPHE_CLI_CLASS_B64: &str = concat!(
    "yv66vgAAADQAZwoAAgADBwAEDAAFAAYBABBqYXZhL2xhbmcvT2JqZWN0AQAGPGluaXQ+AQADKClWCgAI",
    "AAkHAAoMAAsADAEAE2phdmEvaW8vSW5wdXRTdHJlYW0BAARyZWFkAQAFKFtCKUkKAA4ADwcAEAwAEQAS",
    "AQAUamF2YS9pby9PdXRwdXRTdHJlYW0BAAV3cml0ZQEAByhbQklJKVYIABQBAAotLXBhdGNoZXM9CgAW",
    "ABcHABgMABkAGgEAEGphdmEvbGFuZy9TdHJpbmcBAApzdGFydHNXaXRoAQAVKExqYXZhL2xhbmcvU3Ry",
    "aW5nOylaCgAWABwMAB0AHgEACXN1YnN0cmluZwEAFShJKUxqYXZhL2xhbmcvU3RyaW5nOwgAIAEAAi14",
    "CgAWACIMACMAJAEABmVxdWFscwEAFShMamF2YS9sYW5nL09iamVjdDspWgoAJgAnBwAoDAApACoBABBq",
    "YXZhL2xhbmcvU3lzdGVtAQAEZXhpdAEABChJKVYHACwBABVqYXZhL3V0aWwvemlwL1ppcEZpbGUKACsA",
    "LgwABQAvAQAVKExqYXZhL2xhbmcvU3RyaW5nOylWCAAxAQARTUVUQS1JTkYvZmFpbC50eHQKACsAMwwA",
    "NAA1AQAIZ2V0RW50cnkBACwoTGphdmEvbGFuZy9TdHJpbmc7KUxqYXZhL3V0aWwvemlwL1ppcEVudHJ5",
    "OwoAKwA3DAA4ADkBAA5nZXRJbnB1dFN0cmVhbQEALyhMamF2YS91dGlsL3ppcC9aaXBFbnRyeTspTGph",
    "dmEvaW8vSW5wdXRTdHJlYW07CQAmADsMADwAPQEAA2VycgEAFUxqYXZhL2lvL1ByaW50U3RyZWFtOwoA",
    "PwBABwBBDABCAEMBAA1GYWtlTW9ycGhlQ2xpAQAEY29weQEALihMamF2YS9pby9JbnB1dFN0cmVhbTtM",
    "amF2YS9pby9PdXRwdXRTdHJlYW07KVYKAAgARQwARgAGAQAFY2xvc2UHAEgBABNqYXZhL2xhbmcvVGhy",
    "b3dhYmxlCgBHAEoMAEsATAEADWFkZFN1cHByZXNzZWQBABgoTGphdmEvbGFuZy9UaHJvd2FibGU7KVYI",
    "AE4BACpNRVRBLUlORi9wYXRjaGVzLW1ldGFkYXRhLWV4cGVyaW1lbnRhbC50eHQIAFABAB1NRVRBLUlO",
    "Ri9wYXRjaGVzLW1ldGFkYXRhLnR4dAkAJgBSDABTAD0BAANvdXQKACsARQEABENvZGUBAA9MaW5lTnVt",
    "YmVyVGFibGUBAA1TdGFja01hcFRhYmxlBwBZAQACW0IBAApFeGNlcHRpb25zBwBcAQATamF2YS9pby9J",
    "T0V4Y2VwdGlvbgEABG1haW4BABYoW0xqYXZhL2xhbmcvU3RyaW5nOylWBwBgAQATW0xqYXZhL2xhbmcv",
    "U3RyaW5nOwcAYgEAFmphdmEvdXRpbC96aXAvWmlwRW50cnkHAGQBABNqYXZhL2xhbmcvRXhjZXB0aW9u",
    "AQAKU291cmNlRmlsZQEAEkZha2VNb3JwaGVDbGkuamF2YQAhAD8AAgAAAAAAAwABAAUABgABAFUAAAAd",
    "AAEAAQAAAAUqtwABsQAAAAEAVgAAAAYAAQAAAAQACgBCAEMAAgBVAAAAUgAEAAQAAAAcERAAvAhNKiy2",
    "AAdZPgKfAA0rLAMdtgANp//usQAAAAIAVgAAABIABAAAAAYABgAIABEACQAbAAsAVwAAAAwAAvwABgcA",
    "WPwAFAEAWgAAAAQAAQBbAAkAXQBeAAIAVQAAAqoAAwAJAAABEQFMAz0qTi2+NgQDNgUVBRUEogAwLRUF",
    "MjoGGQYSE7YAFZkADhkGEAq2ABtMpwAPEh8ZBrYAIZkABQQ9hAUBp//PK8cABwW4ACW7ACtZK7cALU4t",
    "EjC2ADI6BBkExgA/LRkEtgA2OgUZBbIAOrgAPhkFxgAmGQW2AESnAB46BhkFxgAUGQW2AESnAAw6BxkG",
    "GQe2AEkZBr8EuAAlAToFHJkACy0STbYAMjoFGQXHAAstEk+2ADI6BRkFxgA7LRkFtgA2OgYZBrIAUbgA",
    "PhkGxgAmGQa2AESnAB46BxkGxgAUGQa2AESnAAw6CBkHGQi2AEkZB78ttgBUpwAYOgQttgBUpwAMOgUZ",
    "BBkFtgBJGQS/sQAGAGcAbwB8AEcAgwCIAIsARwDEAMwA2QBHAOAA5QDoAEcAUgD0APsARwD9AQEBBABH",
    "AAIAVgAAAH4AHwAAAA4AAgAPAAQAEAAaABEAJAASAC8AEwA5ABQAOwAQAEEAFwBFABgASQAaAFIAGwBa",
    "ABwAXwAdAGcAHgBvAB8AfAAdAJcAIACbACIAngAjAKIAJACqACYArwAnALcAKQC8ACoAxAArAMwALADZ",
    "ACoA9AAuAPsAGgEQAC8AVwAAANMAFP8ADQAGBwBfBwAWAQcAXwEBAAD8ACEHABb6AAv4AAUH/wAyAAYH",
    "AF8HABYBBwArBwBhBwAIAAEHAEf/AA4ABwcAXwcAFgEHACsHAGEHAAgHAEcAAQcARwj5AAID/AAOBwBh",
    "DP8AIQAHBwBfBwAWAQcAKwcAYQcAYQcACAABBwBH/wAOAAgHAF8HABYBBwArBwBhBwBhBwAIBwBHAAEH",
    "AEcI/wACAAQHAF8HABYBBwArAABGBwBH/wAIAAUHAF8HABYBBwArBwBHAAEHAEcI+QACAFoAAAAEAAEA",
    "YwABAGUAAAACAGY=",
);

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
    panic!("python3/python required for apps.json schema validation test");
}

fn write_zip(path: &Path, entries: &[(&str, Vec<u8>)]) {
    let f = std::fs::File::create(path).expect("create zip");
    let mut z = zip::ZipWriter::new(f);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in entries {
        z.start_file(*name, opts).expect("start zip entry");
        z.write_all(bytes).expect("write zip entry");
    }
    z.finish().expect("finish zip");
}

fn make_class_bytes(utf8_entries: &[&str]) -> Vec<u8> {
    let cp_count = (utf8_entries.len() + 1) as u16;
    let mut out = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61];
    out.extend_from_slice(&cp_count.to_be_bytes());
    for entry in utf8_entries {
        out.push(1);
        out.extend_from_slice(&(entry.len() as u16).to_be_bytes());
        out.extend_from_slice(entry.as_bytes());
    }
    out
}

fn setup_isolated_env(root: &Path) -> (PathBuf, PathBuf) {
    let cfg_dir = root.join("config");
    let tools_dir = root.join("tools");
    std::fs::create_dir_all(&cfg_dir).expect("create config dir");
    std::fs::create_dir_all(&tools_dir).expect("create tools dir");

    let class_bytes = base64::engine::general_purpose::STANDARD
        .decode(FAKE_MORPHE_CLI_CLASS_B64)
        .expect("decode fake morphe-cli class");
    write_zip(
        &tools_dir.join("morphe-cli.jar"),
        &[
            (
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nMain-Class: FakeMorpheCli\r\n".to_vec(),
            ),
            ("FakeMorpheCli.class", class_bytes),
        ],
    );

    let tools_yaml = tools_dir.to_string_lossy().replace('\\', "/");
    std::fs::write(cfg_dir.join("apps.yaml"), "apps: {}\n").expect("write apps.yaml");
    std::fs::write(cfg_dir.join("sources.yaml"), "patch_sources: {}\n")
        .expect("write sources.yaml");
    std::fs::write(
        cfg_dir.join("build.yaml"),
        format!("build:\n  tools_dir: \"{tools_yaml}\"\n"),
    )
    .expect("write build.yaml");

    (cfg_dir, tools_dir)
}

#[test]
fn test_inspect_mpp_help() {
    let bin = env!("CARGO_BIN_EXE_revancex");
    let out = Command::new(bin)
        .args(["inspect-mpp", "--help"])
        .output()
        .expect("run revancex inspect-mpp --help");
    assert!(
        out.status.success(),
        "inspect-mpp --help failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--diff"), "missing --diff in:\n{stdout}");
    assert!(
        stdout.contains("--package"),
        "missing --package in:\n{stdout}"
    );
    assert!(
        stdout.contains("--include-experimental"),
        "missing --include-experimental in:\n{stdout}"
    );
    assert!(
        stdout.contains("--cli-jar"),
        "missing --cli-jar in:\n{stdout}"
    );
    assert!(stdout.contains("--json"), "missing --json in:\n{stdout}");
}

fn run_inspect_json(cfg_dir: &Path, args: &[&str]) -> serde_json::Value {
    let bin = env!("CARGO_BIN_EXE_revancex");
    let mut cmd = Command::new(bin);
    cmd.args(["--config-dir", cfg_dir.to_str().unwrap(), "inspect-mpp"]);
    cmd.args(args);
    let out = cmd.output().expect("run revancex inspect-mpp");
    assert!(
        out.status.success(),
        "inspect-mpp {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse inspect-mpp json")
}

fn write_synthetic_summary_mpp(mpp_path: &Path) {
    let stable_meta = "\
INFO: Index: 0
Name: Universal Helper
Description: Applies to any target app.
Enabled: false

INFO: Index: 1
Name: Alpha Ads
Description: Removes ads in Alpha.
Enabled: true
Compatible packages:
\tPackage name: com.example.alpha
\tCompatible versions:
\t\t1.0.0
\t\t1.2.0
\tVersion codes:
\t\t1.0.0: ARM64_V8A=1001, ARMEABI_V7A=1000
\t\t1.2.0: ARM64_V8A=1201

INFO: Index: 2
Name: Alpha Theme
Description: Optional dark theme.
Enabled: false
Compatible packages:
\tPackage name: com.example.alpha
\tCompatible versions:
\t\t1.2.0

INFO: Index: 3
Name: Beta Unlock
Description: Unconstrained unlock for Beta.
Enabled: true
Compatible packages:
\tPackage name: com.example.beta
";

    let experimental_meta = format!(
        "{stable_meta}\n\
INFO: Index: 1\n\
Name: Alpha Ads\n\
Enabled: true\n\
Compatible packages:\n\
\tPackage name: com.example.alpha\n\
\tCompatible versions:\n\
\t\t1.0.0\n\
\t\t1.2.0\n\
\t\t2.0.0-beta.1\n\
\tVersion codes:\n\
\t\t2.0.0-beta.1: ARM64_V8A=2001\n\
\n\
INFO: Index: 4\n\
Name: Gamma Experimental\n\
Enabled: true\n\
Compatible packages:\n\
\tPackage name: com.example.gamma\n\
\tCompatible versions:\n\
\t\t0.9.0\n\
\tVersion codes:\n\
\t\t0.9.0: ARM64_V8A=900\n"
    );

    write_zip(
        mpp_path,
        &[
            (
                "META-INF/patches-metadata.txt",
                stable_meta.as_bytes().to_vec(),
            ),
            (
                "META-INF/patches-metadata-experimental.txt",
                experimental_meta.as_bytes().to_vec(),
            ),
            (
                "patches/alpha/Ads.class",
                make_class_bytes(&["com.example.alpha", "extensions/alpha.mpe"]),
            ),
            ("extensions/alpha.mpe", b"alpha-ext-v1".to_vec()),
        ],
    );
}

fn assert_stable_summary(summary: &serde_json::Value) {
    assert_eq!(summary["total_patches"], 4);
    assert_eq!(summary["total_packages"], 2);
    assert_eq!(
        summary["universal_patches"],
        serde_json::json!(["Universal Helper"])
    );

    let alpha = &summary["apps"]["com.example.alpha"];
    assert_eq!(alpha["patch_count"], 2);
    assert_eq!(alpha["default_patch_count"], 1);
    assert_eq!(
        alpha["stable_versions"],
        serde_json::json!(["1.0.0", "1.2.0"])
    );
    assert_eq!(alpha["experimental_versions"], serde_json::json!([]));
    assert_eq!(alpha["all_versions"], serde_json::json!(["1.0.0", "1.2.0"]));
    assert_eq!(alpha["latest_stable_version"], "1.2.0");
    assert_eq!(alpha["latest_version"], "1.2.0");
    assert_eq!(alpha["version_codes"]["1.0.0"]["ARM64_V8A"], 1001);
    assert_eq!(alpha["version_codes"]["1.0.0"]["ARMEABI_V7A"], 1000);
    assert_eq!(alpha["version_codes"]["1.2.0"]["ARM64_V8A"], 1201);
    assert_eq!(alpha["unconstrained"], false);

    let beta = &summary["apps"]["com.example.beta"];
    assert_eq!(beta["patch_count"], 1);
    assert_eq!(beta["unconstrained"], true);
    assert!(beta["latest_stable_version"].is_null());
}

fn assert_experimental_summary(exp_summary: &serde_json::Value) {
    assert_eq!(exp_summary["total_packages"], 3);
    let exp_alpha = &exp_summary["apps"]["com.example.alpha"];
    assert_eq!(
        exp_alpha["stable_versions"],
        serde_json::json!(["1.0.0", "1.2.0"])
    );
    assert_eq!(
        exp_alpha["experimental_versions"],
        serde_json::json!(["2.0.0-beta.1"])
    );
    assert_eq!(
        exp_alpha["all_versions"],
        serde_json::json!(["1.0.0", "1.2.0", "2.0.0-beta.1"])
    );
    assert_eq!(exp_alpha["latest_stable_version"], "1.2.0");
    assert_eq!(exp_alpha["latest_version"], "2.0.0-beta.1");
    assert_eq!(
        exp_alpha["version_codes"]["2.0.0-beta.1"]["ARM64_V8A"],
        2001
    );

    let gamma = &exp_summary["apps"]["com.example.gamma"];
    assert_eq!(gamma["stable_versions"], serde_json::json!([]));
    assert_eq!(gamma["experimental_versions"], serde_json::json!(["0.9.0"]));
    assert_eq!(gamma["version_codes"]["0.9.0"]["ARM64_V8A"], 900);
}

#[test]
fn test_inspect_mpp_json_and_include_experimental() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (cfg_dir, tools_dir) = setup_isolated_env(tmp.path());
    let mpp_path = tools_dir.join("synthetic.mpp");
    write_synthetic_summary_mpp(&mpp_path);
    let mpp_str = mpp_path.to_str().unwrap();

    let summary = run_inspect_json(&cfg_dir, &[mpp_str, "--json"]);
    assert_stable_summary(&summary);

    let exp_summary = run_inspect_json(&cfg_dir, &[mpp_str, "--include-experimental", "--json"]);
    assert_experimental_summary(&exp_summary);

    let filtered = run_inspect_json(
        &cfg_dir,
        &[mpp_str, "--package", "com.example.alpha", "--json"],
    );
    assert_eq!(filtered["total_packages"], 1);
    assert!(filtered["apps"]["com.example.alpha"].is_object());
    assert!(filtered["apps"].get("com.example.beta").is_none());
}

#[test]
fn test_inspect_mpp_requires_trusted_tools_dir_or_explicit_cli_jar() {
    let bin = env!("CARGO_BIN_EXE_revancex");
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_dir = tmp.path().join("config");
    let empty_tools_dir = tmp.path().join("empty_tools");
    let untrusted_dir = tmp.path().join("untrusted");
    std::fs::create_dir_all(&cfg_dir).expect("create config dir");
    std::fs::create_dir_all(&empty_tools_dir).expect("create empty tools dir");
    std::fs::create_dir_all(&untrusted_dir).expect("create untrusted dir");

    let tools_yaml = empty_tools_dir.to_string_lossy().replace('\\', "/");
    std::fs::write(cfg_dir.join("apps.yaml"), "apps: {}\n").expect("write apps.yaml");
    std::fs::write(cfg_dir.join("sources.yaml"), "patch_sources: {}\n")
        .expect("write sources.yaml");
    std::fs::write(
        cfg_dir.join("build.yaml"),
        format!("build:\n  tools_dir: \"{tools_yaml}\"\n"),
    )
    .expect("write build.yaml");

    let class_bytes = base64::engine::general_purpose::STANDARD
        .decode(FAKE_MORPHE_CLI_CLASS_B64)
        .expect("decode fake morphe-cli class");
    let adjacent_jar = untrusted_dir.join("morphe-cli.jar");
    write_zip(
        &adjacent_jar,
        &[
            (
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nMain-Class: FakeMorpheCli\r\n".to_vec(),
            ),
            ("FakeMorpheCli.class", class_bytes),
        ],
    );

    let mpp_path = untrusted_dir.join("synthetic.mpp");
    write_synthetic_summary_mpp(&mpp_path);
    let mpp_str = mpp_path.to_str().unwrap();

    // Without --cli-jar, an adjacent morphe-cli.jar next to the .mpp MUST NOT be executed.
    let denied = Command::new(bin)
        .args([
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "inspect-mpp",
            mpp_str,
            "--json",
        ])
        .output()
        .expect("run inspect-mpp without --cli-jar");
    assert!(
        !denied.status.success(),
        "expected inspect-mpp to reject adjacent untrusted morphe-cli.jar, got stdout:\n{}",
        String::from_utf8_lossy(&denied.stdout)
    );
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        stderr.contains("morphe-cli.jar not found at")
            && stderr.contains("run 'revancex download-tools' first"),
        "unexpected error without --cli-jar:\n{stderr}"
    );

    // Passing explicit --cli-jar succeeds and produces the expected summary.
    let summary = run_inspect_json(
        &cfg_dir,
        &[
            mpp_str,
            "--cli-jar",
            adjacent_jar.to_str().unwrap(),
            "--json",
        ],
    );
    assert_stable_summary(&summary);
}

#[test]
fn test_inspect_mpp_diff_json() {
    let bin = env!("CARGO_BIN_EXE_revancex");
    let tmp = tempfile::tempdir().expect("tempdir");
    let (cfg_dir, tools_dir) = setup_isolated_env(tmp.path());

    let old_meta = "\
Name: UnchangedPatch
Enabled: true
Compatible packages:
\tPackage name: com.example.unchanged
\tCompatible versions:
\t\t5.0.0

Name: UpdatedPatch
Enabled: true
Compatible packages:
\tPackage name: com.example.updated
\tCompatible versions:
\t\t1.0.0

Name: RemovedPatch
Enabled: true
Compatible packages:
\tPackage name: com.example.removed
\tCompatible versions:
\t\t3.0.0
";

    let new_meta = "\
Name: UnchangedPatch
Enabled: true
Compatible packages:
\tPackage name: com.example.unchanged
\tCompatible versions:
\t\t5.0.0

Name: UpdatedPatch
Enabled: true
Compatible packages:
\tPackage name: com.example.updated
\tCompatible versions:
\t\t1.0.0
\t\t1.1.0

Name: AddedPatch
Enabled: true
Compatible packages:
\tPackage name: com.example.added
\tCompatible versions:
\t\t2.0.0
";

    let old_mpp = tools_dir.join("old.mpp");
    let new_mpp = tools_dir.join("new.mpp");

    let unchanged_cls = make_class_bytes(&["com.example.unchanged", "extensions/unchanged.mpe"]);
    let updated_cls_v1 = make_class_bytes(&["com.example.updated", "extensions/updated.mpe"]);
    let mut updated_cls_v2 = updated_cls_v1.clone();
    updated_cls_v2.extend_from_slice(b"v2");
    let removed_cls = make_class_bytes(&["com.example.removed"]);
    let added_cls = make_class_bytes(&["com.example.added"]);

    write_zip(
        &old_mpp,
        &[
            (
                "META-INF/patches-metadata.txt",
                old_meta.as_bytes().to_vec(),
            ),
            ("classes.dex", b"root-dex-old".to_vec()),
            ("patches/unchanged/Main.class", unchanged_cls.clone()),
            ("patches/updated/Main.class", updated_cls_v1),
            ("patches/removed/Main.class", removed_cls),
            ("extensions/unchanged.mpe", b"unchanged-ext".to_vec()),
            ("extensions/updated.mpe", b"updated-ext-v1".to_vec()),
        ],
    );
    write_zip(
        &new_mpp,
        &[
            (
                "META-INF/patches-metadata.txt",
                new_meta.as_bytes().to_vec(),
            ),
            ("classes.dex", b"root-dex-new-mirror".to_vec()),
            ("patches/unchanged/Main.class", unchanged_cls),
            ("patches/updated/Main.class", updated_cls_v2),
            ("patches/added/Main.class", added_cls),
            ("extensions/unchanged.mpe", b"unchanged-ext".to_vec()),
            ("extensions/updated.mpe", b"updated-ext-v2".to_vec()),
        ],
    );

    let out = Command::new(bin)
        .args([
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "inspect-mpp",
            new_mpp.to_str().unwrap(),
            "--diff",
            old_mpp.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run inspect-mpp --diff --json");
    assert!(
        out.status.success(),
        "inspect-mpp --diff --json failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let diff: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("parse bundle diff json");
    let added = diff["added_apps"].as_array().expect("added_apps array");
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["package"], "com.example.added");
    assert_eq!(added[0]["latest_version"], "2.0.0");

    assert_eq!(
        diff["removed_apps"],
        serde_json::json!(["com.example.removed"])
    );
    assert_eq!(
        diff["unchanged_apps"],
        serde_json::json!(["com.example.unchanged"])
    );

    let updated = diff["updated_apps"].as_array().expect("updated_apps array");
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0]["package"], "com.example.updated");
    assert_eq!(updated[0]["versions_added"], serde_json::json!(["1.1.0"]));
    assert_eq!(updated[0]["versions_removed"], serde_json::json!([]));
    assert_eq!(updated[0]["code_changed"], true);
    assert_eq!(updated[0]["extension_changed"], true);
    assert_eq!(updated[0]["previous_latest_version"], "1.0.0");
    assert_eq!(updated[0]["new_latest_version"], "1.1.0");
}

#[test]
fn test_cli_gen_apps_json_determinism_and_schema_validation() {
    let bin = env!("CARGO_BIN_EXE_revancex");
    let py = find_python();
    let tmp = tempfile::tempdir().expect("tempdir");

    let out1 = tmp.path().join("apps1.json");
    let out2 = tmp.path().join("apps2.json");
    let upd1 = tmp.path().join("upd1");
    let upd2 = tmp.path().join("upd2");

    for (out_path, upd_dir) in [(&out1, &upd1), (&out2, &upd2)] {
        let res = Command::new(bin)
            .args([
                "gen-apps-json",
                "--out",
                out_path.to_str().unwrap(),
                "--update-dir",
                upd_dir.to_str().unwrap(),
            ])
            .output()
            .expect("run revancex gen-apps-json");
        assert!(
            res.status.success(),
            "gen-apps-json failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        );
    }

    let bytes1 = std::fs::read(&out1).expect("read apps1.json");
    let bytes2 = std::fs::read(&out2).expect("read apps2.json");
    assert_eq!(
        bytes1, bytes2,
        "revancex gen-apps-json must produce byte-identical deterministic output"
    );

    let validate = Command::new(py)
        .args([
            "scripts/validate_apps_json.py",
            out1.to_str().unwrap(),
            "docs/apps.schema.json",
        ])
        .output()
        .expect("run validate_apps_json.py");
    assert!(
        validate.status.success(),
        "validate_apps_json.py failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&validate.stdout),
        String::from_utf8_lossy(&validate.stderr)
    );
}
