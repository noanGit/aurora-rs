//! Linux/glibc: return free arena pages after a burst of activity. Never
//! evict live allocations or ask the kernel to swap out code or audio data.
use std::time::{Duration, Instant};

const QUIET: Duration = Duration::from_secs(10);
const COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct IdleMemory {
    due: Option<Instant>,
    last: Option<Instant>,
}

impl IdleMemory {
    // None means no timer is needed. A quiet app stays asleep after one trim,
    // even if the frame counter, animations or other timers keep ticking.
    fn delay(&mut self, now: Instant, busy: bool) -> Option<Duration> {
        if busy || (self.due.is_none() && self.last.is_none()) {
            let earliest = self.last.map_or(now, |last| last + COOLDOWN);
            self.due = Some(earliest.max(now + QUIET));
        }
        let due = self.due?;
        if now >= due {
            self.due = None;
            self.last = Some(now);
        }
        Some(due.saturating_duration_since(now))
    }

    pub fn poll(&mut self, ctx: &egui::Context, busy: bool) {
        let busy = busy || ctx.input(|i| !i.events.is_empty());
        let Some(delay) = self.delay(Instant::now(), busy) else {
            return;
        };
        if !delay.is_zero() {
            ctx.request_repaint_after(delay);
            return;
        }
        // Trimming can take allocator locks. Keep it off the render and audio threads.
        let _ = std::thread::Builder::new()
            .name("aurora-trim".into())
            .spawn(trim);
    }
}

pub fn trim() {
    // SAFETY: glibc's thread-safe trim accepts zero padding and only releases
    // free heap pages. No application pointers are involved.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_period_resets_on_activity_and_fires_only_once() {
        let mut idle = IdleMemory::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        assert_eq!(idle.delay(start, false), Some(QUIET));
        assert_eq!(idle.delay(at(9), true), Some(QUIET));
        assert_eq!(idle.delay(at(10), false), Some(Duration::from_secs(9)));
        assert_eq!(idle.delay(at(19), false), Some(Duration::ZERO));
        assert_eq!(idle.delay(at(20), false), None);
        assert_eq!(idle.delay(at(21), true), Some(Duration::from_secs(58)));
        assert_eq!(idle.delay(at(79), false), Some(Duration::ZERO));
        assert_eq!(idle.delay(at(300), false), None);
    }
}
