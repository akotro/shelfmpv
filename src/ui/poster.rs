//! Artwork for the detail pane, drawn with whatever graphics protocol the terminal
//! admits to supporting.

use std::collections::{HashMap, HashSet, VecDeque};

use image::DynamicImage;
use ratatui::layout::{Rect, Size};
use ratatui::Frame;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, StatefulImage};

/// Pixels asked of the server. Generous enough to stay sharp when the terminal scales it
/// onto a high-DPI cell grid, small enough to stay one quick request.
pub const WIDTH: u32 = 400;
pub const HEIGHT: u32 = 600;

/// Decoded posters kept around. Browsing a long library would otherwise accumulate every
/// poster ever selected.
const CAPACITY: usize = 48;

pub struct Posters {
    picker: Option<Picker>,
    ready: HashMap<String, StatefulProtocol>,
    /// Insertion order, for evicting the oldest once `CAPACITY` is passed.
    order: VecDeque<String>,
    /// Every key requested so far, whether or not it produced a picture, so an item
    /// without artwork is asked about once rather than on every redraw.
    asked: HashSet<String>,
}

impl Posters {
    /// Asks the terminal what it can draw. Must run before the alternate screen is
    /// entered: the query writes an escape sequence to stdout and reads the reply back.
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

    /// Draws with unicode half blocks, which any terminal can manage. For tests, which
    /// have no terminal to ask.
    pub fn halfblocks() -> Self {
        Self {
            picker: Some(Picker::halfblocks()),
            ..Self::disabled()
        }
    }

    /// No terminal to ask, so no artwork. What headless runs get.
    pub fn disabled() -> Self {
        Self {
            picker: None,
            ready: HashMap::new(),
            order: VecDeque::new(),
            asked: HashSet::new(),
        }
    }

    /// Rating keys are only unique within one server, so everything cached has to go
    /// when the server changes or the wrong artwork is served under the right key.
    pub fn clear(&mut self) {
        self.ready.clear();
        self.order.clear();
        self.asked.clear();
    }

    pub fn enabled(&self) -> bool {
        self.picker.is_some()
    }

    /// Whether this key is worth a fetch. Marks it as asked, so a caller that checks on
    /// every redraw still only fires one request.
    pub fn claim(&mut self, key: &str) -> bool {
        self.picker.is_some() && self.asked.insert(key.to_string())
    }

    pub fn insert(&mut self, key: String, image: DynamicImage) {
        let Some(picker) = &self.picker else { return };

        self.ready
            .insert(key.clone(), picker.new_resize_protocol(image));
        self.order.push_back(key);

        while self.order.len() > CAPACITY {
            if let Some(old) = self.order.pop_front() {
                self.ready.remove(&old);
                self.asked.remove(&old);
            }
        }
    }

    /// Paints the poster centred in `area`, or nothing if it has not arrived.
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
