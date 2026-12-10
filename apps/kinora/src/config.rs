//! Tiny TOML persistence: `config.toml` (settings) and `recent.toml` (recent files).
//! Both live in the per-user config dir. Reads/writes are best-effort and never panic.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Per-user config directory (`%APPDATA%\Kinora`, `~/Library/Application Support/Kinora`,
/// `$XDG_CONFIG_HOME/kinora`).
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("Kinora"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|p| PathBuf::from(p).join("Library/Application Support/Kinora"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|p| p.join("kinora"))
    }
}

/// Window geometry in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    pub w: f32,
    pub h: f32,
    pub x: Option<f32>,
    pub y: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: String,
    pub layout: String,
    /// Accent colour override as `#RRGGBB`; absent or invalid keeps the theme's own accent.
    pub accent: Option<String>,
    /// UI font id: `manrope` (default), `inter` or `system`.
    pub font: String,
    pub volume: f32,
    pub muted: bool,
    /// Always-on-top (the pin toggle), in every layout. Off by default.
    pub always_on_top: bool,
    pub reduced_motion: Option<bool>,
    pub bicubic: bool,
    pub window: Option<Geometry>,
    /// The frameless Mini layout's own size and position.
    pub mini_window: Option<Geometry>,
    /// Seconds each photo is shown in the slideshow.
    pub photo_slideshow_secs: u32,
    /// Preferred subtitle languages, comma separated (`en, es`). Empty: system language, then English.
    pub subtitle_languages: String,
    /// Preferred audio languages, comma separated. Empty keeps the file's default track.
    pub audio_languages: String,
    /// Subtitle size multiplier (1.0 = default).
    pub subtitle_size: f32,
    /// OpenSubtitles API key. Stored in plain text in the user config folder.
    pub opensubtitles_key: Secret,
    /// SubDL API key. Stored in plain text in the user config folder.
    pub subdl_key: Secret,
    /// Upload speed in Mbit/s, used to warn a Watch Together host whose link is too slow. Unset: no warning.
    pub together_upload_mbps: Option<f64>,
    /// Base URL of the room-code service (8-digit Watch Together codes). Empty turns codes off;
    /// the full ticket always works.
    pub together_code_server: String,
    /// Shortcut overrides (`"player.play_pause" = ["Space", "K"]`); everything else keeps its default.
    #[serde(
        deserialize_with = "lenient_keybinds",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub keybinds: BTreeMap<String, Vec<String>>,
    /// Watch Together v2 audio, camera and tile preferences (`[rt]` table).
    pub rt: RtConfig,
    /// Watch Together relay, send-cap and buffer tuning (`[together_net]`).
    pub together_net: kinora_together::NetTuning,
    /// How far ahead a Watch Together guest fetches the host's movie (`[together_prefetch]`).
    /// Unset fetches the whole movie.
    pub together_prefetch: kinora_together::PrefetchConfig,
}

/// Watch Together v2 preferences. Device choices are stored by id (the platform's stable id
/// where there is one, else the name); `None` follows the system default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RtConfig {
    pub mic_device: Option<String>,
    pub speaker_device: Option<String>,
    pub camera_device: Option<String>,
    /// `open`, `voice` or `ptt`.
    pub mic_mode: String,
    /// Mirror the self view.
    pub mirror_self: bool,
    /// Last tile arrangement preset (`dock-right`, `dock-bottom`, `grid`).
    pub tile_preset: String,
    /// First-run prompt answer: `Some(true)` headphones, `Some(false)` speakers, `None` not asked yet.
    pub headphones: Option<bool>,
}

impl Default for RtConfig {
    fn default() -> Self {
        Self {
            mic_device: None,
            speaker_device: None,
            camera_device: None,
            mic_mode: "voice".into(),
            mirror_self: true,
            tile_preset: "dock-right".into(),
            headphones: None,
        }
    }
}

/// Accepts a list or a single string per action and skips anything else, so a hand-edited
/// shortcut can never cost the user the rest of their settings.
fn lenient_keybinds<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, Vec<String>>, D::Error> {
    let raw = BTreeMap::<String, toml::Value>::deserialize(d)?;
    let mut out = BTreeMap::new();
    for (id, value) in raw {
        match value {
            toml::Value::String(s) => {
                out.insert(id, vec![s]);
            }
            toml::Value::Array(list) => {
                out.insert(
                    id,
                    list.into_iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect(),
                );
            }
            _ => tracing::warn!(id, "ignoring invalid shortcut entry in config"),
        }
    }
    Ok(out)
}

/// A string that never shows up in `Debug` output (and therefore never in logs).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_empty() {
            "Secret(unset)"
        } else {
            "Secret(***)"
        })
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: kinora_theme::DEFAULT_THEME.into(),
            layout: kinora_theme::DEFAULT_LAYOUT.into(),
            accent: None,
            font: "manrope".into(),
            volume: 1.0,
            muted: false,
            always_on_top: false,
            reduced_motion: None,
            bicubic: true,
            window: None,
            mini_window: None,
            photo_slideshow_secs: 3,
            subtitle_languages: String::new(),
            audio_languages: String::new(),
            subtitle_size: 1.0,
            opensubtitles_key: Secret::default(),
            subdl_key: Secret::default(),
            together_upload_mbps: None,
            together_code_server: kinora_together::DEFAULT_CODE_SERVER.to_owned(),
            keybinds: BTreeMap::new(),
            rt: RtConfig::default(),
            together_net: kinora_together::NetTuning::default(),
            together_prefetch: kinora_together::PrefetchConfig::default(),
        }
    }
}

pub fn system_reduced_motion() -> bool {
    use std::process::Command;

    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("powershell.exe");
        command.creation_flags(0x08000000);
        command.args(["-NoProfile", "-NonInteractive", "-Command",
            "Add-Type -AssemblyName PresentationFramework; [System.Windows.SystemParameters]::ClientAreaAnimation"]);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("defaults");
        command.args(["read", "com.apple.universalaccess", "reduceMotion"]);
        command
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut command = {
        let mut command = Command::new("gsettings");
        command.args(["get", "org.gnome.desktop.interface", "enable-animations"]);
        command
    };
    let Ok(output) = command.output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let value = String::from_utf8_lossy(&output.stdout);
    match value.trim() {
        "1" if cfg!(target_os = "macos") => true,
        value if !cfg!(target_os = "macos") => value.eq_ignore_ascii_case("false"),
        _ => false,
    }
}

impl Config {
    /// Synchronous on purpose: a few hundred bytes, needed to size the first window.
    pub fn load() -> Self {
        config_dir()
            .and_then(|d| std::fs::read_to_string(d.join("config.toml")).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(dir) = config_dir() else { return };
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(s) = toml::to_string_pretty(self) {
            let _ = std::fs::write(dir.join("config.toml"), s);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    pub path: PathBuf,
    pub title: String,
    /// Resume position in microseconds.
    #[serde(default)]
    pub pos: i64,
    #[serde(default)]
    pub duration: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RecentFile {
    #[serde(default)]
    recent: Vec<Recent>,
}

pub const MAX_RECENT: usize = 10;

pub fn load_recent() -> Vec<Recent> {
    config_dir()
        .and_then(|d| std::fs::read_to_string(d.join("recent.toml")).ok())
        .and_then(|s| toml::from_str::<RecentFile>(&s).ok())
        .map(|f| f.recent)
        .unwrap_or_default()
}

pub fn save_recent(list: &[Recent]) {
    let Some(dir) = config_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let file = RecentFile {
        recent: list.iter().take(MAX_RECENT).cloned().collect(),
    };
    if let Ok(s) = toml::to_string_pretty(&file) {
        let _ = std::fs::write(dir.join("recent.toml"), s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keybinds_round_trip_and_stay_out_of_the_way() {
        let mut cfg = Config::default();
        assert!(!toml::to_string_pretty(&cfg).unwrap().contains("keybinds"));
        cfg.keybinds
            .insert("player.play_pause".into(), vec!["Space".into(), "K".into()]);
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("[keybinds]"), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn together_net_round_trips_and_a_config_without_it_gets_the_defaults() {
        use kinora_together::{NetTuning, RelayChoice, SendCap};
        let mut cfg = Config {
            together_net: NetTuning {
                relay: RelayChoice::AsiaPacific,
                send_cap: SendCap::Fixed(3.5),
                opening_burst_mbps: 8.0,
                prefetch_fragments: 4,
                receive_window_kib: 2048,
                ..NetTuning::default()
            },
            ..Config::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("[together_net]"), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.together_net, cfg.together_net);
        for cap in [SendCap::Auto, SendCap::Off] {
            cfg.together_net.send_cap = cap;
            let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
            assert_eq!(back.together_net.send_cap, cap);
        }
        // A self-hosted relay is stored as an inline table and survives the round trip.
        cfg.together_net.relay = RelayChoice::custom("https://relay.example.net").unwrap();
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("custom"), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.together_net.relay, cfg.together_net.relay);
        // An invalid hand-edited relay falls back without resetting the rest of the config.
        let bad: Config = toml::from_str(
            "volume = 0.5\n[together_net]\nrelay = { custom = \"ftp://x\" }\nprefetch_fragments = 3\n",
        )
        .unwrap();
        assert_eq!(bad.volume, 0.5);
        assert_eq!(bad.together_net.relay, RelayChoice::default());
        assert_eq!(bad.together_net.prefetch_fragments, 3);
        // The fetch-ahead limit round-trips; a config without it fetches the whole movie.
        cfg.together_prefetch = kinora_together::PrefetchConfig::minutes(20);
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back.together_prefetch.minutes_ahead, Some(20));
        let old: Config = toml::from_str("volume = 0.5\n").unwrap();
        assert_eq!(old.together_prefetch.minutes_ahead, None);
        assert_eq!(old.together_net, NetTuning::default());
        let partial: Config = toml::from_str("[together_net]\nsend_window_kib = 1024\n").unwrap();
        assert_eq!(partial.together_net.send_window_kib, 1024);
        assert_eq!(partial.together_net.stream_window_kib, 1024);
    }

    #[test]
    fn malformed_keybind_entries_do_not_discard_other_settings() {
        let text = r#"
volume = 0.25
[keybinds]
"player.play_pause" = "K"
"global.mute" = 5
"player.next" = ["N", 3, "J"]
"#;
        let cfg: Config = toml::from_str(text).unwrap();
        assert_eq!(cfg.volume, 0.25);
        assert_eq!(cfg.keybinds["player.play_pause"], vec!["K"]);
        assert!(!cfg.keybinds.contains_key("global.mute"));
        assert_eq!(cfg.keybinds["player.next"], vec!["N", "J"]);
    }
}
