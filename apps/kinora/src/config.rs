//! Tiny TOML persistence: `config.toml` (settings) and `recent.toml` (recent files).
//! Both live in the per-user config dir. Reads/writes are best-effort and never panic.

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
        std::env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Application Support/Kinora"))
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
    pub volume: f32,
    pub muted: bool,
    /// Always-on-top for the full player layouts.
    pub always_on_top: bool,
    /// Always-on-top for the mini (PiP) layout; on by default.
    pub mini_always_on_top: bool,
    pub reduced_motion: Option<bool>,
    pub bicubic: bool,
    pub window: Option<Geometry>,
    pub mini: Option<Geometry>,
    /// Seconds each photo is shown in the slideshow.
    pub photo_slideshow_secs: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: kinora_theme::DEFAULT_THEME.into(),
            layout: kinora_theme::DEFAULT_LAYOUT.into(),
            volume: 1.0,
            muted: false,
            always_on_top: false,
            mini_always_on_top: true,
            reduced_motion: None,
            bicubic: true,
            window: None,
            mini: None,
            photo_slideshow_secs: 3,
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
    let Ok(output) = command.output() else { return false };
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
    let file = RecentFile { recent: list.iter().take(MAX_RECENT).cloned().collect() };
    if let Ok(s) = toml::to_string_pretty(&file) {
        let _ = std::fs::write(dir.join("recent.toml"), s);
    }
}
