#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(track) = kinora_subtitle::vtt::parse(data) {
        for c in track.cues().iter().take(8) {
            let _ = track.active_at(c.start).count();
        }
    }
});
