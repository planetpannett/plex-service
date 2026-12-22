//! Updates for this app (service, tray and Setup), from the GitHub releases.
//!
//! The newest release's Setup .exe is downloaded to the temp folder and run.
//! Setup closes the tray, upgrades in place and keeps the settings.

use sha2::Digest;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Where releases are published.
pub const REPO: &str = "planetpannett/plex-service";

/// A release newer than the one running.
#[derive(Clone, Debug)]
pub struct Release {
    /// "2.0.1"
    pub version: String,
    /// The Setup .exe to download.
    pub setup_url: String,
    pub setup_name: String,
    pub setup_size: u64,
    /// SHA-256 GitHub lists for the Setup (lower-case hex; empty if there isn't one).
    pub setup_sha256: String,
    /// The release page, for "What's new".
    pub page: String,
}

fn agent() -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .user_agent(&format!("PlexMediaServerService/{}", pms_common::VERSION));
    if let Ok(tls) = native_tls::TlsConnector::new() {
        b = b.tls_connector(Arc::new(tls));
    }
    b.build()
}

/// "v2.0.1" or "2.0.1" → [2, 0, 1]. Anything after a '-' (e.g. "-beta") is ignored.
fn parse_version(text: &str) -> Vec<u64> {
    text.trim()
        .trim_start_matches(['v', 'V'])
        .split('-')
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| p.trim().parse::<u64>().unwrap_or(0))
        .collect()
}

/// True if `a` is a newer version than `b`.
pub fn is_newer(a: &str, b: &str) -> bool {
    let (mut x, mut y) = (parse_version(a), parse_version(b));
    let n = x.len().max(y.len());
    x.resize(n, 0);
    y.resize(n, 0);
    x > y
}

/// Asks GitHub for the newest release. `Ok(None)` means this version is the newest.
pub fn check() -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = agent()
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(404, _) => "No releases were found on GitHub.".to_string(),
            ureq::Error::Status(403, _) | ureq::Error::Status(429, _) => {
                "GitHub is limiting requests right now. Try again in a while.".to_string()
            }
            ureq::Error::Status(code, _) => format!("GitHub answered with error {code}."),
            ureq::Error::Transport(_) => "Couldn't reach GitHub. Check the internet connection.".to_string(),
        })?;
    let text = resp.into_string().map_err(|e| format!("GitHub's answer couldn't be read: {e}"))?;
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("GitHub's answer couldn't be read: {e}"))?;

    let tag = json["tag_name"].as_str().unwrap_or_default();
    if tag.is_empty() {
        return Err("GitHub's answer had no version in it.".into());
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if !is_newer(&version, pms_common::VERSION) {
        return Ok(None);
    }

    let page = json["html_url"].as_str().unwrap_or_default().to_string();
    let asset = json["assets"].as_array().and_then(|list| {
        list.iter().find(|a| {
            a["name"].as_str().map(|n| n.to_ascii_lowercase().ends_with("-setup.exe")).unwrap_or(false)
        })
    });
    let Some(asset) = asset else {
        return Err(format!("Version {version} is out, but its release has no Setup file yet."));
    };
    Ok(Some(Release {
        version,
        setup_url: asset["browser_download_url"].as_str().unwrap_or_default().to_string(),
        setup_name: asset["name"].as_str().unwrap_or("Setup.exe").to_string(),
        setup_size: asset["size"].as_u64().unwrap_or(0),
        setup_sha256: checksum(asset["digest"].as_str().unwrap_or_default()),
        page,
    }))
}

/// "sha256:AB12…" as GitHub lists it → "ab12…"; empty if it isn't one.
fn checksum(digest: &str) -> String {
    digest
        .strip_prefix("sha256:")
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Downloads the release's Setup .exe to the temp folder and checks it.
pub fn download(rel: &Release) -> Result<PathBuf, String> {
    if rel.setup_url.is_empty() {
        return Err("The release has no download address.".into());
    }
    if rel.setup_sha256.is_empty() {
        return Err("GitHub hasn't listed a checksum for this download yet. Try again later.".into());
    }
    let dir = std::env::temp_dir().join("Plex Service update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't make a temp folder: {e}"))?;
    // Only keep a plain file name from GitHub's answer.
    let name: String = rel
        .setup_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let name = if name.to_ascii_lowercase().ends_with(".exe") { name } else { "Setup.exe".to_string() };
    let target = dir.join(&name);
    let part = dir.join(format!("{name}.part"));

    let resp = agent().get(&rel.setup_url).call().map_err(|e| format!("Download failed: {e}"))?;
    let mut data = Vec::with_capacity(rel.setup_size as usize);
    resp.into_reader()
        .take(512 * 1024 * 1024)
        .read_to_end(&mut data)
        .map_err(|e| format!("Download failed: {e}"))?;

    if rel.setup_size > 0 && data.len() as u64 != rel.setup_size {
        return Err(format!(
            "The download was incomplete ({} of {} bytes). Try again.",
            data.len(),
            rel.setup_size
        ));
    }
    // Exactly the file that was released, not a damaged or swapped one.
    let sum: String = sha2::Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if sum != rel.setup_sha256 {
        return Err("The download doesn't match the released file, so it wasn't used. Try again.".into());
    }
    if data.len() < 1024 * 1024 || !data.starts_with(b"MZ") {
        return Err("The downloaded file isn't a Windows program. Try again later.".into());
    }
    std::fs::write(&part, &data).map_err(|e| format!("Couldn't save the download: {e}"))?;
    let _ = std::fs::remove_file(&target);
    std::fs::rename(&part, &target).map_err(|e| format!("Couldn't save the download: {e}"))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn checksums() {
        let h = "AB".repeat(32);
        assert_eq!(super::checksum(&format!("sha256:{h}")), h.to_lowercase());
        assert_eq!(super::checksum("sha256:12"), "");
        assert_eq!(super::checksum(""), "");
    }

    #[test]
    fn versions() {
        assert!(is_newer("2.0.1", "2.0.0"));
        assert!(is_newer("v2.1", "2.0.9"));
        assert!(is_newer("10.0.0", "9.9.9"));
        assert!(!is_newer("2.0.0", "2.0.0"));
        assert!(!is_newer("v2.0", "2.0.0"));
        assert!(!is_newer("1.9.9", "2.0.0"));
    }
}
