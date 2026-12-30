//! Puts the console's video packets back in order and notices the missing
//! ones, so they can be asked for again before the picture is given up.
//!
//! A picture builds on the one before it. Without this, a single lost packet
//! freezes the image until the console has sent a complete new one.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long a missing packet is waited for. Past this, asking for a complete
/// new picture gets the image moving sooner.
const PATIENCE: Duration = Duration::from_millis(60);
/// A request, or the answer to it, can get lost too.
const ASK_AGAIN: Duration = Duration::from_millis(15);
/// A console that never answers is not worth waiting for: then only packets
/// that overtook each other on the way get this long to turn up...
const PATIENCE_UNANSWERED: Duration = Duration::from_millis(5);
/// ...after this many packets in a row were asked for in vain.
const UNANSWERED: u32 = 20;
/// A jump further ahead than this is a new beginning, not a loss.
const LONGEST_GAP: usize = 512;

enum Place<T> {
    Here(T),
    Missing { since: Instant, asked: Option<Instant> },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Next<T> {
    Packet(T),
    /// This many packets are not coming any more.
    Lost(u64),
}

/// Packets that have arrived but cannot be used yet. The first place is
/// always the packet that is due next.
pub struct Queue<T> {
    due: Option<u16>,
    places: VecDeque<Place<T>>,
    /// Packets given up since one last came after being asked for.
    in_vain: u32,
    /// Missing packets that arrived after all.
    pub repaired: u64,
}

impl<T> Queue<T> {
    pub fn new() -> Self {
        Self { due: None, places: VecDeque::new(), in_vain: 0, repaired: 0 }
    }

    pub fn push(&mut self, number: u16, packet: T, now: Instant) {
        let due = *self.due.get_or_insert(number);
        let ahead = usize::from(number.wrapping_sub(due));
        if ahead >= 0x8000 {
            // A second copy, or an answer that came after we had given up.
            // Either way the console does answer.
            self.in_vain = 0;
            return;
        }
        if ahead > LONGEST_GAP {
            // Everything up to here is given up by `next`, being long overdue.
            let long_ago = now.checked_sub(PATIENCE).unwrap_or(now);
            self.places.clear();
            self.places.push_back(Place::Missing { since: long_ago, asked: None });
            self.due = Some(number.wrapping_sub(1));
            self.places.push_back(Place::Here(packet));
            return;
        }
        while self.places.len() <= ahead {
            self.places.push_back(Place::Missing { since: now, asked: None });
        }
        if let Place::Missing { since, .. } = self.places[ahead] {
            if since != now {
                self.repaired += 1;
                self.in_vain = 0;
            }
            self.places[ahead] = Place::Here(packet);
        }
    }

    fn patience(&self) -> Duration {
        if self.in_vain >= UNANSWERED { PATIENCE_UNANSWERED } else { PATIENCE }
    }

    /// What can be passed on, in order. `None` while waiting for a packet.
    pub fn next(&mut self, now: Instant) -> Option<Next<T>> {
        let patience = self.patience();
        let mut lost = 0;
        while let Some(Place::Missing { since, .. }) = self.places.front()
            && now.duration_since(*since) >= patience
        {
            self.places.pop_front();
            lost += 1;
        }
        self.advance(lost);
        if lost > 0 {
            self.in_vain = self.in_vain.saturating_add(u32::from(lost));
            return Some(Next::Lost(lost.into()));
        }
        if !matches!(self.places.front(), Some(Place::Here(_))) {
            return None;
        }
        let Some(Place::Here(packet)) = self.places.pop_front() else { return None };
        self.advance(1);
        Some(Next::Packet(packet))
    }

    fn advance(&mut self, by: u16) {
        self.due = self.due.map(|due| due.wrapping_add(by));
    }

    /// The numbers of the packets to ask for now.
    pub fn wanted(&mut self, now: Instant) -> Vec<u16> {
        let Some(due) = self.due else { return Vec::new() };
        let mut wanted = Vec::new();
        for (index, place) in self.places.iter_mut().enumerate() {
            if let Place::Missing { asked, .. } = place
                && asked.is_none_or(|at| now.duration_since(at) >= ASK_AGAIN)
            {
                *asked = Some(now);
                wanted.push(due.wrapping_add(index as u16));
            }
        }
        wanted
    }

    /// When to look again if nothing arrives until then.
    pub fn deadline(&self) -> Option<Instant> {
        let patience = self.patience();
        self.places
            .iter()
            .filter_map(|place| match place {
                Place::Here(_) => None,
                Place::Missing { since, asked } => {
                    Some((*since + patience).min(asked.unwrap_or(*since) + ASK_AGAIN))
                }
            })
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    /// Everything that can be passed on now; `None` stands for a loss.
    fn drain(queue: &mut Queue<u16>, now: Instant) -> Vec<Option<u16>> {
        std::iter::from_fn(|| queue.next(now))
            .map(|next| match next {
                Next::Packet(number) => Some(number),
                Next::Lost(_) => None,
            })
            .collect()
    }

    #[test]
    fn packets_in_order_are_passed_on_at_once() {
        let (mut queue, now) = (Queue::new(), Instant::now());
        for number in [65_534, 65_535, 0, 1] {
            queue.push(number, number, now);
            assert_eq!(drain(&mut queue, now), [Some(number)]);
            assert_eq!((queue.wanted(now), queue.deadline()), (vec![], None));
        }
        assert_eq!(queue.repaired, 0);
    }

    #[test]
    fn a_missing_packet_is_asked_for_and_fits_back_in() {
        let (mut queue, now) = (Queue::new(), Instant::now());
        for number in [10, 11, 13, 14] {
            queue.push(number, number, now);
        }
        assert_eq!(drain(&mut queue, now), [Some(10), Some(11)]);
        assert_eq!(queue.wanted(now), [12]);
        assert_eq!(queue.wanted(now + ms(5)), [0u16; 0], "asked only just now");
        assert_eq!(queue.deadline(), Some(now + ASK_AGAIN));
        assert_eq!(queue.wanted(now + ASK_AGAIN), [12]);
        queue.push(12, 12, now + ms(20));
        assert_eq!(drain(&mut queue, now + ms(20)), [Some(12), Some(13), Some(14)]);
        assert_eq!(queue.repaired, 1);
    }

    #[test]
    fn a_packet_that_never_comes_is_given_up() {
        let (mut queue, now) = (Queue::new(), Instant::now());
        for number in [10, 13] {
            queue.push(number, number, now);
        }
        assert_eq!(drain(&mut queue, now), [Some(10)]);
        assert_eq!(drain(&mut queue, now + PATIENCE - ms(1)), []);
        assert_eq!(queue.next(now + PATIENCE), Some(Next::Lost(2)));
        assert_eq!(drain(&mut queue, now + PATIENCE), [Some(13)]);
        queue.push(11, 11, now + PATIENCE);
        assert_eq!(drain(&mut queue, now + PATIENCE), [], "too late to be of use");
    }

    #[test]
    fn a_console_that_does_not_answer_is_not_waited_for() {
        let (mut queue, now) = (Queue::new(), Instant::now());
        queue.push(0, 0, now);
        queue.push(UNANSWERED as u16 + 1, 1, now);
        assert_eq!(drain(&mut queue, now + PATIENCE).len(), 3);
        queue.push(100, 100, now);
        assert_eq!(queue.deadline(), Some(now + PATIENCE_UNANSWERED));
        // One answer, however late, and it is trusted again.
        queue.push(5, 5, now);
        assert_eq!(queue.patience(), PATIENCE);
    }

    #[test]
    fn a_far_jump_is_a_new_beginning() {
        let (mut queue, now) = (Queue::new(), Instant::now() + ms(1000));
        queue.push(10, 10, now);
        assert_eq!(drain(&mut queue, now), [Some(10)]);
        queue.push(5000, 5000, now);
        assert_eq!(drain(&mut queue, now), [None, Some(5000)]);
        queue.push(5001, 5001, now);
        assert_eq!(drain(&mut queue, now), [Some(5001)]);
    }
}
