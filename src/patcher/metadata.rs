use crate::config::Config;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::OnceCell;

#[derive(Debug, Clone)]
pub struct PatchMeta {
    pub name: String,
    pub enabled_by_default: bool,
    pub compatible_packages: Vec<PackageCompat>,
}

#[derive(Debug, Clone)]
pub struct PackageCompat {
    pub name: String,
    pub versions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    len: u64,
    modified_ns: u128,
}

static CACHE: OnceCell<Mutex<HashMap<CacheKey, Arc<Vec<PatchMeta>>>>> = OnceCell::const_new();

async fn get_cache() -> &'static Mutex<HashMap<CacheKey, Arc<Vec<PatchMeta>>>> {
    CACHE
        .get_or_init(|| async { Mutex::new(HashMap::new()) })
        .await
}

pub async fn load(cfg: &Config, mpp_path: &str) -> Result<Arc<Vec<PatchMeta>>> {
    let file_meta = tokio::fs::metadata(mpp_path).await?;
    let modified_ns = file_meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let key = CacheKey {
        path: PathBuf::from(mpp_path),
        len: file_meta.len(),
        modified_ns,
    };
    {
        let cache = crate::utils::lock_unpoisoned(get_cache().await);
        if let Some(cached) = cache.get(&key) {
            return Ok(cached.clone());
        }
    }

    let cli_jar = format!("{}/morphe-cli.jar", cfg.build.tools_dir);
    let output = tokio::process::Command::new("java")
        .args([
            "-jar",
            &cli_jar,
            "list-patches",
            &format!("--patches={mpp_path}"),
            "-p",
            "-v",
        ])
        .output()
        .await?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        anyhow::bail!(
            "morphe-cli list-patches exited with {} for {mpp_path}: {detail}",
            output.status
        );
    }

    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let patches = parse_list_patches_output(&text);
    let arc = Arc::new(patches);

    {
        let mut cache = crate::utils::lock_unpoisoned(get_cache().await);
        cache.insert(key, arc.clone());
    }

    Ok(arc)
}

pub fn parse_list_patches_output(text: &str) -> Vec<PatchMeta> {
    let mut patches = Vec::new();
    let mut current_name = String::new();
    let mut current_enabled = true;
    let mut current_packages: Vec<PackageCompat> = Vec::new();
    let mut current_pkg_name = String::new();
    let mut current_pkg_versions: Vec<String> = Vec::new();
    let mut in_compatible = false;

    let flush_pkg = |pkg_name: &mut String,
                     pkg_versions: &mut Vec<String>,
                     packages: &mut Vec<PackageCompat>| {
        if !pkg_name.is_empty() {
            packages.push(PackageCompat {
                name: std::mem::take(pkg_name),
                versions: std::mem::take(pkg_versions),
            });
        }
    };

    let flush_patch = |name: &mut String,
                       enabled: &mut bool,
                       pkg_name: &mut String,
                       pkg_versions: &mut Vec<String>,
                       packages: &mut Vec<PackageCompat>,
                       patches: &mut Vec<PatchMeta>| {
        flush_pkg(pkg_name, pkg_versions, packages);
        if !name.is_empty() {
            patches.push(PatchMeta {
                name: std::mem::take(name),
                enabled_by_default: std::mem::replace(enabled, true),
                compatible_packages: std::mem::take(packages),
            });
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix("Name:") {
            flush_patch(
                &mut current_name,
                &mut current_enabled,
                &mut current_pkg_name,
                &mut current_pkg_versions,
                &mut current_packages,
                &mut patches,
            );
            current_name = name.trim().to_string();
            current_enabled = true;
            in_compatible = false;
        } else if let Some(val) = trimmed.strip_prefix("Enabled:") {
            current_enabled = !val.trim().eq_ignore_ascii_case("false");
            in_compatible = false;
        } else if let Some(pkg) = trimmed.strip_prefix("Package name:") {
            flush_pkg(
                &mut current_pkg_name,
                &mut current_pkg_versions,
                &mut current_packages,
            );
            current_pkg_name = pkg.trim().to_string();
            in_compatible = false;
        } else if trimmed.starts_with("Compatible versions:") {
            in_compatible = true;
        } else if in_compatible {
            if trimmed.is_empty()
                || trimmed.starts_with("Version codes:")
                || trimmed.starts_with("Index:")
                || trimmed.starts_with("Name:")
                || trimmed.starts_with("Package name:")
            {
                in_compatible = false;
            } else if !current_pkg_versions.contains(&trimmed.to_string()) {
                current_pkg_versions.push(trimmed.to_string());
            }
        }
    }

    flush_patch(
        &mut current_name,
        &mut current_enabled,
        &mut current_pkg_name,
        &mut current_pkg_versions,
        &mut current_packages,
        &mut patches,
    );

    patches
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CompatibleVersions {
    Unconstrained,
    Intersection(Vec<String>),
    Conflict {
        patch_versions: Vec<(String, Vec<String>)>,
    },
    Unknown,
}

impl CompatibleVersions {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        match self {
            CompatibleVersions::Unconstrained | CompatibleVersions::Unknown => true,
            CompatibleVersions::Intersection(v) => v.is_empty(),
            CompatibleVersions::Conflict { .. } => true,
        }
    }

    pub fn to_vec(&self) -> Vec<String> {
        match self {
            CompatibleVersions::Intersection(v) => v.clone(),
            _ => Vec::new(),
        }
    }
}

fn select_active_patches<'a>(
    patches: &'a [PatchMeta],
    enabled_patches: &[String],
    excluded_patches: &[String],
) -> Vec<&'a PatchMeta> {
    patches
        .iter()
        .filter(|patch| {
            if excluded_patches.iter().any(|e| {
                e.eq_ignore_ascii_case(&patch.name)
                    || crate::patcher::name::normalize(e)
                        == crate::patcher::name::normalize(&patch.name)
            }) {
                return false;
            }
            if enabled_patches.is_empty() {
                patch.enabled_by_default
            } else {
                enabled_patches.iter().any(|e| {
                    e.eq_ignore_ascii_case(&patch.name)
                        || crate::patcher::name::normalize(e)
                            == crate::patcher::name::normalize(&patch.name)
                })
            }
        })
        .collect()
}

pub fn count_applicable_patches(
    patches: &[PatchMeta],
    package: &str,
    enabled_patches: &[String],
    excluded_patches: &[String],
) -> usize {
    select_active_patches(patches, enabled_patches, excluded_patches)
        .into_iter()
        .filter(|patch| {
            patch.compatible_packages.is_empty()
                || patch.compatible_packages.iter().any(|c| c.name == package)
        })
        .count()
}

pub fn resolve_compatible_versions(
    patches: &[PatchMeta],
    package: &str,
    enabled_patches: &[String],
    excluded_patches: &[String],
) -> CompatibleVersions {
    let active_patches = select_active_patches(patches, enabled_patches, excluded_patches);

    if active_patches.is_empty() {
        if !enabled_patches.is_empty() {
            return CompatibleVersions::Intersection(Vec::new());
        } else {
            return CompatibleVersions::Unconstrained;
        }
    }

    let mut constraining: Vec<(String, Vec<String>)> = Vec::new();
    let mut has_universal = false;
    let mut has_incompatible_patch = false;

    for patch in &active_patches {
        if patch.compatible_packages.is_empty() {
            has_universal = true;
            tracing::info!(
                "{package}: patch '{}' has no package/version constraints, treating as compatible with all versions",
                patch.name
            );
        } else if let Some(compat) = patch.compatible_packages.iter().find(|c| c.name == package) {
            if compat.versions.is_empty() {
                has_universal = true;
                tracing::info!(
                    "{package}: patch '{}' has no version constraints, treating as compatible with all versions",
                    patch.name
                );
            } else {
                constraining.push((patch.name.clone(), compat.versions.clone()));
            }
        } else if !enabled_patches.is_empty() {
            tracing::warn!(
                "{package}: enabled patch '{}' does not list {package} in compatible packages",
                patch.name
            );
            has_incompatible_patch = true;
        }
    }

    if has_incompatible_patch {
        return CompatibleVersions::Intersection(Vec::new());
    }

    if constraining.is_empty() {
        if has_universal {
            return CompatibleVersions::Unconstrained;
        } else {
            return CompatibleVersions::Intersection(Vec::new());
        }
    }

    let first_versions = &constraining[0].1;
    let mut intersection: std::collections::HashSet<&str> =
        first_versions.iter().map(|s| s.as_str()).collect();

    for (_, versions) in &constraining[1..] {
        let set: std::collections::HashSet<&str> = versions.iter().map(|s| s.as_str()).collect();
        intersection = intersection.intersection(&set).copied().collect();
    }

    if intersection.is_empty() {
        return CompatibleVersions::Conflict {
            patch_versions: constraining,
        };
    }

    let mut result: Vec<String> = intersection.into_iter().map(String::from).collect();
    result.sort_by(|a, b| {
        let pa = crate::utils::version::parse_version_numbers(a);
        let pb = crate::utils::version::parse_version_numbers(b);
        crate::utils::version::compare_version_parts(&pa, &pb)
    });

    CompatibleVersions::Intersection(result)
}

pub fn expected_mpp_path(cfg: &Config, app: &crate::config::AppConfig) -> Option<String> {
    if app.patch_source.is_empty() || app.patch_source == "none" {
        return None;
    }
    let (repo, source_branch) = cfg
        .patch_sources
        .get(&app.patch_source)
        .map(|p| (p.repo.as_str(), p.branch.as_deref()))
        .unwrap_or((app.patch_source.as_str(), None));
    if repo.is_empty() {
        return None;
    }
    let branch = app
        .patches_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            app.patch_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| source_branch.map(str::trim).filter(|s| !s.is_empty()));
    Some(crate::utils::tools::mpp_bundle_path(
        &cfg.build.tools_dir,
        repo,
        branch,
    ))
}

pub fn resolve_mpp_path(cfg: &Config, app: &crate::config::AppConfig) -> Option<String> {
    let path = expected_mpp_path(cfg, app)?;
    std::path::Path::new(&path).exists().then_some(path)
}

const MAX_MPP_ENTRY_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct MppEntryDigest {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct MppBundleInspection {
    pub extensions_sha256: String,
    pub code_entries: Vec<MppEntryDigest>,
    pub direct_dir_packages: BTreeMap<String, BTreeSet<String>>,
    pub subtree_dir_packages: BTreeMap<String, BTreeSet<String>>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    bytes_to_hex(digest.as_ref())
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn scan_class_utf8_packages(bytes: &[u8], all_packages: &BTreeSet<&str>) -> BTreeSet<String> {
    let mut matched = BTreeSet::new();
    if bytes.len() < 10 || !bytes.starts_with(&[0xCA, 0xFE, 0xBA, 0xBE]) {
        return matched;
    }
    let cp_count = u16::from_be_bytes([bytes[8], bytes[9]]);
    let mut pos = 10usize;
    let mut idx = 1u16;
    while idx < cp_count && pos < bytes.len() {
        let tag = bytes[pos];
        pos += 1;
        match tag {
            1 => {
                if pos + 2 > bytes.len() {
                    break;
                }
                let len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                pos += 2;
                if pos + len > bytes.len() {
                    break;
                }
                if let Ok(s) = std::str::from_utf8(&bytes[pos..pos + len]) {
                    if all_packages.contains(s) {
                        matched.insert(s.to_string());
                    }
                }
                pos += len;
            }
            7 | 8 | 16 | 19 | 20 => pos += 2,
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => pos += 4,
            5 | 6 => {
                pos += 8;
                idx += 1;
            }
            15 => pos += 3,
            _ => break,
        }
        idx += 1;
    }
    matched
}

fn scan_text_packages(bytes: &[u8], all_packages: &BTreeSet<&str>) -> BTreeSet<String> {
    let mut matched = BTreeSet::new();
    if bytes.len() > 512 * 1024 {
        return matched;
    }
    let text = String::from_utf8_lossy(bytes);
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';
    for &pkg in all_packages {
        let mut start = 0;
        while let Some(idx) = text[start..].find(pkg) {
            let abs = start + idx;
            let end = abs + pkg.len();
            let left_ok = abs == 0 || !is_ident(text.as_bytes()[abs - 1]);
            let right_ok = end >= text.len() || !is_ident(text.as_bytes()[end]);
            if left_ok && right_ok {
                matched.insert(pkg.to_string());
                break;
            }
            start = end;
        }
    }
    matched
}

fn extract_referenced_packages(
    bytes: &[u8],
    norm_path: &str,
    all_packages: &BTreeSet<&str>,
) -> BTreeSet<String> {
    if all_packages.is_empty() {
        return BTreeSet::new();
    }
    if norm_path.ends_with(".class") {
        scan_class_utf8_packages(bytes, all_packages)
    } else if [
        ".json",
        ".xml",
        ".properties",
        ".txt",
        ".list",
        ".yaml",
        ".yml",
    ]
    .iter()
    .any(|ext| norm_path.ends_with(ext))
    {
        scan_text_packages(bytes, all_packages)
    } else {
        BTreeSet::new()
    }
}

fn record_dir_packages(
    direct_dir_packages: &mut BTreeMap<String, BTreeSet<String>>,
    subtree_dir_packages: &mut BTreeMap<String, BTreeSet<String>>,
    parent_dir: &str,
    refs: &BTreeSet<String>,
) {
    if refs.is_empty() {
        return;
    }
    direct_dir_packages
        .entry(parent_dir.to_string())
        .or_default()
        .extend(refs.iter().cloned());
    subtree_dir_packages
        .entry(String::new())
        .or_default()
        .extend(refs.iter().cloned());
    if parent_dir.is_empty() {
        return;
    }
    let mut prefix = String::new();
    for seg in parent_dir.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(seg);
        subtree_dir_packages
            .entry(prefix.clone())
            .or_default()
            .extend(refs.iter().cloned());
    }
}

pub fn inspect_mpp_bundle(
    mpp_path: &str,
    all_patches: &[PatchMeta],
) -> Result<MppBundleInspection> {
    let all_packages: BTreeSet<&str> = all_patches
        .iter()
        .flat_map(|p| p.compatible_packages.iter().map(|c| c.name.as_str()))
        .collect();
    let file = std::fs::File::open(mpp_path)?;
    let mut archive = zip::ZipArchive::new(file)?;

    let mut ext_entries: Vec<(String, String)> = Vec::new();
    let mut code_entries: Vec<MppEntryDigest> = Vec::new();
    let mut direct_dir_packages: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut subtree_dir_packages: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let norm_path = entry
            .name()?
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_string();
        let lower = norm_path.to_ascii_lowercase();
        if lower.is_empty() || lower.starts_with("meta-inf/") {
            continue;
        }
        let mut buf = Vec::with_capacity(entry.size().min(4 * 1024 * 1024) as usize);
        std::io::Read::take(&mut entry, MAX_MPP_ENTRY_BYTES + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_MPP_ENTRY_BYTES {
            anyhow::bail!(
                "MPP entry '{}' exceeds maximum allowed uncompressed size of {} bytes",
                norm_path,
                MAX_MPP_ENTRY_BYTES
            );
        }
        let digest = sha256_hex(&buf);

        if lower.starts_with("extensions/") || lower.starts_with("extension/") {
            ext_entries.push((norm_path, digest));
        } else {
            let parent_dir = norm_path
                .rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_default();
            let refs = extract_referenced_packages(&buf, &norm_path, &all_packages);
            record_dir_packages(
                &mut direct_dir_packages,
                &mut subtree_dir_packages,
                &parent_dir,
                &refs,
            );
            code_entries.push(MppEntryDigest {
                path: norm_path,
                sha256: digest,
            });
        }
    }

    ext_entries.sort_by(|a, b| a.0.cmp(&b.0));
    code_entries.sort_by(|a, b| a.path.cmp(&b.path));

    let mut ext_ctx = ring::digest::Context::new(&ring::digest::SHA256);
    for (p, sha) in &ext_entries {
        ext_ctx.update(p.as_bytes());
        ext_ctx.update(b"\0");
        ext_ctx.update(sha.as_bytes());
        ext_ctx.update(b"\n");
    }
    let extensions_sha256 = bytes_to_hex(ext_ctx.finish().as_ref());

    Ok(MppBundleInspection {
        extensions_sha256,
        code_entries,
        direct_dir_packages,
        subtree_dir_packages,
    })
}

fn entry_relevant_to_package(
    inspection: &MppBundleInspection,
    entry_name: &str,
    target_pkg: &str,
) -> bool {
    let entry_dir = entry_name.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    if entry_dir.is_empty() {
        return true;
    }
    if let Some(pkgs) = inspection.subtree_dir_packages.get(entry_dir) {
        if !pkgs.is_empty() {
            return pkgs.contains(target_pkg);
        }
    }
    let mut cur = entry_dir;
    while let Some((parent, _)) = cur.rsplit_once('/') {
        if parent.is_empty() {
            break;
        }
        if let Some(direct_pkgs) = inspection.direct_dir_packages.get(parent) {
            if !direct_pkgs.is_empty() {
                return direct_pkgs.contains(target_pkg);
            }
        }
        cur = parent;
    }
    true
}

fn hash_app_selection_config(ctx: &mut ring::digest::Context, app: &crate::config::AppConfig) {
    let mut inc = app.included_patches.clone();
    inc.sort();
    let mut patches = app.patches.clone();
    patches.sort();
    let mut exc = app.excluded_patches.clone();
    exc.sort();

    for field in [
        app.package.as_str(),
        app.mode.as_str(),
        app.version.as_deref().unwrap_or(""),
        app.min_version.as_deref().unwrap_or(""),
        app.max_version.as_deref().unwrap_or(""),
        app.patcher_args.as_deref().unwrap_or(""),
    ] {
        ctx.update(field.as_bytes());
        ctx.update(b"\0");
    }
    for (tag, list) in [("inc", inc), ("pat", patches), ("exc", exc)] {
        ctx.update(tag.as_bytes());
        for item in list {
            ctx.update(b":");
            ctx.update(item.as_bytes());
        }
        ctx.update(b"\n");
    }
}

pub fn compute_app_patch_digest(
    inspection: &MppBundleInspection,
    all_patches: &[PatchMeta],
    app: &crate::config::AppConfig,
) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    hash_app_selection_config(&mut ctx, app);

    let mut relevant_meta: Vec<&PatchMeta> = all_patches
        .iter()
        .filter(|p| {
            p.compatible_packages.is_empty()
                || p.compatible_packages.iter().any(|c| c.name == app.package)
        })
        .collect();
    relevant_meta.sort_by(|a, b| a.name.cmp(&b.name));
    for p in relevant_meta {
        ctx.update(p.name.as_bytes());
        ctx.update(if p.enabled_by_default { b":1" } else { b":0" });
        for compat in &p.compatible_packages {
            if compat.name == app.package {
                let mut vs = compat.versions.clone();
                vs.sort();
                for v in vs {
                    ctx.update(b":");
                    ctx.update(v.as_bytes());
                }
            }
        }
        ctx.update(b"\n");
    }

    let enabled_patches: Vec<String> = app
        .included_patches
        .iter()
        .chain(app.patches.iter())
        .cloned()
        .collect();
    let has_universal_applicable =
        select_active_patches(all_patches, &enabled_patches, &app.excluded_patches)
            .into_iter()
            .any(|p| p.compatible_packages.is_empty());
    let pkg_seen_in_bundle = inspection
        .subtree_dir_packages
        .get("")
        .is_some_and(|pkgs| pkgs.contains(&app.package));
    let include_all_code = has_universal_applicable || !pkg_seen_in_bundle;

    for entry in &inspection.code_entries {
        if include_all_code || entry_relevant_to_package(inspection, &entry.path, &app.package) {
            ctx.update(entry.path.as_bytes());
            ctx.update(b"\0");
            ctx.update(entry.sha256.as_bytes());
            ctx.update(b"\n");
        }
    }

    let pkg_sha256 = bytes_to_hex(ctx.finish().as_ref());
    format!("v1:ext={}:pkg={}", inspection.extensions_sha256, pkg_sha256)
}

pub fn compute_app_mpp_digest(
    mpp_path: &str,
    all_patches: &[PatchMeta],
    app: &crate::config::AppConfig,
) -> Result<String> {
    let inspection = inspect_mpp_bundle(mpp_path, all_patches)?;
    Ok(compute_app_patch_digest(&inspection, all_patches, app))
}

pub fn extract_extensions_sha256(digest: &str) -> Option<&str> {
    let rest = digest.strip_prefix("v1:ext=")?;
    let (ext, _pkg) = rest.split_once(":pkg=")?;
    (!ext.is_empty()).then_some(ext)
}

pub fn check_app_version_compatibility(
    id: &str,
    app: &crate::config::AppConfig,
    patches: &[PatchMeta],
) -> Option<String> {
    let min_c = app.version.as_deref().or(app.min_version.as_deref());
    let max_c = app.version.as_deref().or(app.max_version.as_deref());
    if min_c.is_none() && max_c.is_none() {
        return None;
    }
    if min_c == Some("auto") || max_c == Some("auto") {
        return None;
    }

    let mut has_versioned_patch = false;
    let mut any_compatible = false;

    let enabled: Vec<&str> = if !app.included_patches.is_empty() {
        app.included_patches.iter().map(|s| s.as_str()).collect()
    } else {
        app.patches.iter().map(|s| s.as_str()).collect()
    };

    for patch in patches {
        if enabled.is_empty() && !patch.enabled_by_default {
            continue;
        }
        if !enabled.is_empty() && !enabled.iter().any(|p| p.eq_ignore_ascii_case(&patch.name)) {
            continue;
        }
        if app.excluded_patches.iter().any(|e| {
            e.eq_ignore_ascii_case(&patch.name)
                || crate::patcher::name::normalize(e)
                    == crate::patcher::name::normalize(&patch.name)
        }) {
            continue;
        }
        for compat in &patch.compatible_packages {
            if compat.name == app.package {
                if compat.versions.is_empty() {
                    any_compatible = true;
                    break;
                }
                has_versioned_patch = true;
                for v in &compat.versions {
                    if crate::utils::version::check_compatibility(v, min_c, max_c) {
                        any_compatible = true;
                        break;
                    }
                }
            }
        }
        if any_compatible {
            break;
        }
    }

    if has_versioned_patch && !any_compatible {
        Some(format!(
            "App '{id}': pinned version constraints (min={min_c:?}, max={max_c:?}) fall outside every enabled patch's compatible range"
        ))
    } else {
        None
    }
}

pub async fn validate_patch_compatibilities(
    cfg: &Config,
    targets: Option<&[String]>,
) -> Vec<String> {
    let has_any_mpp = std::path::Path::new(&cfg.build.tools_dir)
        .read_dir()
        .map(|entries| {
            entries.filter_map(Result::ok).any(|e| {
                e.path()
                    .extension()
                    .map(|ext| ext == "mpp")
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);

    if !has_any_mpp {
        return Vec::new();
    }

    let mut warnings = Vec::new();
    for (id, app) in &cfg.apps {
        if !app.enabled || app.patch_source == "none" || app.patch_source.is_empty() {
            continue;
        }
        if let Some(target_list) = targets {
            if !target_list.iter().any(|t| t == id) {
                continue;
            }
        }
        let mpp_path = resolve_mpp_path(cfg, app);
        let is_auto = app
            .version
            .as_deref()
            .map(|v| v.eq_ignore_ascii_case("auto"))
            .unwrap_or(true);

        if let Some(ref mpp) = mpp_path {
            if let Ok(meta) = load(cfg, mpp).await {
                if let Some(warn) = check_app_version_compatibility(id, app, &meta) {
                    warnings.push(warn);
                } else if is_auto {
                    let pkg_in_bundle = meta
                        .iter()
                        .any(|p| p.compatible_packages.iter().any(|c| c.name == app.package));
                    if !pkg_in_bundle {
                        warnings.push(format!(
                            "App '{id}': enabled with version=auto but package '{}' was not found in patch bundle",
                            app.package
                        ));
                    } else {
                        let enabled = if !app.included_patches.is_empty() {
                            &app.included_patches
                        } else {
                            &app.patches
                        };
                        let compat = resolve_compatible_versions(
                            &meta,
                            &app.package,
                            enabled,
                            &app.excluded_patches,
                        );
                        if let CompatibleVersions::Conflict { patch_versions } = compat {
                            let conflict_desc = patch_versions
                                .iter()
                                .map(|(p, vs)| format!("{p}: [{}]", vs.join(", ")))
                                .collect::<Vec<_>>()
                                .join("; ");
                            warnings.push(format!(
                                "App '{id}': version conflict between enabled patches: {conflict_desc}"
                            ));
                        }
                    }
                }
            } else {
                warnings.push(format!(
                    "App '{id}': could not load patch metadata from {mpp}"
                ));
            }
        } else if is_auto {
            warnings.push(format!(
                "App '{id}': enabled with version=auto but no patch bundle (.mpp) found on disk"
            ));
        }
    }
    warnings
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn test_two_patches_same_compat_versions_returns_intersection() {
        let patches = vec![
            PatchMeta {
                name: "PatchA".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["1.0.0".to_string(), "2.0.0".to_string()],
                }],
            },
            PatchMeta {
                name: "PatchB".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["2.0.0".to_string(), "3.0.0".to_string()],
                }],
            },
        ];
        let res = resolve_compatible_versions(&patches, "com.test", &[], &[]);
        assert_eq!(
            res,
            CompatibleVersions::Intersection(vec!["2.0.0".to_string()])
        );
    }

    #[test]
    fn test_two_patches_disjoint_compat_versions_returns_conflict() {
        let patches = vec![
            PatchMeta {
                name: "PatchA".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["1.0.0".to_string()],
                }],
            },
            PatchMeta {
                name: "PatchB".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["2.0.0".to_string()],
                }],
            },
        ];
        let res = resolve_compatible_versions(&patches, "com.test", &[], &[]);
        match res {
            CompatibleVersions::Conflict { patch_versions } => {
                assert_eq!(patch_versions.len(), 2);
                assert_eq!(patch_versions[0].0, "PatchA");
                assert_eq!(patch_versions[1].0, "PatchB");
            }
            _ => panic!("Expected Conflict, got {:?}", res),
        }
    }

    #[test]
    fn test_excluded_patches_resolves_conflict() {
        let patches = vec![
            PatchMeta {
                name: "PatchA".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["1.0.0".to_string()],
                }],
            },
            PatchMeta {
                name: "PatchB".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["2.0.0".to_string()],
                }],
            },
        ];
        let res = resolve_compatible_versions(&patches, "com.test", &[], &["PatchB".to_string()]);
        assert_eq!(
            res,
            CompatibleVersions::Intersection(vec!["1.0.0".to_string()])
        );
    }

    #[test]
    fn test_universal_patch_and_constrained_patch_returns_constrained_range() {
        let patches = vec![
            PatchMeta {
                name: "Universal".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec![],
                }],
            },
            PatchMeta {
                name: "Constrained".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["2.0.0".to_string(), "2.1.0".to_string()],
                }],
            },
        ];
        let res = resolve_compatible_versions(&patches, "com.test", &[], &[]);
        assert_eq!(
            res,
            CompatibleVersions::Intersection(vec!["2.0.0".to_string(), "2.1.0".to_string()])
        );
    }

    #[test]
    fn test_irrelevant_patch_does_not_affect_result() {
        let patches = vec![
            PatchMeta {
                name: "Irrelevant".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.other".to_string(),
                    versions: vec!["9.9.9".to_string()],
                }],
            },
            PatchMeta {
                name: "Relevant".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["1.2.3".to_string()],
                }],
            },
        ];
        let res = resolve_compatible_versions(&patches, "com.test", &[], &[]);
        assert_eq!(
            res,
            CompatibleVersions::Intersection(vec!["1.2.3".to_string()])
        );
    }

    #[test]
    fn test_empty_enabled_patches_uses_every_patch() {
        let patches = vec![
            PatchMeta {
                name: "P1".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["1.0.0".to_string(), "2.0.0".to_string()],
                }],
            },
            PatchMeta {
                name: "P2".to_string(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.test".to_string(),
                    versions: vec!["2.0.0".to_string(), "3.0.0".to_string()],
                }],
            },
        ];
        let res_empty = resolve_compatible_versions(&patches, "com.test", &[], &[]);
        assert_eq!(
            res_empty,
            CompatibleVersions::Intersection(vec!["2.0.0".to_string()])
        );

        let res_explicit =
            resolve_compatible_versions(&patches, "com.test", &["P1".to_string()], &[]);
        assert_eq!(
            res_explicit,
            CompatibleVersions::Intersection(vec!["1.0.0".to_string(), "2.0.0".to_string()])
        );
    }

    #[test]
    fn test_disabled_by_default_patch_ignored_unless_explicitly_enabled() {
        let raw = "\
Name: DefaultOn
Enabled: true
Compatible packages:
\tPackage name: com.pinterest
\tCompatible versions:
\t\t14.23.0
\t\t14.43.0

Name: OptionalOff
Enabled: false
Compatible packages:
\tPackage name: com.pinterest
\tCompatible versions:
\t\t14.43.0
";
        let parsed = parse_list_patches_output(raw);
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].enabled_by_default);
        assert!(!parsed[1].enabled_by_default);

        let res_default = resolve_compatible_versions(&parsed, "com.pinterest", &[], &[]);
        assert_eq!(
            res_default,
            CompatibleVersions::Intersection(vec!["14.23.0".to_string(), "14.43.0".to_string()])
        );

        let res_explicit = resolve_compatible_versions(
            &parsed,
            "com.pinterest",
            &["DefaultOn".to_string(), "OptionalOff".to_string()],
            &[],
        );
        assert_eq!(
            res_explicit,
            CompatibleVersions::Intersection(vec!["14.43.0".to_string()])
        );
    }

    fn make_class_bytes(utf8_entry: &str) -> Vec<u8> {
        make_class_bytes_multi(&[utf8_entry])
    }

    fn make_class_bytes_multi(entries: &[&str]) -> Vec<u8> {
        let cp_count = (entries.len() + 1) as u16;
        let mut out = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61];
        out.extend_from_slice(&cp_count.to_be_bytes());
        for entry in entries {
            out.push(1);
            out.extend_from_slice(&(entry.len() as u16).to_be_bytes());
            out.extend_from_slice(entry.as_bytes());
        }
        out
    }

    fn write_test_mpp(path: &std::path::Path, entries: &[(&str, Vec<u8>)]) {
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
    fn mpp_inspection_isolates_per_app_digests_and_detects_shared_and_extensions_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let mpp1 = tmp.path().join("bundle1.mpp");
        let mpp2 = tmp.path().join("bundle2.mpp");
        let mpp3 = tmp.path().join("bundle3.mpp");

        let patches = vec![
            PatchMeta {
                name: "YtAds".into(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.google.android.youtube".into(),
                    versions: vec!["21.13.164".into()],
                }],
            },
            PatchMeta {
                name: "MusicAds".into(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.google.android.apps.youtube.music".into(),
                    versions: vec!["9.15.51".into()],
                }],
            },
        ];

        let yt_app = crate::config::AppConfig {
            package: "com.google.android.youtube".into(),
            ..Default::default()
        };
        let ytm_app = crate::config::AppConfig {
            package: "com.google.android.apps.youtube.music".into(),
            ..Default::default()
        };

        let yt_class_v1 = make_class_bytes("com.google.android.youtube");
        let yt_class_v2 = {
            let mut b = make_class_bytes("com.google.android.youtube");
            b.extend_from_slice(b"extra");
            b
        };
        let ytm_class = make_class_bytes("com.google.android.apps.youtube.music");

        write_test_mpp(
            &mpp1,
            &[
                ("extensions/shared.rve", b"ext-v1".to_vec()),
                ("app/patches/shared/Shared.class", b"shared-v1".to_vec()),
                ("app/patches/youtube/Ads.class", yt_class_v1.clone()),
                ("app/patches/music/Ads.class", ytm_class.clone()),
            ],
        );
        write_test_mpp(
            &mpp2,
            &[
                ("extensions/shared.rve", b"ext-v1".to_vec()),
                ("app/patches/shared/Shared.class", b"shared-v1".to_vec()),
                ("app/patches/youtube/Ads.class", yt_class_v2),
                ("app/patches/music/Ads.class", ytm_class.clone()),
            ],
        );
        write_test_mpp(
            &mpp3,
            &[
                ("extensions/shared.rve", b"ext-v2".to_vec()),
                ("app/patches/shared/Shared.class", b"shared-v2".to_vec()),
                ("app/patches/youtube/Ads.class", yt_class_v1),
                ("app/patches/music/Ads.class", ytm_class),
            ],
        );

        let i1 = inspect_mpp_bundle(mpp1.to_str().unwrap(), &patches).unwrap();
        let i2 = inspect_mpp_bundle(mpp2.to_str().unwrap(), &patches).unwrap();
        let i3 = inspect_mpp_bundle(mpp3.to_str().unwrap(), &patches).unwrap();

        let d1_yt = compute_app_patch_digest(&i1, &patches, &yt_app);
        let d1_ytm = compute_app_patch_digest(&i1, &patches, &ytm_app);
        let d2_yt = compute_app_patch_digest(&i2, &patches, &yt_app);
        let d2_ytm = compute_app_patch_digest(&i2, &patches, &ytm_app);
        let d3_yt = compute_app_patch_digest(&i3, &patches, &yt_app);
        let d3_ytm = compute_app_patch_digest(&i3, &patches, &ytm_app);

        assert!(d1_yt.starts_with("v1:ext="));
        assert!(d1_yt.contains(":pkg="));
        assert_eq!(
            extract_extensions_sha256(&d1_yt),
            Some(i1.extensions_sha256.as_str())
        );
        assert_ne!(d1_yt, d2_yt);
        assert_eq!(
            d1_ytm, d2_ytm,
            "YouTube-only class change must not alter YTM digest"
        );
        assert_eq!(
            extract_extensions_sha256(&d1_yt),
            extract_extensions_sha256(&d2_yt)
        );
        assert_ne!(
            extract_extensions_sha256(&d1_yt),
            extract_extensions_sha256(&d3_yt)
        );
        assert_ne!(d1_ytm, d3_ytm);
    }

    const FAKE_MORPHE_CLI_CLASS_B64: &str = concat!(
        "yv66vgAAADQAXAoAAgADBwAEDAAFAAYBABBqYXZhL2xhbmcvT2JqZWN0AQAGPGluaXQ+AQADKClWCgAI",
        "AAkHAAoMAAsADAEAE2phdmEvaW8vSW5wdXRTdHJlYW0BAARyZWFkAQAFKFtCKUkKAA4ADwcAEAwAEQAS",
        "AQAUamF2YS9pby9PdXRwdXRTdHJlYW0BAAV3cml0ZQEAByhbQklJKVYIABQBAAotLXBhdGNoZXM9CgAW",
        "ABcHABgMABkAGgEAEGphdmEvbGFuZy9TdHJpbmcBAApzdGFydHNXaXRoAQAVKExqYXZhL2xhbmcvU3Ry",
        "aW5nOylaCgAWABwMAB0AHgEACXN1YnN0cmluZwEAFShJKUxqYXZhL2xhbmcvU3RyaW5nOwoAIAAhBwAi",
        "DAAjACQBABBqYXZhL2xhbmcvU3lzdGVtAQAEZXhpdAEABChJKVYHACYBABVqYXZhL3V0aWwvemlwL1pp",
        "cEZpbGUKACUAKAwABQApAQAVKExqYXZhL2xhbmcvU3RyaW5nOylWCAArAQARTUVUQS1JTkYvZmFpbC50",
        "eHQKACUALQwALgAvAQAIZ2V0RW50cnkBACwoTGphdmEvbGFuZy9TdHJpbmc7KUxqYXZhL3V0aWwvemlw",
        "L1ppcEVudHJ5OwoAJQAxDAAyADMBAA5nZXRJbnB1dFN0cmVhbQEALyhMamF2YS91dGlsL3ppcC9aaXBF",
        "bnRyeTspTGphdmEvaW8vSW5wdXRTdHJlYW07CQAgADUMADYANwEAA2VycgEAFUxqYXZhL2lvL1ByaW50",
        "U3RyZWFtOwoAOQA6BwA7DAA8AD0BAA1GYWtlTW9ycGhlQ2xpAQAEY29weQEALihMamF2YS9pby9JbnB1",
        "dFN0cmVhbTtMamF2YS9pby9PdXRwdXRTdHJlYW07KVYKAAgAPwwAQAAGAQAFY2xvc2UHAEIBABNqYXZh",
        "L2xhbmcvVGhyb3dhYmxlCgBBAEQMAEUARgEADWFkZFN1cHByZXNzZWQBABgoTGphdmEvbGFuZy9UaHJv",
        "d2FibGU7KVYIAEgBAB1NRVRBLUlORi9wYXRjaGVzLW1ldGFkYXRhLnR4dAkAIABKDABLADcBAANvdXQK",
        "ACUAPwEABENvZGUBAA1TdGFja01hcFRhYmxlBwBQAQACW0IBAApFeGNlcHRpb25zBwBTAQATamF2YS9p",
        "by9JT0V4Y2VwdGlvbgEABG1haW4BABYoW0xqYXZhL2xhbmcvU3RyaW5nOylWBwBXAQATW0xqYXZhL2xh",
        "bmcvU3RyaW5nOwcAWQEAFmphdmEvdXRpbC96aXAvWmlwRW50cnkHAFsBABNqYXZhL2xhbmcvRXhjZXB0",
        "aW9uACEAOQACAAAAAAADAAEABQAGAAEATQAAABEAAQABAAAABSq3AAGxAAAAAAAKADwAPQACAE0AAAA5",
        "AAQABAAAABsRBAC8CE0qLLYAB1k+ngANKywDHbYADaf/77EAAAABAE4AAAAMAAL8AAYHAE/8ABMBAFEA",
        "AAAEAAEAUgAJAFQAVQACAE0AAAHjAAMACAAAAOQBTCpNLL4+AzYEFQQdogAhLBUEMjoFGQUSE7YAFZkA",
        "CxkFEAq2ABtMhAQBp//fK8cABwW4AB+7ACVZK7cAJ00sEiq2ACxOLcYAPiwttgAwOgQZBLIANLgAOBkE",
        "xgAmGQS2AD6nAB46BRkExgAUGQS2AD6nAAw6BhkFGQa2AEMZBb8FuAAfLBJHtgAsOgQZBMYAOywZBLYA",
        "MDoFGQWyAEm4ADgZBcYAJhkFtgA+pwAeOgYZBcYAFBkFtgA+pwAMOgcZBhkHtgBDGQa/LLYATKcAFU4s",
        "tgBMpwALOgQtGQS2AEMtv7EABgBRAFkAZgBBAG0AcgB1AEEAmgCiAK8AQQC2ALsAvgBBAD8AygDRAEEA",
        "0gDWANkAQQABAE4AAAC9ABH/AAoABQcAVgcAFgcAVgEBAAAd+AAFB/8ALwAFBwBWBwAWBwAlBwBYBwAI",
        "AAEHAEH/AA4ABgcAVgcAFgcAJQcAWAcACAcAQQABBwBBCPkAAgP/ACkABgcAVgcAFgcAJQcAWAcAWAcA",
        "CAABBwBB/wAOAAcHAFYHABYHACUHAFgHAFgHAAgHAEEAAQcAQQj/AAIAAwcAVgcAFgcAJQAARgcAQf8A",
        "BwAEBwBWBwAWBwAlBwBBAAEHAEEH+QABAFEAAAAEAAEAWgAA",
    );

    pub(crate) fn write_synthetic_cli_jar(path: &std::path::Path) {
        use base64::Engine;
        let class_bytes = base64::engine::general_purpose::STANDARD
            .decode(FAKE_MORPHE_CLI_CLASS_B64)
            .expect("decode fake cli class");
        write_test_mpp(
            path,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\r\nMain-Class: FakeMorpheCli\r\n".to_vec(),
                ),
                ("FakeMorpheCli.class", class_bytes),
            ],
        );
    }

    #[tokio::test]
    async fn metadata_load_executes_synthetic_jar_caches_by_size_and_propagates_nonzero_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let tools_dir = tmp.path().join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        let jar_path = tools_dir.join("morphe-cli.jar");
        write_synthetic_cli_jar(&jar_path);
        assert!(crate::utils::tools::is_valid_jar_or_bundle(&jar_path));

        let mpp_path = tools_dir.join("bundle.mpp");
        let meta_v1 = "\
Name: YtAds
Enabled: true
Compatible packages:
\tPackage name: com.google.android.youtube
\tCompatible versions:
\t\t21.13.164
\t\t21.14.100
";
        write_test_mpp(
            &mpp_path,
            &[("META-INF/patches-metadata.txt", meta_v1.as_bytes().to_vec())],
        );

        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.build.tools_dir = tools_dir.to_string_lossy().to_string();

        let mpp_str = mpp_path.to_str().unwrap();
        let loaded = load(&cfg, mpp_str).await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "YtAds");
        assert_eq!(
            loaded[0].compatible_packages[0].versions,
            vec!["21.13.164".to_string(), "21.14.100".to_string()]
        );

        let meta_v2 = format!(
            "{meta_v1}\nName: YtSponsor\nEnabled: true\nCompatible packages:\n\tPackage name: com.google.android.youtube\n\tCompatible versions:\n\t\t21.14.100\n"
        );
        write_test_mpp(
            &mpp_path,
            &[("META-INF/patches-metadata.txt", meta_v2.as_bytes().to_vec())],
        );
        let reloaded = load(&cfg, mpp_str).await.unwrap();
        assert_eq!(reloaded.len(), 2);

        let bad_mpp = tools_dir.join("broken.mpp");
        write_test_mpp(
            &bad_mpp,
            &[("META-INF/fail.txt", b"corrupt patch manifest".to_vec())],
        );
        let err = load(&cfg, bad_mpp.to_str().unwrap()).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("exited with"), "got: {msg}");
        assert!(msg.contains("corrupt patch manifest"), "got: {msg}");
    }

    fn hoodles_base_entries() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("classes.dex", b"dex-v1".to_vec()),
            (
                "compatibility/Compat.class",
                make_class_bytes_multi(&["com.duolingo", "com.adobe.lrmobile"]),
            ),
            (
                "patches/duolingo/AdsPatch.class",
                make_class_bytes("com.duolingo"),
            ),
            (
                "patches/duolingo/fingerprints/AdsFp.class",
                b"fp-v1".to_vec(),
            ),
            (
                "patches/lightroom/EnablePremiumPatchKt.class",
                b"lr-v1".to_vec(),
            ),
            ("patches/shared/SharedUtil.class", b"shared-v1".to_vec()),
        ]
    }

    fn digest_with_override(
        dir: &std::path::Path,
        name: &str,
        patches: &[PatchMeta],
        app: &crate::config::AppConfig,
        override_entry: Option<(&str, Vec<u8>)>,
    ) -> String {
        let mut entries = hoodles_base_entries();
        if let Some((k, v)) = override_entry {
            let slot = entries.iter_mut().find(|(p, _)| *p == k).unwrap();
            slot.1 = v;
        }
        let path = dir.join(name);
        write_test_mpp(&path, &entries);
        let insp = inspect_mpp_bundle(path.to_str().unwrap(), patches).unwrap();
        compute_app_patch_digest(&insp, patches, app)
    }

    #[test]
    fn mpp_inspection_hoodles_centralized_compat_and_universal_patches() {
        let tmp = tempfile::tempdir().unwrap();
        let patches = vec![
            PatchMeta {
                name: "DuoAds".into(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.duolingo".into(),
                    versions: vec!["6.0.0".into()],
                }],
            },
            PatchMeta {
                name: "LrPremium".into(),
                enabled_by_default: true,
                compatible_packages: vec![PackageCompat {
                    name: "com.adobe.lrmobile".into(),
                    versions: vec!["10.0.0".into()],
                }],
            },
        ];
        let duo = crate::config::AppConfig {
            package: "com.duolingo".into(),
            ..Default::default()
        };
        let lr = crate::config::AppConfig {
            package: "com.adobe.lrmobile".into(),
            ..Default::default()
        };

        let base_duo = digest_with_override(tmp.path(), "b0.mpp", &patches, &duo, None);
        let base_lr = digest_with_override(tmp.path(), "b0.mpp", &patches, &lr, None);

        let lr_changed = digest_with_override(
            tmp.path(),
            "b_lr.mpp",
            &patches,
            &lr,
            Some((
                "patches/lightroom/EnablePremiumPatchKt.class",
                b"lr-v2".to_vec(),
            )),
        );
        assert_ne!(
            base_lr, lr_changed,
            "lightroom unattributed class must affect lightroom"
        );

        let shared_duo = digest_with_override(
            tmp.path(),
            "b_sh.mpp",
            &patches,
            &duo,
            Some(("patches/shared/SharedUtil.class", b"shared-v2".to_vec())),
        );
        let shared_lr = digest_with_override(
            tmp.path(),
            "b_sh.mpp",
            &patches,
            &lr,
            Some(("patches/shared/SharedUtil.class", b"shared-v2".to_vec())),
        );
        assert_ne!(base_duo, shared_duo);
        assert_ne!(base_lr, shared_lr);

        let mut duo_patch_v2 = make_class_bytes("com.duolingo");
        duo_patch_v2.extend_from_slice(b"v2");
        let duo_p_duo = digest_with_override(
            tmp.path(),
            "b_dp.mpp",
            &patches,
            &duo,
            Some(("patches/duolingo/AdsPatch.class", duo_patch_v2.clone())),
        );
        let duo_p_lr = digest_with_override(
            tmp.path(),
            "b_dp.mpp",
            &patches,
            &lr,
            Some(("patches/duolingo/AdsPatch.class", duo_patch_v2)),
        );
        assert_ne!(base_duo, duo_p_duo);
        assert_eq!(
            base_lr, duo_p_lr,
            "duolingo patch must not affect lightroom"
        );

        let fp_duo = digest_with_override(
            tmp.path(),
            "b_fp.mpp",
            &patches,
            &duo,
            Some((
                "patches/duolingo/fingerprints/AdsFp.class",
                b"fp-v2".to_vec(),
            )),
        );
        let fp_lr = digest_with_override(
            tmp.path(),
            "b_fp.mpp",
            &patches,
            &lr,
            Some((
                "patches/duolingo/fingerprints/AdsFp.class",
                b"fp-v2".to_vec(),
            )),
        );
        assert_ne!(base_duo, fp_duo);
        assert_eq!(
            base_lr, fp_lr,
            "duolingo fingerprint must inherit duolingo-only attribution"
        );

        let dex_lr = digest_with_override(
            tmp.path(),
            "b_dex.mpp",
            &patches,
            &lr,
            Some(("classes.dex", b"dex-v2".to_vec())),
        );
        assert_ne!(
            base_lr, dex_lr,
            "root classes.dex must always affect all apps"
        );

        let mut patches_univ = patches.clone();
        patches_univ.push(PatchMeta {
            name: "UniversalPatch".into(),
            enabled_by_default: true,
            compatible_packages: Vec::new(),
        });
        let univ_base = digest_with_override(tmp.path(), "b0.mpp", &patches_univ, &lr, None);
        let univ_after_duo = digest_with_override(
            tmp.path(),
            "b_dp.mpp",
            &patches_univ,
            &lr,
            Some(("patches/duolingo/AdsPatch.class", b"changed".to_vec())),
        );
        assert_ne!(
            univ_base, univ_after_duo,
            "universal patch must include all code entries"
        );
    }

    #[test]
    fn inspect_mpp_bundle_rejects_oversized_entry() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let mpp_path = tmp.path().join("bomb.mpp");
        {
            let f = std::fs::File::create(&mpp_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            z.start_file("patches/huge.bin", opts).unwrap();
            let chunk = vec![0u8; 1024 * 1024];
            for _ in 0..65 {
                z.write_all(&chunk).unwrap();
            }
            z.finish().unwrap();
        }
        let err = inspect_mpp_bundle(mpp_path.to_str().unwrap(), &[]).unwrap_err();
        assert!(
            err.to_string().contains("exceeds maximum allowed"),
            "unexpected error: {err}"
        );
    }
}
