use image::DynamicImage;
use ratatui::layout::{Rect, Size};
use ratatui::Frame;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, StatefulImage};

use crate::details::Bounded;

pub const WIDTH: u32 = 400;
pub const HEIGHT: u32 = 600;

const CAPACITY: usize = 48;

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

    pub fn claim(&mut self, key: &str) -> bool {
        self.picker.is_some() && self.ready.claim(key)
    }

    pub fn round(&self) -> u64 {
        self.ready.round()
    }

    pub fn failed(&mut self, key: &str) {
        self.ready.failed(key);
    }

    pub fn insert(&mut self, key: String, image: DynamicImage) {
        let Some(picker) = &self.picker else { return };

        self.ready.insert(key, picker.new_resize_protocol(image));
    }

    pub fn draw(&mut self, frame: &mut Frame, key: &str, area: Rect) {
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
