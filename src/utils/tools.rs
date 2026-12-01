use crate::config::Config;
use crate::ui;
use crate::utils::github;
use anyhow::Result;
use reqwest::Client;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use super::http::download_file_with_client;
use super::system::{is_command_available, warn_io};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolSidecar {
    pub repo: String,
    pub branch: Option<String>,
    pub tag: String,
    pub asset_name: String,
    pub sha256: String,
    pub etag: Option<String>,
    pub fetched_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct DownloadToolsSummary {
    pub tools_changed: bool,
    pub patch_results: BTreeMap<String, Result<String, String>>,
}

pub fn compute_file_sha256<P: AsRef<Path>>(path: P) -> Result<String> {
    let bytes = std::fs::read(path)?;
    let hash = ring::digest::digest(&ring::digest::SHA256, &bytes);
    let mut s = String::with_capacity(64);
    for b in hash.as_ref() {
        use std::fmt::Write;
        let _ = write!(s, "{:02x}", b);
    }
    Ok(s)
}

pub fn load_tool_sidecar(file_path: &str) -> Option<ToolSidecar> {
    let sidecar_p = format!("{file_path}.meta.json");
    let content = std::fs::read_to_string(sidecar_p).ok()?;
    serde_json::from_str(&content).ok()
}

pub(crate) async fn save_tool_sidecar_async(file_path: &str, sidecar: &ToolSidecar) -> Result<()> {
    let sidecar_p = format!("{file_path}.meta.json");
    let json = serde_json::to_string_pretty(sidecar)?;
    tokio::fs::write(sidecar_p, json).await?;
    Ok(())
}

pub(crate) async fn check_sidecar_and_integrity_async(
    file_path: &str,
) -> (bool, Option<ToolSidecar>) {
    let p = file_path.to_string();
    tokio::task::spawn_blocking(move || check_sidecar_and_integrity(&p))
        .await
        .unwrap_or((false, None))
}

pub(crate) async fn is_valid_jar_or_bundle_async(path: &str) -> bool {
    let p = path.to_string();
    tokio::task::spawn_blocking(move || is_valid_jar_or_bundle(&p))
        .await
        .unwrap_or(false)
}

pub(crate) async fn compute_file_sha256_async(path: &str) -> Result<String> {
    let p = path.to_string();
    tokio::task::spawn_blocking(move || compute_file_sha256(&p))
        .await
        .map_err(|e| anyhow::anyhow!("sha256 task panicked: {e}"))?
}

pub fn check_sidecar_and_integrity(file_path: &str) -> (bool, Option<ToolSidecar>) {
    let sidecar = load_tool_sidecar(file_path);
    if !is_valid_jar_or_bundle(file_path) {
        let _ = std::fs::remove_file(file_path);
        let _ = std::fs::remove_file(format!("{file_path}.meta.json"));
        return (false, None);
    }
    if let Some(ref sc) = sidecar {
        if let Ok(actual_sha) = compute_file_sha256(file_path) {
            if actual_sha != sc.sha256 {
                tracing::warn!(
                    "SHA-256 mismatch for {file_path} against sidecar; removing file and sidecar"
                );
                warn_io(
                    std::fs::remove_file(file_path),
                    &format!("Removing mismatched tool {file_path}"),
                );
                warn_io(
                    std::fs::remove_file(format!("{file_path}.meta.json")),
                    &format!("Removing stale sidecar {file_path}.meta.json"),
                );
                return (false, None);
            }
        } else {
            return (false, None);
        }
    }
    (true, sidecar)
}

pub fn is_sidecar_within_interval(sidecar: &ToolSidecar, interval_hours: u64) -> bool {
    if interval_hours == 0 {
        return false;
    }
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(&sidecar.fetched_at) {
        let age_hours = (chrono::Utc::now() - parsed.with_timezone(&chrono::Utc)).num_hours();
        age_hours >= 0 && (age_hours as u64) < interval_hours
    } else {
        false
    }
}

fn sanitize_mpp_component(raw: &str) -> String {
    let mut s: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while s.contains("..") {
        s = s.replace("..", "_");
    }
    if s.is_empty() || s == "." {
        "_".to_string()
    } else {
        s
    }
}

pub fn mpp_bundle_path(tools_dir: &str, repo: &str, effective_branch: Option<&str>) -> String {
    let safe_repo = sanitize_mpp_component(repo);
    match effective_branch.map(str::trim) {
        Some(b) if !b.is_empty() && !b.eq_ignore_ascii_case("latest") => {
            let safe_branch = sanitize_mpp_component(b);
            format!("{tools_dir}/patches_{safe_repo}_{safe_branch}.mpp")
        }
        _ => format!("{tools_dir}/patches_{safe_repo}.mpp"),
    }
}

pub fn clean_stale_tools(cfg: &Config) -> Result<()> {
    let tools_dir = Path::new(&cfg.build.tools_dir);
    if !tools_dir.exists() {
        return Ok(());
    }

    let mut referenced_stems: HashSet<String> = HashSet::new();
    for app in cfg.apps.values() {
        if app.enabled && !app.patch_source.is_empty() && app.patch_source != "none" {
            let (repo, source_branch) = cfg
                .patch_sources
                .get(&app.patch_source)
                .map(|p| (p.repo.clone(), p.branch.clone()))
                .unwrap_or_else(|| (app.patch_source.clone(), None));

            if repo.is_empty() {
                continue;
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
                .or(source_branch.as_deref());

            let bundle_path = mpp_bundle_path(&cfg.build.tools_dir, &repo, branch);
            if let Some(stem) = Path::new(&bundle_path).file_stem().and_then(|s| s.to_str()) {
                referenced_stems.insert(stem.to_string());
            }
        }
    }

    for entry in std::fs::read_dir(tools_dir)? {
        let p = entry?.path();
        if !p.is_file() {
            continue;
        }
        let Some(fname) = p.file_name().and_then(|f| f.to_str()) else {
            continue;
        };

        if fname.starts_with("patches_") || fname.starts_with("patches-") {
            let stem = [".mpp.meta.json", ".mpp", ".jar.meta.json", ".jar"]
                .iter()
                .find_map(|ext| fname.strip_suffix(ext));
            let Some(stem) = stem else {
                continue;
            };
            if !referenced_stems.contains(stem) {
                tracing::info!("clean: removing stale tool bundle {}", p.display());
                warn_io(
                    std::fs::remove_file(&p),
                    &format!("Removing stale tool {}", p.display()),
                );
            }
        }
    }

    Ok(())
}

fn patch_line(msg: String) {
    let body = msg.strip_prefix("patches: ").unwrap_or(&msg);
    let (target, status) = body.rsplit_once(' ').unwrap_or((body, ""));
    let (repo, tag) = target.split_once('@').unwrap_or((target, ""));
    let st = match status {
        "failed" => ui::Status::Fail,
        s if s.starts_with("skipped") => ui::Status::Skip,
        _ => ui::Status::Ok,
    };
    ui::item(st, repo, tag, status, None);
}

struct BundleCheckStats {
    api_calls: u32,
    downloaded: bool,
}

async fn ensure_cli_tool(
    cfg: &Config,
    tools_dir: &str,
    client: &Client,
) -> Option<BundleCheckStats> {
    if cfg.cli_repo.is_empty() {
        return None;
    }
    let cli_dest = format!("{tools_dir}/morphe-cli.jar");
    let (valid, sidecar) = check_sidecar_and_integrity_async(&cli_dest).await;
    if valid
        && sidecar
            .as_ref()
            .is_some_and(|s| is_sidecar_within_interval(s, cfg.build.tools_check_interval_hours))
    {
        let tag = sidecar
            .as_ref()
            .map(|s| s.tag.as_str())
            .unwrap_or("unknown");
        patch_line(format!(
            "patches: {}@{} skipped(interval)",
            cfg.cli_repo, tag
        ));
        return Some(BundleCheckStats {
            api_calls: 0,
            downloaded: false,
        });
    }

    let if_none_match = sidecar.as_ref().and_then(|s| s.etag.as_deref());
    let mut downloaded = false;
    match github::get_latest_release_conditional(client, &cfg.cli_repo, None, if_none_match).await {
        Ok(github::ReleaseCheck::NotModified) => {
            let tag = sidecar
                .as_ref()
                .map(|s| s.tag.as_str())
                .unwrap_or("unknown");
            patch_line(format!("patches: {}@{} cached", cfg.cli_repo, tag));
            if let Some(mut sc) = sidecar {
                sc.fetched_at = chrono::Utc::now().to_rfc3339();
                warn_io(
                    save_tool_sidecar_async(&cli_dest, &sc).await,
                    &format!("Saving sidecar for {cli_dest}"),
                );
            }
        }
        Ok(github::ReleaseCheck::Modified { release, etag }) => {
            if let Some(asset) = github::pick_asset(&release, &cfg.cli_pattern) {
                let is_same_tag =
                    valid && sidecar.as_ref().map(|s| &s.tag) == Some(&release.tag_name);
                if is_same_tag {
                    patch_line(format!(
                        "patches: {}@{} cached",
                        cfg.cli_repo, release.tag_name
                    ));
                    if let Some(mut sc) = sidecar {
                        sc.etag = etag;
                        sc.fetched_at = chrono::Utc::now().to_rfc3339();
                        warn_io(
                            save_tool_sidecar_async(&cli_dest, &sc).await,
                            &format!("Saving sidecar for {cli_dest}"),
                        );
                    }
                } else {
                    match download_file_with_client(
                        client,
                        &asset.browser_download_url,
                        &cli_dest,
                        cfg.build.download_retries,
                        None,
                    )
                    .await
                    {
                        Ok(_) if is_valid_jar_or_bundle_async(&cli_dest).await => {
                            if let Ok(sha256) = compute_file_sha256_async(&cli_dest).await {
                                let sc = ToolSidecar {
                                    repo: cfg.cli_repo.clone(),
                                    branch: None,
                                    tag: release.tag_name.clone(),
                                    asset_name: asset.name.clone(),
                                    sha256,
                                    etag,
                                    fetched_at: chrono::Utc::now().to_rfc3339(),
                                };
                                warn_io(
                                    save_tool_sidecar_async(&cli_dest, &sc).await,
                                    &format!("Saving sidecar for {cli_dest}"),
                                );
                                downloaded = true;
                                patch_line(format!(
                                    "patches: {}@{} downloaded",
                                    cfg.cli_repo, release.tag_name
                                ));
                            } else {
                                patch_line(format!(
                                    "patches: {}@{} failed",
                                    cfg.cli_repo, release.tag_name
                                ));
                            }
                        }
                        Ok(_) => {
                            let _ = tokio::fs::remove_file(&cli_dest).await;
                            patch_line(format!(
                                "patches: {}@{} failed",
                                cfg.cli_repo, release.tag_name
                            ));
                        }
                        Err(_) => {
                            patch_line(format!(
                                "patches: {}@{} failed",
                                cfg.cli_repo, release.tag_name
                            ));
                        }
                    }
                }
            } else {
                patch_line(format!(
                    "patches: {}@{} failed",
                    cfg.cli_repo, release.tag_name
                ));
            }
        }
        Err(err @ github::FetchReleaseError::RateLimited { .. }) => {
            ui::warn_once(&err.to_string());
            let tag = sidecar
                .as_ref()
                .map(|s| s.tag.as_str())
                .unwrap_or("unknown");
            patch_line(if valid {
                format!("patches: {}@{} cached", cfg.cli_repo, tag)
            } else {
                format!("patches: {}@unknown failed", cfg.cli_repo)
            });
        }
        Err(_) => {
            let tag = sidecar
                .as_ref()
                .map(|s| s.tag.as_str())
                .unwrap_or("unknown");
            patch_line(if valid {
                format!("patches: {}@{} cached", cfg.cli_repo, tag)
            } else {
                format!("patches: {}@unknown failed", cfg.cli_repo)
            });
        }
    }

    Some(BundleCheckStats {
        api_calls: 1,
        downloaded,
    })
}

async fn ensure_apkeditor_present(cfg: &Config, tools_dir: &str, client: &Client) -> bool {
    let apkeditor_dest = format!("{tools_dir}/APKEditor.jar");
    if is_valid_jar_or_bundle_async(&apkeditor_dest).await {
        return false;
    }
    let url = "https://github.com/REAndroid/APKEditor/releases/download/V1.4.9/APKEditor-1.4.9.jar";
    if download_file_with_client(
        client,
        url,
        &apkeditor_dest,
        cfg.build.download_retries,
        None,
    )
    .await
    .is_ok()
        && is_valid_jar_or_bundle_async(&apkeditor_dest).await
    {
        if let Ok(sha256) = compute_file_sha256_async(&apkeditor_dest).await {
            let sc = ToolSidecar {
                repo: "REAndroid/APKEditor".to_string(),
                branch: None,
                tag: "V1.4.9".to_string(),
                asset_name: "APKEditor-1.4.9.jar".to_string(),
                sha256,
                etag: None,
                fetched_at: chrono::Utc::now().to_rfc3339(),
            };
            warn_io(
                save_tool_sidecar_async(&apkeditor_dest, &sc).await,
                &format!("Saving sidecar for {apkeditor_dest}"),
            );
            return true;
        }
    }
    false
}

async fn ensure_apkeep_present(cfg: &Config, tools_dir: &str, client: &Client) -> Option<bool> {
    let apkeep_filename = if cfg!(windows) {
        "apkeep.exe"
    } else {
        "apkeep"
    };
    let apkeep_dest = format!("{tools_dir}/{apkeep_filename}");
    if is_command_available("apkeep") || tokio::fs::metadata(&apkeep_dest).await.is_ok() {
        return None;
    }
    let apkeep_url = if cfg!(windows) {
        "https://github.com/EFForg/apkeep/releases/download/1.1.0/apkeep-x86_64-pc-windows-msvc.exe"
    } else {
        "https://github.com/EFForg/apkeep/releases/download/1.1.0/apkeep-x86_64-unknown-linux-gnu"
    };
    let ok = download_file_with_client(
        client,
        apkeep_url,
        &apkeep_dest,
        cfg.build.download_retries,
        None,
    )
    .await
    .is_ok();
    if ok {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            warn_io(
                tokio::fs::set_permissions(&apkeep_dest, std::fs::Permissions::from_mode(0o755))
                    .await,
                &format!("Setting executable permissions on {apkeep_dest}"),
            );
        }
    }
    Some(ok)
}

fn collect_repo_branches(
    cfg: &Config,
    targets: Option<&[String]>,
) -> BTreeMap<(String, Option<String>), String> {
    let mut repo_branches: BTreeMap<(String, Option<String>), String> = BTreeMap::new();
    let target_apps: Vec<&crate::config::AppConfig> = match targets {
        Some(tlist) => tlist.iter().filter_map(|id| cfg.apps.get(id)).collect(),
        None => cfg.apps.values().collect(),
    };
    for app in target_apps {
        if !app.enabled || app.patch_source.is_empty() || app.patch_source == "none" {
            continue;
        }
        let (repo, source_branch) = cfg
            .patch_sources
            .get(&app.patch_source)
            .map(|p| (p.repo.clone(), p.branch.clone()))
            .unwrap_or_else(|| (app.patch_source.clone(), None));
        if repo.is_empty() {
            continue;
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
            .or(source_branch.as_deref())
            .filter(|b| !b.eq_ignore_ascii_case("latest"))
            .map(str::to_string);
        repo_branches
            .entry((repo, branch))
            .or_insert_with(|| app.patch_source.clone());
    }
    repo_branches
}

pub async fn ensure_cli_jar_only(cfg: &Config, client: &Client) -> Result<String> {
    let cli_dest = format!("{}/morphe-cli.jar", cfg.build.tools_dir);
    let (valid, _sidecar) = check_sidecar_and_integrity_async(&cli_dest).await;
    if valid {
        return Ok(cli_dest);
    }
    if cfg.cli_repo.is_empty() {
        anyhow::bail!("cli_repo is not configured and morphe-cli.jar is missing");
    }
    let release = github::fetch_release_for_branch(client, &cfg.cli_repo, None)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to fetch CLI release from {}: {e}", cfg.cli_repo))?;
    let (asset_name, download_url) = {
        let asset = github::pick_asset(&release, &cfg.cli_pattern).ok_or_else(|| {
            anyhow::anyhow!(
                "No asset matching '{}' in {} release {}",
                cfg.cli_pattern,
                cfg.cli_repo,
                release.tag_name
            )
        })?;
        (asset.name.clone(), asset.browser_download_url.clone())
    };
    download_file_with_client(
        client,
        &download_url,
        &cli_dest,
        cfg.build.download_retries,
        None,
    )
    .await?;
    if !is_valid_jar_or_bundle_async(&cli_dest).await {
        let _ = tokio::fs::remove_file(&cli_dest).await;
        anyhow::bail!("Downloaded morphe-cli.jar failed ZIP integrity check");
    }
    let sha256 = compute_file_sha256_async(&cli_dest).await?;
    let sc = ToolSidecar {
        repo: cfg.cli_repo.clone(),
        branch: None,
        tag: release.tag_name,
        asset_name,
        sha256,
        etag: None,
        fetched_at: chrono::Utc::now().to_rfc3339(),
    };
    warn_io(
        save_tool_sidecar_async(&cli_dest, &sc).await,
        &format!("Saving sidecar for {cli_dest}"),
    );
    Ok(cli_dest)
}

pub async fn ensure_selective_patch_bundle(
    cfg: &Config,
    client: &Client,
    repo: &str,
    effective_branch: Option<&str>,
    release: &github::GhRelease,
    asset: &github::GhAsset,
) -> Result<String> {
    let dest = mpp_bundle_path(&cfg.build.tools_dir, repo, effective_branch);
    let (valid, sidecar) = check_sidecar_and_integrity_async(&dest).await;
    if valid && sidecar.as_ref().is_some_and(|s| s.tag == release.tag_name) {
        return Ok(dest);
    }
    if let Err(e) = download_file_with_client(
        client,
        &asset.browser_download_url,
        &dest,
        cfg.build.download_retries,
        None,
    )
    .await
    {
        let _ = tokio::fs::remove_file(&dest).await;
        let _ = tokio::fs::remove_file(format!("{dest}.meta.json")).await;
        return Err(e);
    }
    if !is_valid_jar_or_bundle_async(&dest).await {
        let _ = tokio::fs::remove_file(&dest).await;
        let _ = tokio::fs::remove_file(format!("{dest}.meta.json")).await;
        anyhow::bail!("Downloaded patch bundle {dest} failed ZIP integrity check");
    }
    let sha256 = compute_file_sha256_async(&dest).await?;
    let sc = ToolSidecar {
        repo: repo.to_string(),
        branch: effective_branch.map(str::to_string),
        tag: release.tag_name.clone(),
        asset_name: asset.name.clone(),
        sha256,
        etag: None,
        fetched_at: chrono::Utc::now().to_rfc3339(),
    };
    save_tool_sidecar_async(&dest, &sc).await?;
    Ok(dest)
}

struct PatchBundleTarget<'a> {
    repo: &'a str,
    branch: Option<&'a str>,
    source_alias: &'a str,
    dest: &'a str,
}

async fn download_and_store_patch_bundle(
    cfg: &Config,
    client: &Client,
    target: &PatchBundleTarget<'_>,
    tag_name: &str,
    asset: &github::GhAsset,
    etag: Option<String>,
) -> (Result<String, String>, bool) {
    match download_file_with_client(
        client,
        &asset.browser_download_url,
        target.dest,
        cfg.build.download_retries,
        None,
    )
    .await
    {
        Ok(_) if is_valid_jar_or_bundle_async(target.dest).await => {
            match compute_file_sha256_async(target.dest).await {
                Ok(sha256) => {
                    let sc = ToolSidecar {
                        repo: target.repo.to_string(),
                        branch: target.branch.map(str::to_string),
                        tag: tag_name.to_string(),
                        asset_name: asset.name.clone(),
                        sha256,
                        etag,
                        fetched_at: chrono::Utc::now().to_rfc3339(),
                    };
                    warn_io(
                        save_tool_sidecar_async(target.dest, &sc).await,
                        &format!("Saving sidecar for {}", target.dest),
                    );
                    patch_line(format!("patches: {}@{tag_name} downloaded", target.repo));
                    (Ok(target.dest.to_string()), true)
                }
                Err(e) => {
                    let _ = tokio::fs::remove_file(target.dest).await;
                    patch_line(format!("patches: {}@{tag_name} failed", target.repo));
                    (Err(format!("sha256 calculation failed: {e}")), false)
                }
            }
        }
        Ok(_) => {
            let _ = tokio::fs::remove_file(target.dest).await;
            patch_line(format!("patches: {}@{tag_name} failed", target.repo));
            (
                Err("Downloaded file is not a valid JAR/bundle".to_string()),
                false,
            )
        }
        Err(e) => {
            patch_line(format!("patches: {}@{tag_name} failed", target.repo));
            (Err(format!("Download failed: {e}")), false)
        }
    }
}

fn fallback_cached_bundle(
    target: &PatchBundleTarget<'_>,
    sidecar: Option<&ToolSidecar>,
    valid: bool,
    err_msg: String,
) -> Result<String, String> {
    if valid {
        let tag = sidecar.map(|s| s.tag.as_str()).unwrap_or("unknown");
        patch_line(format!("patches: {}@{tag} cached", target.repo));
        Ok(target.dest.to_string())
    } else {
        patch_line(format!("patches: {}@unknown failed", target.repo));
        Err(err_msg)
    }
}

async fn handle_modified_patch_release(
    cfg: &Config,
    client: &Client,
    target: &PatchBundleTarget<'_>,
    valid: bool,
    sidecar: Option<ToolSidecar>,
    release: github::GhRelease,
    etag: Option<String>,
) -> (Result<String, String>, bool) {
    let pattern = cfg
        .patch_sources
        .get(target.source_alias)
        .map(|p| p.asset_pattern.as_str())
        .unwrap_or("*.mpp");
    let Some(asset) = github::pick_asset(&release, pattern) else {
        patch_line(format!(
            "patches: {}@{} failed",
            target.repo, release.tag_name
        ));
        return (
            Err(format!(
                "No asset matching pattern '{pattern}' found in release"
            )),
            false,
        );
    };

    if valid && sidecar.as_ref().map(|s| &s.tag) == Some(&release.tag_name) {
        patch_line(format!(
            "patches: {}@{} cached",
            target.repo, release.tag_name
        ));
        if let Some(mut sc) = sidecar {
            sc.etag = etag;
            sc.fetched_at = chrono::Utc::now().to_rfc3339();
            warn_io(
                save_tool_sidecar_async(target.dest, &sc).await,
                &format!("Saving sidecar for {}", target.dest),
            );
        }
        return (Ok(target.dest.to_string()), false);
    }

    download_and_store_patch_bundle(cfg, client, target, &release.tag_name, asset, etag).await
}

async fn ensure_patch_bundle(
    cfg: &Config,
    tools_dir: &str,
    repo: &str,
    branch: Option<&str>,
    source_alias: &str,
    client: &Client,
) -> (Result<String, String>, BundleCheckStats) {
    let dest = mpp_bundle_path(tools_dir, repo, branch);
    let target = PatchBundleTarget {
        repo,
        branch,
        source_alias,
        dest: &dest,
    };

    let (valid, sidecar) = check_sidecar_and_integrity_async(&dest).await;
    if valid
        && sidecar
            .as_ref()
            .is_some_and(|s| is_sidecar_within_interval(s, cfg.build.tools_check_interval_hours))
    {
        let tag = sidecar
            .as_ref()
            .map(|s| s.tag.as_str())
            .unwrap_or("unknown");
        patch_line(format!("patches: {repo}@{tag} skipped(interval)"));
        return (
            Ok(dest),
            BundleCheckStats {
                api_calls: 0,
                downloaded: false,
            },
        );
    }

    let if_none_match = sidecar.as_ref().and_then(|s| s.etag.as_deref());
    let rel_check =
        github::get_latest_release_conditional(client, repo, branch, if_none_match).await;
    let mut downloaded = false;
    let res = match rel_check {
        Ok(github::ReleaseCheck::NotModified) => {
            let tag = sidecar
                .as_ref()
                .map(|s| s.tag.as_str())
                .unwrap_or("unknown");
            patch_line(format!("patches: {repo}@{tag} cached"));
            if let Some(mut sc) = sidecar {
                sc.fetched_at = chrono::Utc::now().to_rfc3339();
                warn_io(
                    save_tool_sidecar_async(&dest, &sc).await,
                    &format!("Saving sidecar for {dest}"),
                );
            }
            Ok(dest)
        }
        Ok(github::ReleaseCheck::Modified { release, etag }) => {
            let (r, dl) =
                handle_modified_patch_release(cfg, client, &target, valid, sidecar, release, etag)
                    .await;
            downloaded = dl;
            r
        }
        Err(err @ github::FetchReleaseError::RateLimited { .. }) => {
            ui::warn_once(&err.to_string());
            fallback_cached_bundle(
                &target,
                sidecar.as_ref(),
                valid,
                "Rate limited and no valid cached bundle".to_string(),
            )
        }
        Err(e) => fallback_cached_bundle(
            &target,
            sidecar.as_ref(),
            valid,
            format!("GitHub release error: {e}"),
        ),
    };

    (
        res,
        BundleCheckStats {
            api_calls: 1,
            downloaded,
        },
    )
}

pub async fn download_tools(
    cfg: &Config,
    targets: Option<&[String]>,
    client: &Client,
) -> Result<DownloadToolsSummary> {
    let tools_dir = &cfg.build.tools_dir;
    let mut total_needed = 0usize;
    let mut total_downloaded = 0usize;
    let mut api_calls = 0u32;
    let mut tools_changed = false;
    let mut patch_results: BTreeMap<String, Result<String, String>> = BTreeMap::new();

    if let Some(stats) = ensure_cli_tool(cfg, tools_dir, client).await {
        total_needed += 1;
        api_calls += stats.api_calls;
        if stats.downloaded {
            total_downloaded += 1;
            tools_changed = true;
        }
    }

    if !cfg.cli_repo.is_empty() {
        total_needed += 1;
        if ensure_apkeditor_present(cfg, tools_dir, client).await {
            total_downloaded += 1;
            tools_changed = true;
        }
    }

    if let Some(downloaded_apkeep) = ensure_apkeep_present(cfg, tools_dir, client).await {
        total_needed += 1;
        if downloaded_apkeep {
            total_downloaded += 1;
            tools_changed = true;
        }
    }

    for ((repo, branch), source_alias) in collect_repo_branches(cfg, targets) {
        total_needed += 1;
        let (res, stats) = ensure_patch_bundle(
            cfg,
            tools_dir,
            &repo,
            branch.as_deref(),
            &source_alias,
            client,
        )
        .await;
        api_calls += stats.api_calls;
        if stats.downloaded {
            total_downloaded += 1;
            tools_changed = true;
        }
        let cache_key =
            crate::utils::cache::patch_source_cache_key(&source_alias, branch.as_deref());
        patch_results.insert(cache_key, res);
    }

    ui::item(
        ui::Status::Info,
        "tools",
        "",
        &format!("{total_needed} needed, {total_downloaded} downloaded, {api_calls} api calls"),
        None,
    );

    Ok(DownloadToolsSummary {
        tools_changed,
        patch_results,
    })
}

pub fn is_valid_jar_or_bundle<P: AsRef<Path>>(path: P) -> bool {
    let p = path.as_ref();
    if !p.is_file() {
        return false;
    }
    let metadata = match std::fs::metadata(p) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if metadata.len() < 1024 {
        return false;
    }
    let file = match std::fs::File::open(p) {
        Ok(f) => f,
        Err(_) => return false,
    };
    ::zip::ZipArchive::new(file).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn make_valid_zip_bytes(marker: &[u8]) -> Vec<u8> {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut cursor);
            let opts =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            z.start_file("META-INF/MANIFEST.MF", opts).unwrap();
            z.write_all(b"Manifest-Version: 1.0\r\n").unwrap();
            z.start_file("patches/pad.bin", opts).unwrap();
            let mut payload = vec![0x42; 1100];
            let copy_len = marker.len().min(payload.len());
            payload[..copy_len].copy_from_slice(&marker[..copy_len]);
            z.write_all(&payload).unwrap();
            z.finish().unwrap();
        }
        cursor.into_inner()
    }

    async fn spawn_binary_server(
        routes: HashMap<String, Vec<u8>>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let routes = Arc::new(routes);

        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let routes = Arc::clone(&routes);
                let seen = Arc::clone(&seen_clone);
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
                    seen.lock().unwrap().push(path.to_string());
                    if let Some(body) = routes.get(path) {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes()).await;
                        let _ = stream.write_all(body).await;
                    } else {
                        let body = b"not found";
                        let hdr = format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes()).await;
                        let _ = stream.write_all(body).await;
                    }
                });
            }
        });
        (format!("http://{addr}"), seen)
    }

    #[test]
    fn mpp_bundle_path_isolates_repo_and_branch_without_collisions() {
        let stable = mpp_bundle_path("tools", "anddea/revanced-patches", None);
        let empty = mpp_bundle_path("tools", "anddea/revanced-patches", Some(""));
        let latest = mpp_bundle_path("tools", "anddea/revanced-patches", Some("Latest"));
        let dev = mpp_bundle_path("tools", "anddea/revanced-patches", Some("dev"));
        let xlite = mpp_bundle_path("tools", "crimera/piko", Some("x-lite"));
        let slash = mpp_bundle_path("tools", "org/repo", Some("release/1.x"));

        assert_eq!(stable, "tools/patches_anddea_revanced-patches.mpp");
        assert_eq!(empty, stable);
        assert_eq!(latest, stable);
        assert_eq!(dev, "tools/patches_anddea_revanced-patches_dev.mpp");
        assert_ne!(stable, dev);
        assert_eq!(xlite, "tools/patches_crimera_piko_x-lite.mpp");
        assert_eq!(slash, "tools/patches_org_repo_release_1.x.mpp");

        let traversal = mpp_bundle_path("tools", r"..\evil:repo", None);
        let fname = traversal.strip_prefix("tools/").unwrap();
        assert!(!fname.contains(".."), "unexpected '..' in {traversal}");
        assert!(!fname.contains('\\'), "unexpected '\\' in {traversal}");
        assert!(!fname.contains(':'), "unexpected ':' in {traversal}");
        assert!(!fname.contains('/'), "unexpected '/' in {traversal}");
        assert_eq!(traversal, "tools/patches___evil_repo.mpp");
    }

    #[tokio::test]
    async fn ensure_selective_patch_bundle_downloads_caches_and_rejects_corrupt_zip() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.build.tools_dir = dir.path().to_string_lossy().to_string();
        cfg.build.download_retries = 1;

        let valid_v1 = make_valid_zip_bytes(b"v1-payload");
        let valid_v2 = make_valid_zip_bytes(b"v2-payload");
        let (base_url, seen) = spawn_binary_server(HashMap::from([
            ("/v1.mpp".to_string(), valid_v1),
            ("/v2.mpp".to_string(), valid_v2),
            ("/corrupt.mpp".to_string(), b"not-a-zip".to_vec()),
        ]))
        .await;
        let client = Client::new();

        let rel_v1 = github::GhRelease {
            tag_name: "v1.0.0".into(),
            target_commitish: "dev".into(),
            prerelease: true,
            assets: Vec::new(),
        };
        let asset_v1 = github::GhAsset {
            name: "patches-1.0.0.mpp".into(),
            browser_download_url: format!("{base_url}/v1.mpp"),
        };

        let dest = ensure_selective_patch_bundle(
            &cfg,
            &client,
            "anddea/revanced-patches",
            Some("dev"),
            &rel_v1,
            &asset_v1,
        )
        .await
        .unwrap();
        assert!(Path::new(&dest).exists());
        assert_eq!(load_tool_sidecar(&dest).unwrap().tag, "v1.0.0");
        assert_eq!(seen.lock().unwrap().len(), 1);

        let dest_cached = ensure_selective_patch_bundle(
            &cfg,
            &client,
            "anddea/revanced-patches",
            Some("dev"),
            &rel_v1,
            &asset_v1,
        )
        .await
        .unwrap();
        assert_eq!(dest_cached, dest);
        assert_eq!(seen.lock().unwrap().len(), 1);

        let rel_bad = github::GhRelease {
            tag_name: "v1.0.1".into(),
            target_commitish: "dev".into(),
            prerelease: true,
            assets: Vec::new(),
        };
        let asset_bad = github::GhAsset {
            name: "patches-1.0.1.mpp".into(),
            browser_download_url: format!("{base_url}/corrupt.mpp"),
        };
        let err = ensure_selective_patch_bundle(
            &cfg,
            &client,
            "anddea/revanced-patches",
            Some("dev"),
            &rel_bad,
            &asset_bad,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("ZIP integrity"));
        assert!(!Path::new(&dest).exists());
        assert!(!Path::new(&format!("{dest}.meta.json")).exists());
    }

    #[tokio::test]
    async fn ensure_cli_jar_only_accepts_valid_local_jar_and_errors_when_unconfigured() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::load_config("./config").unwrap();
        cfg.build.tools_dir = dir.path().to_string_lossy().to_string();
        cfg.cli_repo = String::new();
        let client = Client::new();

        let err = ensure_cli_jar_only(&cfg, &client).await.unwrap_err();
        assert!(err.to_string().contains("cli_repo is not configured"));

        let jar_path = dir.path().join("morphe-cli.jar");
        std::fs::write(&jar_path, make_valid_zip_bytes(b"cli")).unwrap();
        let ok_path = ensure_cli_jar_only(&cfg, &client).await.unwrap();
        assert_eq!(ok_path, format!("{}/morphe-cli.jar", cfg.build.tools_dir));
    }
}
