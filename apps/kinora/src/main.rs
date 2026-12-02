//! Kinora desktop app.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod abloop;
mod app;
mod bg;
mod capture;
mod config;
mod engine;
mod icons;
mod photo;
mod playlist;
mod poster;
mod resume;
mod room;
mod seek;
mod speed;
mod style;
mod subs;
mod thumbs;
mod ui;
mod urls;

use app::{App, window_settings};
use config::Config;
use iced::Color;
use std::time::Instant;

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> iced::Result {
    #[cfg(feature = "ffmpeg")]
    kinora_media::remote::run_if_requested();
    let started = Instant::now();
    let log = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "kinora=info".into()),
        )
        .with_ansi(false);
    if let Some(path) = std::env::var_os("KINORA_LOG_FILE")
        && let Ok(file) = std::fs::File::create(path)
    {
        log.with_writer(std::sync::Mutex::new(file)).init();
    } else {
        log.with_writer(std::io::stderr).init();
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |report| {
        tracing::error!(%report, "panic");
        default_hook(report);
    }));
    tracing::info!(pid = std::process::id(), "starting Kinora");
    // Tiny TOML read; needed to size/position the first window correctly.
    let cfg = Config::load();
    let catalog = kinora_theme::Catalog::builtin();
    let layout = catalog
        .layout(&cfg.layout)
        .unwrap_or(&catalog.layouts[0])
        .clone();
    let ws = window_settings(&cfg, &layout);
    iced::application(
        move || App::boot(cfg.clone(), started),
        App::update,
        App::view,
    )
    .title(App::window_title)
    .subscription(App::subscription)
    .theme(App::iced_theme)
    .style(|_, theme| iced::theme::Style {
        background_color: Color::TRANSPARENT,
        text_color: theme.palette().text,
    })
    .window(ws)
    .default_font(style::FONT)
    .antialiasing(false)
    .run()
}
