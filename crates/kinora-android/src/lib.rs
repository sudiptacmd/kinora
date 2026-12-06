//! Kinora for Android: the Rust side of the Kotlin app.
//!
//! The Kotlin UI owns the screen, permissions, media session and lifecycle. This library owns playback
//! (the shared `kinora-player` engine: FFmpeg demux/decode, audio output, the master clock) and draws video
//! frames onto the `Surface` the UI hands over. On every other platform the crate is empty.
#![cfg(target_os = "android")]

mod jni_api;
mod logging;
mod player;
mod render;
