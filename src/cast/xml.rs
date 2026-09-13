//! Just enough XML to answer Plex.
//!
//! Plex's player API speaks flat, attribute-only XML, so elements and attributes are
//! all there is to build. Escaping is the part that cannot be skipped: titles carry
//! ampersands and quotes, and an unescaped one turns a valid answer into a parse error
//! on the controller.

use std::fmt::Display;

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
