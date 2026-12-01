#[cfg(test)]
use anyhow::Context;
use anyhow::Result;
use reqwest::{Client, StatusCode};
use serde::Deserialize;

const GITHUB_API_BASE: &str = "https://api.github.com";

#[derive(Debug, Deserialize, Clone)]
pub struct GhRelease {
    pub tag_name: String,
    #[serde(default)]
    pub target_commitish: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct GhAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug)]
pub enum ReleaseCheck {
    NotModified,
    Modified {
        release: GhRelease,
        etag: Option<String>,
    },
}

#[derive(Debug)]
pub enum FetchReleaseError {
    RateLimited {
        repo: String,
        detail: String,
    },
    NotFound {
        repo: String,
        detail: String,
    },
    BranchNotFound {
        repo: String,
        branch: String,
        detail: String,
    },
    Unauthorized {
        repo: String,
        detail: String,
    },
    Forbidden {
        repo: String,
        detail: String,
    },
    Unprocessable {
        repo: String,
        detail: String,
    },
    Other(anyhow::Error),
}

impl std::fmt::Display for FetchReleaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchReleaseError::RateLimited { repo, detail } => write!(
                f,
                "GitHub API rate limit exceeded for {repo} ({detail}). Set GITHUB_TOKEN to increase the limit."
            ),
            FetchReleaseError::NotFound { repo, detail } => {
                write!(f, "GitHub resource not found for {repo} ({detail})")
            }
            FetchReleaseError::BranchNotFound {
                repo,
                branch,
                detail,
            } => write!(
                f,
                "No GitHub release matching branch '{branch}' found for {repo} ({detail})"
            ),
            FetchReleaseError::Unauthorized { repo, detail } => write!(
                f,
                "GitHub authentication failed for {repo} ({detail}) — if external private repo, provide PAT"
            ),
            FetchReleaseError::Forbidden { repo, detail } => {
                write!(f, "GitHub access forbidden for {repo} ({detail})")
            }
            FetchReleaseError::Unprocessable { repo, detail } => {
                write!(f, "GitHub request unprocessable for {repo} ({detail})")
            }
            FetchReleaseError::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for FetchReleaseError {}

fn github_token() -> Option<String> {
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn encode_uri_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn encode_ref_path(s: &str) -> String {
    s.split('/')
        .map(encode_uri_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn github_api_get(
    client: &Client,
    url: &str,
    if_none_match: Option<&str>,
) -> reqwest::RequestBuilder {
    let mut req = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(token) = github_token() {
        req = req.bearer_auth(token);
    }
    if let Some(etag) = if_none_match {
        req = req.header("If-None-Match", etag);
    }
    req
}

fn summarize_error_body(body: &str) -> String {
    let extracted = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .and_then(|m| m.as_str())
                .map(str::to_string)
        });
    let raw = extracted.unwrap_or_else(|| body.to_string());
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((idx, _)) = single_line.char_indices().nth(200) {
        format!("{}...", &single_line[..idx])
    } else {
        single_line
    }
}

fn format_http_detail(
    status: StatusCode,
    url: &str,
    body: &str,
    retry_after: Option<&str>,
) -> String {
    let msg = summarize_error_body(body);
    let mut detail = format!("HTTP {} on GET {url}", status.as_u16());
    if !msg.is_empty() {
        detail.push_str(": ");
        detail.push_str(&msg);
    }
    if let Some(ra) = retry_after {
        detail.push_str(&format!(" [retry-after={ra}]"));
    }
    detail
}

fn is_secondary_rate_limit(retry_after: Option<&str>, body: &str) -> bool {
    if retry_after.is_some() {
        return true;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("rate limit") || lower.contains("abuse detection")
}

async fn send_github_json<T: serde::de::DeserializeOwned>(
    client: &Client,
    url: &str,
    repo: &str,
    if_none_match: Option<&str>,
) -> std::result::Result<Option<(T, Option<String>)>, FetchReleaseError> {
    let resp = github_api_get(client, url, if_none_match)
        .send()
        .await
        .map_err(|e| FetchReleaseError::Other(anyhow::anyhow!("GET {url}: {e}")))?;

    let status = resp.status();
    tracing::debug!("GitHub API GET {url} -> {}", status.as_u16());
    if status == StatusCode::NOT_MODIFIED {
        return Ok(None);
    }

    let remaining = resp
        .headers()
        .get("X-RateLimit-Remaining")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let retry_after = resp
        .headers()
        .get("Retry-After")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let new_etag = resp
        .headers()
        .get("ETag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let detail = format_http_detail(status, url, &body, retry_after.as_deref());
        return Err(match status {
            StatusCode::NOT_FOUND => FetchReleaseError::NotFound {
                repo: repo.to_string(),
                detail,
            },
            StatusCode::UNAUTHORIZED => FetchReleaseError::Unauthorized {
                repo: repo.to_string(),
                detail,
            },
            StatusCode::TOO_MANY_REQUESTS => FetchReleaseError::RateLimited {
                repo: repo.to_string(),
                detail,
            },
            StatusCode::FORBIDDEN
                if remaining.as_deref() == Some("0")
                    || is_secondary_rate_limit(retry_after.as_deref(), &body) =>
            {
                FetchReleaseError::RateLimited {
                    repo: repo.to_string(),
                    detail,
                }
            }
            StatusCode::FORBIDDEN => FetchReleaseError::Forbidden {
                repo: repo.to_string(),
                detail,
            },
            StatusCode::UNPROCESSABLE_ENTITY => FetchReleaseError::Unprocessable {
                repo: repo.to_string(),
                detail,
            },
            _ => {
                FetchReleaseError::Other(anyhow::anyhow!("GitHub API error for {repo} ({detail})"))
            }
        });
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| FetchReleaseError::Other(anyhow::anyhow!("Reading body from {url}: {e}")))?;
    let parsed = serde_json::from_slice::<T>(&bytes).map_err(|e| {
        let preview = summarize_error_body(&String::from_utf8_lossy(&bytes));
        FetchReleaseError::Other(anyhow::anyhow!(
            "Invalid JSON from {url} for {repo}: {e} (body: {preview})"
        ))
    })?;

    Ok(Some((parsed, new_etag)))
}

enum ReleaseTargetSelector<'a> {
    LatestStable,
    Dev,
    PinnedTag(&'a str),
    NamedBranch(&'a str),
}

fn classify_branch_selector(branch: Option<&str>) -> ReleaseTargetSelector<'_> {
    let Some(raw) = branch.map(str::trim).filter(|s| !s.is_empty()) else {
        return ReleaseTargetSelector::LatestStable;
    };
    if raw.eq_ignore_ascii_case("latest") {
        return ReleaseTargetSelector::LatestStable;
    }
    if raw.eq_ignore_ascii_case("dev") {
        return ReleaseTargetSelector::Dev;
    }
    let tail = raw.strip_prefix(['v', 'V']).unwrap_or(raw);
    if tail.chars().next().is_some_and(|c| c.is_ascii_digit()) && tail.contains('.') {
        return ReleaseTargetSelector::PinnedTag(raw);
    }
    ReleaseTargetSelector::NamedBranch(raw)
}

async fn fetch_single_release_or_304(
    client: &Client,
    url: &str,
    repo: &str,
    if_none_match: Option<&str>,
) -> std::result::Result<ReleaseCheck, FetchReleaseError> {
    match send_github_json::<GhRelease>(client, url, repo, if_none_match).await? {
        None => Ok(ReleaseCheck::NotModified),
        Some((release, etag)) => Ok(ReleaseCheck::Modified { release, etag }),
    }
}

pub(crate) async fn fetch_release_for_branch_conditional_with_base(
    client: &Client,
    api_base: &str,
    repo: &str,
    branch: Option<&str>,
    if_none_match: Option<&str>,
) -> std::result::Result<ReleaseCheck, FetchReleaseError> {
    let api_base = api_base.trim_end_matches('/');
    match classify_branch_selector(branch) {
        ReleaseTargetSelector::LatestStable => {
            let url = format!("{api_base}/repos/{repo}/releases/latest");
            fetch_single_release_or_304(client, &url, repo, if_none_match).await
        }
        ReleaseTargetSelector::PinnedTag(tag) => {
            let enc = encode_ref_path(tag);
            let url = format!("{api_base}/repos/{repo}/releases/tags/{enc}");
            match fetch_single_release_or_304(client, &url, repo, if_none_match).await {
                Err(FetchReleaseError::NotFound { .. }) if !tag.starts_with(['v', 'V']) => {
                    let v_enc = encode_ref_path(&format!("v{tag}"));
                    let v_url = format!("{api_base}/repos/{repo}/releases/tags/{v_enc}");
                    fetch_single_release_or_304(client, &v_url, repo, if_none_match).await
                }
                other => other,
            }
        }
        ReleaseTargetSelector::Dev => {
            let url = format!("{api_base}/repos/{repo}/releases?per_page=15");
            let Some((releases, etag)) =
                send_github_json::<Vec<GhRelease>>(client, &url, repo, if_none_match).await?
            else {
                return Ok(ReleaseCheck::NotModified);
            };
            let rel = releases.into_iter().find(|r| {
                r.target_commitish.eq_ignore_ascii_case("dev")
                    || r.tag_name.to_ascii_lowercase().contains("dev")
                    || r.prerelease
            });
            match rel {
                Some(release) => Ok(ReleaseCheck::Modified { release, etag }),
                None => Err(FetchReleaseError::BranchNotFound {
                    repo: repo.to_string(),
                    branch: "dev".to_string(),
                    detail: format!("no matching dev/prerelease entry returned from {url}"),
                }),
            }
        }
        ReleaseTargetSelector::NamedBranch(named) => {
            let url = format!("{api_base}/repos/{repo}/releases?per_page=30");
            let Some((releases, etag)) =
                send_github_json::<Vec<GhRelease>>(client, &url, repo, if_none_match).await?
            else {
                return Ok(ReleaseCheck::NotModified);
            };
            let named_lower = named.to_ascii_lowercase();
            let rel = releases.into_iter().find(|r| {
                r.target_commitish.eq_ignore_ascii_case(named)
                    || r.tag_name.to_ascii_lowercase().contains(&named_lower)
            });
            match rel {
                Some(release) => Ok(ReleaseCheck::Modified { release, etag }),
                None => Err(FetchReleaseError::BranchNotFound {
                    repo: repo.to_string(),
                    branch: named.to_string(),
                    detail: format!("no release matching branch '{named}' returned from {url}"),
                }),
            }
        }
    }
}

pub async fn fetch_release_for_branch(
    client: &Client,
    repo: &str,
    branch: Option<&str>,
) -> std::result::Result<GhRelease, FetchReleaseError> {
    match fetch_release_for_branch_conditional_with_base(
        client,
        GITHUB_API_BASE,
        repo,
        branch,
        None,
    )
    .await?
    {
        ReleaseCheck::Modified { release, .. } => Ok(release),
        ReleaseCheck::NotModified => Err(FetchReleaseError::Other(anyhow::anyhow!(
            "Unexpected 304 without If-None-Match for {repo}"
        ))),
    }
}

pub async fn get_latest_release_conditional(
    client: &Client,
    repo: &str,
    branch: Option<&str>,
    if_none_match: Option<&str>,
) -> std::result::Result<ReleaseCheck, FetchReleaseError> {
    fetch_release_for_branch_conditional_with_base(
        client,
        GITHUB_API_BASE,
        repo,
        branch,
        if_none_match,
    )
    .await
}

pub async fn get_release_by_tag(
    client: &Client,
    repo: &str,
    tag: &str,
) -> std::result::Result<GhRelease, FetchReleaseError> {
    let enc_tag = encode_ref_path(tag);
    let url = format!("{GITHUB_API_BASE}/repos/{repo}/releases/tags/{enc_tag}");
    let (rel, _) = send_github_json::<GhRelease>(client, &url, repo, None)
        .await?
        .ok_or_else(|| {
            FetchReleaseError::Other(anyhow::anyhow!(
                "Unexpected 304 without If-None-Match for {repo}"
            ))
        })?;
    Ok(rel)
}

pub async fn get_latest_release(
    client: &Client,
    repo: &str,
    branch: Option<&str>,
) -> Result<GhRelease> {
    fetch_release_for_branch(client, repo, branch)
        .await
        .map_err(anyhow::Error::new)
}

const BLOCKED_ASSET_SUFFIXES: &[&str] = &[
    ".asc", ".json", ".sig", ".sha256", ".sha512", ".minisig", ".txt", ".md5", ".pem", ".pub",
];

fn is_blocked_metadata_asset(name: &str, pattern: &str) -> bool {
    let name_lower = name.to_ascii_lowercase();
    let pat_lower = pattern.trim().to_ascii_lowercase();
    BLOCKED_ASSET_SUFFIXES
        .iter()
        .any(|sfx| name_lower.ends_with(sfx) && !pat_lower.ends_with(sfx))
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    if !pattern.contains('*') {
        return text == pattern;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let first = parts[0];
    if !text.starts_with(first) {
        return false;
    }
    let mut pos = first.len();
    let last = parts[parts.len() - 1];
    if !text[pos..].ends_with(last) {
        return false;
    }
    let end = text.len() - last.len();
    for &part in &parts[1..parts.len() - 1] {
        if part.is_empty() {
            continue;
        }
        let Some(idx) = text[pos..end].find(part) else {
            return false;
        };
        pos += idx + part.len();
    }
    true
}

pub fn pick_asset<'a>(release: &'a GhRelease, pattern: &str) -> Option<&'a GhAsset> {
    let pat = pattern.trim();
    if pat.is_empty() {
        return None;
    }
    release
        .assets
        .iter()
        .find(|a| !is_blocked_metadata_asset(&a.name, pat) && glob_matches(pat, &a.name))
}

#[cfg(test)]
pub(crate) async fn resolve_asset_url(
    client: &Client,
    repo: &str,
    pattern: &str,
    branch: Option<&str>,
) -> Result<String> {
    let release = get_latest_release(client, repo, branch)
        .await
        .with_context(|| format!("Fetching release for {repo}"))?;

    pick_asset(&release, pattern)
        .map(|a| a.browser_download_url.clone())
        .ok_or_else(|| anyhow::anyhow!("No asset matching '{pattern}' in {repo}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockReply {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl MockReply {
        fn json(status: u16, body: serde_json::Value) -> Self {
            Self {
                status,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: body.to_string(),
            }
        }

        fn with_header(mut self, k: &str, v: &str) -> Self {
            self.headers.push((k.to_string(), v.to_string()));
            self
        }
    }

    async fn spawn_mock_github(
        routes: HashMap<String, MockReply>,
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
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req_str = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req_str.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");
                    seen.lock().unwrap().push(path.to_string());

                    let reply = routes.get(path).cloned().unwrap_or_else(|| {
                        MockReply::json(
                            404,
                            serde_json::json!({ "message": format!("unmocked path {path}") }),
                        )
                    });
                    let reason = match reply.status {
                        200 => "OK",
                        304 => "Not Modified",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        404 => "Not Found",
                        422 => "Unprocessable Entity",
                        429 => "Too Many Requests",
                        502 => "Bad Gateway",
                        _ => "Status",
                    };
                    let mut hdr_block = format!(
                        "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        reply.status,
                        reply.body.len()
                    );
                    for (k, v) in &reply.headers {
                        hdr_block.push_str(&format!("{k}: {v}\r\n"));
                    }
                    hdr_block.push_str("\r\n");
                    let _ = stream.write_all(hdr_block.as_bytes()).await;
                    let _ = stream.write_all(reply.body.as_bytes()).await;
                });
            }
        });

        (format!("http://{addr}"), seen)
    }

    fn test_client() -> Client {
        Client::builder()
            .user_agent("revancex-test")
            .build()
            .unwrap()
    }

    fn release_json(
        tag: &str,
        commitish: &str,
        prerelease: bool,
        assets: &[&str],
    ) -> serde_json::Value {
        serde_json::json!({
            "tag_name": tag,
            "target_commitish": commitish,
            "prerelease": prerelease,
            "assets": assets.iter().map(|n| serde_json::json!({
                "name": n,
                "browser_download_url": format!("https://example.invalid/{tag}/{n}")
            })).collect::<Vec<_>>()
        })
    }

    #[tokio::test]
    async fn branch_modes_latest_and_pinned_tags() {
        let mut routes = HashMap::new();
        routes.insert(
            "/repos/org/stable/releases/latest".into(),
            MockReply::json(
                200,
                release_json("v1.23.1", "main", false, &["patches-1.23.1.mpp"]),
            ),
        );
        routes.insert(
            "/repos/org/pinned/releases/tags/v2.0.0".into(),
            MockReply::json(
                200,
                release_json("v2.0.0", "main", false, &["patches-2.0.0.mpp"]),
            ),
        );
        routes.insert(
            "/repos/org/pinned-nov/releases/tags/2.1.0".into(),
            MockReply::json(404, serde_json::json!({ "message": "Not Found" })),
        );
        routes.insert(
            "/repos/org/pinned-nov/releases/tags/v2.1.0".into(),
            MockReply::json(
                200,
                release_json("v2.1.0", "main", false, &["patches-2.1.0.mpp"]),
            ),
        );

        let (base_url, _) = spawn_mock_github(routes).await;
        let client = test_client();

        for b in [None, Some(""), Some("Latest")] {
            let res = fetch_release_for_branch_conditional_with_base(
                &client,
                &base_url,
                "org/stable",
                b,
                None,
            )
            .await
            .unwrap();
            let ReleaseCheck::Modified { release, .. } = res else {
                panic!("expected Modified");
            };
            assert_eq!(release.tag_name, "v1.23.1");
        }

        let pin_res = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "org/pinned",
            Some("v2.0.0"),
            None,
        )
        .await
        .unwrap();
        let ReleaseCheck::Modified {
            release: pin_rel, ..
        } = pin_res
        else {
            panic!("expected Modified");
        };
        assert_eq!(pin_rel.tag_name, "v2.0.0");

        let pin_nov = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "org/pinned-nov",
            Some("2.1.0"),
            None,
        )
        .await
        .unwrap();
        let ReleaseCheck::Modified {
            release: pin_nov_rel,
            ..
        } = pin_nov
        else {
            panic!("expected Modified");
        };
        assert_eq!(pin_nov_rel.tag_name, "v2.1.0");
    }

    #[tokio::test]
    async fn branch_modes_dev_and_named_branch_without_fallback() {
        let mut routes = HashMap::new();
        routes.insert(
            "/repos/org/anddea/releases?per_page=15".into(),
            MockReply::json(
                200,
                serde_json::json!([
                    release_json("v4.4.0", "main", false, &["patches-4.4.0.mpp"]),
                    release_json("v4.4.0-dev.9", "dev", true, &["patches-4.4.0-dev.9.mpp"]),
                ]),
            ),
        );
        routes.insert(
            "/repos/crimera/piko/releases?per_page=30".into(),
            MockReply::json(
                200,
                serde_json::json!([
                    release_json("v4.0.0", "main", false, &["patches-4.0.0.mpp"]),
                    release_json("v3.11.1", "x-lite", false, &["patches-3.11.1.mpp"]),
                ]),
            ),
        );
        routes.insert(
            "/repos/crimera/piko-missing/releases?per_page=30".into(),
            MockReply::json(
                200,
                serde_json::json!([release_json(
                    "v4.0.0",
                    "main",
                    false,
                    &["patches-4.0.0.mpp"]
                ),]),
            ),
        );
        routes.insert(
            "/repos/crimera/piko-missing/releases/latest".into(),
            MockReply::json(
                200,
                release_json("v4.0.0", "main", false, &["patches-4.0.0.mpp"]),
            ),
        );

        let (base_url, seen) = spawn_mock_github(routes).await;
        let client = test_client();

        let dev_res = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "org/anddea",
            Some("dev"),
            None,
        )
        .await
        .unwrap();
        let ReleaseCheck::Modified {
            release: dev_rel, ..
        } = dev_res
        else {
            panic!("expected Modified");
        };
        assert_eq!(dev_rel.tag_name, "v4.4.0-dev.9");

        let xlite_res = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "crimera/piko",
            Some("x-lite"),
            None,
        )
        .await
        .unwrap();
        let ReleaseCheck::Modified {
            release: xlite_rel, ..
        } = xlite_res
        else {
            panic!("expected Modified");
        };
        assert_eq!(xlite_rel.tag_name, "v3.11.1");

        let err = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "crimera/piko-missing",
            Some("x-lite"),
            None,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, FetchReleaseError::BranchNotFound { ref branch, .. } if branch == "x-lite"),
            "expected BranchNotFound, got: {err:?}"
        );
        let recorded = seen.lock().unwrap().clone();
        assert!(
            !recorded
                .iter()
                .any(|p| p == "/repos/crimera/piko-missing/releases/latest"),
            "NamedBranch must never fall back to /releases/latest: {recorded:?}"
        );
    }

    #[tokio::test]
    async fn error_mapping_distinguishes_secondary_rate_limit_403_404_and_502() {
        let mut routes = HashMap::new();
        routes.insert(
            "/repos/org/sec-rl/releases/latest".into(),
            MockReply::json(
                403,
                serde_json::json!({ "message": "You have exceeded a secondary rate limit." }),
            )
            .with_header("X-RateLimit-Remaining", "4912")
            .with_header("Retry-After", "60"),
        );
        routes.insert(
            "/repos/org/blocked/releases/latest".into(),
            MockReply::json(
                403,
                serde_json::json!({ "message": "Repository access blocked" }),
            )
            .with_header("X-RateLimit-Remaining", "4912"),
        );
        routes.insert(
            "/repos/org/missing/releases/latest".into(),
            MockReply::json(404, serde_json::json!({ "message": "Not Found" })),
        );
        routes.insert(
            "/repos/org/down/releases/latest".into(),
            MockReply::json(
                502,
                serde_json::json!({ "message": "Bad Gateway upstream" }),
            ),
        );

        let (base_url, _) = spawn_mock_github(routes).await;
        let client = test_client();

        let rl_err = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "org/sec-rl",
            None,
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(rl_err, FetchReleaseError::RateLimited { .. }));
        let rl_msg = rl_err.to_string();
        assert!(rl_msg.contains("secondary rate limit"), "got: {rl_msg}");
        assert!(rl_msg.contains("retry-after=60"), "got: {rl_msg}");

        let fb_err = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "org/blocked",
            None,
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(fb_err, FetchReleaseError::Forbidden { .. }));
        assert!(fb_err.to_string().contains("Repository access blocked"));

        let nf_err = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "org/missing",
            None,
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(nf_err, FetchReleaseError::NotFound { .. }));
        assert!(nf_err.to_string().contains("HTTP 404"));

        let s502_err = fetch_release_for_branch_conditional_with_base(
            &client, &base_url, "org/down", None, None,
        )
        .await
        .unwrap_err();
        let s502_msg = s502_err.to_string();
        assert!(s502_msg.contains("HTTP 502"), "got: {s502_msg}");
        assert!(s502_msg.contains("Bad Gateway upstream"), "got: {s502_msg}");
    }

    #[tokio::test]
    async fn multibyte_utf8_error_body_truncates_safely_and_handles_304() {
        let mut long_utf8 = "error — ".repeat(35);
        long_utf8.push_str("…tail");
        let summary = summarize_error_body(&long_utf8);
        assert!(summary.ends_with("..."));

        let mut routes = HashMap::new();
        routes.insert(
            "/repos/org/cached/releases/latest".into(),
            MockReply::json(304, serde_json::json!({})),
        );
        let (base_url, _) = spawn_mock_github(routes).await;
        let check = fetch_release_for_branch_conditional_with_base(
            &test_client(),
            &base_url,
            "org/cached",
            None,
            Some("\"etag-1\""),
        )
        .await
        .unwrap();
        assert!(matches!(check, ReleaseCheck::NotModified));
    }

    #[test]
    fn pick_asset_blocks_signatures_and_supports_multi_wildcard_globs() {
        let rel = GhRelease {
            tag_name: "v1.0.0".into(),
            target_commitish: "main".into(),
            prerelease: false,
            assets: vec![
                GhAsset {
                    name: "patches-1.0.0.mpp.asc".into(),
                    browser_download_url: "u1".into(),
                },
                GhAsset {
                    name: "patches-1.0.0.json".into(),
                    browser_download_url: "u2".into(),
                },
                GhAsset {
                    name: "patches-1.0.0.mpp.sha256".into(),
                    browser_download_url: "u3".into(),
                },
                GhAsset {
                    name: "patches-1.0.0.mpp".into(),
                    browser_download_url: "u4".into(),
                },
                GhAsset {
                    name: "morphe-cli-1.2.3-all.jar.sig".into(),
                    browser_download_url: "u5".into(),
                },
                GhAsset {
                    name: "morphe-cli-1.2.3-all.jar".into(),
                    browser_download_url: "u6".into(),
                },
                GhAsset {
                    name: "microg-armeabi-v7a.apk".into(),
                    browser_download_url: "u7".into(),
                },
                GhAsset {
                    name: "microg-arm64-v8a-release.apk".into(),
                    browser_download_url: "u8".into(),
                },
            ],
        };

        assert_eq!(
            pick_asset(&rel, "*.mpp").map(|a| a.name.as_str()),
            Some("patches-1.0.0.mpp")
        );
        assert_eq!(
            pick_asset(&rel, "morphe-*-all.jar").map(|a| a.name.as_str()),
            Some("morphe-cli-1.2.3-all.jar")
        );
        assert_eq!(
            pick_asset(&rel, "*arm64*.apk").map(|a| a.name.as_str()),
            Some("microg-arm64-v8a-release.apk")
        );
        assert_eq!(
            pick_asset(&rel, "*.json").map(|a| a.name.as_str()),
            Some("patches-1.0.0.json")
        );

        let only_sigs = GhRelease {
            tag_name: "v1.0.0".into(),
            target_commitish: "main".into(),
            prerelease: false,
            assets: vec![
                GhAsset {
                    name: "patches.mpp.asc".into(),
                    browser_download_url: "u".into(),
                },
                GhAsset {
                    name: "patches.json".into(),
                    browser_download_url: "u".into(),
                },
            ],
        };
        assert!(pick_asset(&only_sigs, "*").is_none());
        assert!(pick_asset(&only_sigs, "*.mpp").is_none());
    }

    #[test]
    fn pick_asset_handles_empty_assets_empty_pattern_and_all_blocked_suffixes() {
        let empty = GhRelease {
            tag_name: "v1.0.0".into(),
            target_commitish: "main".into(),
            prerelease: false,
            assets: Vec::new(),
        };
        assert!(pick_asset(&empty, "*.mpp").is_none());
        assert!(pick_asset(&empty, "*").is_none());

        let blocked_assets = [
            "patches.mpp.asc",
            "patches.json",
            "patches.mpp.sig",
            "patches.mpp.sha256",
            "patches.mpp.sha512",
            "patches.mpp.minisig",
            "notes.txt",
            "checksum.md5",
            "key.pem",
            "key.pub",
        ]
        .into_iter()
        .map(|name| GhAsset {
            name: name.to_string(),
            browser_download_url: "u".to_string(),
        })
        .collect();
        let meta_only = GhRelease {
            tag_name: "v1.0.0".into(),
            target_commitish: "main".into(),
            prerelease: false,
            assets: blocked_assets,
        };
        assert!(pick_asset(&meta_only, "*").is_none());
        assert!(pick_asset(&meta_only, "*.mpp").is_none());
        assert!(pick_asset(&meta_only, "").is_none());
        assert!(pick_asset(&meta_only, "   ").is_none());
        assert_eq!(
            pick_asset(&meta_only, "*.sha256").map(|a| a.name.as_str()),
            Some("patches.mpp.sha256")
        );
    }

    #[tokio::test]
    async fn named_branch_matches_tag_containing_branch_and_dev_returns_branch_not_found() {
        let mut routes = HashMap::new();
        routes.insert(
            "/repos/crimera/piko-tag/releases?per_page=30".into(),
            MockReply::json(
                200,
                serde_json::json!([
                    release_json("v4.0.0", "main", false, &["patches-4.0.0.mpp"]),
                    release_json("v3.11.1-x-lite", "main", false, &["patches-3.11.1.mpp"]),
                ]),
            ),
        );
        routes.insert(
            "/repos/org/no-dev/releases?per_page=15".into(),
            MockReply::json(
                200,
                serde_json::json!([release_json(
                    "v4.0.0",
                    "main",
                    false,
                    &["patches-4.0.0.mpp"]
                )]),
            ),
        );
        let (base_url, seen) = spawn_mock_github(routes).await;
        let client = test_client();

        let tag_match = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "crimera/piko-tag",
            Some("x-lite"),
            None,
        )
        .await
        .unwrap();
        let ReleaseCheck::Modified { release, .. } = tag_match else {
            panic!("expected Modified");
        };
        assert_eq!(release.tag_name, "v3.11.1-x-lite");

        let dev_err = fetch_release_for_branch_conditional_with_base(
            &client,
            &base_url,
            "org/no-dev",
            Some("dev"),
            None,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(dev_err, FetchReleaseError::BranchNotFound { ref branch, .. } if branch == "dev"),
            "expected BranchNotFound for dev, got: {dev_err:?}"
        );
        assert!(
            !seen
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.ends_with("/releases/latest")),
            "dev and named branch queries must not hit /releases/latest"
        );
    }
}
