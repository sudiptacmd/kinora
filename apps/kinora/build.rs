use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;

fn main() -> io::Result<()> {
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
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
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
