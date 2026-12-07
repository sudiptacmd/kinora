//! Kinora for Android: the Rust side of the Kotlin app.
//!
//! The Kotlin UI owns the screen, permissions, media session and lifecycle. This library owns playback
//! (the shared `kinora-player` engine: FFmpeg demux/decode, audio output, the master clock) and draws video
//! frames onto the `Surface` the UI hands over. On other platforms only the platform-neutral helpers (subtitle conversion) are built, for tests.

#![cfg_attr(not(target_os = "android"), allow(dead_code))]

mod camyuv;
#[cfg(target_os = "android")]
mod camera;
#[cfg(target_os = "android")]
mod camera_jni;
#[cfg(target_os = "android")]
mod jni_api;
#[cfg(target_os = "android")]
mod logging;
#[cfg(target_os = "android")]
mod player;
#[cfg(target_os = "android")]
mod render;
mod subs;
#[cfg(target_os = "android")]
mod together;
