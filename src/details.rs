//! Full metadata for items a listing described only in part.
//!
//! A library listing carries `Media` and `Part` but not the `Stream` records under them,
//! so anything that lives on a stream - dynamic range above all - is missing for most of
//! what is on screen. Which listings leave streams out is the server's business and is
//! not consistent: the Continue Watching shelf sends them, the Recently Added in Movies
//! shelf on the same screen does not, and search never does whatever it is asked.
//!
//! Rather than pay for streams on every row of every page, the one item being looked at
//! is fetched in full when it is looked at. Shaped after [`crate::ui::poster::Posters`],
//! which has the same job for artwork.
//!
//! An album is short in a different way: it is not a file, so it has no streams to be
//! missing, and no listing says how many tracks are on one. What it is made of is fetched
//! alongside it, so the panel can say what its tracks are where they are all the same.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::media::Item;

/// Items kept around. Walking a long library would otherwise accumulate every item ever
/// selected.
const CAPACITY: usize = 64;

/// One item, as fully as the server will describe it.
#[derive(Default)]
pub struct Detail {
    pub key: String,
    pub item: Item,
    /// What the item is made of, for something that is made of files rather than being
    /// one. Empty for anything with a file of its own, which describes itself.
    pub contents: Vec<Item>,
}

pub type Details = Bounded<Detail, CAPACITY>;

/// Whatever is fetched per key and drawn on redraw: at most `CAP` of them, the oldest
/// dropped first.
pub struct Bounded<V, const CAP: usize> {
    ready: HashMap<String, V>,
    /// Insertion order, for evicting the oldest once `CAP` is passed.
    order: VecDeque<String>,
    /// Every key requested so far, whether or not it produced anything, so a key the
    /// server has nothing for is asked about once rather than on every redraw.
    asked: HashSet<String>,
}

impl<V, const CAP: usize> Default for Bounded<V, CAP> {
    fn default() -> Self {
        Self {
            ready: HashMap::new(),
            order: VecDeque::new(),
            asked: HashSet::new(),
        }
    }
}

impl<V, const CAP: usize> Bounded<V, CAP> {
    /// Whether this key is worth a fetch. Marks it as asked, so a caller that checks on
    /// every redraw still only fires one request.
    pub fn claim(&mut self, key: &str) -> bool {
        self.asked.insert(key.to_string())
    }

    pub fn insert(&mut self, key: String, value: V) {
        self.order.push_back(key.clone());
        self.ready.insert(key, value);

        while self.order.len() > CAP {
            if let Some(old) = self.order.pop_front() {
                self.ready.remove(&old);
                self.asked.remove(&old);
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.ready.get(key)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.ready.get_mut(key)
    }

    /// Rating keys are only unique within one server, so everything held has to go when
    /// the server changes.
    pub fn clear(&mut self) {
        self.ready.clear();
        self.order.clear();
        self.asked.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &str) -> Item {
        Item {
            title: Some(title.to_string()),
            ..Item::default()
        }
    }

    fn detail(key: &str, title: &str) -> Detail {
        Detail {
            key: key.to_string(),
            item: item(title),
            contents: Vec::new(),
        }
    }

    /// A caller that asks on every redraw must still only fetch once, including for an
    /// item the server turned out to have nothing more to say about.
    #[test]
    fn an_item_is_asked_about_once_however_often_it_is_looked_at() {
        let mut details = Details::default();

        assert!(details.claim("21192"), "nobody has asked yet");
        assert!(
            !details.claim("21192"),
            "the second look must not fetch again"
        );
        assert!(
            !details.claim("21192"),
            "and an answer never arriving does not reopen the question"
        );
        assert!(
            details.claim("10137"),
            "a different item is its own question"
        );
    }

    /// Walking a long library must not accumulate every item ever selected, and an item
    /// dropped that way becomes askable again rather than staying silently claimed.
    #[test]
    fn the_oldest_items_are_dropped_once_enough_have_been_looked_at() {
        let mut details = Details::default();
        for n in 0..CAPACITY + 2 {
            let key = n.to_string();
            details.claim(&key);
            details.insert(key.clone(), detail(&key, &format!("item {n}")));
        }

        assert!(details.get("0").is_none(), "the oldest two are gone");
        assert!(details.get("1").is_none());
        assert!(details.get("2").is_some(), "the rest are still here");
        assert_eq!(
            details
                .get(&(CAPACITY + 1).to_string())
                .and_then(|held| held.item.title.as_deref()),
            Some(&*format!("item {}", CAPACITY + 1)),
        );
        assert!(
            details.claim("0"),
            "an item dropped to make room can be asked about again"
        );
    }

    /// Rating keys mean nothing on a server they did not come from, so switching servers
    /// must not leave the previous one's items behind to be drawn under the same keys.
    #[test]
    fn nothing_survives_a_change_of_server() {
        let mut details = Details::default();
        details.claim("21192");
        details.insert("21192".into(), detail("21192", "Tony"));

        details.clear();

        assert!(details.get("21192").is_none());
        assert!(
            details.claim("21192"),
            "the key is free to be asked about on the new server"
        );
    }
}
