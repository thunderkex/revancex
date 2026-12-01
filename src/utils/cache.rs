use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use tracing::info;

pub const NEGATIVE_CACHE_TTL_SECS: i64 = 8 * 3600; // 8 hours TTL

#[derive(serde::Serialize, serde::Deserialize, Default, Clone, Debug, PartialEq, Eq)]
pub struct VersionCache {
    #[serde(default)]
    pub patch_source_tags: BTreeMap<String, String>,
    #[serde(default)]
    pub app_versions: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub app_patch_bundles: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub app_patch_digests: BTreeMap<String, String>,
}

#[derive(serde::Serialize, serde::Deserialize, Default, Clone, Debug, PartialEq, Eq)]
pub struct NegativeCache {
    #[serde(default)]
    pub entries: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordBuildStateSummary {
    pub updated_apps: Vec<String>,
    pub skipped_failed_apps: Vec<String>,
    pub updated_sources: Vec<String>,
    pub held_sources: Vec<String>,
    pub cache_path: PathBuf,
}

#[derive(serde::Deserialize, Default)]
struct RegistryBackfillFile {
    #[serde(default)]
    stock_apps: BTreeMap<String, RegistryVersionEntry>,
    #[serde(default)]
    single_modules: BTreeMap<String, RegistryVersionEntry>,
}

#[derive(serde::Deserialize, Default)]
struct RegistryVersionEntry {
    #[serde(default)]
    version: Option<String>,
}

static NEGATIVE_CACHE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn negative_cache_path(temp_dir: impl AsRef<Path>) -> PathBuf {
    temp_dir.as_ref().join("negative_cache.json")
}

fn negative_cache_key(source: &str, package: &str, version: Option<&str>) -> String {
    format!("{}:{}:{}", source, package, version.unwrap_or("latest"))
}

fn load_negative_cache(path: &Path) -> NegativeCache {
    let mut cache: NegativeCache = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let now = chrono::Utc::now().timestamp();
    cache
        .entries
        .retain(|_, &mut ts| now - ts < NEGATIVE_CACHE_TTL_SECS);
    cache
}

fn save_negative_cache(path: &Path, cache: &NegativeCache) {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            crate::utils::warn_io(
                std::fs::create_dir_all(parent),
                &format!("Creating negative cache parent dir {}", parent.display()),
            );
        }
    }
    if let Ok(mut json) = serde_json::to_string_pretty(cache) {
        json.push('\n');
        crate::utils::warn_io(
            std::fs::write(path, json),
            &format!("Writing negative cache to {}", path.display()),
        );
    }
}

pub fn is_negative_cached(
    cache: &NegativeCache,
    source: &str,
    package: &str,
    version: Option<&str>,
) -> bool {
    let key = negative_cache_key(source, package, version);
    cache
        .entries
        .get(&key)
        .is_some_and(|&ts| chrono::Utc::now().timestamp() - ts < NEGATIVE_CACHE_TTL_SECS)
}

pub fn record_negative_cache(
    cache: &mut NegativeCache,
    source: &str,
    package: &str,
    version: Option<&str>,
) {
    let key = negative_cache_key(source, package, version);
    cache.entries.insert(key, chrono::Utc::now().timestamp());
}

pub fn is_negative_cached_in_temp_dir(
    temp_dir: impl AsRef<Path>,
    source: &str,
    package: &str,
    version: Option<&str>,
) -> bool {
    let _guard = crate::utils::lock_unpoisoned(&NEGATIVE_CACHE_LOCK);
    let cache = load_negative_cache(&negative_cache_path(temp_dir));
    is_negative_cached(&cache, source, package, version)
}

pub fn record_negative_cache_in_temp_dir(
    temp_dir: impl AsRef<Path>,
    source: &str,
    package: &str,
    version: Option<&str>,
) {
    let _guard = crate::utils::lock_unpoisoned(&NEGATIVE_CACHE_LOCK);
    let path = negative_cache_path(temp_dir);
    let mut cache = load_negative_cache(&path);
    record_negative_cache(&mut cache, source, package, version);
    save_negative_cache(&path, &cache);
}

pub fn patch_source_cache_key(alias: &str, effective_branch: Option<&str>) -> String {
    match effective_branch.map(str::trim) {
        Some(branch) if !branch.is_empty() && !branch.eq_ignore_ascii_case("latest") => {
            format!("{alias}@{branch}")
        }
        _ => alias.to_string(),
    }
}

pub fn app_patch_source_key(
    cfg: &crate::config::Config,
    app: &crate::config::AppConfig,
) -> Option<String> {
    if app.patch_source.is_empty() || app.patch_source == "none" {
        return None;
    }
    let source_branch = cfg
        .patch_sources
        .get(&app.patch_source)
        .and_then(|p| p.branch.as_deref());
    let eff_branch = app
        .patches_version
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| app.patch_branch.as_deref().filter(|s| !s.trim().is_empty()))
        .or(source_branch);
    Some(patch_source_cache_key(&app.patch_source, eff_branch))
}

pub fn canonical_patch_bundle_id(repo: &str, tag: &str, asset_name: &str) -> String {
    let repo_clean = repo.trim().trim_matches('/');
    let tag_without_v = tag.trim().trim_start_matches(['v', 'V']);
    let ext = Path::new(asset_name.trim())
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("mpp");
    format!("{repo_clean}/patches-{tag_without_v}.{ext}")
}

pub fn canonical_github_apk_bundle_id(repo: &str, asset_name: &str, tag: &str) -> String {
    let repo_clean = repo.trim().trim_matches('/');
    format!("{repo_clean}/{}@{}", asset_name.trim(), tag.trim())
}

pub fn bundle_ids_equivalent(stored: &str, canonical: &str, latest_tag: &str) -> bool {
    if stored == canonical {
        return true;
    }
    !stored.is_empty()
        && !stored.contains('/')
        && !latest_tag.is_empty()
        && stored.trim_start_matches(['v', 'V']) == latest_tag.trim_start_matches(['v', 'V'])
}

pub fn prev_app_patch_bundle<'a>(
    cache: &'a VersionCache,
    app_id: &str,
    source_key: &str,
) -> Option<&'a str> {
    cache
        .app_patch_bundles
        .get(app_id)
        .or_else(|| cache.patch_source_tags.get(source_key))
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn patch_bundle_matches(
    cache: &VersionCache,
    app_id: &str,
    source_key: &str,
    latest_bundle: &str,
    latest_tag: &str,
) -> bool {
    prev_app_patch_bundle(cache, app_id, source_key)
        .is_some_and(|stored| bundle_ids_equivalent(stored, latest_bundle, latest_tag))
}

pub fn github_apk_matches_state(
    cache: &VersionCache,
    app_id: &str,
    latest_bundle: &str,
    release_tag: &str,
    asset_name: &str,
) -> bool {
    if let Some(stored) = cache
        .app_patch_bundles
        .get(app_id)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return stored == latest_bundle;
    }
    let Some(built) = cache
        .app_versions
        .get(app_id)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    if crate::utils::version::version_eq(built, release_tag) {
        return true;
    }
    crate::utils::version::extract_version_from_url_or_filename(release_tag)
        .is_some_and(|v| crate::utils::version::version_eq(built, &v))
        || crate::utils::version::extract_version_from_asset_filename(asset_name)
            .is_some_and(|v| crate::utils::version::version_eq(built, &v))
        || crate::utils::version::extract_version_from_url_or_filename(asset_name)
            .is_some_and(|v| crate::utils::version::version_eq(built, &v))
}

pub fn backfill_versions_from_registry(cache: &mut VersionCache, registry_path: &Path) {
    if !registry_path.exists() {
        return;
    }
    let content = match std::fs::read_to_string(registry_path) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("Could not read registry {}: {e}", registry_path.display());
            return;
        }
    };
    let reg: RegistryBackfillFile = match serde_json::from_str(&content) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("Could not parse registry {}: {e}", registry_path.display());
            return;
        }
    };
    for (app_id, entry) in reg.stock_apps.iter().chain(reg.single_modules.iter()) {
        if cache.app_versions.contains_key(app_id) {
            continue;
        }
        let Some(ver) = entry.version.as_deref().map(str::trim).filter(|v| {
            !v.is_empty() && !v.eq_ignore_ascii_case("auto") && !v.eq_ignore_ascii_case("latest")
        }) else {
            continue;
        };
        cache.app_versions.insert(app_id.clone(), ver.to_string());
    }
}

pub fn prune_stale_cache_keys(cache: &mut VersionCache, cfg: &crate::config::Config) {
    cache.patch_source_tags.retain(|key, _| {
        if key == "cli" {
            return true;
        }
        let alias = key.split('@').next().unwrap_or(key);
        let valid = cfg.patch_sources.contains_key(alias);
        if !valid {
            tracing::info!("Pruned stale cache key from patch_source_tags: {key}");
        }
        valid
    });

    for (map_name, map) in [
        ("app_versions", &mut cache.app_versions),
        ("app_patch_bundles", &mut cache.app_patch_bundles),
        ("app_patch_digests", &mut cache.app_patch_digests),
    ] {
        map.retain(|app_id, _| {
            let valid = cfg.apps.get(app_id).is_some_and(|a| a.enabled);
            if !valid {
                tracing::info!("Pruned stale cache key from {map_name}: {app_id}");
            }
            valid
        });
    }
}

pub fn load_version_cache_with_config(
    path: impl AsRef<Path>,
    cfg: Option<&crate::config::Config>,
) -> VersionCache {
    let mut cache: VersionCache = std::fs::read_to_string(path.as_ref())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    if let Some(c) = cfg {
        prune_stale_cache_keys(&mut cache, c);
    }

    cache
}

fn write_version_cache_checked(path: &Path, cache: &VersionCache) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Creating cache parent dir {}", parent.display()))?;
        }
    }
    let mut json =
        serde_json::to_string_pretty(cache).context("Serializing version cache as pretty JSON")?;
    json.push('\n');
    std::fs::write(path, json)
        .with_context(|| format!("Writing version cache to {}", path.display()))
}

#[cfg(test)]
pub fn save_version_cache(path: impl AsRef<Path>, cache: &VersionCache) {
    let path = path.as_ref();
    crate::utils::warn_io(
        write_version_cache_checked(path, cache),
        &format!("Writing version cache to {}", path.display()),
    );
}

fn load_build_report_apps(
    report_path: &Path,
) -> Result<BTreeMap<String, crate::report::AppBuildReport>> {
    let content = std::fs::read_to_string(report_path)
        .with_context(|| format!("Failed to read build report {}", report_path.display()))?;
    if let Ok(br) = serde_json::from_str::<crate::report::BuildReport>(&content) {
        return Ok(br.apps);
    }
    serde_json::from_str::<BTreeMap<String, crate::report::AppBuildReport>>(&content)
        .with_context(|| format!("Failed to parse build report {}", report_path.display()))
}

fn load_failed_test_apps(test_report_path: Option<&Path>) -> Result<BTreeSet<String>> {
    let Some(path) = test_report_path else {
        return Ok(BTreeSet::new());
    };
    if !path.exists() {
        info!(
            "Test report not found at {} — continuing without test failures",
            path.display()
        );
        return Ok(BTreeSet::new());
    }
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read test report {}", path.display()))?;
    let report: crate::testing::TestReport = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse test report {}", path.display()))?;
    Ok(report
        .items
        .into_iter()
        .filter(|item| item.status == crate::testing::TestStatus::Failed)
        .map(|item| item.app)
        .collect())
}

fn first_valid_version(candidates: [&Option<String>; 3]) -> Option<&str> {
    candidates.into_iter().flatten().find_map(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case("auto")
            && !trimmed.eq_ignore_ascii_case("latest"))
        .then_some(trimmed)
    })
}

fn resolve_app_provenance(
    cfg: &crate::config::Config,
    app_id: &str,
    rep: &crate::report::AppBuildReport,
) -> (Option<String>, Option<String>, Option<String>) {
    let source_key = rep
        .patch_source_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "none" && !s.starts_with("github:"))
        .map(str::to_string)
        .or_else(|| {
            cfg.apps
                .get(app_id)
                .and_then(|a| app_patch_source_key(cfg, a))
        });

    if let Some(bid) = rep
        .patch_bundle_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return (
            source_key,
            Some(bid.to_string()),
            rep.patch_bundle_tag.clone(),
        );
    }

    let sidecar_res = cfg
        .apps
        .get(app_id)
        .filter(|a| !a.patch_source.is_empty() && a.patch_source != "none")
        .and_then(|a| crate::patcher::metadata::resolve_mpp_path(cfg, a))
        .and_then(|mpp| crate::utils::tools::load_tool_sidecar(&mpp));

    if let Some(sc) = sidecar_res {
        let bid = canonical_patch_bundle_id(&sc.repo, &sc.tag, &sc.asset_name);
        return (source_key, Some(bid), Some(sc.tag));
    }

    (source_key, None, rep.patch_bundle_tag.clone())
}

fn collect_source_siblings(cfg: &crate::config::Config) -> BTreeMap<String, Vec<String>> {
    let mut siblings: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (app_id, app) in &cfg.apps {
        if !app.enabled {
            continue;
        }
        if let Some(sk) = app_patch_source_key(cfg, app) {
            siblings.entry(sk).or_default().push(app_id.clone());
        }
    }
    siblings
}

fn reconcile_patch_source_tags(
    cfg: &crate::config::Config,
    cache: &mut VersionCache,
    old_source_tags: &BTreeMap<String, String>,
    succeeded_bundles: BTreeMap<String, (String, String)>,
    succeeded_apps_by_source: &BTreeMap<String, BTreeSet<String>>,
    failed_sources: &BTreeSet<String>,
    summary: &mut RecordBuildStateSummary,
) {
    let source_siblings = collect_source_siblings(cfg);
    for (sk, (new_bundle_id, new_tag)) in succeeded_bundles {
        let succeeded_apps = succeeded_apps_by_source.get(&sk);
        let siblings = source_siblings.get(&sk);
        if let Some(sibs) = siblings {
            for sib_id in sibs {
                let was_built = succeeded_apps.is_some_and(|s| s.contains(sib_id));
                if !was_built && !cache.app_patch_bundles.contains_key(sib_id) {
                    if let Some(old_bundle) = old_source_tags.get(&sk) {
                        cache
                            .app_patch_bundles
                            .insert(sib_id.clone(), old_bundle.clone());
                    }
                }
            }
        }
        let all_siblings_ready = siblings.is_none_or(|sibs| {
            sibs.iter().all(|sib_id| {
                succeeded_apps.is_some_and(|s| s.contains(sib_id))
                    || cache.app_patch_bundles.get(sib_id).is_some_and(|stored| {
                        bundle_ids_equivalent(stored, &new_bundle_id, &new_tag)
                    })
            })
        });
        let alias = sk.split('@').next().unwrap_or(&sk);
        if !failed_sources.contains(&sk)
            && all_siblings_ready
            && cfg.patch_sources.contains_key(alias)
        {
            cache.patch_source_tags.insert(sk.clone(), new_bundle_id);
            summary.updated_sources.push(sk);
        } else {
            summary.held_sources.push(sk);
        }
    }
}

struct SourceTrackState<'a> {
    old_source_tags: &'a BTreeMap<String, String>,
    failed_test_apps: &'a BTreeSet<String>,
    succeeded_bundles: BTreeMap<String, (String, String)>,
    succeeded_apps_by_source: BTreeMap<String, BTreeSet<String>>,
    failed_sources: BTreeSet<String>,
}

fn record_app_build_outcome(
    cfg: &crate::config::Config,
    cache: &mut VersionCache,
    state: &mut SourceTrackState<'_>,
    summary: &mut RecordBuildStateSummary,
    app_id: &str,
    rep: &crate::report::AppBuildReport,
) {
    let passed = matches!(
        rep.status,
        crate::report::BuildStatus::Success
            | crate::report::BuildStatus::Degraded
            | crate::report::BuildStatus::SuccessUnpatched
    ) && !state.failed_test_apps.contains(app_id);
    let is_enabled = cfg.apps.get(app_id).is_some_and(|a| a.enabled);
    let (source_key, bundle_id, bundle_tag) = resolve_app_provenance(cfg, app_id, rep);

    if !passed {
        if is_enabled && !cache.app_patch_bundles.contains_key(app_id) {
            if let Some(old_bundle) = source_key
                .as_ref()
                .and_then(|sk| state.old_source_tags.get(sk))
            {
                cache
                    .app_patch_bundles
                    .insert(app_id.to_string(), old_bundle.clone());
            }
        }
        if let Some(sk) = source_key {
            state.failed_sources.insert(sk);
        }
        summary.skipped_failed_apps.push(app_id.to_string());
        return;
    }

    if is_enabled {
        if let Some(ver) = first_valid_version([
            &rep.resolved_version,
            &rep.fetched_version,
            &rep.target_version,
        ]) {
            cache
                .app_versions
                .insert(app_id.to_string(), ver.to_string());
        }
        if let Some(ref bid) = bundle_id {
            cache
                .app_patch_bundles
                .insert(app_id.to_string(), bid.clone());
        }
        if let Some(dig) = rep
            .patch_digest
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cache
                .app_patch_digests
                .insert(app_id.to_string(), dig.to_string());
        }
    }
    summary.updated_apps.push(app_id.to_string());
    if let (Some(sk), Some(bid)) = (source_key, bundle_id) {
        state
            .succeeded_apps_by_source
            .entry(sk.clone())
            .or_default()
            .insert(app_id.to_string());
        state
            .succeeded_bundles
            .insert(sk, (bid, bundle_tag.unwrap_or_default()));
    }
}

pub fn record_build_state_to_cache(
    cfg: &crate::config::Config,
    report_path: &Path,
    registry_path: &Path,
    test_report_path: Option<&Path>,
    cache_path: &Path,
) -> Result<RecordBuildStateSummary> {
    let mut cache = load_version_cache_with_config(cache_path, Some(cfg));
    backfill_versions_from_registry(&mut cache, registry_path);
    prune_stale_cache_keys(&mut cache, cfg);
    let old_source_tags = cache.patch_source_tags.clone();

    let build_apps = load_build_report_apps(report_path)?;
    let failed_test_apps = load_failed_test_apps(test_report_path)?;

    let mut summary = RecordBuildStateSummary {
        cache_path: cache_path.to_path_buf(),
        ..Default::default()
    };
    let mut state = SourceTrackState {
        old_source_tags: &old_source_tags,
        failed_test_apps: &failed_test_apps,
        succeeded_bundles: BTreeMap::new(),
        succeeded_apps_by_source: BTreeMap::new(),
        failed_sources: BTreeSet::new(),
    };

    for (app_id, rep) in &build_apps {
        record_app_build_outcome(cfg, &mut cache, &mut state, &mut summary, app_id, rep);
    }

    reconcile_patch_source_tags(
        cfg,
        &mut cache,
        &old_source_tags,
        state.succeeded_bundles,
        &state.succeeded_apps_by_source,
        &state.failed_sources,
        &mut summary,
    );
    prune_stale_cache_keys(&mut cache, cfg);
    write_version_cache_checked(cache_path, &cache)?;
    Ok(summary)
}

pub fn clean_cache(cfg: &crate::config::Config, all: bool) -> Result<()> {
    info!("Cleaning cache (all={all})...");
    let tmp = &cfg.build.temp_dir;
    if Path::new(tmp).exists() {
        std::fs::remove_dir_all(tmp)?;
        std::fs::create_dir_all(tmp)?;
    }
    if all {
        let tools = &cfg.build.tools_dir;
        if Path::new(tools).exists() {
            std::fs::remove_dir_all(tools)?;
            std::fs::create_dir_all(tools)?;
        }
    }
    crate::ui::line("Cache cleaned successfully.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{AppBuildReport, BuildReport, BuildReportSummary, BuildStatus};
    use crate::testing::{TestReport, TestReportItem, TestStatus};

    #[test]
    fn canonical_and_bare_tag_equivalence() {
        assert_eq!(patch_source_cache_key("anddea", Some("dev")), "anddea@dev");
        assert_eq!(patch_source_cache_key("rushiranpise", None), "rushiranpise");
        assert_eq!(
            patch_source_cache_key("rushiranpise", Some("")),
            "rushiranpise"
        );
        assert_eq!(
            patch_source_cache_key("rushiranpise", Some("latest")),
            "rushiranpise"
        );
        assert_eq!(
            patch_source_cache_key("rushiranpise", Some("Latest")),
            "rushiranpise"
        );

        let canonical = canonical_patch_bundle_id(
            "anddea/revanced-patches",
            "v4.4.0-dev.9",
            "patches-4.4.0-dev.9.mpp",
        );
        assert_eq!(canonical, "anddea/revanced-patches/patches-4.4.0-dev.9.mpp");
        assert_eq!(
            canonical_patch_bundle_id("org/repo", "V1.2.3", "bundle"),
            "org/repo/patches-1.2.3.mpp"
        );
        assert_eq!(
            canonical_github_apk_bundle_id("MorpheApp/MicroG-RE", "microg.apk", "v5.10.0"),
            "MorpheApp/MicroG-RE/microg.apk@v5.10.0"
        );

        assert!(bundle_ids_equivalent(
            "v4.4.0-dev.9",
            &canonical,
            "v4.4.0-dev.9"
        ));
        assert!(bundle_ids_equivalent(
            "4.4.0-dev.9",
            &canonical,
            "v4.4.0-dev.9"
        ));
        assert!(bundle_ids_equivalent(
            &canonical,
            &canonical,
            "v4.4.0-dev.9"
        ));
        assert!(!bundle_ids_equivalent(
            "v4.4.0-dev.8",
            &canonical,
            "v4.4.0-dev.9"
        ));
        assert!(!bundle_ids_equivalent("", &canonical, "v4.4.0-dev.9"));
    }

    #[test]
    fn registry_backfill_populates_missing_and_ignores_versionless() {
        let dir = tempfile::tempdir().unwrap();
        let reg_path = dir.path().join("releases_registry.json");
        std::fs::write(
            &reg_path,
            r#"{
  "stock_apps": {
    "youtube": { "filename": "yt.apk", "url": "https://x", "tag": "t", "updated_at": "z", "version": "21.13.164" },
    "microg": { "filename": "microg.apk", "url": "https://x", "tag": "t", "updated_at": "z", "version": "7.3.2" },
    "drama_box": { "filename": "db.apk", "url": "https://x", "tag": "t", "updated_at": "z" }
  },
  "single_modules": {
    "mx_player": { "filename": "mx.zip", "url": "https://x", "tag": "t", "updated_at": "z", "version": "3.5.3" }
  }
}"#,
        )
        .unwrap();

        let mut cache = VersionCache::default();
        cache
            .app_versions
            .insert("youtube".to_string(), "21.14.0".to_string());

        backfill_versions_from_registry(&mut cache, &reg_path);

        assert_eq!(cache.app_versions.get("youtube").unwrap(), "21.14.0");
        assert_eq!(cache.app_versions.get("microg").unwrap(), "7.3.2");
        assert_eq!(cache.app_versions.get("mx_player").unwrap(), "3.5.3");
        assert!(!cache.app_versions.contains_key("drama_box"));
    }

    #[test]
    fn negative_cache_isolated_to_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let tmp_dir = dir.path().join("tmp");
        let version_cache_path = dir.path().join("version_cache.json");
        save_version_cache(&version_cache_path, &VersionCache::default());
        let before = std::fs::read_to_string(&version_cache_path).unwrap();

        assert!(!is_negative_cached_in_temp_dir(
            &tmp_dir,
            "apkmirror",
            "com.example.app",
            Some("1.0.0")
        ));
        record_negative_cache_in_temp_dir(&tmp_dir, "apkmirror", "com.example.app", Some("1.0.0"));
        assert!(is_negative_cached_in_temp_dir(
            &tmp_dir,
            "apkmirror",
            "com.example.app",
            Some("1.0.0")
        ));
        assert!(negative_cache_path(&tmp_dir).exists());

        let after = std::fs::read_to_string(&version_cache_path).unwrap();
        assert_eq!(before, after);
        assert!(!after.contains("negative_cache"));
    }

    fn sample_partial_failure_build_report(rush_new: &str) -> BuildReport {
        let mut apps = BTreeMap::new();
        for (app_id, ver) in [
            ("adguard", "4.15.0"),
            ("cloudflare_warp", "6.39.0"),
            ("flightradar24", "11.14.0"),
            ("serverauditor", "7.12.0"),
            ("sticker_maker", "1.0.13"),
        ] {
            apps.insert(
                app_id.to_string(),
                AppBuildReport {
                    status: BuildStatus::Success,
                    resolved_version: Some(ver.to_string()),
                    patch_source_key: Some("rushiranpise".to_string()),
                    patch_bundle_id: Some(rush_new.to_string()),
                    patch_bundle_tag: Some("v1.24.0".to_string()),
                    patch_digest: Some(format!("sha_{app_id}")),
                    ..Default::default()
                },
            );
        }
        apps.insert(
            "camscanner".to_string(),
            AppBuildReport {
                status: BuildStatus::Degraded,
                resolved_version: Some("7.25.0".to_string()),
                patch_source_key: Some("rushiranpise".to_string()),
                patch_bundle_id: Some(rush_new.to_string()),
                patch_bundle_tag: Some("v1.24.0".to_string()),
                ..Default::default()
            },
        );
        apps.insert(
            "drama_box".to_string(),
            AppBuildReport {
                status: BuildStatus::Failed,
                target_version: Some("5.9.0".to_string()),
                patch_source_key: Some("rushiranpise".to_string()),
                patch_bundle_id: Some(rush_new.to_string()),
                patch_bundle_tag: Some("v1.24.0".to_string()),
                ..Default::default()
            },
        );
        for (app_id, ver) in [("youtube", "21.14.100"), ("youtube_music", "9.16.0")] {
            apps.insert(
                app_id.to_string(),
                AppBuildReport {
                    status: BuildStatus::Success,
                    resolved_version: Some(ver.to_string()),
                    patch_source_key: Some("anddea@dev".to_string()),
                    patch_bundle_id: Some(
                        "anddea/revanced-patches/patches-4.4.0-dev.10.mpp".to_string(),
                    ),
                    patch_bundle_tag: Some("v4.4.0-dev.10".to_string()),
                    patch_digest: Some(format!("sha_{app_id}")),
                    ..Default::default()
                },
            );
        }
        apps.insert(
            "microg".to_string(),
            AppBuildReport {
                status: BuildStatus::Success,
                resolved_version: Some("0.3.1.4.240913".to_string()),
                patch_bundle_id: Some(
                    "MorpheApp/MicroG-RE/microg-0.3.1.4.240913.apk@v5.10.0".to_string(),
                ),
                patch_bundle_tag: Some("v5.10.0".to_string()),
                ..Default::default()
            },
        );

        BuildReport {
            schema_version: BuildReport::CURRENT_SCHEMA_VERSION.to_string(),
            build_timestamp: "2026-11-30T00:00:00Z".to_string(),
            revancex_version: "1.2.0".to_string(),
            summary: BuildReportSummary::default(),
            apps,
        }
    }

    #[test]
    fn record_build_state_handles_partial_failure_and_test_report() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::config::load_config("./config").unwrap();
        let cache_path = dir.path().join("version_cache.json");
        let reg_path = dir.path().join("releases_registry.json");
        let report_path = dir.path().join("BUILD_REPORT.json");
        let test_report_path = dir.path().join("TEST_REPORT.json");

        std::fs::write(
            &reg_path,
            r#"{"stock_apps":{"microg":{"filename":"microg.apk","url":"u","tag":"t","updated_at":"z","version":"7.3.2"}}}"#,
        )
        .unwrap();

        let mut initial = VersionCache::default();
        initial
            .patch_source_tags
            .insert("rushiranpise".to_string(), "v1.23.1".to_string());
        initial
            .patch_source_tags
            .insert("anddea@dev".to_string(), "v4.4.0-dev.9".to_string());
        initial
            .app_versions
            .insert("drama_box".to_string(), "5.8.1".to_string());
        save_version_cache(&cache_path, &initial);

        let rush_new = "rushiranpise/morphe-patches/patches-1.24.0.mpp";
        let build_rep = sample_partial_failure_build_report(rush_new);
        std::fs::write(
            &report_path,
            serde_json::to_string_pretty(&build_rep).unwrap(),
        )
        .unwrap();

        let test_rep = TestReport {
            items: vec![TestReportItem {
                app: "camscanner".to_string(),
                package: "com.intsig.camscanner".to_string(),
                status: TestStatus::Failed,
                install_ms: None,
                launch_ms: None,
                reason: Some("crashed on launch".to_string()),
                version_strategy: None,
            }],
            passed: 0,
            failed: 1,
            skipped: 0,
        };
        std::fs::write(
            &test_report_path,
            serde_json::to_string_pretty(&test_rep).unwrap(),
        )
        .unwrap();

        let summary = record_build_state_to_cache(
            &cfg,
            &report_path,
            &reg_path,
            Some(&test_report_path),
            &cache_path,
        )
        .unwrap();

        assert_eq!(summary.updated_sources, vec!["anddea@dev".to_string()]);
        assert_eq!(summary.held_sources, vec!["rushiranpise".to_string()]);

        let raw_saved = std::fs::read_to_string(&cache_path).unwrap();
        assert!(raw_saved.ends_with('\n'));
        assert!(!raw_saved.contains("negative_cache"));
        let saved = load_version_cache_with_config(&cache_path, None);

        assert_eq!(saved.app_versions.get("adguard").unwrap(), "4.15.0");
        assert_eq!(saved.app_versions.get("drama_box").unwrap(), "5.8.1");
        assert_eq!(saved.app_versions.get("microg").unwrap(), "0.3.1.4.240913");
        assert_eq!(
            saved.app_patch_bundles.get("microg").unwrap(),
            "MorpheApp/MicroG-RE/microg-0.3.1.4.240913.apk@v5.10.0"
        );
        assert!(!saved.app_versions.contains_key("camscanner"));
        assert_eq!(saved.app_patch_bundles.get("adguard").unwrap(), rush_new);
        assert_eq!(saved.app_patch_bundles.get("drama_box").unwrap(), "v1.23.1");
        assert_eq!(
            saved.app_patch_bundles.get("camscanner").unwrap(),
            "v1.23.1"
        );
        assert_eq!(
            saved.patch_source_tags.get("rushiranpise").unwrap(),
            "v1.23.1"
        );
        assert_eq!(
            saved.patch_source_tags.get("anddea@dev").unwrap(),
            "anddea/revanced-patches/patches-4.4.0-dev.10.mpp"
        );
    }

    #[test]
    fn record_build_state_missing_test_report_and_targeted_app_build_holds_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::config::load_config("./config").unwrap();
        let cache_path = dir.path().join("version_cache.json");
        let reg_path = dir.path().join("releases_registry.json");
        let report_path = dir.path().join("BUILD_REPORT.json");
        let missing_test = dir.path().join("NONEXISTENT_TEST_REPORT.json");

        std::fs::write(&reg_path, "{}").unwrap();
        let mut initial = VersionCache::default();
        initial
            .patch_source_tags
            .insert("rushiranpise".to_string(), "v1.23.1".to_string());
        save_version_cache(&cache_path, &initial);

        let mut apps = BTreeMap::new();
        apps.insert(
            "adguard".to_string(),
            AppBuildReport {
                status: BuildStatus::Success,
                resolved_version: Some("4.15.0".to_string()),
                patch_source_key: Some("rushiranpise".to_string()),
                patch_bundle_id: Some("rushiranpise/morphe-patches/patches-1.24.0.mpp".to_string()),
                patch_bundle_tag: Some("v1.24.0".to_string()),
                ..Default::default()
            },
        );
        std::fs::write(&report_path, serde_json::to_string_pretty(&apps).unwrap()).unwrap();

        let summary = record_build_state_to_cache(
            &cfg,
            &report_path,
            &reg_path,
            Some(&missing_test),
            &cache_path,
        )
        .unwrap();

        assert_eq!(summary.held_sources, vec!["rushiranpise".to_string()]);
        let saved = load_version_cache_with_config(&cache_path, Some(&cfg));
        assert_eq!(
            saved.app_patch_bundles.get("adguard").unwrap(),
            "rushiranpise/morphe-patches/patches-1.24.0.mpp"
        );
        assert_eq!(
            saved.app_patch_bundles.get("camscanner").unwrap(),
            "v1.23.1"
        );
        assert_eq!(
            saved.patch_source_tags.get("rushiranpise").unwrap(),
            "v1.23.1"
        );
    }

    #[test]
    fn prune_stale_cache_keys_retains_microg_and_uses_sidecar_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::load_config("./config").unwrap();
        let tools_dir = dir.path().join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        cfg.build.tools_dir = tools_dir.to_string_lossy().to_string();

        let mut cache = VersionCache::default();
        cache
            .app_versions
            .insert("microg".to_string(), "7.3.2".to_string());
        cache
            .app_versions
            .insert("ghost_app".to_string(), "1.0.0".to_string());
        cache.app_patch_bundles.insert(
            "microg".to_string(),
            "MorpheApp/MicroG-RE/microg.apk@v1".to_string(),
        );
        cache
            .app_patch_bundles
            .insert("ghost_app".to_string(), "x/y".to_string());
        cache
            .app_patch_digests
            .insert("microg".to_string(), "d1".to_string());
        cache
            .app_patch_digests
            .insert("ghost_app".to_string(), "d2".to_string());

        prune_stale_cache_keys(&mut cache, &cfg);
        assert!(cache.app_versions.contains_key("microg"));
        assert!(cache.app_patch_bundles.contains_key("microg"));
        assert!(cache.app_patch_digests.contains_key("microg"));
        assert!(!cache.app_versions.contains_key("ghost_app"));
        assert!(!cache.app_patch_bundles.contains_key("ghost_app"));
        assert!(!cache.app_patch_digests.contains_key("ghost_app"));

        let mpp_path = tools_dir.join("patches_Fripe070_PixivPatches.mpp");
        std::fs::write(&mpp_path, b"dummy").unwrap();
        std::fs::write(
            format!("{}.meta.json", mpp_path.display()),
            r#"{
  "repo": "Fripe070/PixivPatches",
  "branch": null,
  "tag": "v2.3.0",
  "asset_name": "patches-2.3.0.mpp",
  "sha256": "abc",
  "etag": null,
  "fetched_at": "2026-11-30T00:00:00Z"
}"#,
        )
        .unwrap();

        let cache_path = dir.path().join("version_cache.json");
        let reg_path = dir.path().join("releases_registry.json");
        let report_path = dir.path().join("BUILD_REPORT.json");
        std::fs::write(&reg_path, "{}").unwrap();
        let mut apps = BTreeMap::new();
        apps.insert(
            "pixiv".to_string(),
            AppBuildReport {
                status: BuildStatus::Success,
                resolved_version: Some("6.197.0".to_string()),
                ..Default::default()
            },
        );
        std::fs::write(&report_path, serde_json::to_string_pretty(&apps).unwrap()).unwrap();

        let summary =
            record_build_state_to_cache(&cfg, &report_path, &reg_path, None, &cache_path).unwrap();
        assert_eq!(summary.updated_sources, vec!["frip".to_string()]);
        let saved = load_version_cache_with_config(&cache_path, Some(&cfg));
        assert_eq!(
            saved.app_patch_bundles.get("pixiv").unwrap(),
            "Fripe070/PixivPatches/patches-2.3.0.mpp"
        );
        assert_eq!(
            saved.patch_source_tags.get("frip").unwrap(),
            "Fripe070/PixivPatches/patches-2.3.0.mpp"
        );
    }

    #[test]
    fn patch_bundle_and_github_apk_migration_matching() {
        let mut cache = VersionCache::default();
        cache
            .patch_source_tags
            .insert("anddea@dev".to_string(), "v4.4.0-dev.9".to_string());
        cache
            .app_versions
            .insert("microg".to_string(), "7.3.2".to_string());

        assert!(patch_bundle_matches(
            &cache,
            "youtube",
            "anddea@dev",
            "anddea/revanced-patches/patches-4.4.0-dev.9.mpp",
            "v4.4.0-dev.9"
        ));
        assert!(!patch_bundle_matches(
            &cache,
            "youtube",
            "anddea@dev",
            "anddea/revanced-patches/patches-4.4.0-dev.10.mpp",
            "v4.4.0-dev.10"
        ));

        cache.app_patch_bundles.insert(
            "youtube_music".to_string(),
            "anddea/revanced-patches/patches-4.4.0-dev.8.mpp".to_string(),
        );
        assert!(!patch_bundle_matches(
            &cache,
            "youtube_music",
            "anddea@dev",
            "anddea/revanced-patches/patches-4.4.0-dev.9.mpp",
            "v4.4.0-dev.9"
        ));

        assert!(github_apk_matches_state(
            &cache,
            "microg",
            "MorpheApp/MicroG-RE/microg-v7.3.2.apk@v7.3.2",
            "v7.3.2",
            "microg-v7.3.2.apk"
        ));
        assert!(!github_apk_matches_state(
            &cache,
            "microg",
            "MorpheApp/MicroG-RE/microg-v7.4.0.apk@v7.4.0",
            "v7.4.0",
            "microg-v7.4.0.apk"
        ));

        cache.app_patch_bundles.insert(
            "microg".to_string(),
            "MorpheApp/MicroG-RE/microg-v7.3.2.apk@v7.3.2".to_string(),
        );
        assert!(github_apk_matches_state(
            &cache,
            "microg",
            "MorpheApp/MicroG-RE/microg-v7.3.2.apk@v7.3.2",
            "v7.3.2",
            "microg-v7.3.2.apk"
        ));
        assert!(!github_apk_matches_state(
            &cache,
            "microg",
            "MorpheApp/MicroG-RE/microg-v7.3.2-r2.apk@v7.3.2",
            "v7.3.2",
            "microg-v7.3.2-r2.apk"
        ));
    }

    #[test]
    fn app_patch_source_key_isolates_dev_vs_stable_and_overrides() {
        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.patch_sources.insert(
            "anddea_nobranch".to_string(),
            crate::config::patches::PatchSourceEntry {
                repo: "anddea/revanced-patches".to_string(),
                asset_pattern: "*.mpp".to_string(),
                branch: None,
                version: None,
                description: None,
                provider: "github".to_string(),
            },
        );
        let stable_app = crate::config::AppConfig {
            patch_source: "anddea_nobranch".to_string(),
            ..Default::default()
        };
        let dev_app = crate::config::AppConfig {
            patch_source: "anddea_nobranch".to_string(),
            patch_branch: Some("dev".to_string()),
            ..Default::default()
        };
        let pinned_app = crate::config::AppConfig {
            patch_source: "anddea".to_string(),
            patch_branch: Some("dev".to_string()),
            patches_version: Some("v4.3.0".to_string()),
            ..Default::default()
        };
        let none_app = crate::config::AppConfig {
            patch_source: "none".to_string(),
            ..Default::default()
        };

        let stable_key = app_patch_source_key(&cfg, &stable_app).unwrap();
        let dev_key = app_patch_source_key(&cfg, &dev_app).unwrap();
        assert_eq!(stable_key, "anddea_nobranch");
        assert_eq!(dev_key, "anddea_nobranch@dev");
        assert_ne!(stable_key, dev_key);
        assert_eq!(
            app_patch_source_key(&cfg, &pinned_app).as_deref(),
            Some("anddea@v4.3.0")
        );
        assert_eq!(app_patch_source_key(&cfg, &none_app), None);
    }

    #[test]
    fn record_build_state_advances_source_tag_only_after_failed_sibling_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.apps.retain(|k, _| k == "adguard" || k == "drama_box");
        let cache_path = dir.path().join("version_cache.json");
        let reg_path = dir.path().join("releases_registry.json");
        let report_path = dir.path().join("BUILD_REPORT.json");
        std::fs::write(&reg_path, "{}").unwrap();

        let mut initial = VersionCache::default();
        initial
            .patch_source_tags
            .insert("rushiranpise".to_string(), "v1.23.1".to_string());
        initial
            .app_versions
            .insert("adguard".to_string(), "4.14.68".to_string());
        initial
            .app_versions
            .insert("drama_box".to_string(), "5.8.1".to_string());
        save_version_cache(&cache_path, &initial);

        let new_bundle = "rushiranpise/morphe-patches/patches-1.24.0.mpp";
        let mut build1 = BTreeMap::new();
        build1.insert(
            "adguard".to_string(),
            AppBuildReport {
                status: BuildStatus::Success,
                resolved_version: Some("4.15.0".to_string()),
                patch_source_key: Some("rushiranpise".to_string()),
                patch_bundle_id: Some(new_bundle.to_string()),
                patch_bundle_tag: Some("v1.24.0".to_string()),
                ..Default::default()
            },
        );
        build1.insert(
            "drama_box".to_string(),
            AppBuildReport {
                status: BuildStatus::Failed,
                patch_source_key: Some("rushiranpise".to_string()),
                patch_bundle_id: Some(new_bundle.to_string()),
                patch_bundle_tag: Some("v1.24.0".to_string()),
                ..Default::default()
            },
        );
        std::fs::write(&report_path, serde_json::to_string(&build1).unwrap()).unwrap();

        let sum1 =
            record_build_state_to_cache(&cfg, &report_path, &reg_path, None, &cache_path).unwrap();
        assert!(sum1.updated_sources.is_empty());
        assert_eq!(sum1.held_sources, vec!["rushiranpise".to_string()]);

        let mut build2 = BTreeMap::new();
        build2.insert(
            "drama_box".to_string(),
            AppBuildReport {
                status: BuildStatus::Success,
                resolved_version: Some("5.9.0".to_string()),
                patch_source_key: Some("rushiranpise".to_string()),
                patch_bundle_id: Some(new_bundle.to_string()),
                patch_bundle_tag: Some("v1.24.0".to_string()),
                ..Default::default()
            },
        );
        std::fs::write(&report_path, serde_json::to_string(&build2).unwrap()).unwrap();

        let sum2 =
            record_build_state_to_cache(&cfg, &report_path, &reg_path, None, &cache_path).unwrap();
        assert_eq!(sum2.updated_sources, vec!["rushiranpise".to_string()]);
        assert!(sum2.held_sources.is_empty());

        let saved = load_version_cache_with_config(&cache_path, Some(&cfg));
        assert_eq!(
            saved.patch_source_tags.get("rushiranpise").unwrap(),
            new_bundle
        );
        assert_eq!(
            saved.app_patch_bundles.get("drama_box").unwrap(),
            new_bundle
        );
        assert_eq!(saved.app_versions.get("drama_box").unwrap(), "5.9.0");
    }

    #[test]
    fn record_build_state_errors_on_missing_or_corrupt_reports() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::config::load_config("./config").unwrap();
        let cache_path = dir.path().join("version_cache.json");
        let reg_path = dir.path().join("releases_registry.json");
        std::fs::write(&reg_path, "{}").unwrap();

        let missing = dir.path().join("missing.json");
        assert!(record_build_state_to_cache(&cfg, &missing, &reg_path, None, &cache_path).is_err());

        let valid_report = dir.path().join("valid.json");
        std::fs::write(&valid_report, "{}").unwrap();
        let corrupt_test = dir.path().join("bad_test.json");
        std::fs::write(&corrupt_test, "{not json").unwrap();
        assert!(record_build_state_to_cache(
            &cfg,
            &valid_report,
            &reg_path,
            Some(&corrupt_test),
            &cache_path
        )
        .is_err());
    }
}
