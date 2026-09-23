//! Just enough XML to answer Plex.
//!
//! Plex's player API speaks flat, attribute-only XML, so elements and attributes are
//! all there is to build. Escaping is the part that cannot be skipped: titles carry
//! ampersands and quotes, and an unescaped one turns a valid answer into a parse error
//! on the controller.

use std::fmt::Display;

use crate::playback::Kind;

use super::{Player, Snapshot, Target};

pub struct Element {
    name: &'static str,
    attrs: Vec<(String, String)>,
    children: Vec<Element>,
}

impl Element {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            attrs: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn attr(mut self, name: &str, value: impl Display) -> Self {
        self.attrs.push((name.to_string(), value.to_string()));
        self
    }

    /// Set an attribute only when there is something to say. Plex treats a missing
    /// attribute and an empty one differently: an empty `duration` disables seeking.
    pub fn maybe(self, name: &str, value: Option<impl Display>) -> Self {
        match value {
            Some(value) => self.attr(name, value),
            None => self,
        }
    }

    pub fn child(mut self, child: Element) -> Self {
        self.children.push(child);
        self
    }

    pub fn document(&self) -> String {
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        out.push('<');
        out.push_str(self.name);
        for (name, value) in &self.attrs {
            out.push(' ');
            out.push_str(name);
            out.push_str("=\"");
            escape(value, out);
            out.push('"');
        }
        if self.children.is_empty() {
            out.push_str("/>");
            return;
        }
        out.push('>');
        for child in &self.children {
            child.write(out);
        }
        out.push_str("</");
        out.push_str(self.name);
        out.push('>');
    }
}

fn escape(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters are not representable in XML 1.0 at all, not even as
            // an entity, so they are dropped rather than smuggled through.
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => out.push(c),
        }
    }
}

/// The timeline document, as three `Timeline` elements. Controllers expect one per
/// media type and read the states together, so the idle ones are stated rather
/// than omitted.
pub fn timeline(
    target: &Target,
    now: Option<&Snapshot>,
    volume: i64,
    command_id: Option<i64>,
) -> String {
    let location = match now.map(|s| s.kind) {
        Some(Kind::Video) => "fullScreenVideo",
        Some(Kind::Music) => "fullScreenMusic",
        None => "navigation",
    };

    let mut container = Element::new("MediaContainer")
        .maybe("commandID", command_id)
        .attr("location", location);
    for kind in ["video", "music", "photo"] {
        container = container.child(line(target, kind, now, volume));
    }
    container.document()
}

fn line(target: &Target, kind: &'static str, now: Option<&Snapshot>, volume: i64) -> Element {
    let line = Element::new("Timeline").attr("type", kind);
    let Some(now) = now.filter(|s| s.kind.as_plex() == kind) else {
        return line.attr("state", "stopped");
    };

    // A duration of zero is not a short item, it is an unknown one, and offering a
    // scrubber for it would let the controller seek somewhere that does not exist.
    let seekable = now.duration_ms > 0;
    let mut controllable = vec![
        "playPause",
        "stop",
        "stepBack",
        "stepForward",
        "skipNext",
        "skipPrevious",
        "volume",
        "audioStream",
        "subtitleStream",
    ];
    if seekable {
        controllable.push("seekTo");
    }

    line.attr("state", if now.paused { "paused" } else { "playing" })
        .attr("time", now.time_ms)
        .attr("ratingKey", &now.rating_key)
        .attr("key", &now.key)
        // A controller stepping through a queue wants the queue to step through, not the
        // one item. Without a queue the item is the only container there is.
        .attr(
            "containerKey",
            match &now.queued {
                Some(q) => format!("/playQueues/{}", q.queue_id),
                None => now.key.clone(),
            },
        )
        .maybe("playQueueID", now.queued.map(|q| q.queue_id))
        .maybe("playQueueVersion", now.queued.map(|q| q.version))
        .maybe("playQueueItemID", now.queued.map(|q| q.item_id))
        .maybe("duration", seekable.then_some(now.duration_ms))
        .maybe(
            "seekRange",
            seekable.then(|| format!("0-{}", now.duration_ms)),
        )
        .attr("machineIdentifier", &target.machine_identifier)
        .attr("protocol", &target.protocol)
        .attr("address", &target.address)
        .attr("port", target.port)
        .attr("volume", volume)
        .attr("controllable", controllable.join(","))
}

/// What plexmpv is, for `/resources`.
pub fn resources(player: &Player) -> String {
    Element::new("MediaContainer")
        .attr("size", 1)
        .child(
            Element::new("Player")
                .attr("title", &player.name)
                .attr("machineIdentifier", &player.id)
                .attr("product", player.product())
                .attr("platform", "Linux")
                .attr("platformVersion", player.version())
                .attr("protocol", "plex")
                .attr("protocolVersion", 1)
                .attr("protocolCapabilities", player.capabilities())
                .attr("deviceClass", "pc")
                .attr("version", player.version()),
        )
        .document()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_element_closes_itself() {
        let doc = Element::new("Response").attr("code", 200).document();
        assert!(doc.ends_with("<Response code=\"200\"/>"), "{doc}");
    }

    #[test]
    fn a_title_with_markup_in_it_cannot_break_out_of_its_attribute() {
        let doc = Element::new("Timeline")
            .attr("title", "Dungeons & Dragons: \"the\" <movie>")
            .document();
        assert!(
            doc.contains("title=\"Dungeons &amp; Dragons: &quot;the&quot; &lt;movie&gt;\""),
            "{doc}"
        );
    }

    #[test]
    fn an_absent_value_leaves_the_attribute_out_entirely() {
        let doc = Element::new("Timeline")
            .maybe("duration", None::<i64>)
            .maybe("time", Some(5))
            .document();
        assert!(!doc.contains("duration"), "{doc}");
        assert!(doc.contains("time=\"5\""), "{doc}");
    }

    #[test]
    fn children_nest_inside_their_parent() {
        let doc = Element::new("MediaContainer")
            .child(Element::new("Timeline").attr("state", "playing"))
            .child(Element::new("Timeline").attr("state", "stopped"))
            .document();
        assert!(
            doc.ends_with(
                "<MediaContainer><Timeline state=\"playing\"/><Timeline state=\"stopped\"/></MediaContainer>"
            ),
            "{doc}"
        );
    }

    #[test]
    fn a_control_character_is_dropped_rather_than_written_out() {
        let doc = Element::new("Timeline")
            .attr("title", "bell\u{7}here")
            .document();
        assert!(doc.contains("title=\"bellhere\""), "{doc}");
    }
}

#[cfg(test)]
mod document {
    use super::*;
    use crate::plex::timeline::Queued;

    fn target() -> Target {
        Target::new("server-1", "https://pms.example.com:32400")
    }

    fn now(kind: Kind) -> Snapshot {
        Snapshot {
            kind,
            rating_key: "20472".into(),
            key: "/library/metadata/20472".into(),
            time_ms: 61_000,
            duration_ms: 2_700_000,
            paused: false,
            queued: None,
        }
    }

    /// The one `Timeline` element for this media type, as raw text.
    fn one(document: &str, kind: &str) -> String {
        document
            .split("<Timeline ")
            .find(|part| part.starts_with(&format!("type=\"{kind}\"")))
            .unwrap_or_else(|| panic!("no {kind} timeline in {document}"))
            .to_string()
    }

    #[test]
    fn nothing_playing_reports_every_type_as_stopped() {
        let document = timeline(&target(), None, 100, None);
        for kind in ["video", "music", "photo"] {
            assert!(one(&document, kind).contains("state=\"stopped\""), "{kind}");
        }
    }

    #[test]
    fn the_timeline_says_where_the_item_lives_so_a_controller_can_follow_it() {
        let video = one(
            &timeline(&target(), Some(&now(Kind::Video)), 100, None),
            "video",
        );
        assert!(video.contains("state=\"playing\""), "{video}");
        assert!(video.contains("ratingKey=\"20472\""), "{video}");
        assert!(video.contains("key=\"/library/metadata/20472\""), "{video}");
        assert!(video.contains("machineIdentifier=\"server-1\""), "{video}");
        assert!(video.contains("address=\"pms.example.com\""), "{video}");
        assert!(video.contains("port=\"32400\""), "{video}");
        assert!(video.contains("time=\"61000\""), "{video}");
        assert!(video.contains("duration=\"2700000\""), "{video}");
        assert!(video.contains("seekRange=\"0-2700000\""), "{video}");
    }

    /// A controller stepping through what is playing steps through the server's queue,
    /// so the timeline has to name the queue rather than the one item in front of it.
    #[test]
    fn a_queued_item_points_the_controller_at_the_queue_and_not_at_itself() {
        let mut snapshot = now(Kind::Video);
        snapshot.queued = Some(Queued {
            queue_id: 1684,
            version: 1,
            item_id: 22277,
        });

        let video = one(&timeline(&target(), Some(&snapshot), 100, None), "video");
        assert!(
            video.contains("containerKey=\"/playQueues/1684\""),
            "{video}"
        );
        assert!(video.contains("playQueueID=\"1684\""), "{video}");
        assert!(video.contains("playQueueVersion=\"1\""), "{video}");
        assert!(video.contains("playQueueItemID=\"22277\""), "{video}");
    }

    /// Without a queue the item is the only container there is, and a controller given
    /// an empty or missing one has nowhere to step.
    #[test]
    fn an_item_played_on_its_own_is_its_own_container() {
        let video = one(
            &timeline(&target(), Some(&now(Kind::Video)), 100, None),
            "video",
        );
        assert!(
            video.contains("containerKey=\"/library/metadata/20472\""),
            "{video}"
        );
        assert!(!video.contains("playQueueID"), "{video}");
    }

    #[test]
    fn only_the_type_being_played_is_active() {
        let document = timeline(&target(), Some(&now(Kind::Music)), 100, None);
        assert!(one(&document, "music").contains("state=\"playing\""));
        assert!(one(&document, "video").contains("state=\"stopped\""));
    }

    #[test]
    fn music_and_video_put_the_controller_in_different_places() {
        let video = timeline(&target(), Some(&now(Kind::Video)), 100, None);
        assert!(video.contains("location=\"fullScreenVideo\""));

        let music = timeline(&target(), Some(&now(Kind::Music)), 100, None);
        assert!(music.contains("location=\"fullScreenMusic\""));
    }

    #[test]
    fn an_item_of_unknown_length_offers_no_scrubber_to_seek_with() {
        let snapshot = Snapshot {
            duration_ms: 0,
            ..now(Kind::Video)
        };
        let video = one(&timeline(&target(), Some(&snapshot), 100, None), "video");
        assert!(!video.contains("duration="), "{video}");
        assert!(!video.contains("seekRange="), "{video}");
        assert!(!video.contains("seekTo"), "{video}");
        // Everything that does not need a length still works.
        assert!(video.contains("playPause"), "{video}");
    }

    #[test]
    fn the_command_number_is_echoed_back_when_there_is_one() {
        assert!(timeline(&target(), None, 100, Some(7)).contains("commandID=\"7\""));
        assert!(!timeline(&target(), None, 100, None).contains("commandID"));
    }

    #[test]
    fn resources_describe_the_player_the_same_way_discovery_does() {
        let document = resources(&Player::new("player-1", "workshop", 3005));
        assert!(
            document.contains("machineIdentifier=\"player-1\""),
            "{document}"
        );
        assert!(document.contains("title=\"workshop\""), "{document}");
        assert!(
            document.contains("protocolCapabilities=\"timeline,playback,navigation\""),
            "{document}"
        );
    }
}
