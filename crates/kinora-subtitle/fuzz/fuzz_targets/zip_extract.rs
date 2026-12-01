#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = kinora_subtitle::online::extract_subtitle_from_zip(data, Some(1), Some(2));
    let _ = kinora_subtitle::online::extract_subtitle_from_zip(data, None, None);
});
