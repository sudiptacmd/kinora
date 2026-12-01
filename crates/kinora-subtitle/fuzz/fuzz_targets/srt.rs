#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(track) = kinora_subtitle::srt::parse(data) {
        // Exercise the lookup path too.
        let _ = track.active_at(0).count();
        let _ = track.active_at(i64::MAX).count();
        for c in track.cues().iter().take(8) {
            let _ = track.active_at(c.start).count();
        }
    }
});
