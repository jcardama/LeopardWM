//! Which open/close cycle the overlay is in, and who ended it.
//!
//! The daemon advances this the moment it asks for something, before the
//! overlay thread has done it, so either side sees at once that the other one
//! already began a close.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::overview::OverviewEvent;

/// Kept in the upper half of `u64` so strip cycles never collide with the
/// grid overlay's cycle counter or mutate it during parallel tests.
static NEXT_STRIP_CYCLE: AtomicU64 = AtomicU64::new(1 << 63);

/// Who began a close, which decides the event that ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Closer {
    Daemon,
    /// The user went elsewhere and the daemon does not know yet.
    Overlay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Hidden,
    Open,
    /// Lasts until the window is really hidden.
    Closing(Closer),
}

#[derive(Debug)]
pub(super) struct Lifecycle {
    cycle: u64,
    phase: Phase,
}

impl Lifecycle {
    pub(super) const fn new() -> Self {
        Self {
            cycle: 0,
            phase: Phase::Hidden,
        }
    }

    pub(super) fn cycle(&self) -> u64 {
        self.cycle
    }

    pub(super) fn is_open(&self) -> bool {
        self.phase == Phase::Open
    }

    pub(super) fn is_hidden(&self) -> bool {
        self.phase == Phase::Hidden
    }

    /// Start a new cycle, abandoning a close still in progress.
    pub(super) fn open(&mut self) -> u64 {
        self.cycle = NEXT_STRIP_CYCLE.fetch_add(1, Ordering::SeqCst);
        self.phase = Phase::Open;
        self.cycle
    }

    /// Returns false when `cycle` is over or already closing.
    pub(super) fn begin_close(&mut self, cycle: u64, closer: Closer) -> bool {
        let begins = self.cycle == cycle && self.is_open();
        if begins {
            self.phase = Phase::Closing(closer);
        }
        begins
    }

    /// End a close that `cycle` was in and return the event that reports it.
    pub(super) fn finish_close(&mut self, cycle: u64) -> Option<OverviewEvent> {
        let Phase::Closing(closer) = self.phase else {
            return None;
        };
        if self.cycle != cycle {
            return None;
        }
        self.phase = Phase::Hidden;
        Some(match closer {
            Closer::Daemon => OverviewEvent::CloseFinished,
            Closer::Overlay => OverviewEvent::Dismissed { cycle },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_daemon_close_stays_visible_until_it_finishes() {
        let mut lifecycle = Lifecycle::new();
        assert!(lifecycle.is_hidden());
        let cycle = lifecycle.open();
        assert!(lifecycle.is_open());
        assert!(lifecycle.begin_close(cycle, Closer::Daemon));
        assert!(!lifecycle.is_open() && !lifecycle.is_hidden());
        assert_eq!(
            lifecycle.finish_close(cycle),
            Some(OverviewEvent::CloseFinished)
        );
        assert!(lifecycle.is_hidden());
    }

    #[test]
    fn losing_focus_is_a_dismissal_only_if_the_daemon_did_not_close_first() {
        let mut lifecycle = Lifecycle::new();
        let dismissed = lifecycle.open();
        assert!(lifecycle.begin_close(dismissed, Closer::Overlay));
        assert_eq!(
            lifecycle.finish_close(dismissed),
            Some(OverviewEvent::Dismissed { cycle: dismissed })
        );

        let closed = lifecycle.open();
        assert!(lifecycle.begin_close(closed, Closer::Daemon));
        assert!(!lifecycle.begin_close(closed, Closer::Overlay));
        assert_eq!(
            lifecycle.finish_close(closed),
            Some(OverviewEvent::CloseFinished)
        );
    }

    #[test]
    fn showing_during_a_close_outlives_it() {
        let mut lifecycle = Lifecycle::new();
        let first = lifecycle.open();
        assert!(lifecycle.begin_close(first, Closer::Daemon));
        let second = lifecycle.open();
        assert_ne!(first, second);
        assert_eq!(lifecycle.finish_close(first), None);
        // A late focus loss of the first cycle.
        assert!(!lifecycle.begin_close(first, Closer::Overlay));
        assert!(lifecycle.is_open());
    }

    #[test]
    fn a_second_close_changes_nothing_and_reports_nothing() {
        let mut lifecycle = Lifecycle::new();
        let cycle = lifecycle.open();
        assert!(lifecycle.begin_close(cycle, Closer::Overlay));
        assert!(!lifecycle.begin_close(cycle, Closer::Daemon));
        assert_eq!(
            lifecycle.finish_close(cycle),
            Some(OverviewEvent::Dismissed { cycle })
        );
        assert_eq!(lifecycle.finish_close(cycle), None);
        assert!(!lifecycle.begin_close(cycle, Closer::Daemon));
    }

    #[test]
    fn nothing_to_close_while_hidden() {
        let mut lifecycle = Lifecycle::new();
        assert!(!lifecycle.begin_close(lifecycle.cycle(), Closer::Daemon));
        assert_eq!(lifecycle.finish_close(lifecycle.cycle()), None);
    }

    #[test]
    fn cycles_do_not_collide_with_grid_overlay() {
        let mut lifecycle = Lifecycle::new();
        let first = lifecycle.open();
        let second = lifecycle.open();
        assert!(first >= (1 << 63));
        assert!(second > first);
    }
}
