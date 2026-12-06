//! Kinora desktop app.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod abloop;
mod app;
mod appearance;
mod bg;
use kinora_player::{engine, urls, voicehub};
mod capture;
mod config;
mod fakert;
mod icons;
mod keymap;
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
mod tiles;
mod ui;

use app::{App, window_settings};
use config::Config;
use iced::Color;
use std::time::Instant;

#[cfg(not(target_os = "linux"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> iced::Result {
    let started = Instant::now();
    #[cfg(feature = "ffmpeg")]
    kinora_media::remote::run_if_requested();
    kinora_render::prefer_native_backend();
    let startup = Startup {
        started,
        enabled: std::env::var_os("KINORA_TRACE_STARTUP").as_deref() == Some("1".as_ref()),
    };
    let mut filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "kinora=info".into());
    if startup.enabled {
        filter = filter.add_directive(
            "kinora::startup=info"
                .parse()
                .expect("valid startup filter"),
        );
    }
    let log = tracing_subscriber::fmt()
        .with_env_filter(filter)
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
    startup.phase("logging initialized");
    // Tiny TOML read; needed to size/position the first window correctly.
    let cfg = Config::load();
    startup.phase("settings read");
    let catalog = kinora_theme::Catalog::builtin();
    let layout = catalog
        .layout(&cfg.layout)
        .unwrap_or(&catalog.layouts[0])
        .clone();
    let ws = window_settings(&cfg, &layout);
    startup.phase("window settings ready");
    appearance::set_font(appearance::font_of(&cfg));
    let inter_at_boot = appearance::font_of(&cfg) == appearance::FontChoice::Inter;
    let mut app = iced::application(
        move || App::boot(cfg.clone(), catalog.clone(), startup),
        App::update,
        App::view,
    )
    .title(App::window_title)
    .subscription(App::subscription)
    .theme(App::iced_theme)
    .style(|app, theme| iced::theme::Style {
        background_color: if app.video_clears_window() {
            Color::BLACK
        } else {
            Color::TRANSPARENT
        },
        text_color: theme.palette().text,
    })
    .window(ws)
    .font(include_bytes!("../assets/fonts/Manrope-Medium.ttf").as_slice())
    .font(include_bytes!("../assets/fonts/Manrope-Bold.ttf").as_slice())
    .default_font(style::FONT)
    .antialiasing(false);
    if inter_at_boot {
        for bytes in appearance::INTER_FONTS {
            app = app.font(bytes);
        }
    }
    app.run()
}

#[derive(Clone, Copy, Debug)]
struct Startup {
    started: Instant,
    enabled: bool,
}

impl Startup {
    fn phase(self, phase: &'static str) {
        if self.enabled {
            tracing::info!(
                target: "kinora::startup",
                phase,
                elapsed_ms = self.started.elapsed().as_secs_f64() * 1_000.0,
                "startup"
            );
        }
    }
}
