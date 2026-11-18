use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::style::Color;

use crate::screen::Backend;

static JELLYFIN: AtomicBool = AtomicBool::new(false);

pub fn set(backend: Backend) {
    JELLYFIN.store(backend == Backend::Jellyfin, Ordering::Relaxed);
}

fn pick(plex: Color, jellyfin: Color) -> Color {
    match JELLYFIN.load(Ordering::Relaxed) {
        true => jellyfin,
        false => plex,
    }
}

pub fn accent() -> Color {
    pick(Color::Rgb(0xe5, 0xa0, 0x0d), Color::Rgb(0x00, 0xa4, 0xdc))
}

pub fn surface() -> Color {
    pick(Color::Rgb(0x25, 0x28, 0x30), Color::Rgb(0x29, 0x29, 0x29))
}

pub fn rule() -> Color {
    pick(Color::Rgb(0x32, 0x35, 0x3d), Color::Rgb(0x33, 0x33, 0x33))
}

pub const TEXT: Color = Color::Rgb(0xe4, 0xe4, 0xe7);
pub const MUTED: Color = Color::Rgb(0x9c, 0x9c, 0xa6);
pub const FAINT: Color = Color::Rgb(0x5a, 0x5c, 0x66);
pub const WATCHED: Color = Color::Rgb(0x60, 0xc6, 0x8a);
pub const ERROR: Color = Color::Rgb(0xe0, 0x6c, 0x75);
