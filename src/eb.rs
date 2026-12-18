/// 6.4b: the Enable Banking's state (data/eb.json — local only,
/// never in git). The SCHEDULER's door: the core reads the consent's
/// expiry (the plugin's tick reports it) and the PANEL shows the
/// sync's state. The CODE (the link + the sync) lives in the
/// financas PLUGIN (the financial domain).
///
/// The struct is shared between the core (the panel + the
/// scheduler's alert) and the plugin (the eb.json's format): the
/// SAME fields, the SAME serde, the SAME file
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// the app's bank (an entry of GET /aspsps)
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Aspsp {
    pub name: String,
    pub country: String,
}

/// the app's state (data/eb.json — local only, never in git).
/// Absent or corrupt file = not linked (fail-soft: the daemon and
/// the sync never die for this)
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct EbState {
    /// the app's id (client id; the JWT's kid) — set once at the
    /// registration
    #[serde(default)]
    pub app_id: String,
    /// the bank linked at the last link (None = pick at link time)
    #[serde(default)]
    pub aspsp: Option<Aspsp>,
    /// the PSD2 session (POST /sessions) — None = not linked
    #[serde(default)]
    pub session_id: Option<String>,
    /// the consent's validity (unix ts; the requested valid_until)
    #[serde(default)]
    pub valid_until: i64,
    /// the link's ts (unix)
    #[serde(default)]
    pub linked_at: i64,
    /// the last sync's ts (unix; 0 = never)
    #[serde(default)]
    pub last_sync: i64,
    /// the last sync's one-line observation (the daemon's log + the
    /// panel's detail)
    #[serde(default)]
    pub last_sync_obs: String,
    /// the last "consent expired" alert's ts (unix; the alert is at
    /// most once a day)
    #[serde(default)]
    pub last_alert: i64,
}

impl EbState {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("eb.json")
    }

    pub fn load(data_dir: &Path) -> Self {
        std::fs::read_to_string(Self::path(data_dir))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        if let Some(parent) = Self::path(data_dir).parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(Self::path(data_dir), serde_json::to_string_pretty(self)?)
    }

    pub fn linked(&self) -> bool {
        !self.session_id.as_deref().unwrap_or("").is_empty()
    }
}
