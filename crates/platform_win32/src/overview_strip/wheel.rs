//! Turns wheel messages into whole steps through the strip, by the rules of
//! modifier+wheel navigation.

use crate::gestures::WheelGestureEngine;
use std::time::{Duration, Instant};

/// How long after its last message a swipe keeps to the axis it stepped along.
const AXIS_LOCK: Duration = Duration::from_millis(200);

/// Which way through the strip a delta points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Axis {
    Horizontal,
    Vertical,
}

pub(super) struct Wheel {
    horizontal: WheelGestureEngine,
    vertical: WheelGestureEngine,
    started_at: Instant,
    /// The axis last stepped along, and when a message last came for it.
    locked: Option<(Axis, Instant)>,
}

impl Default for Wheel {
    fn default() -> Self {
        Self {
            horizontal: WheelGestureEngine::new(),
            vertical: WheelGestureEngine::new(),
            started_at: Instant::now(),
            locked: None,
        }
    }
}

impl Wheel {
    /// Take one wheel message and return the step it makes, signed like
    /// `delta`, or 0.
    pub(super) fn feed(&mut self, axis: Axis, delta: i32, now: Instant) -> i32 {
        // A swipe is never quite straight, and its drift must not move anything.
        let locked = self.locked.filter(|(_, at)| now - *at <= AXIS_LOCK);
        if locked.is_some_and(|(along, _)| along != axis) {
            return 0;
        }
        let now_ms = now.duration_since(self.started_at).as_millis();
        let (along, across) = match axis {
            Axis::Horizontal => (&mut self.horizontal, &mut self.vertical),
            Axis::Vertical => (&mut self.vertical, &mut self.horizontal),
        };
        let step = along.step(delta, now_ms);
        if step != 0 && locked.is_none() {
            *across = WheelGestureEngine::new();
        }
        if step != 0 || locked.is_some() {
            self.locked = Some((axis, now));
        }
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed `count` equal deltas `gap_ms` apart and sum the steps.
    fn run(
        wheel: &mut Wheel,
        now: &mut Instant,
        (count, gap_ms): (usize, u64),
        axis: Axis,
        delta: i32,
    ) -> i32 {
        (0..count)
            .map(|_| {
                *now += Duration::from_millis(gap_ms);
                wheel.feed(axis, delta, *now)
            })
            .sum()
    }

    fn start() -> (Wheel, Instant) {
        (Wheel::default(), Instant::now())
    }

    #[test]
    fn separate_notches_step_once_each_along_either_axis() {
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let (mut wheel, mut now) = start();
            assert_eq!(run(&mut wheel, &mut now, (3, 100), axis, 120), 3);
            assert_eq!(run(&mut wheel, &mut now, (2, 100), axis, -120), -2);
        }
    }

    #[test]
    fn a_touchpad_swipe_is_a_few_steps_not_dozens() {
        let (mut wheel, mut now) = start();
        // Travel per 50 ms, recorded from a touchpad through a remote desktop.
        let steps: i32 = [928, 752, 592, 648, 568, 520, 400, 408, 336, 216, 168]
            .into_iter()
            .map(|travel| run(&mut wheel, &mut now, (5, 10), Axis::Vertical, travel / 5))
            .sum();
        assert!((3..=5).contains(&steps), "{steps}");
    }

    #[test]
    fn drift_across_a_swipe_moves_nothing() {
        for (along, across) in [
            (Axis::Horizontal, Axis::Vertical),
            (Axis::Vertical, Axis::Horizontal),
        ] {
            let (mut wheel, mut now) = start();
            let (mut steps, mut drift) = (0, 0);
            for _ in 0..60 {
                steps += run(&mut wheel, &mut now, (1, 5), along, 25);
                drift += run(&mut wheel, &mut now, (1, 5), across, 9);
            }
            assert!(steps > 1, "{steps}");
            assert_eq!(drift, 0);
            // The other axis is free again once the swipe is over.
            now += AXIS_LOCK;
            assert_eq!(run(&mut wheel, &mut now, (1, 10), across, 120), 1);
        }
    }

    #[test]
    fn drift_before_the_first_step_is_dropped() {
        let (mut wheel, mut now) = start();
        assert_eq!(run(&mut wheel, &mut now, (1, 10), Axis::Horizontal, 100), 0);
        assert_eq!(run(&mut wheel, &mut now, (1, 10), Axis::Vertical, 120), 1);
        let leftover = wheel
            .horizontal
            .step(30, now.duration_since(wheel.started_at).as_millis());
        assert_eq!(leftover, 0);
    }
}
