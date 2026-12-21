//! Talking to Plex on this PC (http://127.0.0.1:32400) and checking the internet (plex.tv).
//!
//! If Plex refuses plain HTTP (Settings → Network → Secure connections: Required), requests
//! switch to HTTPS on the same address. Plex's certificate is for its *.plex.direct name, so
//! for this one local address the name check is skipped; nothing leaves the PC.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const HTTP: &str = "http://127.0.0.1:32400";
const HTTPS: &str = "https://127.0.0.1:32400";

pub struct PlexApi {
    local: ureq::Agent,
    internet: ureq::Agent,
    prefer_https: AtomicBool,
}

#[derive(Debug)]
pub enum ApiError {
    /// Plex didn't answer at all.
    NoAnswer(String),
    /// Plex answered with an error status.
    Status(u16),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::NoAnswer(e) => write!(f, "no answer ({e})"),
            ApiError::Status(c) => write!(f, "HTTP {c}"),
        }
    }
}

/// Plex's account / remote access status (/myplex/account).
#[derive(Debug, Default, Clone)]
pub struct Account {
    pub sign_in_state: String,
    pub mapping_state: String,
    pub mapping_error: String,
    pub mapping_error_message: String,
    pub public_address: String,
}

impl PlexApi {
    pub fn new() -> PlexApi {
        let local_tls = native_tls::TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .build()
            .ok();
        let mut local = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(15));
        if let Some(tls) = local_tls {
            local = local.tls_connector(Arc::new(tls));
        }
        let mut internet = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout(Duration::from_secs(12));
        if let Ok(tls) = native_tls::TlsConnector::new() {
            internet = internet.tls_connector(Arc::new(tls));
        }
        PlexApi { local: local.build(), internet: internet.build(), prefer_https: AtomicBool::new(false) }
    }

    fn request(&self, method: &str, path: &str, token: Option<&str>) -> Result<String, ApiError> {
        let first_https = self.prefer_https.load(Ordering::Relaxed);
        let order = if first_https { [HTTPS, HTTP] } else { [HTTP, HTTPS] };
        let mut last_err = ApiError::NoAnswer("not tried".into());
        for (i, base) in order.iter().enumerate() {
            let url = format!("{base}{path}");
            let mut req = self
                .local
                .request(method, &url)
                .set("Accept", "application/xml")
                .set("X-Plex-Client-Identifier", "PlexMediaServerService")
                .set("X-Plex-Product", "Plex Media Server Service")
                .set("X-Plex-Version", pms_common::VERSION);
            if let Some(t) = token {
                req = req.set("X-Plex-Token", t);
            }
            let result = if method == "GET" { req.call() } else { req.send_bytes(&[]) };
            match result {
                Ok(resp) => {
                    if i == 1 {
                        // The other scheme worked: use it first from now on.
                        self.prefer_https.store(*base == HTTPS, Ordering::Relaxed);
                        log::info!("Plex answers on {}; using that from now on.", base);
                    }
                    return resp.into_string().map_err(|e| ApiError::NoAnswer(e.to_string()));
                }
                // Plex answered: an HTTP error isn't fixed by switching scheme, except 403 on
                // plain HTTP when secure connections are required.
                Err(ureq::Error::Status(code, _)) => {
                    if code == 403 && *base == HTTP && i == 0 {
                        last_err = ApiError::Status(code);
                        continue;
                    }
                    return Err(ApiError::Status(code));
                }
                Err(e) => {
                    last_err = ApiError::NoAnswer(e.to_string());
                }
            }
        }
        Err(last_err)
    }

    pub fn get(&self, path: &str, token: Option<&str>) -> Result<String, ApiError> {
        self.request("GET", path, token)
    }

    pub fn put(&self, path: &str, token: &str) -> Result<(), ApiError> {
        self.request("PUT", path, Some(token)).map(|_| ())
    }

    /// Plex answers at all (no sign-in needed).
    pub fn identity(&self) -> Result<(), ApiError> {
        self.get("/identity", None).map(|_| ())
    }

    pub fn account(&self, token: &str) -> Result<Account, ApiError> {
        let xml = self.get("/myplex/account", Some(token))?;
        let a = root_attributes(&xml);
        let get = |k: &str| a.get(k).cloned().unwrap_or_default();
        let address = get("publicAddress");
        let port = get("publicPort");
        Ok(Account {
            sign_in_state: get("signInState"),
            mapping_state: get("mappingState"),
            mapping_error: get("mappingError"),
            mapping_error_message: get("mappingErrorMessage"),
            public_address: if address.is_empty() {
                String::new()
            } else if port.is_empty() {
                address
            } else {
                format!("{address}:{port}")
            },
        })
    }

    /// One of Plex's settings (e.g. "PublishServerOnPlexOnlineKey").
    pub fn pref(&self, token: &str, id: &str) -> Option<String> {
        let xml = self.get("/:/prefs", Some(token)).ok()?;
        let doc = roxmltree::Document::parse(&xml).ok()?;
        let found = doc
            .descendants()
            .find(|n| n.has_tag_name("Setting") && n.attribute("id") == Some(id))?
            .attribute("value")
            .map(|v| v.to_string());
        found
    }

    pub fn set_pref(&self, token: &str, id: &str, value: &str) -> Result<(), ApiError> {
        self.put(&format!("/:/prefs?{id}={value}"), token)
    }

    /// All of Plex's settings, by id.
    pub fn prefs(&self, token: &str) -> Option<HashMap<String, String>> {
        let xml = self.get("/:/prefs", Some(token)).ok()?;
        let doc = roxmltree::Document::parse(&xml).ok()?;
        let map: HashMap<String, String> = doc
            .descendants()
            .filter(|n| n.has_tag_name("Setting"))
            .filter_map(|n| Some((n.attribute("id")?.to_string(), n.attribute("value").unwrap_or("").to_string())))
            .collect();
        Some(map)
    }

    /// Ask Plex to test its remote connection again.
    pub fn refresh_reachability(&self, token: &str) -> Result<(), ApiError> {
        self.put("/myplex/refreshReachability", token)
    }

    /// How many things are playing right now.
    pub fn sessions(&self, token: &str) -> Option<u32> {
        let xml = self.get("/status/sessions", Some(token)).ok()?;
        let a = root_attributes(&xml);
        a.get("size").and_then(|s| s.parse().ok())
    }

    /// Library sections with their folders: (key, title, folders).
    pub fn section_locations(&self, token: &str) -> Option<Vec<(String, String, Vec<String>)>> {
        let xml = self.get("/library/sections", Some(token)).ok()?;
        let doc = roxmltree::Document::parse(&xml).ok()?;
        let list = doc
            .descendants()
            .filter(|n| n.has_tag_name("Directory"))
            .filter_map(|n| {
                let key = n.attribute("key")?.to_string();
                let title = n.attribute("title").unwrap_or("").to_string();
                let folders = n
                    .children()
                    .filter(|c| c.has_tag_name("Location"))
                    .filter_map(|c| c.attribute("path").map(|p| p.to_string()))
                    .collect();
                Some((key, title, folders))
            })
            .collect();
        Some(list)
    }

    /// Background jobs Plex is running right now: (id, title, progress 0–100).
    pub fn activities(&self, token: &str) -> Option<Vec<(String, String, i32)>> {
        let xml = self.get("/activities", Some(token)).ok()?;
        let doc = roxmltree::Document::parse(&xml).ok()?;
        let list = doc
            .descendants()
            .filter(|n| n.has_tag_name("Activity"))
            .map(|n| {
                let id = n.attribute("uuid").unwrap_or("").to_string();
                let title = n
                    .attribute("title")
                    .or_else(|| n.attribute("type"))
                    .unwrap_or("Working")
                    .to_string();
                let progress = n.attribute("progress").and_then(|p| p.parse::<f32>().ok()).unwrap_or(-1.0) as i32;
                (id, title, progress)
            })
            .collect();
        Some(list)
    }

    /// Transcodes Plex knows about (playback, downloads, optimising, recordings).
    pub fn transcode_sessions(&self, token: &str) -> Option<usize> {
        let xml = self.get("/transcode/sessions", Some(token)).ok()?;
        let doc = roxmltree::Document::parse(&xml).ok()?;
        Some(doc.descendants().filter(|n| n.has_tag_name("TranscodeSession")).count())
    }

    /// What's playing: who, what, on which device, and whether it's being transcoded.
    pub fn sessions_detail(&self, token: &str) -> Option<Vec<pms_common::SessionInfo>> {
        let xml = self.get("/status/sessions", Some(token)).ok()?;
        let doc = roxmltree::Document::parse(&xml).ok()?;
        let root = doc.root_element();
        let list = root
            .children()
            .filter(|n| n.is_element())
            .map(|n| {
                let title = match (n.attribute("grandparentTitle"), n.attribute("title")) {
                    (Some(show), Some(ep)) if !show.is_empty() => format!("{show} – {ep}"),
                    (_, Some(t)) => t.to_string(),
                    _ => "Something".to_string(),
                };
                let child_attr = |tag: &str, attr: &str| {
                    n.children()
                        .find(|c| c.has_tag_name(tag))
                        .and_then(|c| c.attribute(attr))
                        .unwrap_or("")
                        .to_string()
                };
                let transcoding = n.children().filter(|c| c.has_tag_name("TranscodeSession")).any(|t| {
                    t.attribute("videoDecision") == Some("transcode") || t.attribute("audioDecision") == Some("transcode")
                });
                pms_common::SessionInfo {
                    user: child_attr("User", "title"),
                    title,
                    player: {
                        let p = child_attr("Player", "title");
                        if p.is_empty() { child_attr("Player", "product") } else { p }
                    },
                    transcoding,
                }
            })
            .collect();
        Some(list)
    }

    /// Ask Plex to look for an update (it doesn't download or install it).
    pub fn updater_check(&self, token: &str) -> Result<(), ApiError> {
        self.put("/updater/check?download=0", token)
    }

    /// The newer version Plex has found, if any, and whether it can install it.
    pub fn updater_status(&self, token: &str) -> Option<(Option<String>, bool)> {
        let xml = self.get("/updater/status", Some(token)).ok()?;
        let doc = roxmltree::Document::parse(&xml).ok()?;
        let root = doc.root_element();
        let can_install = root.attribute("canInstall") == Some("1");
        let version = doc
            .descendants()
            .find(|n| n.has_tag_name("Release"))
            .and_then(|n| n.attribute("version"))
            .map(|v| v.to_string());
        Some((version, can_install))
    }

    /// Download and install the update Plex has found. Plex closes itself to do it.
    pub fn updater_apply(&self, token: &str) -> Result<(), ApiError> {
        self.put("/updater/apply", token)
    }

    /// The internet (plex.tv) can be reached. Any HTTP answer counts.
    pub fn internet_ok(&self) -> bool {
        for url in ["https://plex.tv/pms/:/ip", "https://www.plex.tv/"] {
            match self.internet.get(url).call() {
                Ok(_) | Err(ureq::Error::Status(_, _)) => return true,
                Err(_) => {}
            }
        }
        false
    }
}

fn root_attributes(xml: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Ok(doc) = roxmltree::Document::parse(xml) {
        for a in doc.root_element().attributes() {
            out.insert(a.name().to_string(), a.value().to_string());
        }
    }
    out
}
