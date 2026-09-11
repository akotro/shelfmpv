//! One palette, so a restyle is a change here rather than a sweep of the draw code.
//!
//! Nothing sets a window background: leaving the terminal's own background alone is what
//! lets the app sit inside a themed or transparent terminal without clashing.

use ratatui::style::Color;

/// Plex amber, for anything the eye should land on first.
pub const ACCENT: Color = Color::Rgb(0xe5, 0xa0, 0x0d);
pub const TEXT: Color = Color::Rgb(0xe4, 0xe4, 0xe7);
pub const MUTED: Color = Color::Rgb(0x9c, 0x9c, 0xa6);
pub const FAINT: Color = Color::Rgb(0x5a, 0x5c, 0x66);
/// The selected row, and any other raised surface.
pub const SURFACE: Color = Color::Rgb(0x25, 0x28, 0x30);
pub const RULE: Color = Color::Rgb(0x32, 0x35, 0x3d);
pub const WATCHED: Color = Color::Rgb(0x60, 0xc6, 0x8a);
pub const ERROR: Color = Color::Rgb(0xe0, 0x6c, 0x75);
