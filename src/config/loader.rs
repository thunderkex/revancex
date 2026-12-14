use crate::config::apps::AppConfig;
use crate::config::patches::PatchSourceEntry;
use crate::config::sources::{ApkSourceEntry, CliSource};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct TestingConfig {
    #[serde(default = "default_testing_enabled")]
    pub enabled: String,
    #[serde(default = "default_startup_grace")]
    pub startup_grace_secs: u64,
    #[serde(default = "default_install_timeout")]
    pub install_timeout_secs: u64,
    #[serde(default = "default_logcat_lines")]
    pub logcat_lines: u32,
    #[serde(default)]
    pub crash_patterns: Vec<String>,
}

fn default_testing_enabled() -> String {
    "auto".to_string()
}
fn default_startup_grace() -> u64 {
    8
}
fn default_install_timeout() -> u64 {
    180
}
fn default_logcat_lines() -> u32 {
    80
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct BuildConfig {
    #[serde(default = "default_java")]
    pub java_min_version: u32,
    #[serde(default = "default_tools")]
    pub tools_dir: String,
    #[serde(default = "default_output")]
    pub output_dir: String,
    #[serde(default = "default_keys")]
    pub keys_dir: String,
    #[serde(default = "default_temp")]
    pub temp_dir: String,
    #[serde(default)]
    pub keystore: KeystoreConfig,
    #[serde(default = "default_workers")]
    pub workers: usize,
    #[serde(default = "default_retries")]
    pub download_retries: u32,
    #[serde(default = "default_timeout")]
    pub download_timeout_secs: u64,
    #[serde(default = "default_cache")]
    pub version_cache: String,
    #[serde(default)]
    pub bundle: BundleConfig,
    #[serde(default)]
    pub patcher: crate::patcher::plan::PatcherConfig,
    #[serde(default)]
    pub testing: TestingConfig,
    #[serde(default = "default_asset_exclude_patterns")]
    pub asset_exclude_patterns: Vec<String>,
    #[serde(default = "default_version_fallback_attempts")]
    pub version_fallback_attempts: usize,
    #[serde(default = "default_tools_check_interval_hours")]
    pub tools_check_interval_hours: u64,
    #[serde(default = "default_app_timeout_secs")]
    pub app_timeout_secs: u64,
}

fn default_app_timeout_secs() -> u64 {
    std::env::var("REVANCEX_APP_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600)
}

fn default_tools_check_interval_hours() -> u64 {
    6
}

fn default_version_fallback_attempts() -> usize {
    3
}

fn default_asset_exclude_patterns() -> Vec<String> {
    vec!["hw-".to_string()]
}

fn default_java() -> u32 {
    21
}
fn default_tools() -> String {
    "./tools".to_string()
}
fn default_output() -> String {
    "./output".to_string()
}
fn default_keys() -> String {
    "./keys".to_string()
}
fn default_temp() -> String {
    "./tmp".to_string()
}
fn default_keystore_validity() -> u32 {
    10000
}
fn default_keystore_algorithm() -> String {
    "RSA".to_string()
}
fn default_keystore_size() -> u32 {
    4096
}
fn default_keystore_sig_alg() -> String {
    "SHA256withRSA".to_string()
}
fn default_keystore_dname() -> String {
    "CN=ReVanceX, OU=Ministry of Silly Builds, O=Thunderkex, L=CyberSpace, ST=Somewhere Over The Galaxy, C=XX".to_string()
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct KeystoreConfig {
    #[serde(default = "default_keystore_validity")]
    pub validity_days: u32,
    #[serde(default = "default_keystore_algorithm")]
    pub key_algorithm: String,
    #[serde(default = "default_keystore_size")]
    pub key_size: u32,
    #[serde(default = "default_keystore_sig_alg")]
    pub sig_algorithm: String,
    #[serde(default = "default_keystore_dname")]
    pub distinguished_name: String,
}

impl Default for KeystoreConfig {
    fn default() -> Self {
        Self {
            validity_days: default_keystore_validity(),
            key_algorithm: default_keystore_algorithm(),
            key_size: default_keystore_size(),
            sig_algorithm: default_keystore_sig_alg(),
            distinguished_name: default_keystore_dname(),
        }
    }
}
fn default_workers() -> usize {
    4
}
fn default_retries() -> u32 {
    3
}
fn default_timeout() -> u64 {
    180
}
fn default_cache() -> String {
    "./config/version_cache.json".to_string()
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct BundleConfig {
    #[serde(default = "default_max_bytes")]
    pub max_bytes: u64,
    #[serde(default = "default_true_bool")]
    pub include_stock_apks: bool,
}

fn default_max_bytes() -> u64 {
    1_800_000_000
}
fn default_true_bool() -> bool {
    true
}

impl Default for BundleConfig {
    fn default() -> Self {
        Self {
            max_bytes: default_max_bytes(),
            include_stock_apks: default_true_bool(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct ModuleDefinition {
    #[serde(default)]
    pub apps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_apps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_name: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct ModulesFile {
    #[serde(default)]
    pub modules: BTreeMap<String, ModuleDefinition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub single_modules: Vec<String>,
}

fn default_module_id() -> String {
    "revancex".to_string()
}
fn default_module_name() -> String {
    "ReVanceX".to_string()
}
fn default_module_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}
fn default_module_author() -> String {
    "Thunderkex".to_string()
}
fn default_module_description() -> String {
    "Patched apps bundle".to_string()
}
fn default_min_magisk() -> u32 {
    20400
}
fn default_min_kernelsu() -> u32 {
    10200
}

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct ModulePropMeta {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, alias = "update_json")]
    pub update_json: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ModuleMetaConfig {
    #[serde(default = "default_module_id")]
    pub id: String,
    #[serde(default = "default_module_name")]
    pub name: String,
    #[serde(default = "default_module_version")]
    pub version: String,
    #[serde(default = "default_module_author")]
    pub author: String,
    #[serde(default = "default_module_description")]
    pub description: String,
    #[serde(default, alias = "updateJson")]
    pub update_json: String,
    #[serde(default = "default_min_magisk")]
    pub min_magisk: u32,
    #[serde(default = "default_min_kernelsu")]
    pub min_kernelsu: u32,
    #[serde(default)]
    pub prop: Option<ModulePropMeta>,
}

impl Default for ModuleMetaConfig {
    fn default() -> Self {
        Self {
            id: default_module_id(),
            name: default_module_name(),
            version: default_module_version(),
            author: default_module_author(),
            description: default_module_description(),
            update_json: String::new(),
            min_magisk: default_min_magisk(),
            min_kernelsu: default_min_kernelsu(),
            prop: None,
        }
    }
}

impl ModuleMetaConfig {
    pub fn resolved_id(&self) -> &str {
        self.prop
            .as_ref()
            .and_then(|p| p.id.as_deref())
            .unwrap_or(&self.id)
    }

    pub fn resolved_name(&self) -> &str {
        self.prop
            .as_ref()
            .and_then(|p| p.name.as_deref())
            .unwrap_or(&self.name)
    }

    pub fn resolved_author(&self) -> &str {
        self.prop
            .as_ref()
            .and_then(|p| p.author.as_deref())
            .unwrap_or(&self.author)
    }

    pub fn resolved_description(&self) -> &str {
        self.prop
            .as_ref()
            .and_then(|p| p.description.as_deref())
            .unwrap_or(&self.description)
    }

    pub fn resolved_update_json(&self) -> &str {
        self.prop
            .as_ref()
            .and_then(|p| p.update_json.as_deref())
            .unwrap_or(&self.update_json)
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct ModuleMetaFile {
    #[serde(default)]
    pub module: ModuleMetaConfig,
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: std::path::PathBuf,
    pub temp_dir: std::path::PathBuf,
}

impl Default for AppPaths {
    fn default() -> Self {
        Self {
            config_dir: std::path::PathBuf::from("./config"),
            temp_dir: std::path::PathBuf::from(default_temp()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub apps: BTreeMap<String, AppConfig>,
    pub modules: BTreeMap<String, ModuleDefinition>,
    pub cli_repo: String,
    pub cli_pattern: String,
    pub patch_sources: BTreeMap<String, PatchSourceEntry>,
    pub apk_sources: BTreeMap<String, ApkSourceEntry>,
    pub apk_source_order: Vec<String>,
    pub circuit_breakers: crate::config::sources::CircuitBreakersConfig,
    pub fetch: crate::config::sources::FetchConfig,
    pub build: BuildConfig,
    pub module_meta: ModuleMetaConfig,
    pub paths: AppPaths,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPatchSource {
    pub alias: String,
    pub repo: String,
    pub effective_branch: Option<String>,
    pub asset_pattern: String,
    pub bundle_path: String,
    pub cache_key: String,
}

impl Config {
    pub fn resolve_app_id<'a>(&'a self, raw: &str) -> Option<&'a str> {
        crate::patcher::name::resolve_app_id(&self.apps, raw)
    }

    pub fn resolve_patch_source(&self, app: &AppConfig) -> Option<ResolvedPatchSource> {
        if app.patch_source.is_empty() || app.patch_source == "none" {
            return None;
        }
        let entry = self.patch_sources.get(&app.patch_source);
        let repo = entry
            .map(|p| p.repo.as_str())
            .unwrap_or(app.patch_source.as_str());
        if repo.is_empty() {
            return None;
        }
        let effective_branch = app.effective_patch_branch(entry.and_then(|p| p.branch.as_deref()));
        let asset_pattern = entry
            .map(|p| p.asset_pattern.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("*.mpp")
            .to_string();
        let bundle_path = crate::utils::tools::mpp_bundle_path(
            &self.build.tools_dir,
            repo,
            effective_branch.as_deref(),
        );
        let cache_key = crate::utils::cache::patch_source_cache_key(
            &app.patch_source,
            effective_branch.as_deref(),
        );
        Some(ResolvedPatchSource {
            alias: app.patch_source.clone(),
            repo: repo.to_string(),
            effective_branch,
            asset_pattern,
            bundle_path,
            cache_key,
        })
    }

    pub fn resolve_patch_source_alias(&self, alias: &str) -> Option<ResolvedPatchSource> {
        let entry = self.patch_sources.get(alias)?;
        if entry.repo.is_empty() {
            return None;
        }
        let effective_branch = entry
            .branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("latest"))
            .map(str::to_string);
        let asset_pattern = if entry.asset_pattern.trim().is_empty() {
            "*.mpp".to_string()
        } else {
            entry.asset_pattern.trim().to_string()
        };
        let bundle_path = crate::utils::tools::mpp_bundle_path(
            &self.build.tools_dir,
            &entry.repo,
            effective_branch.as_deref(),
        );
        let cache_key =
            crate::utils::cache::patch_source_cache_key(alias, effective_branch.as_deref());
        Some(ResolvedPatchSource {
            alias: alias.to_string(),
            repo: entry.repo.clone(),
            effective_branch,
            asset_pattern,
            bundle_path,
            cache_key,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct AppsFile {
    apps: BTreeMap<String, AppConfig>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SourcesFile {
    #[serde(default)]
    cli: Option<CliSource>,
    #[serde(default)]
    patch_sources: BTreeMap<String, PatchSourceEntry>,
    #[serde(default)]
    apk_sources: BTreeMap<String, ApkSourceEntry>,
    #[serde(default)]
    apk_source_order: Vec<String>,
    #[serde(default)]
    circuit_breakers: crate::config::sources::CircuitBreakersConfig,
    #[serde(default)]
    fetch: crate::config::sources::FetchConfig,
}

#[derive(Debug, Deserialize, Serialize)]
struct BuildFile {
    build: BuildConfig,
}

pub fn bundle_eligible_apps(apps: &BTreeMap<String, AppConfig>) -> Vec<String> {
    apps.iter()
        .filter(|(id, a)| {
            a.enabled
                && !id.eq_ignore_ascii_case("microg")
                && a.mode != "install"
                && a.module.bundle
        })
        .map(|(id, _)| id.clone())
        .collect()
}

#[cfg(test)]
pub fn sync_modules_file(config_dir: &str, cfg: &Config) -> Result<ModulesFile> {
    let path = format!("{config_dir}/modules.yaml");
    let mut modules_file: ModulesFile = if std::path::Path::new(&path).exists() {
        let content = std::fs::read_to_string(&path).with_context(|| format!("Reading {path}"))?;
        serde_yaml::from_str(&content).with_context(|| format!("Parsing {path}"))?
    } else {
        ModulesFile::default()
    };

    for (mod_name, module) in &mut modules_file.modules {
        let mut active = Vec::new();
        let mut disabled = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for a in module.apps.drain(..) {
            if !seen.insert(a.clone()) {
                continue;
            }
            if let Some(app_cfg) = cfg.apps.get(&a) {
                if app_cfg.enabled && app_cfg.module.bundle {
                    active.push(a);
                } else {
                    disabled.push(a);
                }
            } else {
                tracing::warn!(
                    "Module '{mod_name}' references unknown app '{a}'; preserving without deleting"
                );
                active.push(a);
            }
        }

        for a in module.disabled_apps.drain(..) {
            if !seen.insert(a.clone()) {
                continue;
            }
            if let Some(app_cfg) = cfg.apps.get(&a) {
                if app_cfg.enabled && app_cfg.module.bundle {
                    active.push(a);
                } else {
                    disabled.push(a);
                }
            } else {
                tracing::warn!(
                    "Module '{mod_name}' references unknown app '{a}' in disabled_apps; preserving without deleting"
                );
                disabled.push(a);
            }
        }

        module.apps = active;
        module.disabled_apps = disabled;
    }

    if let Some(all_mod) = modules_file.modules.get_mut("all") {
        all_mod.apps = bundle_eligible_apps(&cfg.apps);
        all_mod.disabled_apps.clear();
    }
    modules_file.single_modules.clear();

    let yaml_str = serde_yaml::to_string(&modules_file)?;
    std::fs::write(&path, yaml_str)?;
    Ok(modules_file)
}

pub fn load_config(config_dir: impl AsRef<std::path::Path>) -> Result<Config> {
    let config_dir = config_dir.as_ref();
    let read = |name: &str| -> Result<String> {
        let path = config_dir.join(name);
        std::fs::read_to_string(&path).with_context(|| format!("Reading {}", path.display()))
    };

    let apps: AppsFile = serde_yaml::from_str(&read("apps.yaml")?).context("Parsing apps.yaml")?;
    let sources: SourcesFile =
        serde_yaml::from_str(&read("sources.yaml")?).context("Parsing sources.yaml")?;
    let build_file: BuildFile =
        serde_yaml::from_str(&read("build.yaml")?).context("Parsing build.yaml")?;

    let modules_path = config_dir.join("modules.yaml");
    let mut modules: ModulesFile = if modules_path.exists() {
        let content = std::fs::read_to_string(&modules_path)
            .with_context(|| format!("Reading {}", modules_path.display()))?;
        serde_yaml::from_str(&content)
            .with_context(|| format!("Parsing {}", modules_path.display()))?
    } else {
        ModulesFile::default()
    };

    // Single source of truth: apps.yaml `enabled` + `module.bundle` defines the `all` bundle.
    if !modules.modules.contains_key("all") {
        let all_apps = bundle_eligible_apps(&apps.apps);
        if !all_apps.is_empty() {
            modules.modules.insert(
                "all".to_string(),
                ModuleDefinition {
                    apps: all_apps,
                    ..Default::default()
                },
            );
        }
    }

    let module_meta_path = config_dir.join("module.yaml");
    let module_meta_file: ModuleMetaFile = if module_meta_path.exists() {
        let content = std::fs::read_to_string(&module_meta_path)
            .with_context(|| format!("Reading {}", module_meta_path.display()))?;
        serde_yaml::from_str(&content)
            .with_context(|| format!("Parsing {}", module_meta_path.display()))?
    } else {
        ModuleMetaFile::default()
    };

    let (cli_repo, cli_pattern) = match sources.cli {
        Some(c) => (c.repo, c.asset_pattern),
        None => (
            "MorpheApp/morphe-desktop".to_string(),
            "morphe-*-all.jar".to_string(),
        ),
    };

    let paths = AppPaths {
        config_dir: config_dir.to_path_buf(),
        temp_dir: std::path::PathBuf::from(&build_file.build.temp_dir),
    };

    Ok(Config {
        apps: apps.apps,
        modules: modules.modules,
        cli_repo,
        cli_pattern,
        patch_sources: sources.patch_sources,
        apk_sources: sources.apk_sources,
        apk_source_order: sources.apk_source_order,
        circuit_breakers: sources.circuit_breakers,
        fetch: sources.fetch,
        build: build_file.build,
        module_meta: module_meta_file.module,
        paths,
    })
}

pub fn validate_config(cfg: &Config, strict: bool) -> Result<()> {
    for (id, app) in &cfg.apps {
        for dep in app.dependencies.all() {
            if !cfg.apps.contains_key(&dep) {
                anyhow::bail!("App '{id}' has unknown dependency '{dep}'");
            }
        }
        if strict && app.enabled && app.package.is_empty() {
            anyhow::bail!("App '{id}' is enabled but has no package defined");
        }
    }

    if strict {
        for (id, app) in &cfg.apps {
            if app.enabled
                && !app.patch_source.is_empty()
                && app.patch_source != "none"
                && !cfg.patch_sources.contains_key(&app.patch_source)
            {
                anyhow::bail!(
                    "App '{id}' has patch_source '{}' which does not exist in patch_sources",
                    app.patch_source
                );
            }
        }
    }

    for (module_name, module_def) in &cfg.modules {
        let mut pkg_map: HashMap<String, Vec<String>> = HashMap::new();
        for app_id in &module_def.apps {
            let Some(app) = cfg.apps.get(app_id) else {
                if strict {
                    anyhow::bail!("Module '{module_name}' references non-existent app '{app_id}'");
                } else {
                    crate::ui::warn_once(&format!(
                        "Module '{module_name}' references non-existent app '{app_id}'"
                    ));
                    continue;
                }
            };
            if !app.enabled {
                if strict {
                    anyhow::bail!("Module '{module_name}' references disabled app '{app_id}'");
                } else {
                    crate::ui::warn_once(&format!(
                        "Module '{module_name}' references disabled app '{app_id}'"
                    ));
                }
            }
            if !app.module.bundle {
                if strict {
                    anyhow::bail!(
                        "Module '{module_name}' references app '{app_id}' which has module.bundle=false in apps.yaml"
                    );
                } else {
                    crate::ui::warn_once(&format!(
                        "Module '{module_name}' references app '{app_id}' with module.bundle=false"
                    ));
                }
            }
            pkg_map
                .entry(app.package.clone())
                .or_default()
                .push(app_id.clone());
        }

        for app_id in &module_def.disabled_apps {
            if !cfg.apps.contains_key(app_id) {
                if strict {
                    anyhow::bail!(
                        "Module '{module_name}' references non-existent app '{app_id}' in disabled_apps"
                    );
                } else {
                    crate::ui::warn_once(&format!(
                        "Module '{module_name}' references non-existent app '{app_id}' in disabled_apps"
                    ));
                }
            }
        }

        if strict {
            for (pkg, app_ids) in pkg_map {
                if app_ids.len() > 1 {
                    anyhow::bail!(
                        "Package collision in module '{module_name}': multiple apps {:?} share package '{pkg}'",
                        app_ids
                    );
                }
            }
        }
    }

    crate::ui::item_ok(
        "validate",
        "",
        &format!("Config valid. Total apps configured: {}", cfg.apps.len()),
        None,
    );
    Ok(())
}

pub fn check_yaml_duplicate_keys(content: &str) -> Result<()> {
    let mut stack: Vec<(usize, std::collections::HashSet<String>)> = Vec::new();

    for (line_idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let indent = line.len() - line.trim_start().len();

        if trimmed.starts_with('-') {
            while let Some((top_indent, _)) = stack.last() {
                if *top_indent > indent {
                    stack.pop();
                } else {
                    break;
                }
            }
            continue;
        }

        if let Some(colon_idx) = trimmed.find(':') {
            let key = trimmed[..colon_idx].trim();
            if key.is_empty() || key.starts_with('{') || key.starts_with('[') {
                continue;
            }

            while let Some((top_indent, _)) = stack.last() {
                if *top_indent > indent {
                    stack.pop();
                } else {
                    break;
                }
            }

            if let Some((top_indent, keys)) = stack.last_mut() {
                if *top_indent == indent {
                    if keys.contains(key) {
                        anyhow::bail!("Duplicate key '{key}' found at line {}", line_idx + 1);
                    }
                    keys.insert(key.to_string());
                    continue;
                }
            }

            let mut new_set = std::collections::HashSet::new();
            new_set.insert(key.to_string());
            stack.push((indent, new_set));
        }
    }

    Ok(())
}

pub fn validate_yaml_duplicates(config_dir: impl AsRef<std::path::Path>) -> Result<()> {
    let config_dir = config_dir.as_ref();
    let files = [
        "apps.yaml",
        "sources.yaml",
        "modules.yaml",
        "build.yaml",
        "module.yaml",
    ];
    for file in &files {
        let path = config_dir.join(file);
        if path.exists() {
            let content = std::fs::read_to_string(&path).with_context(|| {
                format!("Reading {} for duplicate key validation", path.display())
            })?;
            check_yaml_duplicate_keys(&content)
                .with_context(|| format!("Duplicate key check failed in {}", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_duplicate_key_detection() {
        let yaml_valid = r#"
cli:
  repo: MorpheApp/morphe-desktop
patch_sources:
  anddea:
    repo: anddea/revanced-patches
  rushiranpise:
    repo: rushiranpise/morphe-patches
"#;
        assert!(check_yaml_duplicate_keys(yaml_valid).is_ok());

        let yaml_dup = r#"
patch_sources:
  rushiranpise:
    repo: a
  rushiranpise:
    repo: b
"#;
        let err = check_yaml_duplicate_keys(yaml_dup).unwrap_err();
        assert!(err.to_string().contains("Duplicate key 'rushiranpise'"));
    }

    #[test]
    fn test_load_config_parse_error_is_fatal() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().to_str().unwrap();
        std::fs::write(tmp.path().join("apps.yaml"), "apps: {}\n").unwrap();
        std::fs::write(tmp.path().join("sources.yaml"), "patch_sources: {}\n").unwrap();
        std::fs::write(tmp.path().join("build.yaml"), "build: {}\n").unwrap();
        std::fs::write(tmp.path().join("modules.yaml"), "modules: [broken\n").unwrap();

        let err = load_config(dir).unwrap_err();
        assert!(
            err.to_string().contains("Parsing"),
            "Expected fatal parse error for modules.yaml, got: {err}"
        );
    }

    #[test]
    fn test_sync_modules_file_preserves_unknown_and_skips_nulls() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().to_str().unwrap();
        std::fs::write(
            tmp.path().join("apps.yaml"),
            "apps:\n  youtube:\n    enabled: true\n    package: com.google.android.youtube\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join("sources.yaml"), "patch_sources: {}\n").unwrap();
        std::fs::write(tmp.path().join("build.yaml"), "build: {}\n").unwrap();
        std::fs::write(
            tmp.path().join("modules.yaml"),
            "modules:\n  core:\n    apps:\n    - youtube\n    - ghost_app\n",
        )
        .unwrap();

        let cfg = load_config(dir).unwrap();
        let synced = sync_modules_file(dir, &cfg).unwrap();
        let core = synced.modules.get("core").unwrap();
        assert!(core.apps.contains(&"youtube".to_string()));
        assert!(
            core.apps.contains(&"ghost_app".to_string()),
            "Unknown app id must never be auto-deleted"
        );

        let written = std::fs::read_to_string(tmp.path().join("modules.yaml")).unwrap();
        assert!(
            !written.contains(": null"),
            "None fields must not serialize as null:\n{written}"
        );

        // Corrupt modules.yaml must fail without overwriting
        let broken = "modules:\n  core: [unclosed\n";
        std::fs::write(tmp.path().join("modules.yaml"), broken).unwrap();
        assert!(sync_modules_file(dir, &cfg).is_err());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("modules.yaml")).unwrap(),
            broken
        );
    }

    #[test]
    fn test_validate_config_unknown_app_strict_vs_non_strict() {
        let mut cfg = load_config("./config").expect("load default config");
        cfg.modules.insert(
            "custom_test".to_string(),
            ModuleDefinition {
                apps: vec!["nonexistent_app_xyz".to_string()],
                ..Default::default()
            },
        );
        assert!(validate_config(&cfg, false).is_ok());
        assert!(validate_config(&cfg, true).is_err());
    }

    #[test]
    fn test_single_source_of_truth_bundle_all() {
        let cfg = load_config("./config").expect("load default config");
        let all_mod = cfg.modules.get("all").expect("synthesized 'all' bundle");
        for app_id in [
            "google_maps",
            "pinterest",
            "mx_player",
            "capcut",
            "pvz_free",
            "cloudflare_warp",
            "sticker_maker",
            "drama_box",
            "stellarium",
            "serverauditor",
            "moviebox",
        ] {
            assert!(
                all_mod.apps.contains(&app_id.to_string()),
                "Expected bundle:true app '{app_id}' in synthesized 'all' bundle"
            );
        }
        assert!(
            !all_mod.apps.contains(&"microg".to_string()),
            "microg (bundle:false) must not be in 'all' bundle"
        );
    }

    #[test]
    fn test_resolve_patch_source_and_alias_branch_precedence() {
        let cfg = load_config("./config").expect("load default config");
        let anddea = cfg.resolve_patch_source_alias("anddea").expect("anddea");
        assert_eq!(anddea.repo, "anddea/revanced-patches");
        assert_eq!(anddea.effective_branch.as_deref(), Some("dev"));
        assert_eq!(anddea.cache_key, "anddea@dev");
        assert!(anddea
            .bundle_path
            .ends_with("patches_anddea_revanced-patches_dev.mpp"));

        let mut app = AppConfig {
            patch_source: "anddea".into(),
            patches_version: Some("v5.0.0".into()),
            patch_branch: Some("ignored".into()),
            ..Default::default()
        };
        let r1 = cfg.resolve_patch_source(&app).unwrap();
        assert_eq!(r1.effective_branch.as_deref(), Some("v5.0.0"));
        assert_eq!(r1.cache_key, "anddea@v5.0.0");

        app.patches_version = Some("latest".into());
        let r2 = cfg.resolve_patch_source(&app).unwrap();
        assert_eq!(r2.effective_branch, None);
        assert_eq!(r2.cache_key, "anddea");

        app.patch_source = "none".into();
        assert!(cfg.resolve_patch_source(&app).is_none());
    }
}
