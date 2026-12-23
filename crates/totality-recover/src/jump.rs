//! The order a long scan visits a disk in: coarse first, then finer. Pieces 0, n/2, n/4, 3n/4, ... so the whole disk has
//! been sampled early, a scan that is stopped has seen pieces everywhere rather than only the front, and a disk with its
//! file table in the middle shows results in the first minutes. Every piece is visited exactly once. The state is two
//! numbers, so a stopped scan can go on where it was.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Jump {
    n: u64,
    stride: u64,
    k: u64,
}

const NOT_STARTED: u64 = u64::MAX;

impl Jump {
    /// Over pieces `0..n`.
    pub fn new(n: u64) -> Jump {
        Jump { n, stride: NOT_STARTED, k: 0 }
    }

    /// The two numbers of [`Jump::state`], for a scan that was stopped. `None` when they cannot belong to a scan over `n` pieces.
    pub fn from_state(n: u64, stride: u64, k: u64) -> Option<Jump> {
        let ok = stride == NOT_STARTED || (stride == 0 && k == 1) || (stride.is_power_of_two() && stride <= n.next_power_of_two() && k % 2 == 1);
        ok.then_some(Jump { n, stride, k })
    }

    pub fn state(&self) -> (u64, u64) {
        (self.stride, self.k)
    }
}

impl Iterator for Jump {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        if self.n == 0 {
            return None;
        }
        if self.stride == NOT_STARTED {
            self.stride = self.n.next_power_of_two();
            self.k = 1;
            return Some(0);
        }
        loop {
            if self.stride == 0 {
                self.k = 1;
                return None;
            }
            let at = self.k.checked_mul(self.stride);
            match at {
                Some(i) if i < self.n => {
                    self.k += 2;
                    return Some(i);
                }
                _ => {
                    self.stride /= 2;
                    self.k = 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_piece_exactly_once() {
        for n in [0u64, 1, 2, 3, 7, 8, 9, 10, 100, 1000, 1023, 1024, 1025, 4097] {
            let v: Vec<u64> = Jump::new(n).collect();
            assert_eq!(v.len() as u64, n, "n={n}");
            let mut s = v.clone();
            s.sort_unstable();
            assert!(s.iter().enumerate().all(|(i, &x)| x == i as u64), "n={n}: not a permutation");
        }
    }

    #[test]
    fn the_order_is_coarse_first() {
        let v: Vec<u64> = Jump::new(10).collect();
        assert_eq!(v, [0, 8, 4, 2, 6, 1, 3, 5, 7, 9]);
    }

    #[test]
    fn early_pieces_are_spread_over_the_whole_disk() {
        let n = 1 << 20;
        let first: Vec<u64> = Jump::new(n).take(16).collect();
        // sixteen pieces, and they reach into every sixteenth of the disk
        let mut parts = [false; 16];
        for p in first {
            parts[(p * 16 / n) as usize] = true;
        }
        assert!(parts.iter().all(|&b| b));
    }

    #[test]
    fn a_stopped_scan_goes_on_where_it_was() {
        let all: Vec<u64> = Jump::new(1000).collect();
        let mut j = Jump::new(1000);
        let first: Vec<u64> = j.by_ref().take(333).collect();
        let (s, k) = j.state();
        let rest: Vec<u64> = Jump::from_state(1000, s, k).unwrap().collect();
        assert_eq!([first, rest].concat(), all);
    }

    #[test]
    fn a_finished_scan_stays_finished() {
        let mut j = Jump::new(5);
        assert_eq!(j.by_ref().count(), 5);
        assert_eq!(j.next(), None);
        let (s, k) = j.state();
        assert_eq!(Jump::from_state(5, s, k).unwrap().next(), None);
    }

    #[test]
    fn state_of_another_size_is_refused() {
        assert!(Jump::from_state(10, 3, 1).is_none()); // not a power of two
        assert!(Jump::from_state(10, 1 << 20, 1).is_none()); // larger than the disk allows
        assert!(Jump::from_state(10, 4, 2).is_none()); // k must be odd
    }

    #[test]
    fn huge_sizes_do_not_overflow() {
        let mut j = Jump::new(1 << 40);
        let first: Vec<u64> = j.by_ref().take(5).collect();
        assert_eq!(first[0], 0);
        assert!(first[1..].iter().all(|&p| p < 1 << 40));
    }
}
