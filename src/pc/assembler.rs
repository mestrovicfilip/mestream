//! Puts pictures back together from their parts, in order.
//!
//! A lost part is worked out from the spare ones that come with each picture
//! (see `repair`). If too much is lost for that, the parts are asked for
//! again, and only when that fails too is the PC asked to start over.

use super::protocol::{ALL_PARTS, Part, Request};
use super::repair;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Parts may overtake each other; one this late counts as lost.
const LATE: Duration = Duration::from_millis(2);
/// The end of the newest picture is given this long to arrive by itself.
const ARRIVING: Duration = Duration::from_millis(10);
/// Time a request and its answer are given before asking again: half as much
/// again as they usually take, within these limits.
const ASK_AGAIN_MIN: Duration = Duration::from_millis(10);
const ASK_AGAIN_MAX: Duration = Duration::from_millis(60);
/// A picture still incomplete after this long, or after three round trips, is
/// given up on.
const GIVE_UP: Duration = Duration::from_millis(90);
/// How often a complete picture is asked for while waiting for one.
const KEYFRAME_AGAIN: Duration = Duration::from_millis(200);
/// Pictures further ahead than this mean we have lost track.
const MAX_AHEAD: u32 = 60;

/// A complete encoded picture.
pub struct Picture {
    pub data: Vec<u8>,
    /// When its first part arrived.
    pub arrival: Instant,
    pub timestamp: u32,
    pub preparation: u16,
    pub keyframe: bool,
}

/// Requests made for a picture.
#[derive(Clone, Copy, Default)]
struct Asked {
    last: Option<Instant>,
    /// Set while exactly one request is out, so its answer can be timed.
    timing: Option<Instant>,
}

impl Asked {
    fn again(&mut self, now: Instant) {
        self.timing = self.last.is_none().then_some(now);
        self.last = Some(now);
    }
}

struct Pending {
    /// The picture's own parts, then the spare ones.
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    /// The highest part seen so far: everything before it should be here.
    highest: usize,
    about: Part,
    arrival: Instant,
    asked: Asked,
}

/// A picture of which nothing has arrived, known only from its successors.
struct Absent {
    noticed: Instant,
    asked: Asked,
}

#[derive(Default)]
pub struct Assembler {
    pending: BTreeMap<u32, Pending>,
    absent: BTreeMap<u32, Absent>,
    /// The picture to hand out next; `None` until a complete picture came.
    next: Option<u32>,
    newest: Option<u32>,
    keyframe_asked: Option<Instant>,
    /// How long an answer usually takes.
    round_trip: Duration,
    /// Parts that had to be asked for.
    pub lost: u64,
    /// Pictures made whole with spare parts.
    pub repaired: u64,
}

impl Pending {
    fn new(about: Part, now: Instant, asked: Asked) -> Self {
        let count = usize::from(about.count);
        let parts = vec![None; count + repair::spares_for(count)];
        Self { parts, received: 0, highest: 0, about, arrival: now, asked }
    }

    fn count(&self) -> usize {
        usize::from(self.about.count)
    }

    /// Any parts will do, as long as there are as many as the picture has.
    fn is_enough(&self) -> bool {
        self.received >= self.count()
    }

    fn needs_repair(&self) -> bool {
        self.parts[..self.count()].iter().any(Option::is_none)
    }

    fn into_picture(mut self) -> Picture {
        let count = self.count();
        if self.needs_repair() {
            repair::restore(&mut self.parts, count);
        }
        let mut data: Vec<u8> = self.parts.into_iter().take(count).flatten().flatten().collect();
        data.truncate(self.about.size as usize);
        Picture {
            data,
            arrival: self.arrival,
            timestamp: self.about.timestamp,
            preparation: self.about.preparation,
            keyframe: self.about.keyframe,
        }
    }
}

fn due(asked: Option<Instant>, now: Instant, again: Duration) -> bool {
    asked.is_none_or(|at| now.duration_since(at) >= again)
}

impl Assembler {
    /// Takes in one part and returns the pictures that are now ready.
    pub fn add(&mut self, part: Part, bytes: &[u8], now: Instant) -> Vec<Picture> {
        if let Some(next) = self.next {
            if part.frame.abs_diff(next) > MAX_AHEAD {
                self.start_over(); // far off: the PC has begun counting anew
            } else if part.frame < next {
                return Vec::new(); // sent again although it had arrived after all
            }
        }
        if let (Some(next), Some(newest)) = (self.next, self.newest) {
            for frame in newest.max(next.saturating_sub(1)) + 1..part.frame {
                self.absent.insert(frame, Absent { noticed: now, asked: Asked::default() });
            }
        }
        self.newest = self.newest.max(Some(part.frame));
        let asked = self.absent.remove(&part.frame).map(|absent| absent.asked).unwrap_or_default();

        let pending = self.pending.entry(part.frame).or_insert_with(|| Pending::new(part, now, asked));
        let index = usize::from(part.index);
        if let Some(slot) = pending.parts.get_mut(index)
            && slot.is_none()
        {
            *slot = Some(bytes.to_vec());
            pending.received += 1;
            pending.highest = pending.highest.max(index);
            if let Some(asked) = pending.asked.timing.take() {
                self.round_trip = (self.round_trip * 7 + now.duration_since(asked)) / 8;
            }
        }
        self.ready()
    }

    fn ready(&mut self) -> Vec<Picture> {
        if self.next.is_none() {
            // Begin at the newest complete picture that needs no earlier one.
            let start = self.pending.iter().rev().find(|(_, p)| p.about.keyframe && p.is_enough()).map(|(f, _)| *f);
            let Some(start) = start else {
                // Whatever came before a keyframe that is on its way is of no use.
                while self.pending.len() > MAX_AHEAD as usize {
                    self.pending.pop_first();
                }
                return Vec::new();
            };
            self.pending = self.pending.split_off(&start);
            self.next = Some(start);
            self.keyframe_asked = None;
        }
        let mut pictures = Vec::new();
        while let Some(next) = self.next
            && self.pending.get(&next).is_some_and(Pending::is_enough)
            && let Some(pending) = self.pending.remove(&next)
        {
            self.repaired += u64::from(pending.needs_repair());
            pictures.push(pending.into_picture());
            self.next = Some(next + 1);
        }
        pictures
    }

    /// Forgets everything and waits for a complete picture.
    pub fn start_over(&mut self) {
        self.pending.clear();
        self.absent.clear();
        self.next = None;
        self.newest = None;
        self.keyframe_asked = None;
    }

    /// True while pictures are missing something, so `requests` should be
    /// called again soon.
    pub fn has_gaps(&self) -> bool {
        !self.absent.is_empty() || !self.pending.is_empty()
    }

    /// What to ask the PC for right now.
    pub fn requests(&mut self, now: Instant) -> Vec<Request> {
        let Some(next) = self.next else { return self.keyframe_request(now) };

        let give_up = GIVE_UP.max(self.round_trip * 3);
        let hopeless = self.pending.get(&next).is_some_and(|p| now.duration_since(p.arrival) > give_up)
            || self.absent.get(&next).is_some_and(|a| now.duration_since(a.noticed) > give_up);
        if hopeless {
            self.start_over();
            return self.keyframe_request(now);
        }

        let ask_again = (self.round_trip * 3 / 2).clamp(ASK_AGAIN_MIN, ASK_AGAIN_MAX);
        let mut requests = Vec::new();
        for (&frame, absent) in &mut self.absent {
            if now.duration_since(absent.noticed) >= LATE && due(absent.asked.last, now, ask_again) {
                absent.asked.again(now);
                self.lost += 1;
                requests.push(Request::Resend { frame, parts: vec![ALL_PARTS] });
            }
        }
        let newest = self.newest;
        for (&frame, pending) in &mut self.pending {
            // The end of the newest picture may simply still be on its way.
            let arriving = newest == Some(frame) && now.duration_since(pending.arrival) < ARRIVING;
            let to_come = if arriving { pending.parts.len() - 1 - pending.highest } else { 0 };
            if pending.received + to_come >= pending.count()
                || now.duration_since(pending.arrival) < LATE
                || !due(pending.asked.last, now, ask_again)
            {
                continue;
            }
            let expected = if arriving { pending.highest.min(pending.count()) } else { pending.count() };
            let parts: Vec<u16> =
                (0..expected).filter(|&index| pending.parts[index].is_none()).map(|index| index as u16).collect();
            pending.asked.again(now);
            self.lost += parts.len() as u64;
            requests.push(Request::Resend { frame, parts });
        }
        requests
    }

    fn keyframe_request(&mut self, now: Instant) -> Vec<Request> {
        if !due(self.keyframe_asked, now, KEYFRAME_AGAIN) {
            return Vec::new();
        }
        self.keyframe_asked = Some(now);
        vec![Request::Keyframe]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn part(frame: u32, index: u16, count: u16, keyframe: bool) -> Part {
        Part { frame, index, count, size: u32::from(count), timestamp: frame * 1500, preparation: 0, keyframe }
    }

    /// Adds a part whose content is its own number, and returns the finished pictures' bytes.
    fn add(a: &mut Assembler, frame: u32, index: u16, count: u16, keyframe: bool, now: Instant) -> Vec<Vec<u8>> {
        a.add(part(frame, index, count, keyframe), &[index as u8], now).into_iter().map(|p| p.data).collect()
    }

    /// An assembler that has just shown picture 0.
    fn playing(now: Instant) -> Assembler {
        let mut a = Assembler::default();
        assert_eq!(add(&mut a, 0, 0, 1, true, now).len(), 1);
        a
    }

    #[test]
    fn nothing_is_shown_before_a_complete_picture_to_start_from() {
        let now = Instant::now();
        let mut a = Assembler::default();
        assert!(add(&mut a, 5, 0, 1, false, now).is_empty());
        assert_eq!(a.requests(now), vec![Request::Keyframe]);
        assert!(a.requests(now + MS).is_empty(), "asked only just now");
        assert!(add(&mut a, 6, 0, 2, true, now).is_empty());
        assert_eq!(add(&mut a, 6, 1, 2, true, now), vec![vec![0, 1]]);
        assert_eq!(add(&mut a, 7, 0, 1, false, now).len(), 1);
    }

    #[test]
    fn parts_in_the_wrong_order_are_sorted_without_asking() {
        let now = Instant::now();
        let mut a = playing(now);
        assert!(add(&mut a, 1, 2, 3, false, now).is_empty());
        assert!(a.requests(now + MS).is_empty(), "they may still be on their way");
        add(&mut a, 1, 0, 3, false, now + MS);
        assert_eq!(add(&mut a, 1, 1, 3, false, now + MS), vec![vec![0, 1, 2]]);
        assert_eq!(a.lost, 0);
        assert!(!a.has_gaps());
    }

    #[test]
    fn a_lost_part_is_asked_for_and_later_pictures_wait_for_it() {
        let now = Instant::now();
        let mut a = playing(now);
        add(&mut a, 1, 0, 3, false, now);
        add(&mut a, 1, 2, 3, false, now);
        assert!(add(&mut a, 2, 0, 1, false, now + MS).is_empty(), "picture 2 needs picture 1");
        assert_eq!(a.requests(now + 3 * MS), vec![Request::Resend { frame: 1, parts: vec![1] }]);
        assert!(a.requests(now + 5 * MS).is_empty(), "the answer needs time");
        assert_eq!(add(&mut a, 1, 1, 3, false, now + 6 * MS), vec![vec![0, 1, 2], vec![0]]);
    }

    #[test]
    fn a_lost_part_is_worked_out_from_a_spare_without_asking() {
        let now = Instant::now();
        let mut a = playing(now);
        let parts: [&[u8]; 3] = [&[10], &[20], &[30]];
        let spares = repair::spares(parts.into_iter());
        a.add(part(1, 0, 3, false), parts[0], now);
        a.add(part(1, 2, 3, false), parts[2], now);
        assert!(a.requests(now + 3 * MS).is_empty(), "the spare may still come");
        let pictures = a.add(part(1, 3, 3, false), &spares[0], now + 4 * MS);
        assert_eq!(pictures[0].data, [10, 20, 30]);
        assert_eq!((a.repaired, a.lost), (1, 0));
    }

    #[test]
    fn a_slow_network_is_not_asked_twice_for_the_same_part() {
        let now = Instant::now();
        let mut a = playing(now);
        // Every answer takes 30 ms.
        let mut at = now;
        for frame in 1..30 {
            add(&mut a, frame, 0, 3, false, at);
            at += 12 * MS;
            assert!(!a.requests(at).is_empty());
            at += 30 * MS;
            add(&mut a, frame, 1, 3, false, at);
            assert_eq!(add(&mut a, frame, 2, 3, false, at).len(), 1);
        }
        add(&mut a, 30, 0, 3, false, at);
        assert_eq!(a.requests(at + 12 * MS).len(), 1);
        assert!(a.requests(at + 45 * MS).is_empty(), "the answer is due only now");
        assert_eq!(a.requests(at + 60 * MS).len(), 1);
    }

    #[test]
    fn a_picture_lost_whole_is_noticed_from_the_next_one() {
        let now = Instant::now();
        let mut a = playing(now);
        assert!(add(&mut a, 2, 0, 1, false, now).is_empty());
        assert_eq!(a.requests(now + 3 * MS), vec![Request::Resend { frame: 1, parts: vec![ALL_PARTS] }]);
        assert_eq!(add(&mut a, 1, 0, 1, false, now + 5 * MS).len(), 2);
        assert!(!a.has_gaps());
    }

    #[test]
    fn what_cannot_be_recovered_is_replaced_by_a_fresh_start() {
        let now = Instant::now();
        let mut a = playing(now);
        add(&mut a, 1, 0, 2, false, now);
        assert_eq!(a.requests(now + 100 * MS), vec![Request::Keyframe]);
        assert!(add(&mut a, 2, 0, 1, false, now + 101 * MS).is_empty());
        assert_eq!(add(&mut a, 3, 0, 1, true, now + 110 * MS).len(), 1);
    }

    #[test]
    fn a_pc_that_starts_counting_anew_is_followed() {
        let now = Instant::now();
        let mut a = Assembler::default();
        assert_eq!(add(&mut a, 5000, 0, 1, true, now).len(), 1);
        assert_eq!(add(&mut a, 0, 0, 1, true, now).len(), 1);
        assert_eq!(add(&mut a, 1, 0, 1, false, now).len(), 1);
    }

    #[test]
    fn a_part_that_arrives_twice_is_harmless() {
        let now = Instant::now();
        let mut a = playing(now);
        add(&mut a, 1, 0, 2, false, now);
        add(&mut a, 1, 0, 2, false, now);
        assert_eq!(add(&mut a, 1, 1, 2, false, now), vec![vec![0, 1]]);
        assert!(add(&mut a, 1, 1, 2, false, now).is_empty());
        assert!(!a.has_gaps());
    }
}
