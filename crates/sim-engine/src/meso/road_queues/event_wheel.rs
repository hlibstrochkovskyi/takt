use super::{DAY_MS, NONE};
use crate::common::SECONDS_PER_DAY;

/// Two-level calendar queue with millisecond resolution. Every id has at most one pending event,
/// so buckets are intrusive linked lists: one head per second of the day, and one head per
/// millisecond of the current second. Events pop in ascending `(time_ms, id)` order.
pub(super) struct EventWheel {
    sec_head: Vec<u32>,
    fine_head: [u32; 1000],
    fine_mask: [u64; 16],
    event_next: Vec<u32>,
    event_time: Vec<u32>,
    /// Ids sharing the current millisecond, sorted descending.
    ms_buf: Vec<u32>,
    now_s: usize,
    cur_word: usize,
    cur_ms: usize,
}

impl EventWheel {
    pub(super) fn new() -> Self {
        Self {
            sec_head: vec![NONE; SECONDS_PER_DAY as usize],
            fine_head: [NONE; 1000],
            fine_mask: [0u64; 16],
            event_next: Vec::new(),
            event_time: Vec::new(),
            ms_buf: Vec::with_capacity(64),
            now_s: 0,
            cur_word: 0,
            cur_ms: 0,
        }
    }

    pub(super) fn reset(&mut self, num_cars: usize) {
        self.now_s = 0;
        self.cur_word = 0;
        self.cur_ms = 0;
        self.ms_buf.clear();
        for w in 0..16 {
            let mut bits = self.fine_mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                self.fine_head[(w << 6) + tz] = NONE;
                bits &= bits - 1;
            }
            self.fine_mask[w] = 0;
        }
        self.sec_head.fill(NONE);
        self.event_next.clear();
        self.event_next.resize(num_cars, NONE);
        self.event_time.clear();
        self.event_time.resize(num_cars, 0);
    }

    #[inline]
    fn push_fine(&mut self, ms: usize, car: u32) {
        // The millisecond being drained lives in `ms_buf`, which stays sorted descending.
        if !self.ms_buf.is_empty() && ms == self.cur_ms {
            if car <= *self.ms_buf.last().unwrap() {
                self.ms_buf.push(car);
            } else {
                let pos = self.ms_buf.partition_point(|&x| x > car);
                self.ms_buf.insert(pos, car);
            }
            return;
        }
        let head = self.fine_head[ms];
        self.event_next[car as usize] = head;
        self.fine_head[ms] = car;
        if head == NONE {
            let w = ms >> 6;
            self.fine_mask[w] |= 1u64 << (ms & 63);
            if w < self.cur_word {
                self.cur_word = w;
            }
        }
    }

    #[inline]
    pub(super) fn schedule(&mut self, time: u32, car: u32) {
        if time >= DAY_MS {
            return;
        }
        self.event_time[car as usize] = time;
        let bucket = (time / 1000) as usize;
        if bucket == self.now_s {
            self.push_fine((time % 1000) as usize, car);
        } else {
            debug_assert!(bucket > self.now_s);
            let head = self.sec_head[bucket];
            self.event_next[car as usize] = head;
            self.sec_head[bucket] = car;
        }
    }

    #[inline]
    pub(super) fn pop(&mut self) -> Option<(u32, u32)> {
        if let Some(car) = self.ms_buf.pop() {
            return Some((self.now_s as u32 * 1000 + self.cur_ms as u32, car));
        }
        loop {
            while self.cur_word < 16 {
                let bits = self.fine_mask[self.cur_word];
                if bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    let ms = (self.cur_word << 6) + tz;
                    let first = self.fine_head[ms];
                    self.fine_head[ms] = NONE;
                    self.fine_mask[self.cur_word] = bits & !(1u64 << tz);
                    let nxt = self.event_next[first as usize];
                    self.cur_ms = ms;
                    if nxt == NONE {
                        return Some((self.now_s as u32 * 1000 + ms as u32, first));
                    }
                    self.ms_buf.push(first);
                    let mut c = nxt;
                    while c != NONE {
                        self.ms_buf.push(c);
                        c = self.event_next[c as usize];
                    }
                    self.ms_buf.sort_unstable_by(|a, b| b.cmp(a));
                    let car = self.ms_buf.pop().unwrap();
                    return Some((self.now_s as u32 * 1000 + ms as u32, car));
                }
                self.cur_word += 1;
            }
            self.now_s += 1;
            while self.now_s < SECONDS_PER_DAY as usize && self.sec_head[self.now_s] == NONE {
                self.now_s += 1;
            }
            if self.now_s >= SECONDS_PER_DAY as usize {
                return None;
            }
            self.cur_word = 16;
            let base_ms = self.now_s as u32 * 1000;
            let mut c = self.sec_head[self.now_s];
            self.sec_head[self.now_s] = NONE;
            while c != NONE {
                let nxt = self.event_next[c as usize];
                let ms = (self.event_time[c as usize] - base_ms) as usize;
                let head = self.fine_head[ms];
                self.event_next[c as usize] = head;
                self.fine_head[ms] = c;
                if head == NONE {
                    let w = ms >> 6;
                    self.fine_mask[w] |= 1u64 << (ms & 63);
                    if w < self.cur_word {
                        self.cur_word = w;
                    }
                }
                c = nxt;
            }
        }
    }
}
