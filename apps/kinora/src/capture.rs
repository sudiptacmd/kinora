//! Screenshot destination: `Pictures/Kinora/<name>_<hh-mm-ss.mmm>.png`, falling back to the home dir.

use std::path::{Path, PathBuf};

use kinora_core::Micros;

/// `hh-mm-ss.mmm`, safe in file names on every platform.
pub fn stamp(us: Micros) -> String {
    let ms = (us.max(0) / 1_000) as u64;
    format!(
        "{:02}-{:02}-{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1_000 % 60,
        ms % 1_000
    )
}

/// File-name-safe version of a title.
pub fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim();
    let limited: String = cleaned.chars().take(80).collect();
    if limited.is_empty() {
        "Kinora".into()
    } else {
        limited
    }
}

pub fn file_name(title: &str, at: Micros) -> String {
    format!("{}_{}.png", sanitize(title), stamp(at))
}

/// `XDG_PICTURES_DIR` from the text of `user-dirs.dirs`.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub fn parse_user_dirs(text: &str, home: &Path) -> Option<PathBuf> {
    text.lines().find_map(|line| {
        let value = line
            .trim()
            .strip_prefix("XDG_PICTURES_DIR=")?
            .trim()
            .trim_matches('"');
        let rel = value
            .strip_prefix("$HOME")
            .map(|r| r.trim_start_matches('/'));
        match rel {
            Some("") => None,
            Some(r) => Some(home.join(r)),
            None => Path::new(value).is_absolute().then(|| PathBuf::from(value)),
        }
    })
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// The user's Pictures folder, or the home dir when there is none (blocking IO).
pub fn pictures_dir() -> Option<PathBuf> {
    let home = home_dir()?;
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let config =
            std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
        if let Some(dir) = std::fs::read_to_string(config.join("user-dirs.dirs"))
            .ok()
            .and_then(|t| parse_user_dirs(&t, &home))
            && dir.is_dir()
        {
            return Some(dir);
        }
    }
    let pictures = home.join("Pictures");
    Some(if pictures.is_dir() { pictures } else { home })
}

/// Saves `image` and returns the file written (blocking; run on a background thread).
pub fn save_screenshot(
    image: &kinora_core::RgbaImage,
    title: &str,
    at: Micros,
) -> Result<PathBuf, String> {
    let dir = pictures_dir()
        .ok_or("Can't find a folder for screenshots.")?
        .join("Kinora");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    let name = file_name(title, at);
    let mut path = dir.join(&name);
    let mut n = 2;
    while path.exists() && n < 1000 {
        path = dir.join(name.replace(".png", &format!("_{n}.png")));
        n += 1;
    }
    let tmp = dir.join(format!(".shot.{}.tmp", std::process::id()));
    kinora_media::save_png(image, &tmp)
        .map_err(|e| format!("Couldn't save the screenshot: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Couldn't save the screenshot: {e}")
    })?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_and_names() {
        assert_eq!(stamp(0), "00-00-00.000");
        assert_eq!(stamp(3_723_456_000), "01-02-03.456");
        assert_eq!(
            file_name("My: Movie/1?", 61_500_000),
            "My_ Movie_1__00-01-01.500.png"
        );
        assert_eq!(sanitize("  ..  "), "Kinora");
        assert_eq!(sanitize(&"x".repeat(200)).len(), 80);
    }

    #[test]
    #[cfg(unix)] // XDG paths are Unix paths; "/data/pics" is not absolute on Windows.
    fn user_dirs_parsing() {
        let home = Path::new("/home/u");
        let text = "XDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_PICTURES_DIR=\"$HOME/Bilder\"\n";
        assert_eq!(
            parse_user_dirs(text, home),
            Some(PathBuf::from("/home/u/Bilder"))
        );
        assert_eq!(
            parse_user_dirs("XDG_PICTURES_DIR=\"/data/pics\"", home),
            Some(PathBuf::from("/data/pics"))
        );
        assert_eq!(parse_user_dirs("XDG_PICTURES_DIR=\"$HOME/\"", home), None);
        assert_eq!(parse_user_dirs("# nothing", home), None);
    }
}
