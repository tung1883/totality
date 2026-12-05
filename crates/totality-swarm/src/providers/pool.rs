//! Several bots take turns. One that was told to slow down waits; the others carry on.

use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Bot {
    pub token: String,
    pub index: usize,
}

pub struct BotPool {
    bots: Vec<Bot>,
    /// next in turn, and until when each bot has to wait
    state: Mutex<(usize, Vec<Instant>)>,
}

impl BotPool {
    /// `tokens` must not be empty.
    pub fn new(tokens: Vec<String>) -> Self {
        assert!(!tokens.is_empty(), "a pool without bots");
        let waits = vec![Instant::now(); tokens.len()];
        Self { bots: tokens.into_iter().enumerate().map(|(index, token)| Bot { token, index }).collect(), state: Mutex::new((0, waits)) }
    }

    pub fn size(&self) -> usize {
        self.bots.len()
    }

    /// The bot that uploaded something; the first one when that is unknown.
    pub fn get(&self, index: usize) -> &Bot {
        self.bots.get(index).unwrap_or(&self.bots[0])
    }

    /// The next bot that is free, or else the one that is free soonest, after waiting for it.
    pub fn next(&self) -> &Bot {
        let (index, until) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let n = self.bots.len();
            let now = Instant::now();
            let start = state.0;
            let index = (0..n)
                .map(|i| (start + i) % n)
                .find(|&i| state.1[i] <= now)
                .unwrap_or_else(|| (0..n).min_by_key(|&i| state.1[i]).unwrap_or(0));
            state.0 = (index + 1) % n;
            (index, state.1[index])
        };
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
        &self.bots[index]
    }

    pub fn slow_down(&self, bot: usize, wait: Duration) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(until) = state.1.get_mut(bot) {
            *until = (*until).max(Instant::now() + wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bots_take_turns_and_a_slowed_one_is_passed_over() {
        let pool = BotPool::new(vec!["a".into(), "b".into(), "c".into()]);
        assert_eq!([pool.next().index, pool.next().index, pool.next().index, pool.next().index], [0, 1, 2, 0]);
        pool.slow_down(1, Duration::from_secs(60));
        assert_eq!([pool.next().index, pool.next().index, pool.next().index], [2, 0, 2]);
    }

    #[test]
    fn when_all_must_wait_the_soonest_is_waited_for() {
        let pool = BotPool::new(vec!["a".into(), "b".into()]);
        pool.slow_down(0, Duration::from_secs(60));
        pool.slow_down(1, Duration::from_millis(40));
        let start = Instant::now();
        assert_eq!(pool.next().index, 1);
        assert!(start.elapsed() >= Duration::from_millis(30));
    }
}
