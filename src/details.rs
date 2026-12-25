use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::media::Item;

const CAPACITY: usize = 64;

const TRIES: u32 = 3;
const RETRY: Duration = Duration::from_secs(5);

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
    asked: HashMap<String, Asked>,
    round: u64,
}

struct Asked {
    tries: u32,
    again: Option<Instant>,
}

impl<V, const CAP: usize> Default for Bounded<V, CAP> {
    fn default() -> Self {
        Self {
            ready: HashMap::new(),
            order: VecDeque::new(),
            asked: HashMap::new(),
            round: 0,
        }
    }
}

impl<V, const CAP: usize> Bounded<V, CAP> {
    pub fn claim(&mut self, key: &str) -> bool {
        self.claim_at(key, Instant::now())
    }

    fn claim_at(&mut self, key: &str, now: Instant) -> bool {
        match self.asked.get_mut(key) {
            None => {
                let asked = Asked {
                    tries: 1,
                    again: None,
                };
                self.asked.insert(key.to_string(), asked);
                true
            }
            Some(asked) => {
                let again = asked.again.take_if(|at| *at <= now).is_some();
                asked.tries += u32::from(again);
                again
            }
        }
    }

    /// Named by whoever asks and handed back with the answer: one from before the last
    /// `clear` is about another server, or older than the change that cleared it.
    pub fn round(&self) -> u64 {
        self.round
    }

    pub fn failed(&mut self, key: &str) {
        self.failed_at(key, Instant::now());
    }

    fn failed_at(&mut self, key: &str, now: Instant) {
        if let Some(asked) = self.asked.get_mut(key) {
            asked.again = (asked.tries < TRIES).then(|| now + RETRY * asked.tries);
        }
    }

    pub fn insert(&mut self, key: String, value: V) {
        if self.ready.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
        }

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
        self.round += 1;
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
    fn an_answer_given_twice_takes_one_place() {
        let mut details = Details::default();
        for n in 0..CAPACITY {
            details.insert(n.to_string(), detail("", ""));
        }
        details.insert("5".into(), detail("5", "again"));
        assert!(details.get("0").is_some(), "nothing had to make room");
    }

    #[test]
    fn a_failure_is_asked_about_again_later_and_only_so_often() {
        let mut details = Details::default();
        let start = Instant::now();
        assert!(details.claim_at("1", start));
        details.failed_at("1", start);
        assert!(!details.claim_at("1", start), "not at once");
        assert!(details.claim_at("1", start + RETRY));
        assert!(
            !details.claim_at("1", start + RETRY * 9),
            "it is on its way"
        );
        details.failed_at("1", start + RETRY);
        assert!(details.claim_at("1", start + RETRY * 3));
        details.failed_at("1", start + RETRY * 3);
        assert!(
            !details.claim_at("1", start + RETRY * 99),
            "that was enough"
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
