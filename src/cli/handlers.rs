use crate::config::{self, Config};
use crate::testing::TestStatus;
use crate::{builder, module, orchestrator, pages, patcher, report, testing, ui, utils};
use anyhow::{Context, Result};
use std::path::Path;

pub struct BuildCmdArgs {
    pub apps: String,
    pub arch: String,
    pub mode: Option<String>,
    pub output: String,
    pub force: bool,
    pub keep_going: bool,
    pub report: Option<String>,
}

pub async fn handle_build(config: &Config, args: BuildCmdArgs) -> Result<()> {
    utils::check_java_version(config.build.java_min_version)?;
    let output_dir = if args.output != "./output" {
        args.output
    } else {
        config.build.output_dir.clone()
    };
    let summary = orchestrator::build_apps(
        config,
        &args.apps,
        &args.arch,
        args.mode.as_deref(),
        &output_dir,
        args.force,
    )
    .await?;

    let report_path = args
        .report
        .unwrap_or_else(|| format!("{output_dir}/BUILD_REPORT.json"));
    utils::write_build_report(&summary, &report_path)?;

    let allow_fail = |id: &str| {
        config
            .apps
            .get(id)
            .map(|a| a.allow_build_failure)
            .unwrap_or(false)
    };
    let has_failures = summary.failed.iter().any(|(id, _)| !allow_fail(id))
        || summary
            .reports
            .iter()
            .any(|(id, r)| r.status != "success" && !allow_fail(id));

    orchestrator::print_summary(config, &summary);
    if has_failures && !args.keep_going {
        ui::exit(1);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_module(
    config: &Config,
    single: bool,
    bundle: bool,
    apps: String,
    include_webui: bool,
    no_webui: bool,
    output: String,
    version_code: Option<i32>,
    release_tag: Option<String>,
) -> Result<()> {
    let effective_webui = include_webui && !no_webui;
    let build_opts = module::ModuleBuildOptions {
        version_code,
        release_tag,
        include_webui: effective_webui,
    };
    if single {
        module::single::build_single_module_with_options(config, &apps, &output, &build_opts)
            .await?;
    }
    if bundle {
        module::bundle::build_bundle_module_with_options(
            config,
            &apps,
            effective_webui,
            &output,
            &build_opts,
        )
        .await?;
    }
    Ok(())
}

async fn check_online_url(
    client: &reqwest::Client,
    id: &str,
    field: &str,
    url: &str,
) -> Option<String> {
    ui::info(&format!("validating {field} for {id}: {url}"));
    match client.head(url).send().await {
        Ok(resp) => {
            let st = resp.status();
            if st == reqwest::StatusCode::NOT_FOUND || st == reqwest::StatusCode::GONE {
                Some(format!("App '{id}' {field} {url} returned {st}"))
            } else {
                None
            }
        }
        Err(e) => Some(format!("App '{id}' {field} {url} request failed: {e}")),
    }
}

pub async fn handle_validate(
    config: &Config,
    strict: bool,
    online: bool,
    apps: Option<String>,
) -> Result<()> {
    config::validate_yaml_duplicates(&config.paths.config_dir)?;
    config::validate_config(config, strict)?;
    let target_apps = apps
        .as_deref()
        .map(|a| orchestrator::resolver::resolve_targets(config, a))
        .transpose()?;
    let warnings =
        patcher::metadata::validate_patch_compatibilities(config, target_apps.as_deref()).await;
    for w in &warnings {
        ui::warn_once(w);
    }
    if strict && !warnings.is_empty() {
        anyhow::bail!("Strict validation failed: {} warning(s)", warnings.len());
    }
    if online {
        let client = utils::make_browser_client(config)?;
        let mut failures = Vec::new();
        for (id, app) in &config.apps {
            if !app.enabled
                || target_apps
                    .as_ref()
                    .is_some_and(|targets| !targets.iter().any(|t| t == id))
            {
                continue;
            }
            for (field, url_opt) in [
                ("uptodown_url", app.uptodown_url.as_deref()),
                ("apkmirror_url", app.apkmirror_url.as_deref()),
            ] {
                if let Some(url) = url_opt {
                    if let Some(err) = check_online_url(&client, id, field, url).await {
                        failures.push(err);
                    }
                }
            }
        }
        if !failures.is_empty() {
            for f in &failures {
                ui::item(ui::Status::Fail, "validate", "", f, None);
            }
            anyhow::bail!(
                "Online URL validation failed with {} error(s)",
                failures.len()
            );
        }
        ui::item_ok("validate", "", "online URL validation passed", None);
    }
    Ok(())
}

pub fn handle_clean(config: &Config, all: bool, stale_tools: bool) -> Result<()> {
    if stale_tools {
        utils::clean_stale_tools(config)
    } else {
        utils::cache::clean_cache(config, all)
    }
}

pub async fn handle_download_tools(config: &Config, apps: String) -> Result<()> {
    utils::check_java_version(config.build.java_min_version)?;
    let targets = orchestrator::resolver::resolve_targets(config, &apps)?;
    let client = utils::make_github_client(config)?;
    let summary = utils::download_tools(config, Some(&targets), &client).await?;
    if summary.tools_changed {
        if let Ok(path) = std::env::var("GITHUB_OUTPUT") {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                use std::io::Write;
                utils::warn_io(
                    writeln!(file, "tools_changed=true"),
                    &format!("Writing tools_changed to GITHUB_OUTPUT ({path})"),
                );
            }
        }
    }
    Ok(())
}

pub fn handle_gen_apps_json(
    config: &Config,
    opts: pages::GenAppsJsonOptions,
    out: String,
    update_dir: String,
) -> Result<()> {
    let json = pages::generate_apps_json_with_options(config, &opts)?;
    if let Some(parent) = Path::new(&out).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(&out, &json)?;
    println!("{out} written ({} bytes)", json.len());
    if !update_dir.trim().is_empty() {
        let files = pages::generate_ota_endpoints_with_options(config, &opts, &update_dir)?;
        println!("{update_dir} updated ({} file(s))", files.len());
    }
    Ok(())
}

pub async fn handle_fetch_apk(
    config: &Config,
    app: String,
    arch: String,
    dry_run: bool,
    force: bool,
) -> Result<()> {
    let app_cfg = config
        .apps
        .get(&app)
        .ok_or_else(|| anyhow::anyhow!("Unknown app: {app}"))?;
    if dry_run {
        println!("Dry run resolution for {app}:");
        println!("  Package:        {}", app_cfg.package);
        println!("  Patch source:   {}", app_cfg.patch_source);
        println!("  Target arch:    {arch}");
        println!("  Direct APK URL: {:?}", app_cfg.apk_url);
        println!("  Archive URL:    {:?}", app_cfg.archive_url);
        println!("  APKMirror URL:  {:?}", app_cfg.apkmirror_url);
        println!("  Uptodown URL:   {:?}", app_cfg.uptodown_url);
        return Ok(());
    }
    std::fs::create_dir_all(&config.build.temp_dir)?;
    let net = crate::net::SharedNet::new(config)?;
    let path = builder::fetch_apk(config, &app, app_cfg, &arch, force, None, &net)
        .await?
        .path;
    let size = std::fs::metadata(&path)?.len();
    println!("SUCCESS: {app} downloaded to {path} ({size} bytes)");
    Ok(())
}

pub async fn handle_patches(config: &Config, app: String, mode: String, json: bool) -> Result<()> {
    let app_cfg = config
        .apps
        .get(&app)
        .ok_or_else(|| anyhow::anyhow!("Unknown app: {app}"))?;
    let is_root = mode.eq_ignore_ascii_case("root");
    let mpp_path = patcher::metadata::resolve_mpp_path(config, app_cfg);
    let meta = if let Some(ref p) = mpp_path {
        patcher::metadata::load_for_app(config, app_cfg, p)
            .await
            .ok()
    } else {
        None
    };
    let plan = patcher::plan::resolve(
        app_cfg,
        is_root,
        meta.as_ref(),
        None,
        &config.build.patcher.rules,
        &config.build.patcher.auto_disable,
    );
    if json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
    } else {
        println!("Plan for {app} (mode: {mode}):");
        println!("  Included ({}): {:?}", plan.included.len(), plan.included);
        println!("  Excluded ({}): {:?}", plan.excluded.len(), plan.excluded);
        println!("  Auto-disabled: {}", plan.auto_disabled.len());
        for d in &plan.auto_disabled {
            println!("    - {}: {:?}", d.name, d.reason);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_test(
    config: &Config,
    apps: String,
    output: String,
    require_device: bool,
    startup_grace_secs: u64,
    install_timeout_secs: u64,
    json: bool,
    continue_on_error: bool,
    fail_threshold: Option<u32>,
    test_report_out: Option<String>,
) -> Result<()> {
    let report = testing::run_device_tests(
        &apps,
        &output,
        require_device,
        startup_grace_secs,
        install_timeout_secs,
        &config.paths,
    )
    .await?;

    let filter_report = testing::filter_release_artifacts(&output, &report)?;
    let report_path = test_report_out.or_else(|| {
        Path::new(&output)
            .exists()
            .then(|| format!("{output}/TEST_REPORT.json"))
    });
    if let Some(ref rp) = report_path {
        if let Some(parent) = Path::new(rp).parent() {
            if !parent.as_os_str().is_empty() {
                utils::warn_io(
                    std::fs::create_dir_all(parent),
                    &format!("Creating test report directory {}", parent.display()),
                );
            }
        }
        if let Ok(serialized) = serde_json::to_string_pretty(&report) {
            utils::warn_io(
                std::fs::write(rp, serialized),
                &format!("Writing test report to {rp}"),
            );
        }
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        ui::phase("Smoke test");
        for item in &report.items {
            let reason = item.reason.as_deref().unwrap_or("");
            let strat = item
                .version_strategy
                .as_deref()
                .map(|s| format!(" [strategy: {s}]"))
                .unwrap_or_default();
            let status = match item.status {
                TestStatus::Passed => ui::Status::Ok,
                TestStatus::Failed => ui::Status::Fail,
                TestStatus::Skipped => ui::Status::Skip,
            };
            let suffix = if reason.is_empty() {
                String::new()
            } else {
                format!(" — {reason}")
            };
            ui::item(
                status,
                &item.app,
                "",
                &format!("{}{strat}{suffix}", item.status),
                None,
            );
        }
        for excl in &filter_report.excluded_apps {
            ui::warn_once(&format!(
                "excluded from release: {}: {}",
                excl.app, excl.reason
            ));
        }
        ui::item(
            ui::Status::Info,
            "smoke-test",
            "",
            &format!(
                "{} passed, {} failed, {} skipped",
                report.passed, report.failed, report.skipped
            ),
            None,
        );
        ui::end_phase();
    }

    let total = report.passed + report.failed + report.skipped;
    if testing::should_exit_failure(report.failed, total, continue_on_error, fail_threshold) {
        ui::exit(1);
    }
    Ok(())
}

pub async fn handle_sources_probe(
    config: &Config,
    app: String,
    arch: String,
    version: Option<String>,
) -> Result<()> {
    let app_cfg = config
        .apps
        .get(&app)
        .ok_or_else(|| anyhow::anyhow!("App '{app}' not found in configuration"))?;

    let net = crate::net::SharedNet::new(config)?;
    let mut ctx = crate::sources::SourceCtx::new(&net.browser_client, config);
    ctx.no_redirect_client = Some(&net.no_redirect_client);
    ctx.fetcher = Some(&net.fetcher);
    let registry = crate::sources::default_registry();
    let ordered = crate::sources::source_order(&registry, app_cfg, config);

    println!(
        "{:<14} | {:<8} | {:<16} | {:<25} | {:<6} | REASON/TRACE",
        "SOURCE", "OUTCOME", "VERSION", "HOST", "MS"
    );
    println!(
        "{:-<14}-+-{:-<8}-+-{:-<16}-+-{:-<25}-+-{:-<6}-+-----------------------",
        "", "", "", "", ""
    );

    let mut any_resolved = false;
    for src in ordered {
        let start = std::time::Instant::now();
        let outcome = src.resolve(&ctx, app_cfg, version.as_deref(), &arch).await;
        let elapsed_ms = start.elapsed().as_millis();

        match outcome {
            Ok(Some(res)) => {
                any_resolved = true;
                let host = reqwest::Url::parse(&res.url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_string))
                    .unwrap_or_else(|| "-".to_string());
                let ver = res.version_found.unwrap_or_else(|| "-".to_string());
                println!(
                    "{:<14} | {:<8} | {:<16} | {:<25} | {:<6} | OK",
                    src.name(),
                    "hit",
                    ver,
                    host,
                    elapsed_ms
                );
            }
            Ok(None) => println!(
                "{:<14} | {:<8} | {:<16} | {:<25} | {:<6} | not found",
                src.name(),
                "miss",
                "-",
                "-",
                elapsed_ms
            ),
            Err(e) => println!(
                "{:<14} | {:<8} | {:<16} | {:<25} | {:<6} | {e}",
                src.name(),
                "error",
                "-",
                "-",
                elapsed_ms
            ),
        }
    }

    if !any_resolved {
        ui::exit(1);
    }
    Ok(())
}

pub fn handle_report_check(
    config: &Config,
    path: std::path::PathBuf,
    fail_threshold: Option<u32>,
    r#continue: bool,
) -> Result<()> {
    if !path.exists() {
        anyhow::bail!("Build report not found: {}", path.display());
    }
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;

    let (schema_version, apps, summary) = if let Ok(br) =
        serde_json::from_str::<report::BuildReport>(&content)
    {
        (Some(br.schema_version), br.apps, Some(br.summary))
    } else if let Ok(apps_map) =
        serde_json::from_str::<std::collections::BTreeMap<String, report::AppBuildReport>>(&content)
    {
        (None, apps_map, None)
    } else {
        anyhow::bail!(
            "Failed to parse build report in {} as valid BuildReport",
            path.display()
        );
    };

    let mut bad = Vec::new();
    for (app, rep) in &apps {
        let allow_failure = config.apps.get(app).is_some_and(|a| a.allow_build_failure);
        let has_conflict = rep.version_conflict.is_some();
        let is_failed = !matches!(
            rep.status,
            report::BuildStatus::Success | report::BuildStatus::Degraded
        );
        if (is_failed || has_conflict) && !allow_failure {
            bad.push(format!(
                "{app} (status={}, conflict={has_conflict})",
                rep.status
            ));
        }
    }

    if !bad.is_empty() {
        let total = apps.len().max(1);
        let fail_pct = (bad.len() as f64 / total as f64) * 100.0;
        ui::warn_once(&format!(
            "Build report contains {} failed or unallowed app(s) ({:.1}% of total): {}",
            bad.len(),
            fail_pct,
            bad.join(", ")
        ));
        if report::failure_threshold_exceeded(bad.len(), total, r#continue, fail_threshold)
            .is_some()
        {
            anyhow::bail!(
                "Build report failure threshold exceeded ({:.1}% > {:?}%): {}",
                fail_pct,
                fail_threshold,
                bad.join(", ")
            );
        }
    }

    let ver_str = schema_version.as_deref().unwrap_or("legacy");
    if let Some(s) = summary {
        ui::item_ok(
            "report",
            "",
            &format!(
                "schema v{ver_str} valid: {} total, {} success, {} failed, {} skipped",
                s.total, s.success, s.failed, s.skipped
            ),
            None,
        );
    } else {
        ui::item_ok(
            "report",
            "",
            &format!("schema v{ver_str} valid: all apps within threshold"),
            None,
        );
    }
    Ok(())
}

fn resolve_mpp_input_path(config: &Config, mpp_or_source: &str) -> Result<String> {
    if Path::new(mpp_or_source).is_file() {
        return Ok(mpp_or_source.to_string());
    }
    if let Some(resolved) = config.resolve_patch_source_alias(mpp_or_source) {
        if Path::new(&resolved.bundle_path).is_file() {
            return Ok(resolved.bundle_path);
        }
        anyhow::bail!(
            "Patch source alias '{mpp_or_source}' resolves to '{}' which does not exist on disk (run `revancex download-tools` first)",
            resolved.bundle_path
        );
    }
    anyhow::bail!("MPP bundle file or patch_source alias '{mpp_or_source}' not found")
}

fn filter_summary_by_package(
    mut summary: patcher::metadata::MppBundleSummary,
    package: Option<&str>,
) -> patcher::metadata::MppBundleSummary {
    if let Some(pkg) = package {
        summary.apps.retain(|k, _| k == pkg);
        summary.total_packages = summary.apps.len();
    }
    summary
}

fn print_mpp_summary_table(summary: &patcher::metadata::MppBundleSummary) {
    println!(
        "MPP Bundle: {} ({} patch(es), {} package(s), {} universal)",
        summary.path,
        summary.total_patches,
        summary.total_packages,
        summary.universal_patches.len()
    );
    println!(
        "{:<42} | {:>7} | {:<18} | {:<18} | {:>5} | {:>5}",
        "PACKAGE", "PATCHES", "LATEST STABLE", "LATEST (ALL)", "VERS", "CODES"
    );
    println!(
        "{:-<42}-+-{:-<7}-+-{:-<18}-+-{:-<18}-+-{:-<5}-+-{:-<5}",
        "", "", "", "", "", ""
    );
    for inv in summary.apps.values() {
        let stable = inv
            .latest_stable_version
            .as_deref()
            .unwrap_or(if inv.unconstrained { "any" } else { "-" });
        let latest = inv
            .latest_version
            .as_deref()
            .unwrap_or(if inv.unconstrained { "any" } else { "-" });
        println!(
            "{:<42} | {:>3}/{:<3} | {:<18} | {:<18} | {:>5} | {:>5}",
            inv.package,
            inv.default_patch_count,
            inv.patch_count,
            stable,
            latest,
            inv.all_versions.len(),
            inv.version_codes.len()
        );
    }
}

fn print_mpp_diff_table(diff: &patcher::metadata::MppBundleDiff) {
    println!("MPP Diff: {} -> {}", diff.old_path, diff.new_path);
    println!(
        "  Added: {}, Removed: {}, Updated: {}, Unchanged: {}",
        diff.added_apps.len(),
        diff.removed_apps.len(),
        diff.updated_apps.len(),
        diff.unchanged_apps.len()
    );
    for app in &diff.added_apps {
        println!(
            "  + {} (latest: {}, patches: {})",
            app.package,
            app.latest_version.as_deref().unwrap_or("any"),
            app.patch_count
        );
    }
    for pkg in &diff.removed_apps {
        println!("  - {pkg}");
    }
    for upd in &diff.updated_apps {
        let mut reasons = Vec::new();
        if !upd.versions_added.is_empty() {
            reasons.push(format!("+vers[{}]", upd.versions_added.join(",")));
        }
        if !upd.versions_removed.is_empty() {
            reasons.push(format!("-vers[{}]", upd.versions_removed.join(",")));
        }
        if upd.patches_changed {
            reasons.push("patches".to_string());
        }
        if upd.code_changed {
            reasons.push("code".to_string());
        }
        if upd.extension_changed {
            reasons.push("extension".to_string());
        }
        println!(
            "  ~ {} ({} -> {}) [{}]",
            upd.package,
            upd.previous_latest_version.as_deref().unwrap_or("-"),
            upd.new_latest_version.as_deref().unwrap_or("-"),
            reasons.join(", ")
        );
    }
}

pub struct InspectMppArgs {
    pub mpp_or_source: String,
    pub diff: Option<String>,
    pub package: Option<String>,
    pub include_experimental: bool,
    pub cli_jar: Option<String>,
    pub json: bool,
}

pub async fn handle_inspect_mpp(config: &Config, args: InspectMppArgs) -> Result<()> {
    let new_path = resolve_mpp_input_path(config, &args.mpp_or_source)?;
    let new_patches = patcher::metadata::load_with_cli_jar(
        config,
        &new_path,
        args.include_experimental,
        args.cli_jar.as_deref(),
    )
    .await?;
    let new_summary = filter_summary_by_package(
        patcher::metadata::summarize_mpp_bundle(&new_path, &new_patches),
        args.package.as_deref(),
    );

    if let Some(old_arg) = args.diff {
        let old_path = resolve_mpp_input_path(config, &old_arg)?;
        let old_patches = patcher::metadata::load_with_cli_jar(
            config,
            &old_path,
            args.include_experimental,
            args.cli_jar.as_deref(),
        )
        .await?;
        let old_summary = filter_summary_by_package(
            patcher::metadata::summarize_mpp_bundle(&old_path, &old_patches),
            args.package.as_deref(),
        );
        let old_insp = patcher::metadata::inspect_mpp_bundle(&old_path, &old_patches)?;
        let new_insp = patcher::metadata::inspect_mpp_bundle(&new_path, &new_patches)?;
        let bundle_diff =
            patcher::metadata::diff_mpp_bundles(&old_summary, &old_insp, &new_summary, &new_insp);
        if args.json {
            println!("{}", serde_json::to_string_pretty(&bundle_diff)?);
        } else {
            print_mpp_diff_table(&bundle_diff);
        }
        return Ok(());
    }

    if args.json {
        println!("{}", serde_json::to_string_pretty(&new_summary)?);
    } else {
        print_mpp_summary_table(&new_summary);
    }
    Ok(())
}

pub fn handle_record_build_state(
    config: &Config,
    report: std::path::PathBuf,
    registry: std::path::PathBuf,
    test_report: Option<std::path::PathBuf>,
    cache: Option<std::path::PathBuf>,
) -> Result<()> {
    let cache_path = cache.unwrap_or_else(|| std::path::PathBuf::from(&config.build.version_cache));
    let summary = utils::cache::record_build_state_to_cache(
        config,
        &report,
        &registry,
        test_report.as_deref(),
        &cache_path,
    )?;
    let msg = format!(
        "recorded state to {}: {} app(s) updated, {} failed/skipped, {} source(s) advanced, {} source(s) held",
        summary.cache_path.display(),
        summary.updated_apps.len(),
        summary.skipped_failed_apps.len(),
        summary.updated_sources.len(),
        summary.held_sources.len(),
    );
    ui::item_ok("record-build-state", "", &msg, None);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn write_report(
        dir: &tempfile::TempDir,
        name: &str,
        apps: BTreeMap<String, report::AppBuildReport>,
    ) -> std::path::PathBuf {
        let path = dir.path().join(name);
        let json = serde_json::to_string_pretty(&apps).unwrap();
        std::fs::write(&path, json).unwrap();
        path
    }

    #[test]
    fn report_check_does_not_count_degraded_as_fail_on_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config::load_config("./config").unwrap();

        let mut apps = BTreeMap::new();
        apps.insert(
            "app_ok".to_string(),
            report::AppBuildReport {
                status: report::BuildStatus::Success,
                ..Default::default()
            },
        );
        apps.insert(
            "app_deg1".to_string(),
            report::AppBuildReport {
                status: report::BuildStatus::Degraded,
                ..Default::default()
            },
        );
        apps.insert(
            "app_deg2".to_string(),
            report::AppBuildReport {
                status: report::BuildStatus::Degraded,
                ..Default::default()
            },
        );
        let p1 = write_report(&dir, "degraded_only.json", apps);
        assert!(handle_report_check(&cfg, p1, Some(0), false).is_ok());

        let mut apps2 = BTreeMap::new();
        apps2.insert(
            "app_ok".to_string(),
            report::AppBuildReport {
                status: report::BuildStatus::Success,
                ..Default::default()
            },
        );
        apps2.insert(
            "app_deg1".to_string(),
            report::AppBuildReport {
                status: report::BuildStatus::Degraded,
                ..Default::default()
            },
        );
        apps2.insert(
            "app_deg2".to_string(),
            report::AppBuildReport {
                status: report::BuildStatus::Degraded,
                ..Default::default()
            },
        );
        apps2.insert(
            "app_fail".to_string(),
            report::AppBuildReport {
                status: report::BuildStatus::Failed,
                ..Default::default()
            },
        );
        let p2 = write_report(&dir, "mixed.json", apps2);
        assert!(handle_report_check(&cfg, p2.clone(), Some(30), false).is_ok());
        assert!(handle_report_check(&cfg, p2, Some(20), false).is_err());
    }

    #[test]
    fn resolve_mpp_input_path_handles_direct_file_and_source_alias() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config::load_config("./config").unwrap();
        cfg.build.tools_dir = dir.path().to_string_lossy().to_string();

        let direct = dir.path().join("custom.mpp");
        std::fs::write(&direct, b"zip").unwrap();
        assert_eq!(
            resolve_mpp_input_path(&cfg, direct.to_str().unwrap()).unwrap(),
            direct.to_str().unwrap()
        );

        let missing_alias = resolve_mpp_input_path(&cfg, "anddea").unwrap_err();
        assert!(missing_alias.to_string().contains("download-tools"));

        let expected = cfg
            .resolve_patch_source_alias("anddea")
            .unwrap()
            .bundle_path;
        std::fs::write(&expected, b"zip").unwrap();
        assert_eq!(resolve_mpp_input_path(&cfg, "anddea").unwrap(), expected);

        let unknown = resolve_mpp_input_path(&cfg, "nonexistent_source_xyz").unwrap_err();
        assert!(unknown.to_string().contains("not found"));
    }
}
