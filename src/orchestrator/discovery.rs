use crate::config::{AppConfig, Config};
use crate::patcher::metadata::{self, CompatibleVersions, MppBundleInspection, PatchMeta};
use crate::utils::cache::{
    backfill_versions_from_registry, canonical_github_apk_bundle_id, canonical_patch_bundle_id,
    github_apk_matches_state, load_version_cache_with_config, patch_bundle_matches,
    patch_source_cache_key, prev_app_patch_bundle, VersionCache,
};
use crate::utils::github::{self, FetchReleaseError, GhAsset, GhRelease};
use anyhow::Result;
use futures::stream::{self, StreamExt};
use reqwest::Client;
use std::collections::BTreeMap;
use std::path::Path;
use tracing::{info, warn};

const GITHUB_POLL_CONCURRENCY: usize = 8;
const APK_PROBE_CONCURRENCY: usize = 8;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub enum SkipReason {
    ReleaseFetchFailed(String),
    BranchNotFound {
        repo: String,
        branch: String,
    },
    ReleaseAssetPending {
        repo: String,
        tag: String,
        pattern: String,
    },
    BundleDownloadFailed(String),
    MetadataLoadFailed(String),
    PackageNotInBundle,
    VersionConflict(Vec<(String, Vec<String>)>),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ChangedSource {
    pub source: String,
    pub repo: String,
    pub branch: Option<String>,
    pub previous_bundle: String,
    pub latest_bundle: String,
    pub tag: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct AffectedAppDetail {
    pub app: String,
    pub package: String,
    pub reason: String,
    pub previous_version: Option<String>,
    pub target_version: Option<String>,
    pub patch_bundle: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct VersionConflictEntry {
    pub app: String,
    pub package: String,
    pub conflicts: Vec<(String, Vec<String>)>,
    pub fallback_candidate: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default, PartialEq, Eq)]
pub struct CheckUpdatesReport {
    pub has_updates: bool,
    pub changed_apps: Vec<String>,
    pub changed_sources: Vec<ChangedSource>,
    pub affected_details: Vec<AffectedAppDetail>,
    pub version_conflicts: Vec<VersionConflictEntry>,
    pub unresolved_apps: BTreeMap<String, SkipReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TargetKind {
    Patch,
    GithubApk,
}

#[derive(Debug, Clone)]
pub(crate) struct ReleaseTarget {
    pub kind: TargetKind,
    pub source_alias: String,
    pub repo: String,
    pub effective_branch: Option<String>,
    pub asset_pattern: String,
    pub apps: Vec<String>,
}

type TargetGroupKey = (TargetKind, String, String, Option<String>, String);

fn extract_github_repo_from_url(url: &str) -> Option<String> {
    let rest = url.split("github.com/").nth(1)?;
    let mut parts = rest.split('/').filter(|s| !s.is_empty());
    let owner = parts.next()?;
    let repo = parts.next()?;
    Some(format!("{owner}/{repo}"))
}

fn extract_github_tag_from_url(url: &str) -> Option<String> {
    let (_, after_tags) = url.split_once("/releases/tags/")?;
    let tag = after_tags.split(['/', '?', '#']).next()?.trim();
    (!tag.is_empty()).then(|| tag.to_string())
}

fn build_github_apk_target(app: &AppConfig) -> Option<(String, Option<String>, String)> {
    let gh = app.sources.get("github");
    let has_gh_url = app
        .apk_url
        .as_deref()
        .is_some_and(|u| u.contains("github.com/") && u.contains("/releases"));
    if !app.apk_source.eq_ignore_ascii_case("github") && gh.is_none() && !has_gh_url {
        return None;
    }
    let repo = gh
        .and_then(|g| g.repo.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            app.apk_url
                .as_deref()
                .and_then(extract_github_repo_from_url)
        })?;
    let branch = gh
        .and_then(|g| g.tag.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("latest"))
        .map(str::to_string)
        .or_else(|| app.apk_url.as_deref().and_then(extract_github_tag_from_url));
    let primary_arch = app
        .architectures
        .first()
        .map(String::as_str)
        .unwrap_or("arm64-v8a");
    let pattern = gh
        .and_then(|g| g.asset_pattern.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|p| p.replace("{arch}", primary_arch))
        .unwrap_or_else(|| "*.apk".to_string());
    Some((repo, branch, pattern))
}

pub(crate) fn collect_release_targets(cfg: &Config) -> Vec<ReleaseTarget> {
    let mut grouped: BTreeMap<TargetGroupKey, Vec<String>> = BTreeMap::new();

    for (app_id, app) in &cfg.apps {
        if !app.enabled {
            continue;
        }
        if let Some(resolved) = cfg.resolve_patch_source(app) {
            grouped
                .entry((
                    TargetKind::Patch,
                    resolved.alias,
                    resolved.repo,
                    resolved.effective_branch,
                    resolved.asset_pattern,
                ))
                .or_default()
                .push(app_id.clone());
        } else if let Some((repo, branch, pattern)) = build_github_apk_target(app) {
            grouped
                .entry((
                    TargetKind::GithubApk,
                    format!("github:{repo}"),
                    repo,
                    branch,
                    pattern,
                ))
                .or_default()
                .push(app_id.clone());
        }
    }

    grouped
        .into_iter()
        .map(
            |((kind, source_alias, repo, effective_branch, asset_pattern), mut apps)| {
                apps.sort();
                ReleaseTarget {
                    kind,
                    source_alias,
                    repo,
                    effective_branch,
                    asset_pattern,
                    apps,
                }
            },
        )
        .collect()
}

fn pick_target_asset<'a>(
    target: &ReleaseTarget,
    release: &'a GhRelease,
    cfg: &Config,
) -> Option<&'a GhAsset> {
    if target.kind == TargetKind::Patch {
        return github::pick_asset(release, &target.asset_pattern);
    }
    let arch = target
        .apps
        .first()
        .and_then(|id| cfg.apps.get(id))
        .and_then(|a| a.architectures.first())
        .map(String::as_str)
        .unwrap_or("arm64-v8a");
    let exclude = &cfg.build.asset_exclude_patterns;
    let mut filtered = release.clone();
    filtered
        .assets
        .retain(|a| !exclude.iter().any(|pat| a.name.contains(pat)));

    let preferred_name = filtered
        .assets
        .iter()
        .filter(|a| {
            github::pick_asset(
                &GhRelease {
                    tag_name: release.tag_name.clone(),
                    target_commitish: release.target_commitish.clone(),
                    prerelease: release.prerelease,
                    assets: vec![(*a).clone()],
                },
                &target.asset_pattern,
            )
            .is_some()
        })
        .min_by_key(|a| {
            if a.name.contains(arch) {
                0
            } else if a.name.contains("all") || a.name.contains("universal") {
                1
            } else {
                2
            }
        })
        .map(|a| a.name.clone())?;

    release.assets.iter().find(|a| a.name == preferred_name)
}

enum PollResult {
    Ready {
        target: ReleaseTarget,
        release: GhRelease,
        asset: GhAsset,
        latest_bundle: String,
    },
    Unresolved {
        target: ReleaseTarget,
        reason: SkipReason,
    },
}

async fn poll_single_target(
    client: &Client,
    cfg: &Config,
    api_base: Option<&str>,
    target: ReleaseTarget,
) -> PollResult {
    let rel_res = match api_base {
        Some(base) => github::fetch_release_for_branch_conditional_with_base(
            client,
            base,
            &target.repo,
            target.effective_branch.as_deref(),
            None,
        )
        .await
        .and_then(|c| match c {
            github::ReleaseCheck::Modified { release, .. } => Ok(release),
            github::ReleaseCheck::NotModified => Err(github::FetchReleaseError::Other(
                anyhow::anyhow!("unexpected HTTP 304 Not Modified without If-None-Match"),
            )),
        }),
        None => {
            github::fetch_release_for_branch(
                client,
                &target.repo,
                target.effective_branch.as_deref(),
            )
            .await
        }
    };

    let release = match rel_res {
        Ok(r) => r,
        Err(FetchReleaseError::BranchNotFound {
            repo,
            branch,
            detail,
        }) => {
            warn!("Branch '{branch}' not found in {repo}: {detail}");
            return PollResult::Unresolved {
                target,
                reason: SkipReason::BranchNotFound { repo, branch },
            };
        }
        Err(e) => {
            let bdesc = target.effective_branch.as_deref().unwrap_or("latest");
            warn!(
                "Could not check updates for {} ({bdesc}): {e}",
                target.source_alias
            );
            return PollResult::Unresolved {
                target,
                reason: SkipReason::ReleaseFetchFailed(e.to_string()),
            };
        }
    };

    let Some(asset) = pick_target_asset(&target, &release, cfg).cloned() else {
        warn!(
            "Release {} in {} has no matching asset '{}' yet — skipping",
            release.tag_name, target.repo, target.asset_pattern
        );
        let reason = SkipReason::ReleaseAssetPending {
            repo: target.repo.clone(),
            tag: release.tag_name,
            pattern: target.asset_pattern.clone(),
        };
        return PollResult::Unresolved { target, reason };
    };

    let latest_bundle = match target.kind {
        TargetKind::Patch => {
            canonical_patch_bundle_id(&target.repo, &release.tag_name, &asset.name)
        }
        TargetKind::GithubApk => {
            canonical_github_apk_bundle_id(&target.repo, &asset.name, &release.tag_name)
        }
    };
    PollResult::Ready {
        target,
        release,
        asset,
        latest_bundle,
    }
}

fn format_previous_bundle(stored: Option<&str>, repo: &str, asset_name: &str) -> String {
    match stored.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if s.contains('/') => s.to_string(),
        Some(tag) => canonical_patch_bundle_id(repo, tag, asset_name),
        None => String::new(),
    }
}

fn app_wants_latest(app: &AppConfig) -> bool {
    app.version
        .as_deref()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("latest"))
}

fn app_pinned_version(app: &AppConfig) -> Option<String> {
    app.version
        .as_deref()
        .map(str::trim)
        .filter(|v| {
            !v.is_empty() && !v.eq_ignore_ascii_case("auto") && !v.eq_ignore_ascii_case("latest")
        })
        .map(str::to_string)
}

fn has_built_version(cache: &VersionCache, app_id: &str) -> bool {
    cache
        .app_versions
        .get(app_id)
        .is_some_and(|v| !v.trim().is_empty())
}

fn evaluate_github_apk_target(
    target: &ReleaseTarget,
    release: &GhRelease,
    asset: &GhAsset,
    latest_bundle: &str,
    cache: &VersionCache,
    report: &mut CheckUpdatesReport,
) {
    let mut source_recorded = false;
    for app_id in &target.apps {
        let prev_ver = cache.app_versions.get(app_id).cloned();
        let matches =
            github_apk_matches_state(cache, app_id, latest_bundle, &release.tag_name, &asset.name);
        if prev_ver.is_some() && matches {
            continue;
        }
        if !source_recorded {
            let previous_bundle = cache
                .app_patch_bundles
                .get(app_id)
                .cloned()
                .or_else(|| prev_ver.clone())
                .unwrap_or_default();
            report.changed_sources.push(ChangedSource {
                source: target.source_alias.clone(),
                repo: target.repo.clone(),
                branch: target.effective_branch.clone(),
                previous_bundle,
                latest_bundle: latest_bundle.to_string(),
                tag: release.tag_name.clone(),
            });
            source_recorded = true;
        }
        let reason = if prev_ver.is_none() {
            "initial_build"
        } else {
            "github_release_updated"
        };
        let target_version =
            crate::utils::version::extract_version_from_asset_filename(&asset.name)
                .or_else(|| {
                    crate::utils::version::extract_version_from_url_or_filename(&release.tag_name)
                })
                .or_else(|| Some(release.tag_name.clone()));
        report.changed_apps.push(app_id.clone());
        report.affected_details.push(AffectedAppDetail {
            app: app_id.clone(),
            package: String::new(),
            reason: reason.to_string(),
            previous_version: prev_ver,
            target_version,
            patch_bundle: Some(latest_bundle.to_string()),
        });
    }
}

struct PendingProbe {
    app_id: String,
    package: String,
    previous_version: Option<String>,
    patch_bundle: String,
    forced_reason: Option<String>,
    changed_source_candidate: Option<ChangedSource>,
}

enum PatchAppOutcome {
    Ready {
        reason: String,
        target_version: Option<String>,
    },
    NeedsProbe(Box<PendingProbe>),
    Skipped,
}

struct PatchEvalCtx<'a> {
    source_key: &'a str,
    latest_bundle: &'a str,
    release_tag: &'a str,
    is_multi_app: bool,
    patches: &'a [PatchMeta],
    inspection: &'a MppBundleInspection,
    cache: &'a VersionCache,
}

fn determine_forced_reason(
    app_id: &str,
    app: &AppConfig,
    ctx: &PatchEvalCtx<'_>,
) -> Option<String> {
    if ctx
        .cache
        .app_versions
        .get(app_id)
        .is_none_or(|v| v.trim().is_empty())
    {
        return Some("initial_build".to_string());
    }
    if patch_bundle_matches(
        ctx.cache,
        app_id,
        ctx.source_key,
        ctx.latest_bundle,
        ctx.release_tag,
    ) {
        return None;
    }
    if !ctx.is_multi_app {
        return Some("patch_bundle_updated".to_string());
    }
    let curr_digest = metadata::compute_app_patch_digest(ctx.inspection, ctx.patches, app);
    let unchanged = ctx.cache.app_patch_digests.get(app_id).is_some_and(|pd| {
        metadata::extract_extensions_sha256(pd) == metadata::extract_extensions_sha256(&curr_digest)
            && pd == &curr_digest
    });
    (!unchanged).then(|| "patch_bundle_updated".to_string())
}

fn refine_patch_reason(
    forced_reason: String,
    prev_ver: Option<&str>,
    target_version: Option<&str>,
) -> String {
    if forced_reason == "patch_bundle_updated" {
        if let (Some(prev), Some(target)) = (prev_ver, target_version) {
            if !crate::utils::version::version_eq(prev, target) {
                return "patch_version_updated".to_string();
            }
        }
    }
    forced_reason
}

fn resolve_compat_outcome(
    app_id: &str,
    app: &AppConfig,
    latest_bundle: &str,
    prev_ver: Option<String>,
    forced_reason: Option<String>,
    compat: CompatibleVersions,
    report: &mut CheckUpdatesReport,
) -> PatchAppOutcome {
    let fallback = compat.conflict_fallback();
    match compat {
        CompatibleVersions::Intersection(vs) if vs.is_empty() => {
            report
                .unresolved_apps
                .insert(app_id.to_string(), SkipReason::PackageNotInBundle);
            PatchAppOutcome::Skipped
        }
        CompatibleVersions::Intersection(vs) => match forced_reason {
            Some(reason) => {
                let target_version = crate::utils::version::max_version(&vs);
                let reason =
                    refine_patch_reason(reason, prev_ver.as_deref(), target_version.as_deref());
                PatchAppOutcome::Ready {
                    reason,
                    target_version,
                }
            }
            None => PatchAppOutcome::Skipped,
        },
        CompatibleVersions::Conflict { patch_versions } => {
            report.unresolved_apps.insert(
                app_id.to_string(),
                SkipReason::VersionConflict(patch_versions.clone()),
            );
            report.version_conflicts.push(VersionConflictEntry {
                app: app_id.to_string(),
                package: app.package.clone(),
                conflicts: patch_versions,
                fallback_candidate: fallback.clone(),
            });
            match forced_reason {
                Some(reason) => {
                    let reason =
                        refine_patch_reason(reason, prev_ver.as_deref(), fallback.as_deref());
                    PatchAppOutcome::Ready {
                        reason,
                        target_version: fallback,
                    }
                }
                None => PatchAppOutcome::Skipped,
            }
        }
        CompatibleVersions::Unconstrained | CompatibleVersions::Unknown => {
            PatchAppOutcome::NeedsProbe(Box::new(PendingProbe {
                app_id: app_id.to_string(),
                package: app.package.clone(),
                previous_version: prev_ver,
                patch_bundle: latest_bundle.to_string(),
                forced_reason,
                changed_source_candidate: None,
            }))
        }
    }
}

fn evaluate_patch_app(
    app_id: &str,
    app: &AppConfig,
    ctx: &PatchEvalCtx<'_>,
    report: &mut CheckUpdatesReport,
) -> PatchAppOutcome {
    let enabled_patches = app.effective_enabled_patches();
    let pkg_in_bundle = ctx.patches.iter().any(|p| {
        p.compatible_packages.is_empty()
            || p.compatible_packages.iter().any(|c| c.name == app.package)
    });
    let applicable = metadata::count_applicable_patches(
        ctx.patches,
        &app.package,
        &enabled_patches,
        &app.excluded_patches,
    );
    if !pkg_in_bundle || applicable == 0 {
        report
            .unresolved_apps
            .insert(app_id.to_string(), SkipReason::PackageNotInBundle);
        return PatchAppOutcome::Skipped;
    }

    let forced_reason = determine_forced_reason(app_id, app, ctx);

    if let Some(pin) = app_pinned_version(app) {
        return match forced_reason {
            Some(reason) => PatchAppOutcome::Ready {
                reason,
                target_version: Some(pin),
            },
            None => PatchAppOutcome::Skipped,
        };
    }

    let prev_ver = ctx.cache.app_versions.get(app_id).cloned();
    if app_wants_latest(app) {
        return PatchAppOutcome::NeedsProbe(Box::new(PendingProbe {
            app_id: app_id.to_string(),
            package: app.package.clone(),
            previous_version: prev_ver,
            patch_bundle: ctx.latest_bundle.to_string(),
            forced_reason,
            changed_source_candidate: None,
        }));
    }

    let compat = metadata::resolve_compatible_versions_for_app(ctx.patches, app, &enabled_patches);
    resolve_compat_outcome(
        app_id,
        app,
        ctx.latest_bundle,
        prev_ver,
        forced_reason,
        compat,
        report,
    )
}

async fn probe_latest_apk_version(
    cfg: &Config,
    client: &Client,
    app: &AppConfig,
    arch: &str,
) -> Option<String> {
    let allow_source =
        |name: &str| !app.strict_sources || app.source_priority.iter().any(|s| s == name);
    if allow_source("apkpure") {
        let api_entry = cfg.apk_sources.get("apkpure_api");
        if api_entry.is_none_or(|e| e.enabled) {
            let headers = api_entry.map(|e| e.headers.clone()).unwrap_or_default();
            if let Ok(Some(ver)) =
                crate::sources::apkpure::query_latest_version(client, &app.package, arch, &headers)
                    .await
            {
                return Some(ver);
            }
        }
    }
    if allow_source("aptoide") {
        if let Ok(Some(ver)) =
            crate::sources::aptoide::query_latest_version(client, &app.package, arch).await
        {
            return Some(ver);
        }
    }
    None
}

async fn resolve_pending_probes(
    cfg: &Config,
    client: &Client,
    probes: Vec<PendingProbe>,
    report: &mut CheckUpdatesReport,
) {
    let probed: Vec<(PendingProbe, Option<String>)> = stream::iter(probes)
        .map(|p| async move {
            let ver = if let Some(app) = cfg.apps.get(&p.app_id) {
                let arch = app
                    .architectures
                    .first()
                    .map(String::as_str)
                    .unwrap_or("arm64-v8a");
                probe_latest_apk_version(cfg, client, app, arch).await
            } else {
                None
            };
            (p, ver)
        })
        .buffer_unordered(APK_PROBE_CONCURRENCY)
        .collect()
        .await;

    for (p, probed_ver) in probed {
        match p.forced_reason {
            Some(reason) => {
                if let Some(src) = p.changed_source_candidate {
                    push_unique_changed_source(report, src);
                }
                report.changed_apps.push(p.app_id.clone());
                report.affected_details.push(AffectedAppDetail {
                    app: p.app_id,
                    package: p.package,
                    reason,
                    previous_version: p.previous_version,
                    target_version: probed_ver.or_else(|| Some("latest".to_string())),
                    patch_bundle: Some(p.patch_bundle),
                });
            }
            None => {
                if let (Some(pv), Some(prev)) = (probed_ver, p.previous_version.as_deref()) {
                    if !crate::utils::version::version_eq(&pv, prev) {
                        if let Some(src) = p.changed_source_candidate {
                            push_unique_changed_source(report, src);
                        }
                        report.changed_apps.push(p.app_id.clone());
                        report.affected_details.push(AffectedAppDetail {
                            app: p.app_id,
                            package: p.package,
                            reason: "apk_version_updated".to_string(),
                            previous_version: p.previous_version,
                            target_version: Some(pv),
                            patch_bundle: Some(p.patch_bundle),
                        });
                    }
                }
            }
        }
    }
}

struct ReadyPatchTarget<'a> {
    target: &'a ReleaseTarget,
    release: &'a GhRelease,
    asset: &'a GhAsset,
    latest_bundle: &'a str,
}

struct PatchEvalState<'a> {
    check_apk_versions: bool,
    cache: &'a VersionCache,
    cli_ready: &'a mut Option<Result<(), String>>,
    report: &'a mut CheckUpdatesReport,
    pending_probes: &'a mut Vec<PendingProbe>,
}

fn build_changed_source(
    ready: &ReadyPatchTarget<'_>,
    source_key: &str,
    cache: &VersionCache,
) -> ChangedSource {
    let prev_raw = cache
        .patch_source_tags
        .get(source_key)
        .map(String::as_str)
        .or_else(|| {
            ready
                .target
                .apps
                .iter()
                .find_map(|id| prev_app_patch_bundle(cache, id, source_key))
        });
    ChangedSource {
        source: ready.target.source_alias.clone(),
        repo: ready.target.repo.clone(),
        branch: ready.target.effective_branch.clone(),
        previous_bundle: format_previous_bundle(prev_raw, &ready.target.repo, &ready.asset.name),
        latest_bundle: ready.latest_bundle.to_string(),
        tag: ready.release.tag_name.clone(),
    }
}

fn push_unique_changed_source(report: &mut CheckUpdatesReport, src: ChangedSource) {
    if !report
        .changed_sources
        .iter()
        .any(|s| s.source == src.source && s.branch == src.branch)
    {
        report.changed_sources.push(src);
    }
}

async fn prepare_patch_target_mpp(
    cfg: &Config,
    client: &Client,
    ready: &ReadyPatchTarget<'_>,
    needs_download: bool,
    local_mpp: String,
    state: &mut PatchEvalState<'_>,
) -> Option<String> {
    if !needs_download {
        return Some(local_mpp);
    }
    let cli_status = match state.cli_ready {
        Some(res) => res.clone(),
        None => {
            let res = crate::utils::tools::ensure_cli_jar_only(cfg, client)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string());
            *state.cli_ready = Some(res.clone());
            res
        }
    };
    if let Err(err_msg) = cli_status {
        for id in &ready.target.apps {
            state
                .report
                .unresolved_apps
                .insert(id.clone(), SkipReason::MetadataLoadFailed(err_msg.clone()));
        }
        return None;
    }
    match crate::utils::tools::ensure_selective_patch_bundle(
        cfg,
        client,
        &ready.target.repo,
        ready.target.effective_branch.as_deref(),
        ready.release,
        ready.asset,
    )
    .await
    {
        Ok(p) => Some(p),
        Err(e) => {
            for id in &ready.target.apps {
                state
                    .report
                    .unresolved_apps
                    .insert(id.clone(), SkipReason::BundleDownloadFailed(e.to_string()));
            }
            None
        }
    }
}

async fn process_ready_patch_target(
    cfg: &Config,
    client: &Client,
    ready: &ReadyPatchTarget<'_>,
    state: &mut PatchEvalState<'_>,
) {
    let source_key = patch_source_cache_key(
        &ready.target.source_alias,
        ready.target.effective_branch.as_deref(),
    );
    let any_mismatch = ready.target.apps.iter().any(|id| {
        !patch_bundle_matches(
            state.cache,
            id,
            &source_key,
            ready.latest_bundle,
            &ready.release.tag_name,
        )
    });
    let any_missing_ver = ready
        .target
        .apps
        .iter()
        .any(|id| !has_built_version(state.cache, id));
    let any_latest = ready
        .target
        .apps
        .iter()
        .any(|id| cfg.apps.get(id).is_some_and(app_wants_latest));
    let needs_download = any_mismatch || any_missing_ver || state.check_apk_versions || any_latest;

    let local_mpp = crate::utils::tools::mpp_bundle_path(
        &cfg.build.tools_dir,
        &ready.target.repo,
        ready.target.effective_branch.as_deref(),
    );
    let (local_valid, local_sc) =
        crate::utils::tools::check_sidecar_and_integrity_async(&local_mpp).await;
    let has_matching_local = local_valid
        && local_sc
            .as_ref()
            .is_some_and(|s| s.tag == ready.release.tag_name);
    let cli_jar_path = format!("{}/morphe-cli.jar", cfg.build.tools_dir);
    let has_local_cli = crate::utils::tools::is_valid_jar_or_bundle_async(&cli_jar_path).await;

    if !needs_download && !(has_matching_local && has_local_cli) {
        return;
    }

    let Some(mpp_path) =
        prepare_patch_target_mpp(cfg, client, ready, needs_download, local_mpp, state).await
    else {
        return;
    };

    let any_experimental = ready
        .target
        .apps
        .iter()
        .any(|id| cfg.apps.get(id).is_some_and(|a| a.include_experimental));
    let Ok(patches) = metadata::load_with_options(cfg, &mpp_path, any_experimental)
        .await
        .map_err(|e| {
            for id in &ready.target.apps {
                state
                    .report
                    .unresolved_apps
                    .insert(id.clone(), SkipReason::MetadataLoadFailed(e.to_string()));
            }
        })
    else {
        return;
    };
    let Ok(inspection) = metadata::inspect_mpp_bundle(&mpp_path, &patches).map_err(|e| {
        for id in &ready.target.apps {
            state
                .report
                .unresolved_apps
                .insert(id.clone(), SkipReason::MetadataLoadFailed(e.to_string()));
        }
    }) else {
        return;
    };

    let eval_ctx = PatchEvalCtx {
        source_key: &source_key,
        latest_bundle: ready.latest_bundle,
        release_tag: &ready.release.tag_name,
        is_multi_app: ready.target.apps.len() > 1,
        patches: &patches,
        inspection: &inspection,
        cache: state.cache,
    };
    let mut source_recorded = false;
    for app_id in &ready.target.apps {
        let Some(app) = cfg.apps.get(app_id) else {
            continue;
        };
        match evaluate_patch_app(app_id, app, &eval_ctx, state.report) {
            PatchAppOutcome::Ready {
                reason,
                target_version,
            } => {
                state.report.changed_apps.push(app_id.clone());
                state.report.affected_details.push(AffectedAppDetail {
                    app: app_id.clone(),
                    package: app.package.clone(),
                    reason,
                    previous_version: state.cache.app_versions.get(app_id).cloned(),
                    target_version,
                    patch_bundle: Some(ready.latest_bundle.to_string()),
                });
                if any_mismatch && !source_recorded {
                    push_unique_changed_source(
                        state.report,
                        build_changed_source(ready, &source_key, state.cache),
                    );
                    source_recorded = true;
                }
            }
            PatchAppOutcome::NeedsProbe(mut probe) => {
                if any_mismatch && !source_recorded {
                    let src = build_changed_source(ready, &source_key, state.cache);
                    if probe.forced_reason.is_some() {
                        push_unique_changed_source(state.report, src);
                        source_recorded = true;
                    } else {
                        probe.changed_source_candidate = Some(src);
                    }
                }
                state.pending_probes.push(*probe);
            }
            PatchAppOutcome::Skipped => {}
        }
    }
}

pub(crate) async fn evaluate_updates_with_options(
    cfg: &Config,
    github_client: &Client,
    http_client: &Client,
    api_base: Option<&str>,
    check_apk_versions: bool,
) -> Result<CheckUpdatesReport> {
    let mut cache = load_version_cache_with_config(&cfg.build.version_cache, Some(cfg));
    let registry_path = cfg.paths.config_dir.join("releases_registry.json");
    backfill_versions_from_registry(&mut cache, &registry_path);

    let targets = collect_release_targets(cfg);
    let poll_results: Vec<PollResult> = stream::iter(targets)
        .map(|target| poll_single_target(github_client, cfg, api_base, target))
        .buffer_unordered(GITHUB_POLL_CONCURRENCY)
        .collect()
        .await;

    let mut report = CheckUpdatesReport::default();
    let mut cli_ready: Option<Result<(), String>> = None;
    let mut pending_probes: Vec<PendingProbe> = Vec::new();

    for res in poll_results {
        match res {
            PollResult::Unresolved { target, reason } => {
                for app_id in target.apps {
                    report.unresolved_apps.insert(app_id, reason.clone());
                }
            }
            PollResult::Ready {
                target,
                release,
                asset,
                latest_bundle,
            } => {
                if target.kind == TargetKind::GithubApk {
                    evaluate_github_apk_target(
                        &target,
                        &release,
                        &asset,
                        &latest_bundle,
                        &cache,
                        &mut report,
                    );
                } else {
                    let ready = ReadyPatchTarget {
                        target: &target,
                        release: &release,
                        asset: &asset,
                        latest_bundle: &latest_bundle,
                    };
                    let mut eval_state = PatchEvalState {
                        check_apk_versions,
                        cache: &cache,
                        cli_ready: &mut cli_ready,
                        report: &mut report,
                        pending_probes: &mut pending_probes,
                    };
                    process_ready_patch_target(cfg, github_client, &ready, &mut eval_state).await;
                }
            }
        }
    }

    if !pending_probes.is_empty() {
        resolve_pending_probes(cfg, http_client, pending_probes, &mut report).await;
    }

    for detail in &mut report.affected_details {
        if detail.package.is_empty() {
            if let Some(app) = cfg.apps.get(&detail.app) {
                detail.package = app.package.clone();
            }
        }
    }
    report.changed_apps.sort();
    report.changed_apps.dedup();
    report
        .changed_sources
        .sort_by(|a, b| a.source.cmp(&b.source));
    report.affected_details.sort_by(|a, b| a.app.cmp(&b.app));
    report.version_conflicts.sort_by(|a, b| a.app.cmp(&b.app));
    report.has_updates = !report.changed_apps.is_empty();

    info!(
        "check-updates complete: {} sources changed, {} apps affected, {} unresolved",
        report.changed_sources.len(),
        report.changed_apps.len(),
        report.unresolved_apps.len()
    );
    Ok(report)
}

pub async fn check_updates_with_out(
    cfg: &Config,
    json_output: bool,
    out_path: Option<&str>,
    check_apk_versions: bool,
) -> Result<()> {
    let github_client = crate::utils::make_github_client(cfg)?;
    let http_client = crate::utils::make_browser_client(cfg)?;
    let report =
        evaluate_updates_with_options(cfg, &github_client, &http_client, None, check_apk_versions)
            .await?;

    let rows: Vec<crate::ui::UpdateRow> = report
        .affected_details
        .iter()
        .map(|d| crate::ui::UpdateRow {
            app: d.app.clone(),
            previous_version: d.previous_version.clone().unwrap_or_default(),
            target_version: d.target_version.clone().unwrap_or_default(),
            patch_bundle: d.patch_bundle.clone().unwrap_or_default(),
            reason: d.reason.clone(),
        })
        .collect();
    crate::ui::update_summary(
        &rows,
        report.changed_sources.len(),
        report.unresolved_apps.len(),
    );

    if json_output || out_path.is_some() {
        let rendered = serde_json::to_string_pretty(&report)?;
        if let Some(p) = out_path {
            if let Some(parent) = Path::new(p).parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            std::fs::write(p, format!("{rendered}\n"))?;
        }
        if json_output {
            println!("{rendered}");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patcher::metadata::{PackageCompat, PatchMeta};
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_github(routes: HashMap<String, (u16, serde_json::Value)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = std::sync::Arc::new(routes);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let routes = std::sync::Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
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
                    let (status, body) = routes.get(path).cloned().unwrap_or_else(|| {
                        (
                            404,
                            serde_json::json!({ "message": format!("unmocked {path}") }),
                        )
                    });
                    let body_str = body.to_string();
                    let reason = if status == 200 { "OK" } else { "Not Found" };
                    let hdr = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body_str.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes()).await;
                    let _ = stream.write_all(body_str.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn make_test_mpp(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let f = std::fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in entries {
            z.start_file(*name, opts).unwrap();
            z.write_all(bytes).unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn collect_release_targets_dedups_sources_and_includes_microg() {
        let cfg = crate::config::load_config("./config").unwrap();
        let targets = collect_release_targets(&cfg);
        let anddea = targets
            .iter()
            .find(|t| t.source_alias == "anddea")
            .expect("anddea target");
        assert_eq!(anddea.effective_branch.as_deref(), Some("dev"));
        assert_eq!(anddea.apps, vec!["youtube", "youtube_music"]);

        let microg = targets
            .iter()
            .find(|t| t.kind == TargetKind::GithubApk && t.apps.contains(&"microg".to_string()))
            .expect("microg GitHub APK target");
        assert_eq!(microg.repo, "MorpheApp/MicroG-RE");
    }

    fn sample_eval_patches() -> Vec<PatchMeta> {
        vec![
            PatchMeta {
                name: "YtAds".into(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.google.android.youtube".into(),
                    versions: vec!["21.13.164".into(), "21.14.100".into()],
                    ..Default::default()
                }],
                ..Default::default()
            },
            PatchMeta {
                name: "MusicAds".into(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.google.android.apps.youtube.music".into(),
                    versions: vec!["9.15.51".into()],
                    ..Default::default()
                }],
                ..Default::default()
            },
            PatchMeta {
                name: "ConflictA".into(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.conflict".into(),
                    versions: vec!["1.0.0".into(), "1.1.0".into()],
                    ..Default::default()
                }],
                ..Default::default()
            },
            PatchMeta {
                name: "ConflictB".into(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.conflict".into(),
                    versions: vec!["2.0.0".into()],
                    ..Default::default()
                }],
                ..Default::default()
            },
            PatchMeta {
                name: "UnconstrainedPatch".into(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.universal".into(),
                    versions: vec![],
                    ..Default::default()
                }],
                ..Default::default()
            },
        ]
    }

    fn inspect_two_mpp_revisions(
        dir: &tempfile::TempDir,
        patches: &[PatchMeta],
    ) -> (metadata::MppBundleInspection, metadata::MppBundleInspection) {
        let mpp1 = dir.path().join("b1.mpp");
        let mpp2 = dir.path().join("b2.mpp");
        let yt_class = [
            vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61, 0, 2, 1, 0, 26],
            b"com.google.android.youtube".to_vec(),
        ]
        .concat();
        let ytm_class = [
            vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61, 0, 2, 1, 0, 37],
            b"com.google.android.apps.youtube.music".to_vec(),
        ]
        .concat();
        make_test_mpp(
            &mpp1,
            &[
                ("extensions/ext.rve", b"ext1"),
                ("app/patches/youtube/Ads.class", &yt_class),
                ("app/patches/music/Ads.class", &ytm_class),
            ],
        );
        let mut yt_class_v2 = yt_class;
        yt_class_v2.extend_from_slice(b"changed");
        make_test_mpp(
            &mpp2,
            &[
                ("extensions/ext.rve", b"ext1"),
                ("app/patches/youtube/Ads.class", &yt_class_v2),
                ("app/patches/music/Ads.class", &ytm_class),
            ],
        );
        let insp1 = metadata::inspect_mpp_bundle(mpp1.to_str().unwrap(), patches).unwrap();
        let insp2 = metadata::inspect_mpp_bundle(mpp2.to_str().unwrap(), patches).unwrap();
        (insp1, insp2)
    }

    #[test]
    fn evaluate_patch_app_multi_app_digests_and_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let patches = sample_eval_patches();
        let (insp1, insp2) = inspect_two_mpp_revisions(&dir, &patches);

        let yt = AppConfig {
            enabled: true,
            package: "com.google.android.youtube".into(),
            ..Default::default()
        };
        let ytm = AppConfig {
            enabled: true,
            package: "com.google.android.apps.youtube.music".into(),
            ..Default::default()
        };
        let pinned = AppConfig {
            enabled: true,
            package: "com.google.android.youtube".into(),
            version: Some("21.13.164".into()),
            ..Default::default()
        };

        let mut cache = VersionCache::default();
        cache
            .app_versions
            .insert("youtube".into(), "21.13.164".into());
        cache
            .app_versions
            .insert("youtube_music".into(), "9.15.51".into());
        cache
            .app_patch_bundles
            .insert("youtube".into(), "org/repo/patches-1.0.0.mpp".into());
        cache
            .app_patch_bundles
            .insert("youtube_music".into(), "org/repo/patches-1.0.0.mpp".into());
        cache.app_patch_digests.insert(
            "youtube".into(),
            metadata::compute_app_patch_digest(&insp1, &patches, &yt),
        );
        cache.app_patch_digests.insert(
            "youtube_music".into(),
            metadata::compute_app_patch_digest(&insp1, &patches, &ytm),
        );

        let mut report = CheckUpdatesReport::default();
        let multi_ctx = PatchEvalCtx {
            source_key: "anddea@dev",
            latest_bundle: "org/repo/patches-2.0.0.mpp",
            release_tag: "v2.0.0",
            is_multi_app: true,
            patches: &patches,
            inspection: &insp2,
            cache: &cache,
        };
        assert!(matches!(
            evaluate_patch_app("youtube", &yt, &multi_ctx, &mut report),
            PatchAppOutcome::Ready {
                target_version: Some(ref v),
                ..
            } if v == "21.14.100"
        ));
        assert!(
            matches!(
                evaluate_patch_app("youtube_music", &ytm, &multi_ctx, &mut report),
                PatchAppOutcome::Skipped
            ),
            "unaffected sibling on multi-app bundle must be skipped when extensions & pkg digest match"
        );

        let single_ctx = PatchEvalCtx {
            is_multi_app: false,
            ..multi_ctx
        };
        assert!(matches!(
            evaluate_patch_app("youtube_pin", &pinned, &single_ctx, &mut report),
            PatchAppOutcome::Ready {
                target_version: Some(ref v),
                ..
            } if v == "21.13.164"
        ));
    }

    #[test]
    fn evaluate_patch_app_conflict_missing_and_unconstrained() {
        let dir = tempfile::tempdir().unwrap();
        let patches = sample_eval_patches();
        let (_insp1, insp2) = inspect_two_mpp_revisions(&dir, &patches);

        let mut cache = VersionCache::default();
        cache
            .app_versions
            .insert("conflict_app".into(), "1.0.0".into());

        let mut report = CheckUpdatesReport::default();
        let ctx = PatchEvalCtx {
            source_key: "src",
            latest_bundle: "org/repo/patches-2.0.0.mpp",
            release_tag: "v2.0.0",
            is_multi_app: false,
            patches: &patches,
            inspection: &insp2,
            cache: &cache,
        };

        let conflict_app = AppConfig {
            enabled: true,
            package: "com.conflict".into(),
            ..Default::default()
        };
        assert!(matches!(
            evaluate_patch_app("conflict_app", &conflict_app, &ctx, &mut report),
            PatchAppOutcome::Ready {
                target_version: Some(ref v),
                ..
            } if v == "2.0.0"
        ));
        assert_eq!(report.version_conflicts.len(), 1);
        assert!(matches!(
            report.unresolved_apps.get("conflict_app"),
            Some(SkipReason::VersionConflict(_))
        ));

        let missing_pkg = AppConfig {
            enabled: true,
            package: "com.missing.pkg".into(),
            ..Default::default()
        };
        assert!(matches!(
            evaluate_patch_app("missing_app", &missing_pkg, &ctx, &mut report),
            PatchAppOutcome::Skipped
        ));
        assert_eq!(
            report.unresolved_apps.get("missing_app"),
            Some(&SkipReason::PackageNotInBundle)
        );

        let univ_app = AppConfig {
            enabled: true,
            package: "com.universal".into(),
            ..Default::default()
        };
        assert!(matches!(
            evaluate_patch_app("univ_app", &univ_app, &ctx, &mut report),
            PatchAppOutcome::NeedsProbe(_)
        ));
    }

    fn setup_mock_poll_cfg(dir: &tempfile::TempDir) -> (Config, std::path::PathBuf, String) {
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cache_path = dir.path().join("version_cache.json");
        std::fs::write(
            cfg_dir.join("releases_registry.json"),
            r#"{ "stock_apps": { "microg": { "filename": "microg.apk", "url": "u", "tag": "t", "updated_at": "z", "version": "7.3.2" } } }"#,
        )
        .unwrap();

        let initial_cache = serde_json::json!({
            "patch_source_tags": {
                "anddea@dev": "v4.4.0-dev.9",
                "pending_src": "v1.0.0",
                "xlite_src@x-lite": "v3.11.1"
            },
            "app_versions": {
                "youtube": "21.13.164",
                "pending_app": "1.0.0",
                "xlite_app": "12.0.0"
            }
        });
        let cache_raw = format!(
            "{}\n",
            serde_json::to_string_pretty(&initial_cache).unwrap()
        );
        std::fs::write(&cache_path, &cache_raw).unwrap();

        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.apps.clear();
        cfg.patch_sources.clear();
        cfg.paths.config_dir = cfg_dir;
        cfg.build.version_cache = cache_path.to_string_lossy().to_string();
        cfg.build.tools_dir = dir.path().join("tools").to_string_lossy().to_string();

        for (alias, repo, branch) in [
            ("anddea", "anddea/revanced-patches", Some("dev")),
            ("pending_src", "org/pending", None),
            ("xlite_src", "crimera/piko", Some("x-lite")),
        ] {
            cfg.patch_sources.insert(
                alias.to_string(),
                crate::config::patches::PatchSourceEntry {
                    repo: repo.to_string(),
                    asset_pattern: "*.mpp".to_string(),
                    branch: branch.map(str::to_string),
                    version: None,
                    description: None,
                    provider: "github".to_string(),
                },
            );
        }
        cfg.apps.insert(
            "youtube".into(),
            AppConfig {
                enabled: true,
                package: "com.google.android.youtube".into(),
                patch_source: "anddea".into(),
                patch_branch: Some("dev".into()),
                ..Default::default()
            },
        );
        cfg.apps.insert(
            "pending_app".into(),
            AppConfig {
                enabled: true,
                package: "com.pending".into(),
                patch_source: "pending_src".into(),
                ..Default::default()
            },
        );
        cfg.apps.insert(
            "xlite_app".into(),
            AppConfig {
                enabled: true,
                package: "com.twitter.android".into(),
                patch_source: "xlite_src".into(),
                ..Default::default()
            },
        );
        cfg.apps.insert(
            "microg".into(),
            AppConfig {
                enabled: true,
                package: "app.revanced.android.gms".into(),
                patch_source: "none".into(),
                apk_source: "github".into(),
                apk_url: Some("https://github.com/MorpheApp/MicroG-RE/releases/latest".into()),
                ..Default::default()
            },
        );
        (cfg, cache_path, cache_raw)
    }

    fn mock_poll_routes() -> HashMap<String, (u16, serde_json::Value)> {
        HashMap::from([
            (
                "/repos/anddea/revanced-patches/releases?per_page=15".into(),
                (
                    200,
                    serde_json::json!([{
                        "tag_name": "v4.4.0-dev.9",
                        "target_commitish": "dev",
                        "prerelease": true,
                        "assets": [{ "name": "patches-4.4.0-dev.9.mpp", "browser_download_url": "https://invalid/p.mpp" }]
                    }]),
                ),
            ),
            (
                "/repos/org/pending/releases/latest".into(),
                (
                    200,
                    serde_json::json!({
                        "tag_name": "v1.1.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [
                            { "name": "patches-1.1.0.mpp.asc", "browser_download_url": "https://invalid/p.asc" },
                            { "name": "patches-list.json", "browser_download_url": "https://invalid/p.json" }
                        ]
                    }),
                ),
            ),
            (
                "/repos/crimera/piko/releases?per_page=30".into(),
                (
                    200,
                    serde_json::json!([{
                        "tag_name": "v4.0.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [{ "name": "patches-4.0.0.mpp", "browser_download_url": "https://invalid/p4.mpp" }]
                    }]),
                ),
            ),
            (
                "/repos/MorpheApp/MicroG-RE/releases/latest".into(),
                (
                    200,
                    serde_json::json!({
                        "tag_name": "v7.4.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [{ "name": "microg-7.4.0.apk", "browser_download_url": "https://invalid/microg.apk" }]
                    }),
                ),
            ),
        ])
    }

    #[tokio::test]
    async fn poll_and_evaluate_readonly_bare_tag_migration_pending_asset_branch_not_found_and_microg(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, cache_path, cache_raw) = setup_mock_poll_cfg(&dir);
        let api_base = spawn_mock_github(mock_poll_routes()).await;
        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();
        let report = evaluate_updates_with_options(&cfg, &client, &client, Some(&api_base), false)
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&cache_path).unwrap(), cache_raw);
        assert!(report.has_updates);
        assert_eq!(report.changed_apps, vec!["microg".to_string()]);
        assert!(!report.changed_apps.contains(&"youtube".to_string()));
        assert!(!report.changed_apps.contains(&"pending_app".to_string()));
        assert!(!report.changed_apps.contains(&"xlite_app".to_string()));
        assert!(matches!(
            report.unresolved_apps.get("pending_app"),
            Some(SkipReason::ReleaseAssetPending { tag, .. }) if tag == "v1.1.0"
        ));
        assert!(matches!(
            report.unresolved_apps.get("xlite_app"),
            Some(SkipReason::BranchNotFound { branch, .. }) if branch == "x-lite"
        ));
    }

    type MockRouteMap = HashMap<String, (u16, &'static str, Vec<u8>)>;

    async fn spawn_mutable_mock_server(
        routes: std::sync::Arc<std::sync::RwLock<MockRouteMap>>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_clone = std::sync::Arc::clone(&seen);

        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let routes = std::sync::Arc::clone(&routes);
                let seen = std::sync::Arc::clone(&seen_clone);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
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
                    seen.lock().unwrap().push(path.to_string());
                    let (status, ctype, body) = routes
                        .read()
                        .unwrap()
                        .get(path)
                        .cloned()
                        .unwrap_or_else(|| {
                            (
                                404,
                                "application/json",
                                serde_json::json!({ "message": format!("unmocked {path}") })
                                    .to_string()
                                    .into_bytes(),
                            )
                        });
                    let reason = if status == 200 { "OK" } else { "Not Found" };
                    let hdr = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn json_route(status: u16, val: serde_json::Value) -> (u16, &'static str, Vec<u8>) {
        (status, "application/json", val.to_string().into_bytes())
    }

    fn build_mpp_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut cursor);
            let opts =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            for (name, bytes) in entries {
                z.start_file(*name, opts).unwrap();
                z.write_all(bytes).unwrap();
            }
            z.start_file("META-INF/pad.bin", opts).unwrap();
            z.write_all(&[0x55; 1100]).unwrap();
            z.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn copy_real_config_to_temp(dir: &tempfile::TempDir) -> (Config, std::path::PathBuf, Vec<u8>) {
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        for name in [
            "apps.yaml",
            "sources.yaml",
            "build.yaml",
            "module.yaml",
            "modules.yaml",
            "version_cache.json",
            "releases_registry.json",
        ] {
            std::fs::copy(Path::new("./config").join(name), cfg_dir.join(name)).unwrap();
        }
        let cache_path = cfg_dir.join("version_cache.json");
        let cache_bytes = std::fs::read(&cache_path).unwrap();
        let mut cfg = crate::config::load_config(&cfg_dir).unwrap();
        cfg.build.version_cache = cache_path.to_string_lossy().to_string();
        cfg.build.tools_dir = dir.path().join("tools").to_string_lossy().to_string();
        let tmp_dir = dir.path().join("tmp");
        cfg.build.temp_dir = tmp_dir.to_string_lossy().to_string();
        cfg.paths.temp_dir = tmp_dir;
        (cfg, cache_path, cache_bytes)
    }

    #[tokio::test]
    async fn real_config_bare_tag_migration_produces_zero_false_updates() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, cache_path, orig_bytes) = copy_real_config_to_temp(&dir);
        let cache: VersionCache = serde_json::from_slice(&orig_bytes).unwrap();

        let mut routes: MockRouteMap = HashMap::new();
        for target in collect_release_targets(&cfg) {
            if target.kind == TargetKind::GithubApk {
                routes.insert(
                    format!("/repos/{}/releases/latest", target.repo),
                    json_route(
                        200,
                        serde_json::json!({
                            "tag_name": "v7.3.2",
                            "target_commitish": "main",
                            "prerelease": false,
                            "assets": [{ "name": "microg-v7.3.2.apk", "browser_download_url": "https://invalid/microg.apk" }]
                        }),
                    ),
                );
                continue;
            }
            let sk =
                patch_source_cache_key(&target.source_alias, target.effective_branch.as_deref());
            let tag = cache
                .patch_source_tags
                .get(&sk)
                .cloned()
                .unwrap_or_else(|| panic!("missing patch_source_tags entry for {sk}"));
            let tag_no_v = tag.trim_start_matches(['v', 'V']);
            let asset_name = format!("patches-{tag_no_v}.mpp");
            match target.effective_branch.as_deref() {
                Some("dev") => {
                    routes.insert(
                        format!("/repos/{}/releases?per_page=15", target.repo),
                        json_route(
                            200,
                            serde_json::json!([{
                                "tag_name": tag,
                                "target_commitish": "dev",
                                "prerelease": true,
                                "assets": [{ "name": asset_name, "browser_download_url": "https://invalid/p.mpp" }]
                            }]),
                        ),
                    );
                }
                Some(branch) => {
                    routes.insert(
                        format!("/repos/{}/releases?per_page=30", target.repo),
                        json_route(
                            200,
                            serde_json::json!([{
                                "tag_name": tag,
                                "target_commitish": branch,
                                "prerelease": false,
                                "assets": [{ "name": asset_name, "browser_download_url": "https://invalid/p.mpp" }]
                            }]),
                        ),
                    );
                }
                None => {
                    routes.insert(
                        format!("/repos/{}/releases/latest", target.repo),
                        json_route(
                            200,
                            serde_json::json!({
                                "tag_name": tag,
                                "target_commitish": "main",
                                "prerelease": false,
                                "assets": [{ "name": asset_name, "browser_download_url": "https://invalid/p.mpp" }]
                            }),
                        ),
                    );
                }
            }
        }

        let routes = std::sync::Arc::new(std::sync::RwLock::new(routes));
        let (api_base, _) = spawn_mutable_mock_server(routes).await;
        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();
        let report = evaluate_updates_with_options(&cfg, &client, &client, Some(&api_base), false)
            .await
            .unwrap();

        assert!(!report.has_updates, "unexpected updates: {report:?}");
        assert!(report.changed_apps.is_empty());
        assert!(report.changed_sources.is_empty());
        assert!(report.unresolved_apps.is_empty());
        assert_eq!(std::fs::read(&cache_path).unwrap(), orig_bytes);
        assert!(!Path::new(&cfg.build.tools_dir).exists());
    }

    fn setup_branch_isolation_cfg(dir: &tempfile::TempDir) -> Config {
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let tools_dir = dir.path().join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        crate::patcher::metadata::tests::write_synthetic_cli_jar(&tools_dir.join("morphe-cli.jar"));

        let cache_path = dir.path().join("version_cache.json");
        std::fs::write(
            &cache_path,
            serde_json::json!({
                "patch_source_tags": {
                    "anddea": "anddea/revanced-patches/patches-4.3.0.mpp",
                    "anddea@dev": "v4.4.0-dev.9",
                    "newpiko@x-lite": "v3.11.1"
                },
                "app_versions": {
                    "yt_stable": "21.10.0",
                    "yt_dev": "21.13.164",
                    "x_piko": "12.19.1"
                }
            })
            .to_string(),
        )
        .unwrap();

        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.apps.clear();
        cfg.patch_sources.clear();
        cfg.paths.config_dir = cfg_dir;
        cfg.build.version_cache = cache_path.to_string_lossy().to_string();
        cfg.build.tools_dir = tools_dir.to_string_lossy().to_string();
        cfg.patch_sources.insert(
            "anddea".into(),
            crate::config::patches::PatchSourceEntry {
                repo: "anddea/revanced-patches".into(),
                asset_pattern: "*.mpp".into(),
                branch: None,
                version: None,
                description: None,
                provider: "github".into(),
            },
        );
        cfg.patch_sources.insert(
            "newpiko".into(),
            crate::config::patches::PatchSourceEntry {
                repo: "crimera/piko".into(),
                asset_pattern: "*.mpp".into(),
                branch: Some("x-lite".into()),
                version: None,
                description: None,
                provider: "github".into(),
            },
        );
        cfg.apps.insert(
            "yt_stable".into(),
            AppConfig {
                enabled: true,
                package: "com.google.android.youtube".into(),
                patch_source: "anddea".into(),
                ..Default::default()
            },
        );
        cfg.apps.insert(
            "yt_dev".into(),
            AppConfig {
                enabled: true,
                package: "com.google.android.youtube".into(),
                patch_source: "anddea".into(),
                patch_branch: Some("dev".into()),
                ..Default::default()
            },
        );
        cfg.apps.insert(
            "x_piko".into(),
            AppConfig {
                enabled: true,
                package: "com.twitter.android".into(),
                patch_source: "newpiko".into(),
                ..Default::default()
            },
        );
        cfg
    }

    #[tokio::test]
    async fn branch_isolation_and_named_branch_no_fallback_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = setup_branch_isolation_cfg(&dir);
        let stable_mpp = crate::utils::tools::mpp_bundle_path(
            &cfg.build.tools_dir,
            "anddea/revanced-patches",
            None,
        );
        let dev_mpp = crate::utils::tools::mpp_bundle_path(
            &cfg.build.tools_dir,
            "anddea/revanced-patches",
            Some("dev"),
        );
        assert_ne!(stable_mpp, dev_mpp);
        assert_ne!(
            patch_source_cache_key("anddea", None),
            patch_source_cache_key("anddea", Some("dev"))
        );

        let dev_meta = "\
Name: YtAds
Enabled: true
Compatible packages:
\tPackage name: com.google.android.youtube
\tCompatible versions:
\t\t21.14.100
";
        let dev_mpp_bytes =
            build_mpp_zip_bytes(&[("META-INF/patches-metadata.txt", dev_meta.as_bytes())]);

        let routes = std::sync::Arc::new(std::sync::RwLock::new(HashMap::new()));
        let (base, seen) = spawn_mutable_mock_server(std::sync::Arc::clone(&routes)).await;
        {
            let mut w = routes.write().unwrap();
            w.insert(
                "/repos/anddea/revanced-patches/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v4.3.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [{ "name": "patches-4.3.0.mpp", "browser_download_url": format!("{base}/dl/stable.mpp") }]
                    }),
                ),
            );
            w.insert(
                "/repos/anddea/revanced-patches/releases?per_page=15".into(),
                json_route(
                    200,
                    serde_json::json!([{
                        "tag_name": "v4.4.0-dev.10",
                        "target_commitish": "dev",
                        "prerelease": true,
                        "assets": [{ "name": "patches-4.4.0-dev.10.mpp", "browser_download_url": format!("{base}/dl/dev.mpp") }]
                    }]),
                ),
            );
            w.insert(
                "/dl/dev.mpp".into(),
                (200, "application/octet-stream", dev_mpp_bytes),
            );
            w.insert(
                "/repos/crimera/piko/releases?per_page=30".into(),
                json_route(
                    200,
                    serde_json::json!([
                        { "tag_name": "v4.0.0", "target_commitish": "main", "prerelease": false, "assets": [{ "name": "patches-4.0.0.mpp", "browser_download_url": format!("{base}/dl/p4.mpp") }] },
                        { "tag_name": "v3.11.1", "target_commitish": "x-lite", "prerelease": false, "assets": [{ "name": "patches-3.11.1.mpp", "browser_download_url": format!("{base}/dl/xlite.mpp") }] }
                    ]),
                ),
            );
            w.insert(
                "/repos/crimera/piko/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v4.0.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [{ "name": "patches-4.0.0.mpp", "browser_download_url": format!("{base}/dl/p4.mpp") }]
                    }),
                ),
            );
        }

        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();
        let rep1 = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert_eq!(rep1.changed_apps, vec!["yt_dev".to_string()]);
        assert!(!rep1.changed_apps.contains(&"yt_stable".to_string()));
        assert!(!rep1.changed_apps.contains(&"x_piko".to_string()));
        assert!(Path::new(&dev_mpp).exists());
        assert!(!Path::new(&stable_mpp).exists());

        routes.write().unwrap().insert(
            "/repos/crimera/piko/releases?per_page=30".into(),
            json_route(
                200,
                serde_json::json!([{
                    "tag_name": "v4.0.0",
                    "target_commitish": "main",
                    "prerelease": false,
                    "assets": [{ "name": "patches-4.0.0.mpp", "browser_download_url": format!("{base}/dl/p4.mpp") }]
                }]),
            ),
        );
        seen.lock().unwrap().clear();
        let rep2 = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert_eq!(
            rep2.unresolved_apps.get("x_piko"),
            Some(&SkipReason::BranchNotFound {
                repo: "crimera/piko".into(),
                branch: "x-lite".into(),
            })
        );
        assert!(
            !seen
                .lock()
                .unwrap()
                .iter()
                .any(|p| p == "/repos/crimera/piko/releases/latest"),
            "x-lite must never fall back to /releases/latest"
        );
    }

    #[tokio::test]
    async fn pending_mpp_asset_signature_only_and_empty_assets_skipped_until_uploaded() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let tools_dir = dir.path().join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        crate::patcher::metadata::tests::write_synthetic_cli_jar(&tools_dir.join("morphe-cli.jar"));

        let cache_path = dir.path().join("version_cache.json");
        std::fs::write(
            &cache_path,
            serde_json::json!({
                "patch_source_tags": { "sig_src": "v1.0.0", "empty_src": "v1.0.0" },
                "app_versions": { "sig_app": "1.0.0", "empty_app": "1.0.0" }
            })
            .to_string(),
        )
        .unwrap();

        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.apps.clear();
        cfg.patch_sources.clear();
        cfg.paths.config_dir = cfg_dir;
        cfg.build.version_cache = cache_path.to_string_lossy().to_string();
        cfg.build.tools_dir = tools_dir.to_string_lossy().to_string();
        for (alias, repo) in [("sig_src", "org/sig"), ("empty_src", "org/empty")] {
            cfg.patch_sources.insert(
                alias.into(),
                crate::config::patches::PatchSourceEntry {
                    repo: repo.into(),
                    asset_pattern: "*.mpp".into(),
                    branch: None,
                    version: None,
                    description: None,
                    provider: "github".into(),
                },
            );
        }
        cfg.apps.insert(
            "sig_app".into(),
            AppConfig {
                enabled: true,
                package: "com.sig.app".into(),
                patch_source: "sig_src".into(),
                ..Default::default()
            },
        );
        cfg.apps.insert(
            "empty_app".into(),
            AppConfig {
                enabled: true,
                package: "com.empty.app".into(),
                patch_source: "empty_src".into(),
                ..Default::default()
            },
        );

        let routes = std::sync::Arc::new(std::sync::RwLock::new(HashMap::from([
            (
                "/repos/org/sig/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v1.1.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [
                            { "name": "patches-1.1.0.mpp.asc", "browser_download_url": "https://invalid/p.asc" },
                            { "name": "patches-1.1.0.json", "browser_download_url": "https://invalid/p.json" }
                        ]
                    }),
                ),
            ),
            (
                "/repos/org/empty/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v1.1.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": []
                    }),
                ),
            ),
        ])));
        let (base, _) = spawn_mutable_mock_server(std::sync::Arc::clone(&routes)).await;
        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();

        let rep1 = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert!(!rep1.has_updates);
        assert!(rep1.changed_apps.is_empty());
        assert!(rep1.changed_sources.is_empty());
        assert!(matches!(
            rep1.unresolved_apps.get("sig_app"),
            Some(SkipReason::ReleaseAssetPending { tag, .. }) if tag == "v1.1.0"
        ));
        assert!(matches!(
            rep1.unresolved_apps.get("empty_app"),
            Some(SkipReason::ReleaseAssetPending { tag, .. }) if tag == "v1.1.0"
        ));

        let mpp_meta = "Name: SigPatch\nEnabled: true\nCompatible packages:\n\tPackage name: com.sig.app\n\tCompatible versions:\n\t\t1.2.0\n";
        let mpp_bytes =
            build_mpp_zip_bytes(&[("META-INF/patches-metadata.txt", mpp_meta.as_bytes())]);
        {
            let mut w = routes.write().unwrap();
            w.insert(
                "/repos/org/sig/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v1.1.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [
                            { "name": "patches-1.1.0.mpp.asc", "browser_download_url": "https://invalid/p.asc" },
                            { "name": "patches-1.1.0.mpp", "browser_download_url": format!("{base}/dl/sig.mpp") }
                        ]
                    }),
                ),
            );
            w.insert(
                "/dl/sig.mpp".into(),
                (200, "application/octet-stream", mpp_bytes),
            );
        }

        let rep2 = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert!(rep2.has_updates);
        assert_eq!(rep2.changed_apps, vec!["sig_app".to_string()]);
        assert_eq!(rep2.changed_sources.len(), 1);
        assert!(!rep2.unresolved_apps.contains_key("sig_app"));
        assert!(rep2.unresolved_apps.contains_key("empty_app"));
    }

    fn setup_rushiranpise_two_app_cfg(
        dir: &tempfile::TempDir,
        second_app: &str,
        second_pkg: &str,
    ) -> (Config, std::path::PathBuf, std::path::PathBuf) {
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let tools_dir = dir.path().join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        crate::patcher::metadata::tests::write_synthetic_cli_jar(&tools_dir.join("morphe-cli.jar"));

        let cache_path = dir.path().join("version_cache.json");
        let reg_path = cfg_dir.join("releases_registry.json");
        std::fs::write(&reg_path, "{}").unwrap();
        std::fs::write(
            &cache_path,
            serde_json::json!({
                "patch_source_tags": { "rushiranpise": "v1.23.1" },
                "app_versions": { "adguard": "4.14.68", second_app: "5.8.1" }
            })
            .to_string(),
        )
        .unwrap();

        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.apps.retain(|k, _| k == "adguard" || k == second_app);
        cfg.apps.get_mut("adguard").unwrap().package = "com.adguard.android".into();
        cfg.apps.get_mut(second_app).unwrap().package = second_pkg.into();
        cfg.paths.config_dir = cfg_dir;
        cfg.build.version_cache = cache_path.to_string_lossy().to_string();
        cfg.build.tools_dir = tools_dir.to_string_lossy().to_string();
        (cfg, cache_path, reg_path)
    }

    #[tokio::test]
    async fn partial_build_failure_record_build_state_and_next_check_updates_retry() {
        use crate::report::{AppBuildReport, BuildReport, BuildReportSummary, BuildStatus};

        let dir = tempfile::tempdir().unwrap();
        let (cfg, cache_path, reg_path) =
            setup_rushiranpise_two_app_cfg(&dir, "drama_box", "com.storymatrix.drama");

        let meta = "\
Name: AdGuardPrem
Enabled: true
Compatible packages:
\tPackage name: com.adguard.android
\tCompatible versions:
\t\t4.15.0

Name: DramaPrem
Enabled: true
Compatible packages:
\tPackage name: com.storymatrix.drama
\tCompatible versions:
\t\t5.9.0
";
        let mpp_bytes = build_mpp_zip_bytes(&[("META-INF/patches-metadata.txt", meta.as_bytes())]);
        let routes = std::sync::Arc::new(std::sync::RwLock::new(HashMap::new()));
        let (base, _) = spawn_mutable_mock_server(std::sync::Arc::clone(&routes)).await;
        {
            let mut w = routes.write().unwrap();
            w.insert(
                "/repos/rushiranpise/morphe-patches/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v1.24.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [{ "name": "patches-1.24.0.mpp", "browser_download_url": format!("{base}/dl/rush-1.24.0.mpp") }]
                    }),
                ),
            );
            w.insert(
                "/dl/rush-1.24.0.mpp".into(),
                (200, "application/octet-stream", mpp_bytes),
            );
        }
        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();

        let rep1 = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert_eq!(rep1.changed_apps, vec!["adguard", "drama_box"]);

        let new_bundle = "rushiranpise/morphe-patches/patches-1.24.0.mpp";
        let build1_path = dir.path().join("BUILD_REPORT.json");
        let build1 = BuildReport {
            schema_version: BuildReport::CURRENT_SCHEMA_VERSION.to_string(),
            build_timestamp: "2026-11-30T00:00:00Z".into(),
            revancex_version: "1.2.0".into(),
            summary: BuildReportSummary::default(),
            apps: BTreeMap::from([
                (
                    "adguard".into(),
                    AppBuildReport {
                        status: BuildStatus::Success,
                        resolved_version: Some("4.15.0".into()),
                        patch_source_key: Some("rushiranpise".into()),
                        patch_bundle_id: Some(new_bundle.into()),
                        patch_bundle_tag: Some("v1.24.0".into()),
                        ..Default::default()
                    },
                ),
                (
                    "drama_box".into(),
                    AppBuildReport {
                        status: BuildStatus::Failed,
                        patch_source_key: Some("rushiranpise".into()),
                        patch_bundle_id: Some(new_bundle.into()),
                        patch_bundle_tag: Some("v1.24.0".into()),
                        ..Default::default()
                    },
                ),
            ]),
        };
        std::fs::write(&build1_path, serde_json::to_string(&build1).unwrap()).unwrap();
        crate::utils::cache::record_build_state_to_cache(
            &cfg,
            &build1_path,
            &reg_path,
            None,
            &cache_path,
        )
        .unwrap();

        let mid_cache = crate::utils::cache::load_version_cache_with_config(&cache_path, None);
        assert_eq!(
            mid_cache.app_patch_bundles.get("adguard").unwrap(),
            new_bundle
        );
        assert_eq!(mid_cache.app_versions.get("adguard").unwrap(), "4.15.0");
        assert_eq!(
            mid_cache.app_patch_bundles.get("drama_box").unwrap(),
            "v1.23.1"
        );
        assert_eq!(
            mid_cache.patch_source_tags.get("rushiranpise").unwrap(),
            "v1.23.1"
        );

        let rep2 = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert_eq!(rep2.changed_apps, vec!["drama_box".to_string()]);
        assert!(!rep2.changed_apps.contains(&"adguard".to_string()));

        let build2 = BTreeMap::from([(
            "drama_box".to_string(),
            AppBuildReport {
                status: BuildStatus::Success,
                resolved_version: Some("5.9.0".into()),
                patch_source_key: Some("rushiranpise".into()),
                patch_bundle_id: Some(new_bundle.into()),
                patch_bundle_tag: Some("v1.24.0".into()),
                ..Default::default()
            },
        )]);
        std::fs::write(&build1_path, serde_json::to_string(&build2).unwrap()).unwrap();
        crate::utils::cache::record_build_state_to_cache(
            &cfg,
            &build1_path,
            &reg_path,
            None,
            &cache_path,
        )
        .unwrap();
        let rep3 = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert!(!rep3.has_updates);
        assert!(rep3.changed_apps.is_empty());
    }

    #[tokio::test]
    async fn partial_build_test_report_failure_triggers_retry_only_for_failed_app() {
        use crate::report::{AppBuildReport, BuildStatus};
        use crate::testing::{TestReport, TestReportItem, TestStatus};

        let dir = tempfile::tempdir().unwrap();
        let (cfg, cache_path, reg_path) =
            setup_rushiranpise_two_app_cfg(&dir, "camscanner", "com.intsig.camscanner");

        let meta = "\
Name: AdGuardPrem
Enabled: true
Compatible packages:
\tPackage name: com.adguard.android
\tCompatible versions:
\t\t4.15.0

Name: CamScannerPrem
Enabled: true
Compatible packages:
\tPackage name: com.intsig.camscanner
\tCompatible versions:
\t\t7.25.0
";
        let mpp_bytes = build_mpp_zip_bytes(&[("META-INF/patches-metadata.txt", meta.as_bytes())]);
        let routes = std::sync::Arc::new(std::sync::RwLock::new(HashMap::new()));
        let (base, _) = spawn_mutable_mock_server(std::sync::Arc::clone(&routes)).await;
        {
            let mut w = routes.write().unwrap();
            w.insert(
                "/repos/rushiranpise/morphe-patches/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v1.24.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [{ "name": "patches-1.24.0.mpp", "browser_download_url": format!("{base}/dl/rush.mpp") }]
                    }),
                ),
            );
            w.insert(
                "/dl/rush.mpp".into(),
                (200, "application/octet-stream", mpp_bytes),
            );
        }

        let new_bundle = "rushiranpise/morphe-patches/patches-1.24.0.mpp";
        let report_path = dir.path().join("BUILD_REPORT.json");
        let test_path = dir.path().join("TEST_REPORT.json");
        let build_apps = BTreeMap::from([
            (
                "adguard".to_string(),
                AppBuildReport {
                    status: BuildStatus::Success,
                    resolved_version: Some("4.15.0".into()),
                    patch_source_key: Some("rushiranpise".into()),
                    patch_bundle_id: Some(new_bundle.into()),
                    patch_bundle_tag: Some("v1.24.0".into()),
                    ..Default::default()
                },
            ),
            (
                "camscanner".to_string(),
                AppBuildReport {
                    status: BuildStatus::Degraded,
                    resolved_version: Some("7.25.0".into()),
                    patch_source_key: Some("rushiranpise".into()),
                    patch_bundle_id: Some(new_bundle.into()),
                    patch_bundle_tag: Some("v1.24.0".into()),
                    ..Default::default()
                },
            ),
        ]);
        let test_rep = TestReport {
            items: vec![TestReportItem {
                app: "camscanner".into(),
                package: "com.intsig.camscanner".into(),
                status: TestStatus::Failed,
                install_ms: None,
                launch_ms: None,
                reason: Some("launch crash".into()),
                version_strategy: None,
            }],
            passed: 0,
            failed: 1,
            skipped: 0,
        };
        std::fs::write(&report_path, serde_json::to_string(&build_apps).unwrap()).unwrap();
        std::fs::write(&test_path, serde_json::to_string(&test_rep).unwrap()).unwrap();

        crate::utils::cache::record_build_state_to_cache(
            &cfg,
            &report_path,
            &reg_path,
            Some(&test_path),
            &cache_path,
        )
        .unwrap();

        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();
        let report = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert_eq!(report.changed_apps, vec!["camscanner".to_string()]);
    }

    #[tokio::test]
    async fn microg_github_apk_update_populates_canonical_bundle_and_versions() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("releases_registry.json"),
            r#"{ "stock_apps": { "microg": { "filename": "microg.apk", "url": "u", "tag": "t", "updated_at": "z", "version": "7.3.2" } } }"#,
        )
        .unwrap();
        let cache_path = dir.path().join("version_cache.json");
        std::fs::write(&cache_path, "{}").unwrap();

        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.apps.retain(|k, _| k == "microg");
        cfg.patch_sources.clear();
        cfg.paths.config_dir = cfg_dir;
        cfg.build.version_cache = cache_path.to_string_lossy().to_string();
        cfg.build.tools_dir = dir.path().join("tools").to_string_lossy().to_string();

        let routes = std::sync::Arc::new(std::sync::RwLock::new(HashMap::from([(
            "/repos/MorpheApp/MicroG-RE/releases/latest".into(),
            json_route(
                200,
                serde_json::json!({
                    "tag_name": "v7.3.2",
                    "target_commitish": "main",
                    "prerelease": false,
                    "assets": [{ "name": "microg-v7.3.2.apk", "browser_download_url": "https://invalid/mg.apk" }]
                }),
            ),
        )])));
        let (base, _) = spawn_mutable_mock_server(std::sync::Arc::clone(&routes)).await;
        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();

        let rep_same = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert!(!rep_same.has_updates);

        routes.write().unwrap().insert(
            "/repos/MorpheApp/MicroG-RE/releases/latest".into(),
            json_route(
                200,
                serde_json::json!({
                    "tag_name": "v7.4.0",
                    "target_commitish": "main",
                    "prerelease": false,
                    "assets": [
                        { "name": "microg-hw-7.4.0.apk", "browser_download_url": "https://invalid/hw.apk" },
                        { "name": "microg-armeabi-v7a-7.4.0.apk", "browser_download_url": "https://invalid/v7a.apk" },
                        { "name": "microg-arm64-v8a-7.4.0.apk", "browser_download_url": "https://invalid/arm64.apk" },
                        { "name": "microg-arm64-v8a-7.4.0.apk.asc", "browser_download_url": "https://invalid/asc" }
                    ]
                }),
            ),
        );

        let rep_upd = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert!(rep_upd.has_updates);
        assert_eq!(rep_upd.changed_apps, vec!["microg".to_string()]);
        assert_eq!(rep_upd.affected_details.len(), 1);
        let d = &rep_upd.affected_details[0];
        assert_eq!(d.app, "microg");
        assert_eq!(d.package, "app.revanced.android.gms");
        assert_eq!(d.reason, "github_release_updated");
        assert_eq!(d.previous_version.as_deref(), Some("7.3.2"));
        assert_eq!(d.target_version.as_deref(), Some("7.4.0"));
        assert_eq!(
            d.patch_bundle.as_deref(),
            Some("MorpheApp/MicroG-RE/microg-arm64-v8a-7.4.0.apk@v7.4.0")
        );
        assert_eq!(rep_upd.changed_sources.len(), 1);
        assert_eq!(rep_upd.changed_sources[0].tag, "v7.4.0");
    }

    fn setup_target_version_e2e_cfg(dir: &tempfile::TempDir) -> Config {
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let tools_dir = dir.path().join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        crate::patcher::metadata::tests::write_synthetic_cli_jar(&tools_dir.join("morphe-cli.jar"));

        let cache_path = dir.path().join("version_cache.json");
        std::fs::write(
            &cache_path,
            serde_json::json!({
                "patch_source_tags": { "multi": "v1.0.0" },
                "app_versions": {
                    "yt_inter": "21.13.164",
                    "yt_pin": "21.13.164",
                    "conflict_app": "1.0.0",
                    "univ_app": "1.0.0"
                }
            })
            .to_string(),
        )
        .unwrap();

        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.apps.clear();
        cfg.patch_sources.clear();
        cfg.paths.config_dir = cfg_dir;
        cfg.build.version_cache = cache_path.to_string_lossy().to_string();
        cfg.build.tools_dir = tools_dir.to_string_lossy().to_string();
        cfg.patch_sources.insert(
            "multi".into(),
            crate::config::patches::PatchSourceEntry {
                repo: "org/multi".into(),
                asset_pattern: "*.mpp".into(),
                branch: None,
                version: None,
                description: None,
                provider: "github".into(),
            },
        );
        for (id, pkg, ver, strict) in [
            ("yt_inter", "com.yt.inter", None, false),
            ("yt_pin", "com.yt.pin", Some("21.13.164"), false),
            ("conflict_app", "com.conflict", None, false),
            ("univ_app", "com.universal", None, true),
        ] {
            cfg.apps.insert(
                id.into(),
                AppConfig {
                    enabled: true,
                    package: pkg.into(),
                    patch_source: "multi".into(),
                    version: ver.map(str::to_string),
                    strict_sources: strict,
                    ..Default::default()
                },
            );
        }
        cfg
    }

    #[tokio::test]
    async fn target_version_extraction_end_to_end_via_synthetic_cli_jar() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = setup_target_version_e2e_cfg(&dir);
        let meta = "\
Name: YtInterA
Enabled: true
Compatible packages:
\tPackage name: com.yt.inter
\tCompatible versions:
\t\t21.13.164
\t\t21.14.100

Name: YtInterB
Enabled: true
Compatible packages:
\tPackage name: com.yt.inter
\tCompatible versions:
\t\t21.14.100
\t\t21.15.0

Name: YtPin
Enabled: true
Compatible packages:
\tPackage name: com.yt.pin
\tCompatible versions:
\t\t21.13.164
\t\t21.14.100

Name: ConflictA
Enabled: true
Compatible packages:
\tPackage name: com.conflict
\tCompatible versions:
\t\t1.0.0
\t\t1.1.0

Name: ConflictB
Enabled: true
Compatible packages:
\tPackage name: com.conflict
\tCompatible versions:
\t\t2.0.0

Name: UnivPatch
Enabled: true
Compatible packages:
\tPackage name: com.universal
";
        let mpp_bytes = build_mpp_zip_bytes(&[("META-INF/patches-metadata.txt", meta.as_bytes())]);
        let routes = std::sync::Arc::new(std::sync::RwLock::new(HashMap::new()));
        let (base, _) = spawn_mutable_mock_server(std::sync::Arc::clone(&routes)).await;
        {
            let mut w = routes.write().unwrap();
            w.insert(
                "/repos/org/multi/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v2.0.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [{ "name": "patches-2.0.0.mpp", "browser_download_url": format!("{base}/dl/multi.mpp") }]
                    }),
                ),
            );
            w.insert(
                "/dl/multi.mpp".into(),
                (200, "application/octet-stream", mpp_bytes),
            );
        }

        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();
        let rep = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();

        let by_app: HashMap<&str, &AffectedAppDetail> = rep
            .affected_details
            .iter()
            .map(|d| (d.app.as_str(), d))
            .collect();
        assert_eq!(
            by_app["yt_inter"].target_version.as_deref(),
            Some("21.14.100")
        );
        assert_eq!(
            by_app["yt_pin"].target_version.as_deref(),
            Some("21.13.164")
        );
        assert_eq!(
            by_app["conflict_app"].target_version.as_deref(),
            Some("2.0.0")
        );
        assert_eq!(
            by_app["univ_app"].previous_version.as_deref(),
            Some("1.0.0")
        );
        assert_eq!(by_app["univ_app"].target_version.as_deref(), Some("latest"));

        assert_eq!(rep.version_conflicts.len(), 1);
        assert_eq!(rep.version_conflicts[0].app, "conflict_app");
        assert_eq!(
            rep.version_conflicts[0].fallback_candidate.as_deref(),
            Some("2.0.0")
        );
        assert!(matches!(
            rep.unresolved_apps.get("conflict_app"),
            Some(SkipReason::VersionConflict(_))
        ));
    }

    #[tokio::test]
    async fn metadata_load_failure_during_discovery_records_unresolved_app() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let tools_dir = dir.path().join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        crate::patcher::metadata::tests::write_synthetic_cli_jar(&tools_dir.join("morphe-cli.jar"));
        let cache_path = dir.path().join("version_cache.json");
        std::fs::write(
            &cache_path,
            r#"{"patch_source_tags":{"s":"v1.0.0"},"app_versions":{"a":"1.0"}}"#,
        )
        .unwrap();

        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.apps.clear();
        cfg.patch_sources.clear();
        cfg.paths.config_dir = cfg_dir;
        cfg.build.version_cache = cache_path.to_string_lossy().to_string();
        cfg.build.tools_dir = tools_dir.to_string_lossy().to_string();
        cfg.patch_sources.insert(
            "s".into(),
            crate::config::patches::PatchSourceEntry {
                repo: "org/fail".into(),
                asset_pattern: "*.mpp".into(),
                branch: None,
                version: None,
                description: None,
                provider: "github".into(),
            },
        );
        cfg.apps.insert(
            "a".into(),
            AppConfig {
                enabled: true,
                package: "com.fail".into(),
                patch_source: "s".into(),
                ..Default::default()
            },
        );

        let fail_mpp = build_mpp_zip_bytes(&[("META-INF/fail.txt", b"bad bundle")]);
        let routes = std::sync::Arc::new(std::sync::RwLock::new(HashMap::new()));
        let (base, _) = spawn_mutable_mock_server(std::sync::Arc::clone(&routes)).await;
        {
            let mut w = routes.write().unwrap();
            w.insert(
                "/repos/org/fail/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v2.0.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [{ "name": "patches-2.0.0.mpp", "browser_download_url": format!("{base}/dl/fail.mpp") }]
                    }),
                ),
            );
            w.insert(
                "/dl/fail.mpp".into(),
                (200, "application/octet-stream", fail_mpp),
            );
        }

        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();
        let rep = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert!(!rep.has_updates);
        assert!(rep.changed_sources.is_empty());
        assert!(matches!(
            rep.unresolved_apps.get("a"),
            Some(SkipReason::MetadataLoadFailed(msg)) if msg.contains("bad bundle")
        ));
    }

    #[tokio::test]
    async fn multi_app_source_emits_no_phantom_changed_source_when_zero_apps_affected() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, cache_path, _) =
            setup_rushiranpise_two_app_cfg(&dir, "drama_box", "com.storymatrix.drama");

        let meta = "\
Name: AdGuardPrem
Enabled: true
Compatible packages:
\tPackage name: com.adguard.android
\tCompatible versions:
\t\t4.15.0

Name: DramaPrem
Enabled: true
Compatible packages:
\tPackage name: com.storymatrix.drama
\tCompatible versions:
\t\t5.9.0
";
        let adg_class = [
            vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61, 0, 2, 1, 0, 19],
            b"com.adguard.android".to_vec(),
        ]
        .concat();
        let drama_class = [
            vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61, 0, 2, 1, 0, 21],
            b"com.storymatrix.drama".to_vec(),
        ]
        .concat();
        let mpp_bytes = build_mpp_zip_bytes(&[
            ("META-INF/patches-metadata.txt", meta.as_bytes()),
            ("app/adguard/Adg.class", &adg_class),
            ("app/drama/Drama.class", &drama_class),
        ]);
        let tmp_mpp = dir.path().join("inspect.mpp");
        std::fs::write(&tmp_mpp, &mpp_bytes).unwrap();
        let parsed = metadata::parse_list_patches_output(meta);
        let insp = metadata::inspect_mpp_bundle(tmp_mpp.to_str().unwrap(), &parsed).unwrap();
        let drama_digest =
            metadata::compute_app_patch_digest(&insp, &parsed, &cfg.apps["drama_box"]);

        let new_bundle = "rushiranpise/morphe-patches/patches-1.24.0.mpp";
        std::fs::write(
            &cache_path,
            serde_json::json!({
                "patch_source_tags": { "rushiranpise": "v1.23.1" },
                "app_versions": { "adguard": "4.15.0", "drama_box": "5.9.0" },
                "app_patch_bundles": {
                    "adguard": new_bundle,
                    "drama_box": "v1.23.1"
                },
                "app_patch_digests": {
                    "drama_box": drama_digest
                }
            })
            .to_string(),
        )
        .unwrap();

        let routes = std::sync::Arc::new(std::sync::RwLock::new(HashMap::new()));
        let (base, _) = spawn_mutable_mock_server(std::sync::Arc::clone(&routes)).await;
        {
            let mut w = routes.write().unwrap();
            w.insert(
                "/repos/rushiranpise/morphe-patches/releases/latest".into(),
                json_route(
                    200,
                    serde_json::json!({
                        "tag_name": "v1.24.0",
                        "target_commitish": "main",
                        "prerelease": false,
                        "assets": [{ "name": "patches-1.24.0.mpp", "browser_download_url": format!("{base}/dl/rush.mpp") }]
                    }),
                ),
            );
            w.insert(
                "/dl/rush.mpp".into(),
                (200, "application/octet-stream", mpp_bytes),
            );
        }

        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();
        let rep = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert!(!rep.has_updates);
        assert!(rep.changed_apps.is_empty());
        assert!(
            rep.changed_sources.is_empty(),
            "unexpected phantom changed_sources: {:?}",
            rep.changed_sources
        );
    }

    #[tokio::test]
    async fn poll_single_target_handles_unexpected_304_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, _, _) =
            setup_rushiranpise_two_app_cfg(&dir, "drama_box", "com.storymatrix.drama");
        let routes = std::sync::Arc::new(std::sync::RwLock::new(HashMap::from([(
            "/repos/rushiranpise/morphe-patches/releases/latest".into(),
            (304, "application/json", Vec::new()),
        )])));
        let (base, _) = spawn_mutable_mock_server(routes).await;
        let client = Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap();
        let rep = evaluate_updates_with_options(&cfg, &client, &client, Some(&base), false)
            .await
            .unwrap();
        assert!(!rep.has_updates);
        assert!(rep.changed_sources.is_empty());
        assert!(matches!(
            rep.unresolved_apps.get("adguard"),
            Some(SkipReason::ReleaseFetchFailed(msg)) if msg.contains("304")
        ));
    }

    #[test]
    fn evaluate_patch_app_experimental_and_version_bump_reason() {
        let dir = tempfile::tempdir().unwrap();
        let patches = vec![PatchMeta {
            name: "MusicAds".into(),
            enabled_by_default: true,
            compatible_packages: vec![PackageCompat {
                name: "com.google.android.apps.youtube.music".into(),
                versions: vec!["9.15.51".into()],
                experimental_versions: vec!["9.40.51".into()],
                ..Default::default()
            }],
            ..Default::default()
        }];
        let (_i1, insp) = inspect_two_mpp_revisions(&dir, &patches);
        let mut cache = VersionCache::default();
        cache
            .app_versions
            .insert("youtube_music".into(), "9.15.51".into());
        cache
            .app_patch_bundles
            .insert("youtube_music".into(), "org/repo/patches-1.0.0.mpp".into());

        let ctx = PatchEvalCtx {
            source_key: "anddea@dev",
            latest_bundle: "org/repo/patches-2.0.0.mpp",
            release_tag: "v2.0.0",
            is_multi_app: false,
            patches: &patches,
            inspection: &insp,
            cache: &cache,
        };
        let mut report = CheckUpdatesReport::default();

        let stable_app = AppConfig {
            enabled: true,
            package: "com.google.android.apps.youtube.music".into(),
            include_experimental: false,
            ..Default::default()
        };
        assert!(matches!(
            evaluate_patch_app("youtube_music", &stable_app, &ctx, &mut report),
            PatchAppOutcome::Ready {
                ref reason,
                target_version: Some(ref v),
            } if reason == "patch_bundle_updated" && v == "9.15.51"
        ));

        let exp_app = AppConfig {
            include_experimental: true,
            ..stable_app
        };
        assert!(matches!(
            evaluate_patch_app("youtube_music", &exp_app, &ctx, &mut report),
            PatchAppOutcome::Ready {
                ref reason,
                target_version: Some(ref v),
            } if reason == "patch_version_updated" && v == "9.40.51"
        ));
    }
}
