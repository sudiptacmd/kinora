//! Baseline for `size_probe`: the audio crate and the same helper plumbing, no voice stack.

use std::sync::Arc;

use kinora_core::{MasterClock, SharedAudioParams};

fn main() {
    let r = kinora_audio::AudioOutput::open(SharedAudioParams::new(), Arc::new(MasterClock::new()));
    println!("{}", r.is_ok());
    println!(
        "{:?}",
        kinora_audio::devices::list_input_devices().map(|d| d.len())
    );
}
