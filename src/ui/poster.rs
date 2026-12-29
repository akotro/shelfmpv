use image::DynamicImage;
use ratatui::layout::{Rect, Size};
use ratatui::Frame;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, StatefulImage};

use crate::details::Bounded;
use crate::media::{Key, ServerId};

pub const WIDTH: u32 = 400;
pub const HEIGHT: u32 = 600;

const CAPACITY: usize = 48;

const LONGEST_SIDE: u32 = 4096;

/// A few kilobytes can claim to be any size, so the claim is checked before it is believed.
pub fn decode(bytes: Vec<u8>) -> anyhow::Result<DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(LONGEST_SIDE);
    limits.max_image_height = Some(LONGEST_SIDE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

pub struct Posters {
    picker: Option<Picker>,
    ready: Bounded<StatefulProtocol, CAPACITY>,
}

impl Posters {
    // The query writes an escape sequence to stdout and reads the reply back, so this
    // must run before the alternate screen is entered.
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn detect(wanted: bool) -> Self {
        let picker = wanted.then(Picker::from_query_stdio).and_then(Result::ok);
        if let Some(picker) = &picker {
            tracing::debug!(protocol = ?picker.protocol_type(), font = ?picker.font_size(), "posters");
        }

        Self {
            picker,
            ..Self::disabled()
        }
    }

    pub fn halfblocks() -> Self {
        Self {
            picker: Some(Picker::halfblocks()),
            ..Self::disabled()
        }
    }

    pub fn disabled() -> Self {
        Self {
            picker: None,
            ready: Bounded::default(),
        }
    }

    pub fn clear(&mut self) {
        self.ready.clear();
    }

    pub fn enabled(&self) -> bool {
        self.picker.is_some()
    }

    pub fn claim(&mut self, key: &Key) -> bool {
        self.picker.is_some() && self.ready.claim(key)
    }

    pub fn round(&self, server: ServerId) -> u64 {
        self.ready.round(server)
    }

    pub fn failed(&mut self, key: &Key) {
        self.ready.failed(key);
    }

    pub fn insert(&mut self, key: Key, image: DynamicImage) {
        let Some(picker) = &self.picker else { return };

        self.ready.insert(key, picker.new_resize_protocol(image));
    }

    pub fn draw(&mut self, frame: &mut Frame, key: &Key, area: Rect) {
        let Some(protocol) = self.ready.get_mut(key) else {
            return;
        };
        if area.width == 0 || area.height == 0 {
            return;
        }

        let fitted = protocol.size_for(Resize::Fit(None), Size::new(area.width, area.height));
        let centred = Rect {
            x: area.x + area.width.saturating_sub(fitted.width) / 2,
            y: area.y,
            width: fitted.width,
            height: fitted.height,
        };
        frame.render_stateful_widget(StatefulImage::default(), centred, protocol);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_that_says_it_is_enormous_is_not_unpacked() {
        let png = |width, height| {
            let mut bytes = std::io::Cursor::new(Vec::new());
            DynamicImage::new_luma8(width, height)
                .write_to(&mut bytes, image::ImageFormat::Png)
                .expect("encoded");
            bytes.into_inner()
        };
        assert!(decode(png(WIDTH, HEIGHT)).is_ok());
        assert!(decode(png(LONGEST_SIDE + 1, 1)).is_err());
        assert!(decode(png(1, LONGEST_SIDE + 1)).is_err());
        assert!(decode(b"not a picture".to_vec()).is_err());
    }
}
