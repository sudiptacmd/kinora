//! Platform glue for the photo viewer: copy-image-to-clipboard and move-to-trash.
//! Everything here blocks; callers run it on a background thread.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use kinora_image::{DecodeOptions, ImageFormat, decode, sniff};

/// Move `path` to the OS trash (freedesktop Trash on Linux, Recycle Bin, macOS Trash).
pub fn trash(path: &Path) -> Result<(), String> {
    ::trash::delete(path).map_err(|e| e.to_string())
}

/// PNG bytes for the clipboard: PNG files pass through untouched, anything else is decoded
/// (orientation applied) and re-encoded.
fn png_for(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if sniff(&bytes) == Some(ImageFormat::Png) && bytes.len() < 64 << 20 {
        return Ok(bytes);
    }
    let img = decode(path, &DecodeOptions::default()).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
        &mut out,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Adaptive,
    );
    image::ImageEncoder::write_image(
        encoder,
        &img.rgba,
        img.width,
        img.height,
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Copy the picture (not just its path) to the system clipboard.
///
/// iced's clipboard is text-only and pulling in a native image clipboard crate is heavy, so this
/// hands PNG data to the platform's own tool: `wl-copy` / `xclip` (Linux), PowerShell (Windows),
/// `osascript` (macOS). An error means none was usable; the caller falls back to copying the path.
pub fn copy_image(path: &Path) -> Result<(), String> {
    let png = png_for(path)?;
    copy_png(&png)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn copy_png(png: &[u8]) -> Result<(), String> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let tools: [(&str, &[&str]); 2] = [
        ("wl-copy", &["--type", "image/png"]),
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-i"],
        ),
    ];
    let order = if wayland { [0, 1] } else { [1, 0] };
    let mut last = "no clipboard tool found (install wl-clipboard or xclip)".to_owned();
    for i in order {
        let (tool, args) = tools[i];
        match pipe_to(tool, args, png) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn pipe_to(tool: &str, args: &[&str], data: &[u8]) -> Result<(), String> {
    let mut child = Command::new(tool)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{tool}: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(data)
        .map_err(|e| format!("{tool}: {e}"))?;
    let status = child.wait().map_err(|e| format!("{tool}: {e}"))?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("{tool} failed"))
}

#[cfg(any(windows, target_os = "macos"))]
fn copy_png(png: &[u8]) -> Result<(), String> {
    let file = std::env::temp_dir().join(format!("kinora-clip-{}.png", std::process::id()));
    let mut f = std::fs::File::create(&file).map_err(|e| e.to_string())?;
    f.write_all(png).map_err(|e| e.to_string())?;
    drop(f);
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("powershell.exe");
        c.creation_flags(0x08000000);
        c.args([
            "-NoProfile", "-NonInteractive", "-STA", "-Command",
            "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
             $i=[System.Drawing.Image]::FromFile($env:KINORA_CLIP); [System.Windows.Forms.Clipboard]::SetImage($i); $i.Dispose()",
        ]);
        c
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = Command::new("osascript");
        c.args(["-e", "set the clipboard to (read (POSIX file (system attribute \"KINORA_CLIP\")) as \u{ab}class PNGf\u{bb})"]);
        c
    };
    let result = command
        .env("KINORA_CLIP", &file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| e.to_string())
        .and_then(|s| {
            s.success()
                .then_some(())
                .ok_or_else(|| "clipboard command failed".to_owned())
        });
    let _ = std::fs::remove_file(&file);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_for_reencodes_and_passes_through() {
        let dir = std::env::temp_dir().join(format!("kinora-clip-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jpg = dir.join("a.jpg");
        std::fs::write(&jpg, kinora_image::synth::jpeg(32, 16, 80)).unwrap();
        let png = png_for(&jpg).unwrap();
        assert_eq!(sniff(&png), Some(ImageFormat::Png));
        let again = dir.join("b.png");
        std::fs::write(&again, &png).unwrap();
        assert_eq!(png_for(&again).unwrap(), png);
        assert!(png_for(&dir.join("missing.png")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
