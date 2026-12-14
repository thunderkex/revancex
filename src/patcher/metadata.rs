use crate::config::{AppConfig, Config};
use crate::patcher::name::matches_patch_name;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::OnceCell;

fn default_enabled_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PatchMeta {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_enabled_true")]
    pub enabled_by_default: bool,
    #[serde(default)]
    pub compatible_packages: Vec<PackageCompat>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PackageCompat {
    pub name: String,
    #[serde(default)]
    pub versions: Vec<String>,
    #[serde(default)]
    pub experimental_versions: Vec<String>,
    #[serde(default)]
    pub version_codes: BTreeMap<String, BTreeMap<String, u64>>,
}

impl PackageCompat {
    pub fn effective_versions(&self, include_experimental: bool) -> Vec<String> {
        if !include_experimental || self.experimental_versions.is_empty() {
            return self.versions.clone();
        }
        let mut out = self.versions.clone();
        for v in &self.experimental_versions {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    len: u64,
    modified_ns: u128,
    include_experimental: bool,
    cli_jar: PathBuf,
}

static CACHE: OnceCell<Mutex<HashMap<CacheKey, Arc<Vec<PatchMeta>>>>> = OnceCell::const_new();

async fn get_cache() -> &'static Mutex<HashMap<CacheKey, Arc<Vec<PatchMeta>>>> {
    CACHE
        .get_or_init(|| async { Mutex::new(HashMap::new()) })
        .await
}

const LIST_PATCHES_TIMEOUT_SECS: u64 = 120;

fn resolve_cli_jar(cfg: &Config, cli_jar_override: Option<&str>) -> Result<String> {
    let cli_jar = cli_jar_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}/morphe-cli.jar", cfg.build.tools_dir));
    if !Path::new(&cli_jar).is_file() {
        anyhow::bail!("morphe-cli.jar not found at {cli_jar}; run 'revancex download-tools' first");
    }
    Ok(cli_jar)
}

async fn run_list_patches(cli_jar: &str, mpp_path: &str, experimental: bool) -> Result<String> {
    let mut cmd = tokio::process::Command::new("java");
    cmd.kill_on_drop(true).args([
        "-jar",
        cli_jar,
        "list-patches",
        &format!("--patches={mpp_path}"),
        "-p",
        "-v",
    ]);
    if experimental {
        cmd.arg("-x");
    }
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(LIST_PATCHES_TIMEOUT_SECS),
        cmd.output(),
    )
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "morphe-cli list-patches timed out after {LIST_PATCHES_TIMEOUT_SECS}s for {mpp_path}"
        )
    })?
    .context("failed to execute java — install JDK 21+")?;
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
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn merge_package_experimental(stable_pkg: &mut PackageCompat, exp_pkg: &PackageCompat) {
    for v in &exp_pkg.versions {
        if !stable_pkg.versions.contains(v) && !stable_pkg.experimental_versions.contains(v) {
            stable_pkg.experimental_versions.push(v.clone());
        }
    }
    for (ver, abis) in &exp_pkg.version_codes {
        let target = stable_pkg.version_codes.entry(ver.clone()).or_default();
        for (abi, &code) in abis {
            target.entry(abi.clone()).or_insert(code);
        }
    }
}

fn patch_matches_experimental(
    stable_patch: &PatchMeta,
    exp_name: &str,
    exp_pkgs: &HashSet<&str>,
) -> bool {
    if stable_patch.name != exp_name {
        return false;
    }
    if exp_pkgs.is_empty() {
        stable_patch.compatible_packages.is_empty()
    } else {
        stable_patch
            .compatible_packages
            .iter()
            .any(|c| exp_pkgs.contains(c.name.as_str()))
    }
}

fn find_matching_stable_patch<'a>(
    stable: &'a mut [PatchMeta],
    idx: usize,
    exp_patch: &PatchMeta,
) -> Option<&'a mut PatchMeta> {
    let exp_pkgs: HashSet<&str> = exp_patch
        .compatible_packages
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    if stable
        .get(idx)
        .is_some_and(|p| patch_matches_experimental(p, &exp_patch.name, &exp_pkgs))
    {
        return stable.get_mut(idx);
    }
    stable
        .iter_mut()
        .find(|p| patch_matches_experimental(p, &exp_patch.name, &exp_pkgs))
}

fn merge_experimental_metadata(stable: &mut Vec<PatchMeta>, experimental: &[PatchMeta]) {
    for (idx, exp_patch) in experimental.iter().enumerate() {
        if let Some(target) = find_matching_stable_patch(stable, idx, exp_patch) {
            for exp_pkg in &exp_patch.compatible_packages {
                if let Some(stable_pkg) = target
                    .compatible_packages
                    .iter_mut()
                    .find(|c| c.name == exp_pkg.name)
                {
                    merge_package_experimental(stable_pkg, exp_pkg);
                } else {
                    target.compatible_packages.push(PackageCompat {
                        name: exp_pkg.name.clone(),
                        versions: Vec::new(),
                        experimental_versions: exp_pkg.versions.clone(),
                        version_codes: exp_pkg.version_codes.clone(),
                    });
                }
            }
        } else {
            let mut extra = exp_patch.clone();
            for compat in &mut extra.compatible_packages {
                compat.experimental_versions = std::mem::take(&mut compat.versions);
            }
            stable.push(extra);
        }
    }
}

pub async fn load_with_cli_jar(
    cfg: &Config,
    mpp_path: &str,
    include_experimental: bool,
    cli_jar_override: Option<&str>,
) -> Result<Arc<Vec<PatchMeta>>> {
    let cli_jar = resolve_cli_jar(cfg, cli_jar_override)?;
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
        include_experimental,
        cli_jar: PathBuf::from(&cli_jar),
    };
    {
        let cache = crate::utils::lock_unpoisoned(get_cache().await);
        if let Some(cached) = cache.get(&key) {
            return Ok(cached.clone());
        }
    }

    let stable_text = run_list_patches(&cli_jar, mpp_path, false).await?;
    let mut patches = parse_list_patches_output(&stable_text);

    if include_experimental {
        match run_list_patches(&cli_jar, mpp_path, true).await {
            Ok(exp_text) => {
                let exp_patches = parse_list_patches_output(&exp_text);
                merge_experimental_metadata(&mut patches, &exp_patches);
            }
            Err(e) => {
                tracing::debug!(
                    "morphe-cli list-patches -x unavailable for {mpp_path}, falling back to stable metadata: {e}"
                );
            }
        }
    }

    let arc = Arc::new(patches);
    {
        let mut cache = crate::utils::lock_unpoisoned(get_cache().await);
        cache.insert(key, arc.clone());
    }
    Ok(arc)
}

pub async fn load_with_options(
    cfg: &Config,
    mpp_path: &str,
    include_experimental: bool,
) -> Result<Arc<Vec<PatchMeta>>> {
    load_with_cli_jar(cfg, mpp_path, include_experimental, None).await
}

pub async fn load(cfg: &Config, mpp_path: &str) -> Result<Arc<Vec<PatchMeta>>> {
    load_with_options(cfg, mpp_path, false).await
}

pub async fn load_for_app(
    cfg: &Config,
    app: &AppConfig,
    mpp_path: &str,
) -> Result<Arc<Vec<PatchMeta>>> {
    if app.include_experimental {
        load_with_options(cfg, mpp_path, true).await
    } else {
        load(cfg, mpp_path).await
    }
}

fn strip_log_prefix(line: &str) -> &str {
    let trimmed = line.trim();
    for prefix in [
        "INFO:", "WARN:", "WARNING:", "ERROR:", "SEVERE:", "DEBUG:", "FINE:",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    trimmed
}

fn is_section_header(line: &str) -> bool {
    const HEADERS: [&str; 9] = [
        "Index:",
        "Name:",
        "Description:",
        "Enabled:",
        "Options:",
        "Compatible packages:",
        "Package name:",
        "Compatible versions:",
        "Version codes:",
    ];
    HEADERS.iter().any(|h| line.starts_with(h))
}

fn parse_version_codes_line(
    line: &str,
    version_codes: &mut BTreeMap<String, BTreeMap<String, u64>>,
) {
    let Some((ver_part, abis_part)) = line.split_once(':') else {
        return;
    };
    let ver = ver_part.trim();
    if ver.is_empty() {
        return;
    }
    let entry = version_codes.entry(ver.to_string()).or_default();
    for pair in abis_part.split(',') {
        if let Some((abi, code_str)) = pair.split_once('=') {
            let abi = abi.trim();
            if !abi.is_empty() {
                if let Ok(code) = code_str.trim().parse::<u64>() {
                    entry.insert(abi.to_string(), code);
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParseSection {
    None,
    CompatibleVersions,
    VersionCodes,
}

#[derive(Default)]
struct PatchListParser {
    patches: Vec<PatchMeta>,
    name: String,
    description: Option<String>,
    enabled: bool,
    packages: Vec<PackageCompat>,
    pkg_name: String,
    pkg_versions: Vec<String>,
    pkg_version_codes: BTreeMap<String, BTreeMap<String, u64>>,
}

impl PatchListParser {
    fn new() -> Self {
        Self {
            enabled: true,
            ..Default::default()
        }
    }

    fn flush_pkg(&mut self) {
        if !self.pkg_name.is_empty() {
            self.packages.push(PackageCompat {
                name: std::mem::take(&mut self.pkg_name),
                versions: std::mem::take(&mut self.pkg_versions),
                experimental_versions: Vec::new(),
                version_codes: std::mem::take(&mut self.pkg_version_codes),
            });
        }
    }

    fn flush_patch(&mut self) {
        self.flush_pkg();
        if !self.name.is_empty() {
            self.patches.push(PatchMeta {
                name: std::mem::take(&mut self.name),
                description: self.description.take(),
                enabled_by_default: std::mem::replace(&mut self.enabled, true),
                compatible_packages: std::mem::take(&mut self.packages),
            });
        }
    }

    fn push_version(&mut self, ver: &str) {
        let v = ver.trim();
        if !v.is_empty() && !self.pkg_versions.iter().any(|existing| existing == v) {
            self.pkg_versions.push(v.to_string());
        }
    }

    fn feed_line(&mut self, line: &str, section: &mut ParseSection) {
        let cleaned = strip_log_prefix(line);
        if cleaned.is_empty() {
            *section = ParseSection::None;
            return;
        }
        if let Some(name) = cleaned.strip_prefix("Name:") {
            self.flush_patch();
            self.name = name.trim().to_string();
            self.enabled = true;
            *section = ParseSection::None;
        } else if let Some(desc) = cleaned.strip_prefix("Description:") {
            let d = desc.trim();
            self.description = (!d.is_empty()).then(|| d.to_string());
            *section = ParseSection::None;
        } else if let Some(val) = cleaned.strip_prefix("Enabled:") {
            self.enabled = !val.trim().eq_ignore_ascii_case("false");
            *section = ParseSection::None;
        } else if let Some(pkg) = cleaned.strip_prefix("Package name:") {
            self.flush_pkg();
            self.pkg_name = pkg.trim().to_string();
            *section = ParseSection::None;
        } else if let Some(rest) = cleaned.strip_prefix("Compatible versions:") {
            *section = ParseSection::CompatibleVersions;
            for tok in rest.split(',') {
                self.push_version(tok);
            }
        } else if let Some(rest) = cleaned.strip_prefix("Version codes:") {
            *section = ParseSection::VersionCodes;
            let inline = rest.trim();
            if !inline.is_empty() {
                parse_version_codes_line(inline, &mut self.pkg_version_codes);
            }
        } else if is_section_header(cleaned) {
            *section = ParseSection::None;
        } else {
            match *section {
                ParseSection::CompatibleVersions => self.push_version(cleaned),
                ParseSection::VersionCodes => {
                    parse_version_codes_line(cleaned, &mut self.pkg_version_codes);
                }
                ParseSection::None => {}
            }
        }
    }
}

pub fn parse_list_patches_output(text: &str) -> Vec<PatchMeta> {
    let mut parser = PatchListParser::new();
    let mut section = ParseSection::None;
    for line in text.lines() {
        parser.feed_line(line, &mut section);
    }
    parser.flush_patch();
    parser.patches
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

    pub fn conflict_fallback(&self) -> Option<String> {
        match self {
            CompatibleVersions::Conflict { patch_versions } => {
                let smallest = patch_versions
                    .iter()
                    .filter(|(_, v)| !v.is_empty())
                    .min_by_key(|(_, v)| v.len())
                    .map(|(_, v)| v.as_slice())
                    .unwrap_or(&[]);
                crate::utils::version::max_version(smallest)
            }
            _ => None,
        }
    }
}

fn patch_applies_to_package(patch: &PatchMeta, package: &str) -> bool {
    patch.compatible_packages.is_empty()
        || patch.compatible_packages.iter().any(|c| c.name == package)
}

fn select_active_patches_for_package<'a>(
    patches: &'a [PatchMeta],
    package: &str,
    enabled_patches: &[String],
    excluded_patches: &[String],
) -> Vec<&'a PatchMeta> {
    patches
        .iter()
        .filter(|patch| {
            if !patch_applies_to_package(patch, package) {
                return false;
            }
            if excluded_patches
                .iter()
                .any(|e| matches_patch_name(e, &patch.name))
            {
                return false;
            }
            if enabled_patches.is_empty() {
                patch.enabled_by_default
            } else {
                enabled_patches
                    .iter()
                    .any(|e| matches_patch_name(e, &patch.name))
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
    select_active_patches_for_package(patches, package, enabled_patches, excluded_patches).len()
}

fn has_incompatible_explicit_patch(
    patches: &[PatchMeta],
    package: &str,
    enabled_patches: &[String],
    excluded_patches: &[String],
) -> bool {
    for enabled in enabled_patches {
        if excluded_patches
            .iter()
            .any(|e| matches_patch_name(e, enabled))
        {
            continue;
        }
        let any_applicable = patches
            .iter()
            .any(|p| matches_patch_name(enabled, &p.name) && patch_applies_to_package(p, package));
        if !any_applicable {
            tracing::warn!("{package}: enabled patch '{enabled}' does not apply to {package}");
            return true;
        }
    }
    false
}

fn sort_versions_ascending(versions: &mut [String]) {
    versions.sort_by(|a, b| {
        let pa = crate::utils::version::parse_version_numbers(a);
        let pb = crate::utils::version::parse_version_numbers(b);
        crate::utils::version::compare_version_parts(&pa, &pb).then_with(|| a.cmp(b))
    });
}

pub fn resolve_compatible_versions_with_experimental(
    patches: &[PatchMeta],
    package: &str,
    enabled_patches: &[String],
    excluded_patches: &[String],
    include_experimental: bool,
) -> CompatibleVersions {
    if !enabled_patches.is_empty()
        && has_incompatible_explicit_patch(patches, package, enabled_patches, excluded_patches)
    {
        return CompatibleVersions::Intersection(Vec::new());
    }

    let active_patches =
        select_active_patches_for_package(patches, package, enabled_patches, excluded_patches);
    if active_patches.is_empty() {
        return if !enabled_patches.is_empty() {
            CompatibleVersions::Intersection(Vec::new())
        } else {
            CompatibleVersions::Unconstrained
        };
    }

    let mut constraining: Vec<(String, Vec<String>)> = Vec::new();
    let mut has_universal = false;

    for patch in &active_patches {
        if patch.compatible_packages.is_empty() {
            has_universal = true;
            tracing::info!(
                "{package}: patch '{}' has no package/version constraints, treating as compatible with all versions",
                patch.name
            );
        } else if let Some(compat) = patch.compatible_packages.iter().find(|c| c.name == package) {
            let eff = compat.effective_versions(include_experimental);
            if eff.is_empty() {
                has_universal = true;
                tracing::info!(
                    "{package}: patch '{}' has no version constraints, treating as compatible with all versions",
                    patch.name
                );
            } else {
                constraining.push((patch.name.clone(), eff));
            }
        }
    }

    if constraining.is_empty() {
        return if has_universal {
            CompatibleVersions::Unconstrained
        } else {
            CompatibleVersions::Intersection(Vec::new())
        };
    }

    let mut intersection: HashSet<&str> = constraining[0].1.iter().map(String::as_str).collect();
    for (_, versions) in &constraining[1..] {
        let set: HashSet<&str> = versions.iter().map(String::as_str).collect();
        intersection = intersection.intersection(&set).copied().collect();
    }

    if intersection.is_empty() {
        return CompatibleVersions::Conflict {
            patch_versions: constraining,
        };
    }

    let mut result: Vec<String> = intersection.into_iter().map(String::from).collect();
    sort_versions_ascending(&mut result);
    CompatibleVersions::Intersection(result)
}

pub fn resolve_compatible_versions(
    patches: &[PatchMeta],
    package: &str,
    enabled_patches: &[String],
    excluded_patches: &[String],
) -> CompatibleVersions {
    resolve_compatible_versions_with_experimental(
        patches,
        package,
        enabled_patches,
        excluded_patches,
        false,
    )
}

pub fn resolve_compatible_versions_for_app(
    patches: &[PatchMeta],
    app: &AppConfig,
    enabled_patches: &[String],
) -> CompatibleVersions {
    if app.include_experimental {
        resolve_compatible_versions_with_experimental(
            patches,
            &app.package,
            enabled_patches,
            &app.excluded_patches,
            true,
        )
    } else {
        resolve_compatible_versions(
            patches,
            &app.package,
            enabled_patches,
            &app.excluded_patches,
        )
    }
}

pub fn expected_mpp_path(cfg: &Config, app: &AppConfig) -> Option<String> {
    cfg.resolve_patch_source(app).map(|s| s.bundle_path)
}

pub fn resolve_mpp_path(cfg: &Config, app: &AppConfig) -> Option<String> {
    let path = expected_mpp_path(cfg, app)?;
    Path::new(&path).exists().then_some(path)
}

const MAX_MPP_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MPP_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
const MAX_MPP_ENTRIES: usize = 32_768;
const MAX_MPP_PATH_DEPTH: usize = 64;
const MAX_EXT_BINARY_SCAN_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MppEntryDigest {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct MppBundleInspection {
    pub extensions_sha256: String,
    pub has_class_entries: bool,
    pub extension_entries: Vec<MppEntryDigest>,
    pub extension_packages: BTreeMap<String, BTreeSet<String>>,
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

fn is_root_dex(path: &str) -> bool {
    if path.contains('/') {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    lower.starts_with("classes") && lower.ends_with(".dex")
}

fn normalize_extension_ref(raw: &str) -> Option<String> {
    let norm = raw.replace('\\', "/");
    let trimmed = norm.trim().trim_start_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    if (lower.starts_with("extensions/") || lower.starts_with("extension/"))
        && (lower.ends_with(".mpe") || lower.ends_with(".rve"))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn scan_class_utf8_refs(
    bytes: &[u8],
    all_packages: &HashSet<&str>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut matched_pkgs = BTreeSet::new();
    let mut matched_exts = BTreeSet::new();
    if bytes.len() < 10 || !bytes.starts_with(&[0xCA, 0xFE, 0xBA, 0xBE]) {
        return (matched_pkgs, matched_exts);
    }
    let cp_count = u16::from_be_bytes([bytes[8], bytes[9]]) as usize;
    let mut pos = 10usize;
    let mut idx = 1usize;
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
                        matched_pkgs.insert(s.to_string());
                    }
                    if let Some(ext_ref) = normalize_extension_ref(s) {
                        matched_exts.insert(ext_ref);
                    }
                }
                pos += len;
            }
            7 | 8 | 16 | 19 | 20 => pos = pos.saturating_add(2),
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => pos = pos.saturating_add(4),
            5 | 6 => {
                pos = pos.saturating_add(8);
                idx += 1;
            }
            15 => pos = pos.saturating_add(3),
            _ => break,
        }
        idx += 1;
    }
    (matched_pkgs, matched_exts)
}

fn scan_bytes_for_packages(
    bytes: &[u8],
    all_packages: &HashSet<&str>,
    max_bytes: usize,
) -> BTreeSet<String> {
    let mut matched = BTreeSet::new();
    if all_packages.is_empty() || bytes.len() > max_bytes {
        return matched;
    }
    let min_len = all_packages.iter().map(|p| p.len()).min().unwrap_or(0);
    let max_len = all_packages.iter().map(|p| p.len()).max().unwrap_or(0);
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';

    let mut i = 0;
    while i < bytes.len() {
        if !is_ident(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        let mut has_dot = false;
        while i < bytes.len() && is_ident(bytes[i]) {
            if bytes[i] == b'.' {
                has_dot = true;
            }
            i += 1;
        }
        let len = i - start;
        if has_dot && len >= min_len && len <= max_len {
            if let Ok(token) = std::str::from_utf8(&bytes[start..i]) {
                if all_packages.contains(token) {
                    matched.insert(token.to_string());
                }
            }
        }
    }
    matched
}

fn extract_entry_refs(
    bytes: &[u8],
    norm_path: &str,
    all_packages: &HashSet<&str>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    if norm_path.ends_with(".class") {
        scan_class_utf8_refs(bytes, all_packages)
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
        (
            scan_bytes_for_packages(bytes, all_packages, 512 * 1024),
            BTreeSet::new(),
        )
    } else {
        (BTreeSet::new(), BTreeSet::new())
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
    for seg in parent_dir.split('/').take(MAX_MPP_PATH_DEPTH) {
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

fn resolve_dir_packages<'a>(
    parent_dir: &str,
    direct_dir_packages: &'a BTreeMap<String, BTreeSet<String>>,
    subtree_dir_packages: &'a BTreeMap<String, BTreeSet<String>>,
) -> Option<&'a BTreeSet<String>> {
    if parent_dir.is_empty() {
        return None;
    }
    if let Some(pkgs) = subtree_dir_packages.get(parent_dir) {
        if !pkgs.is_empty() {
            return Some(pkgs);
        }
    }
    let mut cur = parent_dir;
    while let Some((parent, _)) = cur.rsplit_once('/') {
        if parent.is_empty() {
            break;
        }
        if let Some(pkgs) = direct_dir_packages.get(parent) {
            if !pkgs.is_empty() {
                return Some(pkgs);
            }
        }
        cur = parent;
    }
    None
}

fn is_generic_ext_stem(stem: &str) -> bool {
    const GENERIC: [&str; 17] = [
        "shared",
        "shared2",
        "extension",
        "extensions",
        "common",
        "all",
        "misc",
        "core",
        "utils",
        "base",
        "microg",
        "gmscore",
        "signature",
        "branding",
        "revenuecat",
        "toast",
        "dpi",
    ];
    stem.len() < 4 || GENERIC.contains(&stem)
}

fn attribute_ext_by_stem(
    ext_path: &str,
    all_packages: &HashSet<&str>,
    subtree_dir_packages: &BTreeMap<String, BTreeSet<String>>,
) -> Option<BTreeSet<String>> {
    let lower = ext_path.to_ascii_lowercase();
    if lower.starts_with("extensions/all/") || lower.starts_with("extension/all/") {
        return None;
    }
    let stem = Path::new(&lower)
        .file_stem()
        .and_then(|s| s.to_str())?
        .trim();
    if is_generic_ext_stem(stem) {
        return None;
    }

    let seg_matches: Vec<&str> = all_packages
        .iter()
        .copied()
        .filter(|pkg| pkg.split('.').any(|seg| seg.eq_ignore_ascii_case(stem)))
        .collect();
    if seg_matches.len() == 1 {
        return Some(BTreeSet::from([seg_matches[0].to_string()]));
    }

    let mut dir_matches: BTreeSet<String> = BTreeSet::new();
    for (dir, pkgs) in subtree_dir_packages {
        let last_seg = dir.rsplit('/').next().unwrap_or("");
        if last_seg.eq_ignore_ascii_case(stem) && pkgs.len() == 1 {
            dir_matches.extend(pkgs.iter().cloned());
        }
    }
    (dir_matches.len() == 1).then_some(dir_matches)
}

fn build_extension_attribution(
    ext_entries: &[MppEntryDigest],
    class_ext_refs: &[(String, BTreeSet<String>, BTreeSet<String>)],
    ext_binary_pkg_refs: &BTreeMap<String, BTreeSet<String>>,
    all_packages: &HashSet<&str>,
    direct_dir_packages: &BTreeMap<String, BTreeSet<String>>,
    subtree_dir_packages: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeMap<String, BTreeSet<String>> {
    let known_exts: HashMap<String, &str> = ext_entries
        .iter()
        .map(|e| (e.path.to_ascii_lowercase(), e.path.as_str()))
        .collect();
    let mut ext_packages: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut shared_exts: BTreeSet<String> = BTreeSet::new();

    for (parent_dir, direct_refs, ext_refs) in class_ext_refs {
        let class_pkgs: Option<BTreeSet<String>> = if !direct_refs.is_empty() {
            Some(direct_refs.clone())
        } else {
            resolve_dir_packages(parent_dir, direct_dir_packages, subtree_dir_packages).cloned()
        };
        for raw_ext in ext_refs {
            let Some(&canonical_ext) = known_exts.get(&raw_ext.to_ascii_lowercase()) else {
                continue;
            };
            if let Some(ref pkgs) = class_pkgs {
                ext_packages
                    .entry(canonical_ext.to_string())
                    .or_default()
                    .extend(pkgs.iter().cloned());
            } else {
                shared_exts.insert(canonical_ext.to_string());
            }
        }
    }

    for shared in &shared_exts {
        ext_packages.remove(shared);
    }

    for entry in ext_entries {
        if shared_exts.contains(&entry.path) || ext_packages.contains_key(&entry.path) {
            continue;
        }
        if let Some(bin_pkgs) = ext_binary_pkg_refs.get(&entry.path) {
            if !bin_pkgs.is_empty() {
                ext_packages.insert(entry.path.clone(), bin_pkgs.clone());
                continue;
            }
        }
        if let Some(stem_pkgs) =
            attribute_ext_by_stem(&entry.path, all_packages, subtree_dir_packages)
        {
            ext_packages.insert(entry.path.clone(), stem_pkgs);
        }
    }

    ext_packages
}

fn hash_entry_digests<'a>(entries: impl Iterator<Item = &'a MppEntryDigest>) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    for entry in entries {
        ctx.update(entry.path.as_bytes());
        ctx.update(b"\0");
        ctx.update(entry.sha256.as_bytes());
        ctx.update(b"\n");
    }
    bytes_to_hex(ctx.finish().as_ref())
}

fn validate_mpp_entry_path(entry: &zip::read::ZipFile<'_, std::fs::File>) -> Result<String> {
    let raw_name = entry.name()?;
    if raw_name.contains('\0')
        || raw_name.starts_with('/')
        || raw_name.starts_with('\\')
        || entry.enclosed_name().is_none()
    {
        anyhow::bail!("MPP archive contains unsafe entry path '{raw_name}'");
    }
    let norm_path = raw_name.replace('\\', "/");
    let mut depth = 0usize;
    for seg in norm_path.split('/') {
        if seg == ".." {
            anyhow::bail!("MPP archive contains traversal entry path '{raw_name}'");
        }
        if !seg.is_empty() {
            depth += 1;
            if depth > MAX_MPP_PATH_DEPTH {
                anyhow::bail!(
                    "MPP entry '{norm_path}' exceeds maximum path depth of {MAX_MPP_PATH_DEPTH}"
                );
            }
        }
    }
    Ok(norm_path)
}

fn read_bounded_mpp_entry(
    entry: &mut zip::read::ZipFile<'_, std::fs::File>,
    norm_path: &str,
    total_bytes: &mut u64,
) -> Result<Vec<u8>> {
    let remaining = MAX_MPP_TOTAL_BYTES.saturating_sub(*total_bytes);
    let limit = remaining.min(MAX_MPP_ENTRY_BYTES);
    let cap = entry.size().min(limit).min(4 * 1024 * 1024) as usize;
    let mut buf = Vec::with_capacity(cap);
    std::io::Read::take(entry, limit + 1).read_to_end(&mut buf)?;
    let read_len = buf.len() as u64;
    if read_len > MAX_MPP_ENTRY_BYTES {
        anyhow::bail!(
            "MPP entry '{norm_path}' exceeds maximum allowed uncompressed size of {MAX_MPP_ENTRY_BYTES} bytes"
        );
    }
    if *total_bytes + read_len > MAX_MPP_TOTAL_BYTES {
        anyhow::bail!(
            "MPP archive exceeds maximum total uncompressed size of {MAX_MPP_TOTAL_BYTES} bytes at entry '{norm_path}'"
        );
    }
    *total_bytes += read_len;
    Ok(buf)
}

pub fn inspect_mpp_bundle(
    mpp_path: &str,
    all_patches: &[PatchMeta],
) -> Result<MppBundleInspection> {
    let all_packages: HashSet<&str> = all_patches
        .iter()
        .flat_map(|p| p.compatible_packages.iter().map(|c| c.name.as_str()))
        .collect();
    let file = std::fs::File::open(mpp_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    if archive.len() > MAX_MPP_ENTRIES {
        anyhow::bail!(
            "MPP archive '{mpp_path}' has {} entries, exceeding maximum allowed of {MAX_MPP_ENTRIES}",
            archive.len()
        );
    }

    let mut extension_entries: Vec<MppEntryDigest> = Vec::new();
    let mut code_entries: Vec<MppEntryDigest> = Vec::new();
    let mut direct_dir_packages: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut subtree_dir_packages: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut class_ext_refs: Vec<(String, BTreeSet<String>, BTreeSet<String>)> = Vec::new();
    let mut ext_binary_pkg_refs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut has_class_entries = false;
    let mut total_bytes = 0u64;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let norm_path = validate_mpp_entry_path(&entry)?;
        if entry.is_dir() {
            continue;
        }
        let lower = norm_path.to_ascii_lowercase();
        if lower.is_empty() || lower.starts_with("meta-inf/") {
            continue;
        }
        let buf = read_bounded_mpp_entry(&mut entry, &norm_path, &mut total_bytes)?;
        let digest = sha256_hex(&buf);

        if lower.starts_with("extensions/") || lower.starts_with("extension/") {
            let bin_pkgs = scan_bytes_for_packages(&buf, &all_packages, MAX_EXT_BINARY_SCAN_BYTES);
            if !bin_pkgs.is_empty() {
                ext_binary_pkg_refs.insert(norm_path.clone(), bin_pkgs);
            }
            extension_entries.push(MppEntryDigest {
                path: norm_path,
                sha256: digest,
            });
        } else {
            if lower.ends_with(".class") {
                has_class_entries = true;
            }
            let parent_dir = norm_path
                .rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_default();
            let (refs, ext_refs) = extract_entry_refs(&buf, &norm_path, &all_packages);
            record_dir_packages(
                &mut direct_dir_packages,
                &mut subtree_dir_packages,
                &parent_dir,
                &refs,
            );
            if !ext_refs.is_empty() {
                class_ext_refs.push((parent_dir, refs, ext_refs));
            }
            code_entries.push(MppEntryDigest {
                path: norm_path,
                sha256: digest,
            });
        }
    }

    extension_entries.sort_by(|a, b| a.path.cmp(&b.path));
    code_entries.sort_by(|a, b| a.path.cmp(&b.path));

    let extensions_sha256 = hash_entry_digests(extension_entries.iter());
    let extension_packages = build_extension_attribution(
        &extension_entries,
        &class_ext_refs,
        &ext_binary_pkg_refs,
        &all_packages,
        &direct_dir_packages,
        &subtree_dir_packages,
    );

    Ok(MppBundleInspection {
        extensions_sha256,
        has_class_entries,
        extension_entries,
        extension_packages,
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
    if inspection.has_class_entries && is_root_dex(entry_name) {
        return false;
    }
    let entry_dir = entry_name.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    if entry_dir.is_empty() {
        return true;
    }
    if let Some(pkgs) = resolve_dir_packages(
        entry_dir,
        &inspection.direct_dir_packages,
        &inspection.subtree_dir_packages,
    ) {
        return pkgs.contains(target_pkg);
    }
    true
}

fn extension_relevant_to_package(
    inspection: &MppBundleInspection,
    ext_path: &str,
    target_pkg: &str,
) -> bool {
    match inspection.extension_packages.get(ext_path) {
        Some(pkgs) if !pkgs.is_empty() => pkgs.contains(target_pkg),
        _ => true,
    }
}

fn package_extensions_sha256(
    inspection: &MppBundleInspection,
    target_pkg: &str,
    include_all: bool,
) -> String {
    if include_all {
        return inspection.extensions_sha256.clone();
    }
    hash_entry_digests(
        inspection
            .extension_entries
            .iter()
            .filter(|e| extension_relevant_to_package(inspection, &e.path, target_pkg)),
    )
}

fn package_code_sha256(
    inspection: &MppBundleInspection,
    target_pkg: &str,
    include_all: bool,
) -> String {
    hash_entry_digests(inspection.code_entries.iter().filter(|entry| {
        !(inspection.has_class_entries && is_root_dex(&entry.path))
            && (include_all || entry_relevant_to_package(inspection, &entry.path, target_pkg))
    }))
}

fn hash_app_selection_config(ctx: &mut ring::digest::Context, app: &AppConfig) {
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
        if app.include_experimental { "1" } else { "0" },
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

fn patch_meta_sort_key(p: &PatchMeta) -> (&str, bool, Vec<&str>) {
    (
        p.name.as_str(),
        p.enabled_by_default,
        p.compatible_packages
            .iter()
            .map(|c| c.name.as_str())
            .collect(),
    )
}

pub fn compute_app_patch_digest(
    inspection: &MppBundleInspection,
    all_patches: &[PatchMeta],
    app: &AppConfig,
) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    hash_app_selection_config(&mut ctx, app);

    let mut relevant_meta: Vec<&PatchMeta> = all_patches
        .iter()
        .filter(|p| patch_applies_to_package(p, &app.package))
        .collect();
    relevant_meta.sort_by(|a, b| patch_meta_sort_key(a).cmp(&patch_meta_sort_key(b)));
    for p in relevant_meta {
        ctx.update(p.name.as_bytes());
        ctx.update(if p.enabled_by_default { b":1" } else { b":0" });
        for compat in &p.compatible_packages {
            if compat.name == app.package {
                let mut vs = compat.effective_versions(app.include_experimental);
                vs.sort();
                for v in vs {
                    ctx.update(b":");
                    ctx.update(v.as_bytes());
                }
            }
        }
        ctx.update(b"\n");
    }

    let enabled_patches = app.effective_enabled_patches();
    let has_universal_applicable = select_active_patches_for_package(
        all_patches,
        &app.package,
        &enabled_patches,
        &app.excluded_patches,
    )
    .into_iter()
    .any(|p| p.compatible_packages.is_empty());
    let pkg_seen_in_bundle = inspection
        .subtree_dir_packages
        .get("")
        .is_some_and(|pkgs| pkgs.contains(&app.package));
    let include_all = has_universal_applicable || !pkg_seen_in_bundle;

    for entry in &inspection.code_entries {
        if inspection.has_class_entries && is_root_dex(&entry.path) {
            continue;
        }
        if include_all || entry_relevant_to_package(inspection, &entry.path, &app.package) {
            ctx.update(entry.path.as_bytes());
            ctx.update(b"\0");
            ctx.update(entry.sha256.as_bytes());
            ctx.update(b"\n");
        }
    }

    let app_ext_sha256 = package_extensions_sha256(inspection, &app.package, include_all);
    let pkg_sha256 = bytes_to_hex(ctx.finish().as_ref());
    format!("v2:ext={app_ext_sha256}:pkg={pkg_sha256}")
}

pub fn compute_app_mpp_digest(
    mpp_path: &str,
    all_patches: &[PatchMeta],
    app: &AppConfig,
) -> Result<String> {
    let inspection = inspect_mpp_bundle(mpp_path, all_patches)?;
    Ok(compute_app_patch_digest(&inspection, all_patches, app))
}

pub fn extract_extensions_sha256(digest: &str) -> Option<&str> {
    let rest = digest
        .strip_prefix("v2:ext=")
        .or_else(|| digest.strip_prefix("v1:ext="))?;
    let (ext, _pkg) = rest.split_once(":pkg=")?;
    (!ext.is_empty()).then_some(ext)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MppAppInventory {
    pub package: String,
    pub patch_count: usize,
    pub default_patch_count: usize,
    pub stable_versions: Vec<String>,
    pub experimental_versions: Vec<String>,
    pub all_versions: Vec<String>,
    pub latest_stable_version: Option<String>,
    pub latest_version: Option<String>,
    pub version_codes: BTreeMap<String, BTreeMap<String, u64>>,
    pub unconstrained: bool,
    pub patches: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MppBundleSummary {
    pub path: String,
    pub total_patches: usize,
    pub total_packages: usize,
    pub universal_patches: Vec<String>,
    pub apps: BTreeMap<String, MppAppInventory>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MppAppDiff {
    pub package: String,
    pub versions_added: Vec<String>,
    pub versions_removed: Vec<String>,
    pub patches_changed: bool,
    pub code_changed: bool,
    pub extension_changed: bool,
    pub previous_latest_version: Option<String>,
    pub new_latest_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MppBundleDiff {
    pub old_path: String,
    pub new_path: String,
    pub added_apps: Vec<MppAppInventory>,
    pub removed_apps: Vec<String>,
    pub updated_apps: Vec<MppAppDiff>,
    pub unchanged_apps: Vec<String>,
}

#[derive(Default)]
struct AppInventoryAccum {
    patch_count: usize,
    default_patch_count: usize,
    stable_set: BTreeSet<String>,
    experimental_set: BTreeSet<String>,
    version_codes: BTreeMap<String, BTreeMap<String, u64>>,
    unconstrained: bool,
    patches: Vec<String>,
}

pub fn summarize_mpp_bundle(mpp_path: &str, patches: &[PatchMeta]) -> MppBundleSummary {
    let mut universal_patches: Vec<String> = Vec::new();
    let mut grouped: BTreeMap<String, AppInventoryAccum> = BTreeMap::new();

    for patch in patches {
        if patch.compatible_packages.is_empty() {
            if !universal_patches.contains(&patch.name) {
                universal_patches.push(patch.name.clone());
            }
            continue;
        }
        for compat in &patch.compatible_packages {
            let acc = grouped.entry(compat.name.clone()).or_default();
            acc.patch_count += 1;
            if patch.enabled_by_default {
                acc.default_patch_count += 1;
            }
            acc.patches.push(patch.name.clone());
            if compat.versions.is_empty() && compat.experimental_versions.is_empty() {
                acc.unconstrained = true;
            }
            acc.stable_set.extend(compat.versions.iter().cloned());
            acc.experimental_set
                .extend(compat.experimental_versions.iter().cloned());
            for (ver, abis) in &compat.version_codes {
                let target = acc.version_codes.entry(ver.clone()).or_default();
                for (abi, &code) in abis {
                    target.entry(abi.clone()).or_insert(code);
                }
            }
        }
    }

    universal_patches.sort();
    let mut apps = BTreeMap::new();
    for (package, mut acc) in grouped {
        acc.patches.sort();
        let mut stable_versions: Vec<String> = acc.stable_set.iter().cloned().collect();
        sort_versions_ascending(&mut stable_versions);

        let mut experimental_versions: Vec<String> = acc
            .experimental_set
            .into_iter()
            .filter(|v| !acc.stable_set.contains(v))
            .collect();
        sort_versions_ascending(&mut experimental_versions);

        let mut all_versions = stable_versions.clone();
        all_versions.extend(experimental_versions.iter().cloned());
        sort_versions_ascending(&mut all_versions);

        let latest_stable_version = stable_versions.last().cloned();
        let latest_version = all_versions.last().cloned();

        apps.insert(
            package.clone(),
            MppAppInventory {
                package,
                patch_count: acc.patch_count,
                default_patch_count: acc.default_patch_count,
                stable_versions,
                experimental_versions,
                all_versions,
                latest_stable_version,
                latest_version,
                version_codes: acc.version_codes,
                unconstrained: acc.unconstrained,
                patches: acc.patches,
            },
        );
    }

    MppBundleSummary {
        path: mpp_path.to_string(),
        total_patches: patches.len(),
        total_packages: apps.len(),
        universal_patches,
        apps,
    }
}

pub fn diff_mpp_bundles(
    old_summary: &MppBundleSummary,
    old_inspection: &MppBundleInspection,
    new_summary: &MppBundleSummary,
    new_inspection: &MppBundleInspection,
) -> MppBundleDiff {
    let mut added_apps = Vec::new();
    let mut removed_apps = Vec::new();
    let mut updated_apps = Vec::new();
    let mut unchanged_apps = Vec::new();

    for (pkg, old_inv) in &old_summary.apps {
        if !new_summary.apps.contains_key(pkg) {
            removed_apps.push(pkg.clone());
            continue;
        }
        let new_inv = &new_summary.apps[pkg];
        let old_set: HashSet<&str> = old_inv.all_versions.iter().map(String::as_str).collect();
        let new_set: HashSet<&str> = new_inv.all_versions.iter().map(String::as_str).collect();

        let mut versions_added: Vec<String> = new_inv
            .all_versions
            .iter()
            .filter(|v| !old_set.contains(v.as_str()))
            .cloned()
            .collect();
        sort_versions_ascending(&mut versions_added);

        let mut versions_removed: Vec<String> = old_inv
            .all_versions
            .iter()
            .filter(|v| !new_set.contains(v.as_str()))
            .cloned()
            .collect();
        sort_versions_ascending(&mut versions_removed);

        let patches_changed = old_inv.patches != new_inv.patches
            || old_inv.default_patch_count != new_inv.default_patch_count
            || old_inv.unconstrained != new_inv.unconstrained;

        let old_seen = old_inspection
            .subtree_dir_packages
            .get("")
            .is_some_and(|pkgs| pkgs.contains(pkg));
        let new_seen = new_inspection
            .subtree_dir_packages
            .get("")
            .is_some_and(|pkgs| pkgs.contains(pkg));
        let include_all = !old_seen || !new_seen;

        let code_changed = package_code_sha256(old_inspection, pkg, include_all)
            != package_code_sha256(new_inspection, pkg, include_all);
        let extension_changed = package_extensions_sha256(old_inspection, pkg, include_all)
            != package_extensions_sha256(new_inspection, pkg, include_all);

        if !versions_added.is_empty()
            || !versions_removed.is_empty()
            || patches_changed
            || code_changed
            || extension_changed
        {
            updated_apps.push(MppAppDiff {
                package: pkg.clone(),
                versions_added,
                versions_removed,
                patches_changed,
                code_changed,
                extension_changed,
                previous_latest_version: old_inv.latest_version.clone(),
                new_latest_version: new_inv.latest_version.clone(),
            });
        } else {
            unchanged_apps.push(pkg.clone());
        }
    }

    for (pkg, new_inv) in &new_summary.apps {
        if !old_summary.apps.contains_key(pkg) {
            added_apps.push(new_inv.clone());
        }
    }

    MppBundleDiff {
        old_path: old_summary.path.clone(),
        new_path: new_summary.path.clone(),
        added_apps,
        removed_apps,
        updated_apps,
        unchanged_apps,
    }
}

pub fn check_app_version_compatibility(
    id: &str,
    app: &AppConfig,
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

    let enabled = app.effective_enabled_patches();
    let active =
        select_active_patches_for_package(patches, &app.package, &enabled, &app.excluded_patches);

    let mut has_versioned_patch = false;
    let mut any_compatible = false;

    for patch in active {
        for compat in &patch.compatible_packages {
            if compat.name == app.package {
                let versions = compat.effective_versions(app.include_experimental);
                if versions.is_empty() {
                    any_compatible = true;
                    break;
                }
                has_versioned_patch = true;
                if versions
                    .iter()
                    .any(|v| crate::utils::version::check_compatibility(v, min_c, max_c))
                {
                    any_compatible = true;
                    break;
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
    let has_any_mpp = Path::new(&cfg.build.tools_dir)
        .read_dir()
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|e| e.path().extension().is_some_and(|ext| ext == "mpp"))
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
            if let Ok(meta) = load_for_app(cfg, app, mpp).await {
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
                        let enabled = app.effective_enabled_patches();
                        let compat = resolve_compatible_versions_for_app(&meta, app, &enabled);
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

    fn pkg(name: &str, versions: &[&str]) -> PackageCompat {
        PackageCompat {
            name: name.to_string(),
            versions: versions.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn patch(
        name: &str,
        enabled_by_default: bool,
        compatible_packages: Vec<PackageCompat>,
    ) -> PatchMeta {
        PatchMeta {
            name: name.to_string(),
            enabled_by_default,
            compatible_packages,
            ..Default::default()
        }
    }

    #[test]
    fn test_two_patches_same_compat_versions_returns_intersection() {
        let patches = vec![
            patch("PatchA", true, vec![pkg("com.test", &["1.0.0", "2.0.0"])]),
            patch("PatchB", true, vec![pkg("com.test", &["2.0.0", "3.0.0"])]),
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
            patch("PatchA", true, vec![pkg("com.test", &["1.0.0"])]),
            patch("PatchB", true, vec![pkg("com.test", &["2.0.0"])]),
        ];
        let res = resolve_compatible_versions(&patches, "com.test", &[], &[]);
        assert_eq!(res.conflict_fallback().as_deref(), Some("1.0.0"));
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
            patch("PatchA", true, vec![pkg("com.test", &["1.0.0"])]),
            patch("PatchB", true, vec![pkg("com.test", &["2.0.0"])]),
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
            patch("Universal", true, vec![pkg("com.test", &[])]),
            patch(
                "Constrained",
                true,
                vec![pkg("com.test", &["2.0.0", "2.1.0"])],
            ),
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
            patch("Irrelevant", true, vec![pkg("com.other", &["9.9.9"])]),
            patch("Relevant", true, vec![pkg("com.test", &["1.2.3"])]),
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
            patch("P1", true, vec![pkg("com.test", &["1.0.0", "2.0.0"])]),
            patch("P2", true, vec![pkg("com.test", &["2.0.0", "3.0.0"])]),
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
    fn test_duplicate_patch_names_across_apps_do_not_false_flag_incompatible() {
        let patches = vec![
            patch(
                "Unlock Premium",
                true,
                vec![pkg("com.aaenabler.app", &["v1.0.14"])],
            ),
            patch(
                "Unlock Premium",
                true,
                vec![pkg("com.digibites.accubattery", &["2.1.8"])],
            ),
            patch(
                "Unlock Premium",
                true,
                vec![pkg("com.ace.ex.file.manager", &["1.6.0.4"])],
            ),
        ];

        assert_eq!(
            count_applicable_patches(
                &patches,
                "com.digibites.accubattery",
                &["Unlock Premium".to_string()],
                &[],
            ),
            1
        );
        let res = resolve_compatible_versions(
            &patches,
            "com.digibites.accubattery",
            &["Unlock Premium".to_string()],
            &[],
        );
        assert_eq!(
            res,
            CompatibleVersions::Intersection(vec!["2.1.8".to_string()])
        );

        let missing = resolve_compatible_versions(
            &patches,
            "com.unrelated.app",
            &["Unlock Premium".to_string()],
            &[],
        );
        assert_eq!(missing, CompatibleVersions::Intersection(Vec::new()));
    }

    #[test]
    fn test_parse_list_patches_output_strips_prefixes_parses_desc_and_version_codes() {
        let raw = "\
INFO: Morphe data root: /tools/morphe-data
INFO: Index: 0
Name: AAAD Premium
Description: Unlocks AAAD Pro subscription features.
Enabled: true
Compatible packages:
\tPackage name: sksa.aa.customapps
\tCompatible versions:
\t\t2.8.5
\tVersion codes:
\t\t2.8.5: ARM64_V8A=47, ARMEABI_V7A=47, X86_64=47, X86=47

WARN: Index: 1
Name: Inline Ver
Description: Inline version list test.
Enabled: false
Compatible packages:
\tPackage name: com.inline.app
\tCompatible versions: 4.14.2, 4.14.3
\tVersion codes:
\t\t4.14.2: ARM64_V8A=42220003, ARMEABI_V7A=42220002
";
        let parsed = parse_list_patches_output(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "AAAD Premium");
        assert_eq!(
            parsed[0].description.as_deref(),
            Some("Unlocks AAAD Pro subscription features.")
        );
        assert!(parsed[0].enabled_by_default);
        assert_eq!(parsed[0].compatible_packages[0].versions, vec!["2.8.5"]);
        assert_eq!(
            parsed[0].compatible_packages[0].version_codes["2.8.5"]["ARM64_V8A"],
            47
        );

        assert_eq!(parsed[1].name, "Inline Ver");
        assert!(!parsed[1].enabled_by_default);
        assert_eq!(
            parsed[1].compatible_packages[0].versions,
            vec!["4.14.2", "4.14.3"]
        );
        assert_eq!(
            parsed[1].compatible_packages[0].version_codes["4.14.2"]["ARM64_V8A"],
            42220003
        );
        assert_eq!(
            parsed[1].compatible_packages[0].version_codes["4.14.2"]["ARMEABI_V7A"],
            42220002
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

    #[test]
    fn test_merge_experimental_and_summarize_and_diff() {
        let mut stable = vec![
            patch("Universal", false, vec![]),
            patch(
                "MusicAds",
                true,
                vec![pkg("com.google.android.apps.youtube.music", &["9.15.51"])],
            ),
        ];
        let exp = vec![
            patch("Universal", false, vec![]),
            patch(
                "MusicAds",
                true,
                vec![pkg(
                    "com.google.android.apps.youtube.music",
                    &["9.40.51", "9.15.51"],
                )],
            ),
        ];
        merge_experimental_metadata(&mut stable, &exp);
        assert_eq!(
            stable[1].compatible_packages[0].versions,
            vec!["9.15.51".to_string()]
        );
        assert_eq!(
            stable[1].compatible_packages[0].experimental_versions,
            vec!["9.40.51".to_string()]
        );

        let stable_compat = resolve_compatible_versions_with_experimental(
            &stable,
            "com.google.android.apps.youtube.music",
            &[],
            &[],
            false,
        );
        assert_eq!(
            stable_compat,
            CompatibleVersions::Intersection(vec!["9.15.51".to_string()])
        );
        let exp_compat = resolve_compatible_versions_with_experimental(
            &stable,
            "com.google.android.apps.youtube.music",
            &[],
            &[],
            true,
        );
        assert_eq!(
            exp_compat,
            CompatibleVersions::Intersection(vec!["9.15.51".to_string(), "9.40.51".to_string()])
        );

        let summary = summarize_mpp_bundle("test.mpp", &stable);
        assert_eq!(summary.universal_patches, vec!["Universal".to_string()]);
        let ytm = &summary.apps["com.google.android.apps.youtube.music"];
        assert_eq!(ytm.latest_stable_version.as_deref(), Some("9.15.51"));
        assert_eq!(ytm.latest_version.as_deref(), Some("9.40.51"));
        assert_eq!(ytm.experimental_versions, vec!["9.40.51".to_string()]);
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

    fn write_test_mpp(path: &Path, entries: &[(&str, Vec<u8>)]) {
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
    fn mpp_inspection_isolates_per_app_digests_and_extensions_and_v1_compat() {
        let tmp = tempfile::tempdir().unwrap();
        let mpp1 = tmp.path().join("bundle1.mpp");
        let mpp2 = tmp.path().join("bundle2.mpp");
        let mpp3 = tmp.path().join("bundle3.mpp");
        let mpp4 = tmp.path().join("bundle4.mpp");

        let patches = vec![
            patch(
                "YtAds",
                true,
                vec![pkg("com.google.android.youtube", &["21.13.164"])],
            ),
            patch(
                "MusicAds",
                true,
                vec![pkg("com.google.android.apps.youtube.music", &["9.15.51"])],
            ),
        ];

        let yt_app = AppConfig {
            package: "com.google.android.youtube".into(),
            ..Default::default()
        };
        let ytm_app = AppConfig {
            package: "com.google.android.apps.youtube.music".into(),
            ..Default::default()
        };

        let yt_class_v1 =
            make_class_bytes_multi(&["com.google.android.youtube", "extensions/youtube.mpe"]);
        let yt_class_v2 = {
            let mut b = yt_class_v1.clone();
            b.extend_from_slice(b"extra");
            b
        };
        let ytm_class = make_class_bytes_multi(&[
            "com.google.android.apps.youtube.music",
            "extensions/music.mpe",
        ]);

        write_test_mpp(
            &mpp1,
            &[
                ("extensions/shared.rve", b"ext-v1".to_vec()),
                ("extensions/youtube.mpe", b"yt-ext-v1".to_vec()),
                ("extensions/music.mpe", b"ytm-ext-v1".to_vec()),
                ("app/patches/shared/Shared.class", b"shared-v1".to_vec()),
                ("app/patches/youtube/Ads.class", yt_class_v1.clone()),
                ("app/patches/music/Ads.class", ytm_class.clone()),
            ],
        );
        write_test_mpp(
            &mpp2,
            &[
                ("extensions/shared.rve", b"ext-v1".to_vec()),
                ("extensions/youtube.mpe", b"yt-ext-v1".to_vec()),
                ("extensions/music.mpe", b"ytm-ext-v1".to_vec()),
                ("app/patches/shared/Shared.class", b"shared-v1".to_vec()),
                ("app/patches/youtube/Ads.class", yt_class_v2),
                ("app/patches/music/Ads.class", ytm_class.clone()),
            ],
        );
        write_test_mpp(
            &mpp3,
            &[
                ("extensions/shared.rve", b"ext-v2".to_vec()),
                ("extensions/youtube.mpe", b"yt-ext-v1".to_vec()),
                ("extensions/music.mpe", b"ytm-ext-v1".to_vec()),
                ("app/patches/shared/Shared.class", b"shared-v2".to_vec()),
                ("app/patches/youtube/Ads.class", yt_class_v1.clone()),
                ("app/patches/music/Ads.class", ytm_class.clone()),
            ],
        );
        write_test_mpp(
            &mpp4,
            &[
                ("extensions/shared.rve", b"ext-v1".to_vec()),
                ("extensions/youtube.mpe", b"yt-ext-v2".to_vec()),
                ("extensions/music.mpe", b"ytm-ext-v1".to_vec()),
                ("app/patches/shared/Shared.class", b"shared-v1".to_vec()),
                ("app/patches/youtube/Ads.class", yt_class_v1),
                ("app/patches/music/Ads.class", ytm_class),
            ],
        );

        let i1 = inspect_mpp_bundle(mpp1.to_str().unwrap(), &patches).unwrap();
        let i2 = inspect_mpp_bundle(mpp2.to_str().unwrap(), &patches).unwrap();
        let i3 = inspect_mpp_bundle(mpp3.to_str().unwrap(), &patches).unwrap();
        let i4 = inspect_mpp_bundle(mpp4.to_str().unwrap(), &patches).unwrap();

        let d1_yt = compute_app_patch_digest(&i1, &patches, &yt_app);
        let d1_ytm = compute_app_patch_digest(&i1, &patches, &ytm_app);
        let d2_yt = compute_app_patch_digest(&i2, &patches, &yt_app);
        let d2_ytm = compute_app_patch_digest(&i2, &patches, &ytm_app);
        let d3_yt = compute_app_patch_digest(&i3, &patches, &yt_app);
        let d3_ytm = compute_app_patch_digest(&i3, &patches, &ytm_app);
        let d4_yt = compute_app_patch_digest(&i4, &patches, &yt_app);
        let d4_ytm = compute_app_patch_digest(&i4, &patches, &ytm_app);

        assert!(d1_yt.starts_with("v2:ext="));
        assert!(d1_yt.contains(":pkg="));
        assert_eq!(extract_extensions_sha256("v1:ext=abc:pkg=def"), Some("abc"));
        assert_eq!(extract_extensions_sha256("v2:ext=xyz:pkg=def"), Some("xyz"));

        assert_ne!(d1_yt, d2_yt);
        assert_eq!(
            d1_ytm, d2_ytm,
            "YouTube-only class change must not alter YTM digest"
        );
        assert_ne!(d1_yt, d3_yt);
        assert_ne!(d1_ytm, d3_ytm);

        assert_ne!(
            d1_yt, d4_yt,
            "YouTube-only extension change must alter YouTube digest"
        );
        assert_eq!(
            d1_ytm, d4_ytm,
            "YouTube-only extension change must not alter YTM digest"
        );

        let s1 = summarize_mpp_bundle("bundle1.mpp", &patches);
        let s4 = summarize_mpp_bundle("bundle4.mpp", &patches);
        let diff = diff_mpp_bundles(&s1, &i1, &s4, &i4);
        assert_eq!(diff.updated_apps.len(), 1);
        assert_eq!(diff.updated_apps[0].package, "com.google.android.youtube");
        assert!(diff.updated_apps[0].extension_changed);
        assert!(!diff.updated_apps[0].code_changed);
        assert_eq!(
            diff.unchanged_apps,
            vec!["com.google.android.apps.youtube.music".to_string()]
        );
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

    pub(crate) fn write_synthetic_cli_jar(path: &Path) {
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

        let loaded_exp = load_with_options(&cfg, mpp_str, true).await.unwrap();
        assert_eq!(loaded_exp.len(), 1);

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
        dir: &Path,
        name: &str,
        patches: &[PatchMeta],
        app: &AppConfig,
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
    fn mpp_inspection_hoodles_centralized_compat_and_dex_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let patches = vec![
            patch("DuoAds", true, vec![pkg("com.duolingo", &["6.0.0"])]),
            patch(
                "LrPremium",
                true,
                vec![pkg("com.adobe.lrmobile", &["10.0.0"])],
            ),
        ];
        let duo = AppConfig {
            package: "com.duolingo".into(),
            ..Default::default()
        };
        let lr = AppConfig {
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
        assert_eq!(
            base_lr, dex_lr,
            "root classes.dex mirror must NOT invalidate per-app digest when .class entries exist"
        );

        // DEX-only bundle (no .class entries): root classes.dex MUST still invalidate digest.
        let dex_only_1 = tmp.path().join("dex_only_1.mpp");
        let dex_only_2 = tmp.path().join("dex_only_2.mpp");
        write_test_mpp(&dex_only_1, &[("classes.dex", b"dex-only-v1".to_vec())]);
        write_test_mpp(&dex_only_2, &[("classes.dex", b"dex-only-v2".to_vec())]);
        let di1 = inspect_mpp_bundle(dex_only_1.to_str().unwrap(), &patches).unwrap();
        let di2 = inspect_mpp_bundle(dex_only_2.to_str().unwrap(), &patches).unwrap();
        assert!(!di1.has_class_entries);
        assert_ne!(
            compute_app_patch_digest(&di1, &patches, &lr),
            compute_app_patch_digest(&di2, &patches, &lr),
            "DEX-only bundle must include root classes.dex in per-app digest"
        );

        let mut patches_univ = patches.clone();
        patches_univ.push(patch("UniversalPatch", true, Vec::new()));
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

    #[test]
    fn inspect_mpp_bundle_rejects_archive_wide_decompression_bomb() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let mpp_path = tmp.path().join("total_bomb.mpp");
        {
            let f = std::fs::File::create(&mpp_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            let chunk = vec![0u8; 1024 * 1024];
            for idx in 0..5 {
                z.start_file(format!("patches/part_{idx}.bin"), opts)
                    .unwrap();
                for _ in 0..55 {
                    z.write_all(&chunk).unwrap();
                }
            }
            z.finish().unwrap();
        }
        let err = inspect_mpp_bundle(mpp_path.to_str().unwrap(), &[]).unwrap_err();
        assert!(
            err.to_string().contains("maximum total uncompressed size"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn inspect_mpp_bundle_rejects_traversal_and_excessive_depth_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let trav_mpp = tmp.path().join("traversal.mpp");
        write_test_mpp(&trav_mpp, &[("../evil.class", b"evil".to_vec())]);
        let err = inspect_mpp_bundle(trav_mpp.to_str().unwrap(), &[]).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("unsafe entry path") || msg.contains("traversal entry path"),
            "unexpected error: {msg}"
        );

        let deep_mpp = tmp.path().join("deep.mpp");
        let deep_path = format!("{}/Leaf.class", vec!["d"; MAX_MPP_PATH_DEPTH + 1].join("/"));
        write_test_mpp(&deep_mpp, &[(&deep_path, b"leaf".to_vec())]);
        let depth_err = inspect_mpp_bundle(deep_mpp.to_str().unwrap(), &[]).unwrap_err();
        assert!(
            depth_err.to_string().contains("maximum path depth"),
            "unexpected error: {depth_err}"
        );
    }

    #[tokio::test]
    async fn load_refuses_untrusted_adjacent_cli_jar_and_allows_explicit_override() {
        let tmp = tempfile::tempdir().unwrap();
        let tools_dir = tmp.path().join("empty_tools");
        let untrusted_dir = tmp.path().join("untrusted_downloads");
        std::fs::create_dir_all(&tools_dir).unwrap();
        std::fs::create_dir_all(&untrusted_dir).unwrap();

        let adjacent_jar = untrusted_dir.join("morphe-cli.jar");
        write_synthetic_cli_jar(&adjacent_jar);

        let mpp_path = untrusted_dir.join("bundle.mpp");
        let meta = "Name: YtAds\nEnabled: true\nCompatible packages:\n\tPackage name: com.google.android.youtube\n\tCompatible versions:\n\t\t21.13.164\n";
        write_test_mpp(
            &mpp_path,
            &[("META-INF/patches-metadata.txt", meta.as_bytes().to_vec())],
        );

        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.build.tools_dir = tools_dir.to_string_lossy().to_string();
        let mpp_str = mpp_path.to_str().unwrap();

        let err_load = load(&cfg, mpp_str).await.unwrap_err();
        let msg_load = err_load.to_string();
        assert!(
            msg_load.contains("morphe-cli.jar not found at")
                && msg_load.contains("run 'revancex download-tools' first"),
            "unexpected load error: {msg_load}"
        );

        let err_opt = load_with_options(&cfg, mpp_str, true).await.unwrap_err();
        let msg_opt = err_opt.to_string();
        assert!(
            msg_opt.contains("morphe-cli.jar not found at")
                && msg_opt.contains("run 'revancex download-tools' first"),
            "unexpected load_with_options error: {msg_opt}"
        );

        let explicit =
            load_with_cli_jar(&cfg, mpp_str, false, Some(adjacent_jar.to_str().unwrap()))
                .await
                .unwrap();
        assert_eq!(explicit.len(), 1);
        assert_eq!(explicit[0].name, "YtAds");
    }

    #[test]
    fn scan_class_utf8_refs_handles_u16_max_cp_count_with_long_double_tags_without_overflow() {
        let mut bytes = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61, 0xFF, 0xFF];
        // 32766 CONSTANT_Long entries advance idx from 1 to 65533;
        // add one tag-7 (idx -> 65534), then a CONSTANT_Long at idx=65534 (idx -> 65536).
        for _ in 0..32_766 {
            bytes.push(5);
            bytes.extend_from_slice(&[0u8; 8]);
        }
        bytes.push(7);
        bytes.extend_from_slice(&[0u8; 2]);
        bytes.push(5);
        bytes.extend_from_slice(&[0u8; 8]);

        let pkgs = HashSet::from(["com.example.app"]);
        let (matched_pkgs, matched_exts) = scan_class_utf8_refs(&bytes, &pkgs);
        assert!(matched_pkgs.is_empty());
        assert!(matched_exts.is_empty());
    }

    #[test]
    fn merge_experimental_metadata_checks_package_overlap_on_reordered_duplicate_names() {
        let mut stable = vec![
            patch("Unlock Premium", true, vec![pkg("com.app.a", &["1.0.0"])]),
            patch("Unlock Premium", true, vec![pkg("com.app.b", &["2.0.0"])]),
        ];
        // Experimental output inserts a new duplicate-named patch at index 0 and swaps order.
        let exp = vec![
            patch("Unlock Premium", true, vec![pkg("com.app.c", &["9.0.0"])]),
            patch(
                "Unlock Premium",
                true,
                vec![pkg("com.app.b", &["2.0.0", "2.1.0-exp"])],
            ),
            patch(
                "Unlock Premium",
                true,
                vec![pkg("com.app.a", &["1.0.0", "1.1.0-exp"])],
            ),
        ];

        merge_experimental_metadata(&mut stable, &exp);
        assert_eq!(stable.len(), 3);

        let a = stable
            .iter()
            .find(|p| p.compatible_packages.iter().any(|c| c.name == "com.app.a"))
            .unwrap();
        assert_eq!(a.compatible_packages.len(), 1);
        assert_eq!(a.compatible_packages[0].versions, vec!["1.0.0"]);
        assert_eq!(
            a.compatible_packages[0].experimental_versions,
            vec!["1.1.0-exp"]
        );

        let b = stable
            .iter()
            .find(|p| p.compatible_packages.iter().any(|c| c.name == "com.app.b"))
            .unwrap();
        assert_eq!(b.compatible_packages.len(), 1);
        assert_eq!(b.compatible_packages[0].versions, vec!["2.0.0"]);
        assert_eq!(
            b.compatible_packages[0].experimental_versions,
            vec!["2.1.0-exp"]
        );

        let c = stable
            .iter()
            .find(|p| p.compatible_packages.iter().any(|c| c.name == "com.app.c"))
            .unwrap();
        assert_eq!(c.compatible_packages.len(), 1);
        assert!(c.compatible_packages[0].versions.is_empty());
        assert_eq!(
            c.compatible_packages[0].experimental_versions,
            vec!["9.0.0"]
        );
    }
}
