//! GitHub and Gitee release lookup for Settings.
//!
//! Network failures are deliberately represented as a UI state instead of an
//! application error. Startup calls this module from a background runtime, so
//! an unavailable network or release API never delays opening the workspace.

use std::path::{Path, PathBuf};
use std::time::Duration;

use cob_fs::Cancellation;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

pub const GITHUB_REPOSITORY: &str = "https://github.com/Jonia430/CobDeck";
pub const GITEE_REPOSITORY: &str = "https://gitee.com/jonia430/cob-deck";

const GITHUB_RELEASES_PAGE: &str = "https://github.com/Jonia430/CobDeck/releases";
const GITEE_RELEASES_PAGE: &str = "https://gitee.com/jonia430/cob-deck/releases";
const GITHUB_LATEST_RELEASE: &str = "https://api.github.com/repos/Jonia430/CobDeck/releases/latest";
const GITHUB_RELEASES: &str = "https://api.github.com/repos/Jonia430/CobDeck/releases?per_page=10";
const GITEE_LATEST_RELEASE: &str =
    "https://gitee.com/api/v5/repos/jonia430/cob-deck/releases/latest";
const GITEE_RELEASES: &str =
    "https://gitee.com/api/v5/repos/jonia430/cob-deck/releases?page=1&per_page=10";
const MAX_RESPONSE_BYTES: usize = 512 * 1024;

fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// The release host used for automatic and manual version checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateSource {
    Github,
    #[default]
    Gitee,
}

impl UpdateSource {
    fn release_page_url(self) -> &'static str {
        match self {
            Self::Github => GITHUB_RELEASES_PAGE,
            Self::Gitee => GITEE_RELEASES_PAGE,
        }
    }

    fn release_endpoints(self) -> &'static [&'static str] {
        match self {
            Self::Github => &[GITHUB_LATEST_RELEASE, GITHUB_RELEASES],
            Self::Gitee => &[GITEE_LATEST_RELEASE, GITEE_RELEASES],
        }
    }
}

impl std::fmt::Display for UpdateSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Github => "GitHub",
            Self::Gitee => "Gitee",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub url: String,
    pub asset: Option<ReleaseAsset>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
}

/// The state rendered by the Settings page. It intentionally has no blocking
/// error variant: a failed lookup is only useful as optional update UI.
#[derive(Clone, Debug)]
pub enum UpdateCheck {
    Idle,
    Checking,
    UpToDate { version: String },
    Available { release: ReleaseInfo },
    NoReleases { source: UpdateSource },
    RateLimited { source: UpdateSource },
    Failed,
}

impl Default for UpdateCheck {
    fn default() -> Self {
        Self::Idle
    }
}

impl UpdateCheck {
    pub fn is_checking(&self) -> bool {
        matches!(self, Self::Checking { .. })
    }

    pub fn available_release(&self) -> Option<&ReleaseInfo> {
        match self {
            Self::Available { release, .. } => Some(release),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub enum UpdateDownload {
    #[default]
    Idle,
    Downloading {
        progress: u8,
        cancel: Cancellation,
    },
    Downloaded {
        version: String,
        path: PathBuf,
    },
    Failed {
        version: String,
    },
}

impl UpdateDownload {
    pub fn is_downloading(&self) -> bool {
        matches!(self, Self::Downloading { .. })
    }
}

#[derive(Clone, Debug)]
pub enum DownloadEvent {
    Progress(u8),
    Finished(PathBuf),
    Failed(String),
}

/// Query the selected release host. The first endpoint is the host's "latest"
/// shortcut; the list endpoint is a fallback for APIs that expose only lists.
pub async fn check(source: UpdateSource) -> UpdateCheck {
    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(8))
        .user_agent(format!("{}/{}", cob_brand::NAME, cob_brand::VERSION))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            log::debug!("update check: client setup failed: {error}");
            return UpdateCheck::Failed;
        }
    };

    let mut newest = None;
    let mut empty_release_list = false;
    let mut rate_limited = false;
    for endpoint in source.release_endpoints() {
        let response = match client
            .get(*endpoint)
            .header("Accept", "application/vnd.github+json, application/json")
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                log::debug!(
                    "update check: {source} request failed: {}",
                    error_chain(&error)
                );
                continue;
            }
        };
        if !response.status().is_success() {
            let status = response.status();
            let limited_by_header = status == reqwest::StatusCode::FORBIDDEN
                && response
                    .headers()
                    .get("x-ratelimit-remaining")
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| value.trim() == "0");
            let limited_by_body = status == reqwest::StatusCode::FORBIDDEN
                && !limited_by_header
                && match response.bytes().await {
                    Ok(bytes) if bytes.len() <= MAX_RESPONSE_BYTES => {
                        body_is_rate_limit_exceeded(&bytes)
                    }
                    _ => false,
                };
            rate_limited |= status == reqwest::StatusCode::TOO_MANY_REQUESTS
                || limited_by_header
                || limited_by_body;
            log::debug!("update check: {source} returned HTTP {status}");
            continue;
        }
        let bytes = match response.bytes().await {
            Ok(bytes) if bytes.len() <= MAX_RESPONSE_BYTES => bytes,
            Ok(bytes) => {
                log::debug!(
                    "update check: {source} response was too large ({} bytes)",
                    bytes.len()
                );
                continue;
            }
            Err(error) => {
                log::debug!("update check: {source} response failed: {error}");
                continue;
            }
        };
        let release = match parse_release(source, &bytes) {
            Ok(Some(release)) => release,
            Ok(None) => {
                empty_release_list = true;
                log::debug!("update check: {source} has no published releases");
                continue;
            }
            Err(error) => {
                log::debug!("update check: {source} response was ignored: {error}");
                continue;
            }
        };
        let replaces_current = newest.as_ref().is_none_or(|current: &ReleaseInfo| {
            version_is_newer(&release.version, &current.version).unwrap_or(false)
        });
        if replaces_current {
            newest = Some(release);
        }
    }

    let Some(latest) = newest else {
        return if rate_limited {
            UpdateCheck::RateLimited { source }
        } else if empty_release_list {
            UpdateCheck::NoReleases { source }
        } else {
            UpdateCheck::Failed
        };
    };
    match version_is_newer(&latest.version, cob_brand::VERSION) {
        Ok(true) => UpdateCheck::Available { release: latest },
        Ok(false) => UpdateCheck::UpToDate {
            version: latest.version,
        },
        Err(error) => {
            log::debug!("update check: version comparison failed: {error}");
            UpdateCheck::Failed
        }
    }
}

fn parse_release(source: UpdateSource, body: &[u8]) -> Result<Option<ReleaseInfo>, String> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| format!("invalid JSON: {error}"))?;
    let release = if let Some(releases) = value.as_array() {
        let Some(release) = releases.first() else {
            return Ok(None);
        };
        release
    } else if let Some(releases) = value.get("data").and_then(Value::as_array) {
        let Some(release) = releases.first() else {
            return Ok(None);
        };
        release
    } else {
        &value
    };

    let tag = ["tag_name", "name"]
        .into_iter()
        .find_map(|key| release.get(key).and_then(Value::as_str))
        .ok_or_else(|| "release has no tag_name or name".to_string())?;
    let version = normalize_version(tag)?;
    let url = release
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|url| !url.trim().is_empty())
        .unwrap_or(source.release_page_url())
        .to_string();
    let asset = release
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|assets| {
            assets
                .iter()
                .filter_map(parse_asset)
                .min_by_key(|asset| asset_priority(&asset.name))
        });
    Ok(Some(ReleaseInfo {
        version,
        url,
        asset,
    }))
}

fn body_is_rate_limit_exceeded(body: &[u8]) -> bool {
    String::from_utf8_lossy(body)
        .to_ascii_lowercase()
        .contains("rate limit exceeded")
}

fn parse_asset(asset: &Value) -> Option<ReleaseAsset> {
    let name = asset.get("name").and_then(Value::as_str)?.trim();
    let url = ["browser_download_url", "download_url"]
        .into_iter()
        .find_map(|key| asset.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|url| url.starts_with("https://"))?;
    let size = asset.get("size").and_then(Value::as_u64);
    Some(ReleaseAsset {
        name: name.to_string(),
        url: url.to_string(),
        size,
    })
}

fn asset_priority(name: &str) -> u8 {
    let name = name.to_ascii_lowercase();
    if name.ends_with(".exe") {
        0
    } else if name.ends_with(".msi") {
        1
    } else if name.ends_with(".zip") {
        2
    } else if name.ends_with(".7z") {
        3
    } else {
        4
    }
}

/// Download a selected release asset into the app's state directory.
///
/// Progress is reported as a percentage. The caller owns the cancellation
/// handle and can stop the transfer between chunks; partial files are removed
/// on cancellation and failure.
pub async fn download_asset(
    asset: ReleaseAsset,
    directory: PathBuf,
    cancel: Cancellation,
    events: async_channel::Sender<DownloadEvent>,
) {
    let result = download_asset_inner(asset, directory, cancel, events.clone()).await;
    let event = match result {
        Ok(path) => DownloadEvent::Finished(path),
        Err(error) => DownloadEvent::Failed(error),
    };
    let _ = events.send(event).await;
}

async fn download_asset_inner(
    asset: ReleaseAsset,
    directory: PathBuf,
    cancel: Cancellation,
    events: async_channel::Sender<DownloadEvent>,
) -> Result<PathBuf, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .user_agent(format!("{}/{}", cob_brand::NAME, cob_brand::VERSION))
        .build()
        .map_err(|error| format!("download client setup failed: {error}"))?;
    let mut response = client
        .get(&asset.url)
        .header("Accept", "application/octet-stream")
        .send()
        .await
        .map_err(|error| format!("download request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("download returned HTTP {}", response.status()));
    }

    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
    let name = safe_filename(&asset.name).ok_or_else(|| "invalid asset filename".to_string())?;
    let final_path = directory.join(&name);
    let part_path = directory.join(format!("{name}.part"));
    let total = response.content_length().or(asset.size);
    let mut file = tokio::fs::File::create(&part_path)
        .await
        .map_err(|error| format!("could not create {}: {error}", part_path.display()))?;
    let mut downloaded = 0_u64;
    let mut last_percent = u8::MAX;

    let result = async {
        let _ = events.send(DownloadEvent::Progress(0)).await;
        loop {
            if cancel.is_cancelled() {
                return Err("download cancelled".to_string());
            }
            let chunk = match tokio::time::timeout(Duration::from_secs(30), response.chunk()).await
            {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => break,
                Ok(Err(error)) => {
                    return Err(format!("download response failed: {error}"));
                }
                Err(_) => return Err("download timed out".to_string()),
            };
            file.write_all(&chunk)
                .await
                .map_err(|error| format!("could not write {}: {error}", part_path.display()))?;
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if let Some(total) = total.filter(|total| *total > 0) {
                let percent = ((downloaded.saturating_mul(100) / total).min(100)) as u8;
                if percent != last_percent {
                    last_percent = percent;
                    let _ = events.send(DownloadEvent::Progress(percent)).await;
                }
            }
        }
        file.flush()
            .await
            .map_err(|error| format!("could not flush download: {error}"))?;
        drop(file);
        if final_path.exists() {
            tokio::fs::remove_file(&final_path)
                .await
                .map_err(|error| format!("could not replace {}: {error}", final_path.display()))?;
        }
        tokio::fs::rename(&part_path, &final_path)
            .await
            .map_err(|error| format!("could not finish download: {error}"))?;
        let _ = events.send(DownloadEvent::Progress(100)).await;
        Ok(final_path.clone())
    }
    .await;

    if result.is_err() {
        let _ = tokio::fs::remove_file(&part_path).await;
    }
    result
}

fn safe_filename(name: &str) -> Option<String> {
    let base = Path::new(name).file_name()?.to_string_lossy();
    let sanitized: String = base
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    (!sanitized.trim_matches('.').is_empty()).then_some(sanitized)
}

fn normalize_version(tag: &str) -> Result<String, String> {
    let tag = tag.trim();
    let version = tag
        .strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(tag)
        .trim()
        .to_string();
    Version::parse(&version)
        .map_err(|error| format!("release tag {tag:?} is not semantic versioning: {error}"))?;
    Ok(version)
}

fn version_is_newer(candidate: &str, current: &str) -> Result<bool, String> {
    let candidate = Version::parse(candidate)
        .map_err(|error| format!("invalid candidate version {candidate:?}: {error}"))?;
    let current = Version::parse(current)
        .map_err(|error| format!("invalid current version {current:?}: {error}"))?;
    Ok(candidate > current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_release_payload_uses_the_tag_and_release_page() {
        let release = parse_release(
            UpdateSource::Github,
            br#"{
                "tag_name": "v0.3.0",
                "name": "CobDeck 0.3.0",
                "html_url": "https://github.com/Jonia430/CobDeck/releases/tag/v0.3.0",
                "assets": [{
                    "name": "CobDeck-Setup-0.3.0-x64.exe",
                    "browser_download_url": "https://github.com/Jonia430/CobDeck/releases/download/v0.3.0/CobDeck-Setup-0.3.0-x64.exe",
                    "size": 1234
                }]
            }"#,
        )
        .unwrap()
        .expect("release");
        assert_eq!(release.version, "0.3.0");
        assert!(release.url.ends_with("/v0.3.0"));
        assert_eq!(
            release.asset.as_ref().map(|asset| asset.name.as_str()),
            Some("CobDeck-Setup-0.3.0-x64.exe")
        );
    }

    #[test]
    fn gitee_release_list_payload_uses_the_first_release() {
        let release = parse_release(
            UpdateSource::Gitee,
            br#"[{
                "tag_name": "V0.4.0",
                "name": "CobDeck 0.4.0",
                "html_url": "https://gitee.com/jonia430/cob-deck/releases/tag/V0.4.0",
                "assets": [{
                    "name": "CobDeck-win64-0.4.0.zip",
                    "download_url": "https://gitee.com/jonia430/cob-deck/releases/download/V0.4.0/CobDeck-win64-0.4.0.zip",
                    "size": 5678
                }]
            }]"#,
        )
        .unwrap()
        .expect("release");
        assert_eq!(release.version, "0.4.0");
        assert_eq!(
            release.asset.as_ref().and_then(|asset| asset.size),
            Some(5678)
        );
    }

    #[test]
    fn empty_release_list_is_not_a_parse_failure() {
        assert_eq!(parse_release(UpdateSource::Github, br#"[]"#), Ok(None));
    }

    #[test]
    fn gitee_rate_limit_response_body_is_detected() {
        assert!(body_is_rate_limit_exceeded(
            b"403 Forbidden (Rate Limit Exceeded)"
        ));
        assert!(!body_is_rate_limit_exceeded(b"403 Forbidden"));
    }

    #[test]
    fn version_comparison_uses_semantic_ordering() {
        assert!(version_is_newer("0.3.0", "0.2.0").unwrap());
        assert!(!version_is_newer("0.2.0", "0.2.0").unwrap());
        assert!(!version_is_newer("0.2.0-rc.1", "0.2.0").unwrap());
    }

    #[test]
    fn update_sources_round_trip_their_persisted_values() {
        let github: UpdateSource = serde_json::from_str(r#""github""#).unwrap();
        let gitee: UpdateSource = serde_json::from_str(r#""gitee""#).unwrap();
        assert_eq!(github, UpdateSource::Github);
        assert_eq!(gitee, UpdateSource::Gitee);
        assert_eq!(UpdateSource::default(), UpdateSource::Gitee);
    }
}
