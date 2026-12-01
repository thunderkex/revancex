pub mod apkcombo;
pub mod apkeep;
pub mod apkfab;
pub mod apkmirror;
pub mod apkpure;
pub mod aptoide;
pub mod archive;
pub mod breaker;
pub mod codeberg;
pub mod common;
pub mod github;
pub mod gitlab;
pub mod uptodown;

use crate::config::{AppConfig, Config};
use anyhow::Result;
use reqwest::Client;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone)]
pub struct SourceCtx<'a> {
    pub client: &'a Client,
    pub no_redirect_client: Option<&'a Client>,
    pub cfg: &'a Config,
    pub fetcher: Option<&'a crate::net::Fetcher>,
    pub breaker_registry: Arc<breaker::BreakerRegistry>,
    pub app_id: Option<String>,
}

impl<'a> SourceCtx<'a> {
    pub fn new(client: &'a Client, cfg: &'a Config) -> Self {
        Self {
            client,
            no_redirect_client: None,
            cfg,
            fetcher: None,
            breaker_registry: Arc::new(breaker::BreakerRegistry::new(&cfg.circuit_breakers)),
            app_id: None,
        }
    }

    pub fn can_try(
        &self,
        source_name: &str,
    ) -> Result<breaker::BreakerState, (breaker::BreakerState, String)> {
        let app = self.app_id.as_deref().unwrap_or("unknown");
        self.breaker_registry.can_try(source_name, app)
    }

    pub fn record_success(&self, source_name: &str) {
        self.breaker_registry.record_success(source_name);
    }

    pub fn record_failure(&self, source_name: &str, block_kind: &breaker::BlockKind) {
        let app = self.app_id.as_deref().unwrap_or("unknown");
        self.breaker_registry
            .record_failure(source_name, app, block_kind);
    }

    pub async fn get_html(&self, url: &str) -> (String, reqwest::header::HeaderMap) {
        if let Some(fetcher) = self.fetcher {
            match fetcher.get(url).await {
                Ok(body) => {
                    return (body, reqwest::header::HeaderMap::new());
                }
                Err(crate::net::FetchError::Blocked { .. }) => {
                    return (String::new(), reqwest::header::HeaderMap::new());
                }
                Err(crate::net::FetchError::Http { status, .. })
                    if status == reqwest::StatusCode::FORBIDDEN =>
                {
                    return (String::new(), reqwest::header::HeaderMap::new());
                }
                Err(crate::net::FetchError::Http { status, .. }) => {
                    tracing::info!(
                        "fetcher: non-challenge HTTP {} for {} — falling back to direct",
                        status,
                        url
                    );
                }
                Err(e) => {
                    tracing::debug!("fetcher get failed for {url}: {e} — falling back to direct");
                }
            }
        }
        match self
            .client
            .get(url)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
        {
            Ok(resp) => {
                let headers = resp.headers().clone();
                let status = resp.status();
                if status == reqwest::StatusCode::FORBIDDEN {
                    return (String::new(), headers);
                }
                let body = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    tracing::info!(
                        "direct GET {} returned {} ({} bytes)",
                        url,
                        status,
                        body.len()
                    );
                }
                (body, headers)
            }
            Err(e) => {
                tracing::warn!("direct GET failed for {url}: {e}");
                (String::new(), reqwest::header::HeaderMap::new())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileKind {
    Apk,
    Xapk,
    Apkm,
    Apks,
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub url: String,
    pub file_kind: FileKind,
    pub version_found: Option<String>,
    pub arch: String,
    pub trace: Vec<String>,
    pub upstream_repo: Option<String>,
    pub upstream_tag: Option<String>,
    pub asset_name: Option<String>,
}

impl Resolved {
    pub fn simple(
        url: impl Into<String>,
        version_found: impl Into<Option<String>>,
        arch: impl Into<String>,
    ) -> Self {
        Self {
            url: url.into(),
            file_kind: FileKind::Apk,
            version_found: version_found.into(),
            arch: arch.into(),
            trace: Vec::new(),
            upstream_repo: None,
            upstream_tag: None,
            asset_name: None,
        }
    }
}

pub trait ApkSource: Send + Sync {
    fn name(&self) -> &'static str;
    fn resolve<'a>(
        &'a self,
        ctx: &'a SourceCtx<'a>,
        app: &'a AppConfig,
        version: Option<&'a str>,
        arch: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<Resolved>>> + Send + 'a>>;

    fn fetch<'a>(
        &'a self,
        ctx: &'a SourceCtx<'a>,
        resolved: &'a Resolved,
        dest: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<PathBuf>> + Send + 'a>>;
}

pub async fn default_fetch(
    ctx: &SourceCtx<'_>,
    resolved: &Resolved,
    dest: &str,
) -> Result<PathBuf> {
    use crate::sources::common::{download_and_extract_if_bundle, is_turnstile_blocked};

    let referer = resolved
        .trace
        .last()
        .map(|s| s.as_str())
        .or(Some("https://apkpure.com/"));

    download_and_extract_if_bundle(ctx.client, &resolved.url, dest, referer).await?;

    if let Ok(meta) = tokio::fs::metadata(dest).await {
        if meta.len() < 1_000_000 {
            if let Ok(snippet) = tokio::fs::read_to_string(dest).await {
                let status = 200u16;
                let empty = reqwest::header::HeaderMap::new();
                if is_turnstile_blocked(status, &empty, &snippet) {
                    let _ = tokio::fs::remove_file(dest).await;
                    anyhow::bail!("Cloudflare challenge page saved as APK file — bypass needed");
                }
            }
        }
    }

    Ok(PathBuf::from(dest))
}

pub const DEFAULT_SOURCE_ORDER: &[&str] = &[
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

pub fn source_order<'a>(
    registry: &'a [Box<dyn ApkSource>],
    app: &AppConfig,
    cfg: &Config,
) -> Vec<&'a dyn ApkSource> {
    let cfg_order: Vec<&str> = if cfg.apk_source_order.is_empty() {
        DEFAULT_SOURCE_ORDER.to_vec()
    } else {
        cfg.apk_source_order.iter().map(|s| s.as_str()).collect()
    };

    let priority: Vec<&str> = if app.strict_sources {
        app.source_priority.iter().map(|s| s.as_str()).collect()
    } else if app.source_priority.is_empty() {
        cfg_order
    } else {
        let mut list: Vec<&str> = app.source_priority.iter().map(|s| s.as_str()).collect();
        for &s in &cfg_order {
            if !list.contains(&s) {
                list.push(s);
            }
        }
        list
    };

    let mut ordered: Vec<&dyn ApkSource> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for name in &priority {
        if seen.insert(*name) {
            let is_unconfigured = match *name {
                "github" | "gitlab" | "codeberg" => !app.sources.contains_key(*name),
                "apkeep" => {
                    !app.sources.contains_key("apkeep") && !cfg.apk_sources.contains_key("apkeep")
                }
                _ => false,
            };
            if is_unconfigured {
                continue;
            }

            if let Some(src) = registry.iter().find(|s| s.name() == *name) {
                ordered.push(src.as_ref());
            }
        }
    }
    ordered
}

pub fn default_registry() -> Vec<Box<dyn ApkSource>> {
    vec![
        Box::new(apkeep::ApkeepSource),
        Box::new(apkmirror::ApkmirrorSource),
        Box::new(uptodown::UptodownSource),
        Box::new(apkpure::ApkpureSource),
        Box::new(aptoide::AptoideSource),
        Box::new(archive::ArchiveSource),
        Box::new(github::GithubSource),
        Box::new(codeberg::CodebergSource),
        Box::new(gitlab::GitlabSource),
        Box::new(apkcombo::ApkcomboSource),
        Box::new(apkfab::ApkfabSource),
    ]
}
