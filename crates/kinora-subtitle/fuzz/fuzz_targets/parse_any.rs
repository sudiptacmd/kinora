#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = kinora_subtitle::detect_format(data, None);
    let _ = kinora_subtitle::parse_any(data, None);
    let _ = kinora_subtitle::parse_any(data, Some("srt"));
    let _ = kinora_subtitle::parse_any(data, Some("ass"));
});
