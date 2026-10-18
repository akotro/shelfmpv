use std::collections::{HashMap, HashSet, VecDeque};

use crate::media::Item;

const CAPACITY: usize = 64;

#[derive(Default)]
pub struct Detail {
    pub key: String,
    pub item: Item,
    pub contents: Vec<Item>,
}

pub type Details = Bounded<Detail, CAPACITY>;

pub struct Bounded<V, const CAP: usize> {
    ready: HashMap<String, V>,
    order: VecDeque<String>,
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
