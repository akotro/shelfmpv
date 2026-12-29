use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::media::{Item, Key, ServerId};

const CAPACITY: usize = 64;

const TRIES: u32 = 3;
const RETRY: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Detail {
    pub item: Item,
    pub contents: Vec<Item>,
}

pub type Details = Bounded<Detail, CAPACITY>;

pub struct Bounded<V, const CAP: usize> {
    ready: HashMap<Key, V>,
    order: VecDeque<Key>,
    asked: HashMap<Key, Asked>,
    round: u64,
    /// How often each server was forgotten on its own.
    forgotten: HashMap<ServerId, u64>,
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
            forgotten: HashMap::new(),
        }
    }
}

impl<V, const CAP: usize> Bounded<V, CAP> {
    pub fn claim(&mut self, key: &Key) -> bool {
        self.claim_at(key, Instant::now())
    }

    fn claim_at(&mut self, key: &Key, now: Instant) -> bool {
        match self.asked.get_mut(key) {
            None => {
                let asked = Asked {
                    tries: 1,
                    again: None,
                };
                self.asked.insert(key.clone(), asked);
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
    /// `clear` or `forget` is about another server, or older than the change behind it.
    pub fn round(&self, server: ServerId) -> u64 {
        self.round + self.forgotten.get(&server).unwrap_or(&0)
    }

    pub fn failed(&mut self, key: &Key) {
        self.failed_at(key, Instant::now());
    }

    fn failed_at(&mut self, key: &Key, now: Instant) {
        if let Some(asked) = self.asked.get_mut(key) {
            asked.again = (asked.tries < TRIES).then(|| now + RETRY * asked.tries);
        }
    }

    pub fn insert(&mut self, key: Key, value: V) {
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

    pub fn get(&self, key: &Key) -> Option<&V> {
        self.ready.get(key)
    }

    pub fn get_mut(&mut self, key: &Key) -> Option<&mut V> {
        self.ready.get_mut(key)
    }

    pub fn clear(&mut self) {
        self.ready.clear();
        self.order.clear();
        self.asked.clear();
        self.round += 1;
    }

    pub fn forget(&mut self, server: ServerId) {
        self.ready.retain(|key, _| key.server != server);
        self.order.retain(|key| key.server != server);
        self.asked.retain(|key, _| key.server != server);
        *self.forgotten.entry(server).or_default() += 1;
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

    fn detail(title: &str) -> Detail {
        Detail {
            item: item(title),
            contents: Vec::new(),
        }
    }

    #[test]
    fn an_item_is_asked_about_once_however_often_it_is_looked_at() {
        let mut details = Details::default();

        assert!(
            details.claim(&Key::on_first("21192")),
            "nobody has asked yet"
        );
        assert!(
            !details.claim(&Key::on_first("21192")),
            "the second look must not fetch again"
        );
        assert!(
            !details.claim(&Key::on_first("21192")),
            "and an answer never arriving does not reopen the question"
        );
        assert!(
            details.claim(&Key::on_first("10137")),
            "a different item is its own question"
        );
    }

    #[test]
    fn the_oldest_items_are_dropped_once_enough_have_been_looked_at() {
        let mut details = Details::default();
        for n in 0..CAPACITY + 2 {
            let key = Key::on_first(&n.to_string());
            details.claim(&key);
            details.insert(key, detail(&format!("item {n}")));
        }

        assert!(
            details.get(&Key::on_first("0")).is_none(),
            "the oldest two are gone"
        );
        assert!(details.get(&Key::on_first("1")).is_none());
        assert!(
            details.get(&Key::on_first("2")).is_some(),
            "the rest are still here"
        );
        assert_eq!(
            details
                .get(&Key::on_first(&(CAPACITY + 1).to_string()))
                .and_then(|held| held.item.title.as_deref()),
            Some(&*format!("item {}", CAPACITY + 1)),
        );
        assert!(
            details.claim(&Key::on_first("0")),
            "an item dropped to make room can be asked about again"
        );
    }

    #[test]
    fn an_answer_given_twice_takes_one_place() {
        let mut details = Details::default();
        for n in 0..CAPACITY {
            details.insert(Key::on_first(&n.to_string()), detail(""));
        }
        details.insert(Key::on_first("5"), detail("again"));
        assert!(
            details.get(&Key::on_first("0")).is_some(),
            "nothing had to make room"
        );
    }

    #[test]
    fn a_failure_is_asked_about_again_later_and_only_so_often() {
        let mut details = Details::default();
        let start = Instant::now();
        assert!(details.claim_at(&Key::on_first("1"), start));
        details.failed_at(&Key::on_first("1"), start);
        assert!(!details.claim_at(&Key::on_first("1"), start), "not at once");
        assert!(details.claim_at(&Key::on_first("1"), start + RETRY));
        assert!(
            !details.claim_at(&Key::on_first("1"), start + RETRY * 9),
            "it is on its way"
        );
        details.failed_at(&Key::on_first("1"), start + RETRY);
        assert!(details.claim_at(&Key::on_first("1"), start + RETRY * 3));
        details.failed_at(&Key::on_first("1"), start + RETRY * 3);
        assert!(
            !details.claim_at(&Key::on_first("1"), start + RETRY * 99),
            "that was enough"
        );
    }

    #[test]
    fn forgetting_one_server_leaves_the_others_and_what_they_were_asked() {
        let mut details = Details::default();
        let (first, second) = (ServerId(0), ServerId(1));
        let on = |server| Key {
            server,
            id: "1".into(),
        };
        for server in [first, second] {
            details.claim(&on(server));
            details.insert(on(server), detail(""));
        }
        let before = [first, second].map(|server| details.round(server));

        details.forget(second);

        assert!(details.get(&on(first)).is_some());
        assert!(details.get(&on(second)).is_none());
        assert!(details.claim(&on(second)), "it can be asked about again");
        assert_eq!(details.round(first), before[0]);
        assert_ne!(details.round(second), before[1]);
    }

    #[test]
    fn nothing_survives_a_change_of_server() {
        let mut details = Details::default();
        details.claim(&Key::on_first("21192"));
        details.insert(Key::on_first("21192"), detail("Tony"));

        details.clear();

        assert!(details.get(&Key::on_first("21192")).is_none());
        assert!(
            details.claim(&Key::on_first("21192")),
            "the key is free to be asked about on the new server"
        );
    }
}
