use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;

fn main() -> io::Result<()> {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    build_icon(&out)?;
    embed_windows_resources()?;
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var_os("CARGO_FEATURE_FFMPEG").is_none()
    {
        return Ok(());
    }
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    let bin = PathBuf::from(env::var_os("FFMPEG_DIR").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Set FFMPEG_DIR to the FFmpeg shared build",
        )
    })?)
    .join("bin");
    println!("cargo:rerun-if-changed={}", bin.display());
    let profile = out
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "build"))
        .and_then(std::path::Path::parent)
        .ok_or_else(|| {
            io::Error::other("Could not locate Cargo's profile output directory from OUT_DIR")
        })?;
    let deps = profile.join("deps");
    fs::create_dir_all(&deps)?;
    let mut copied = false;
    for entry in fs::read_dir(bin)? {
        let entry = entry?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            let contents = fs::read(&path)?;
            for directory in [profile, deps.as_path()] {
                let destination = directory.join(entry.file_name());
                // A running player may have the existing DLL mapped.
                if !fs::read(&destination).is_ok_and(|existing| existing == contents) {
                    fs::copy(&path, destination)?;
                }
            }
            copied = true;
        }
    }
    if copied {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "No FFmpeg DLLs found in FFMPEG_DIR/bin",
        ))
    }
}

fn build_icon(out: &std::path::Path) -> io::Result<()> {
    const LOGO: &str = "assets/logo.svg";
    const THEME: &str = "../../crates/kinora-theme/builtin/themes/midnight.toml";
    println!("cargo:rerun-if-changed={LOGO}");
    println!("cargo:rerun-if-changed={THEME}");
    let theme = fs::read_to_string(THEME)?;
    let accent = theme
        .lines()
        .find_map(|line| line.strip_prefix("accent = "))
        .expect("Midnight defines an accent")
        .trim_matches('"');
    let source = fs::read_to_string(LOGO)?.replace("currentColor", accent);
    let tree = resvg::usvg::Tree::from_str(&source, &resvg::usvg::Options::default())
        .map_err(io::Error::other)?;
    let size = tree.size().to_int_size();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size.width(), size.height())
        .ok_or_else(|| io::Error::other("Invalid window icon dimensions"))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    let mut pixels = pixmap.take();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let a = u32::from(pixel[3]);
        for c in &mut pixel[..3] {
            *c = (u32::from(*c) * 255 + a / 2).checked_div(a).unwrap_or(0) as u8;
        }
    }
    fs::write(out.join("logo.rgba"), pixels)
}

/// Embeds the application icon and version information into `kinora.exe` (Windows targets only).
#[cfg(windows)]
fn embed_windows_resources() -> io::Result<()> {
    println!("cargo:rerun-if-changed=assets/kinora.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/kinora.ico")
        .set("ProductName", "Kinora")
        .set("FileDescription", "Kinora media player")
        .set("LegalCopyright", "Kinora contributors, MPL-2.0");
    res.compile()
}

#[cfg(not(windows))]
fn embed_windows_resources() -> io::Result<()> {
    Ok(())
}
