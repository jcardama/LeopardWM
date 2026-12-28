//! What keys, the wheel and clicks ask the daemon for.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};

use super::camera::Hit;
use super::wheel::Axis;
use crate::overview::{
    InputKey, OverviewDirection, OverviewEvent, OVERVIEW_MOVE_DOWN, OVERVIEW_MOVE_UP, OVERVIEW_NOOP,
};

const VK_1: u16 = 0x31;
const VK_9: u16 = 0x39;

/// What an open overlay knows when input arrives.
#[derive(Debug, Clone, Copy)]
pub(super) struct Context {
    pub(super) cycle: u64,
    /// Generation of the input session.
    pub(super) generation: u32,
    pub(super) focused_window: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum KeyOutcome {
    /// Not a key of the overview.
    Pass,
    Swallow,
    Event(OverviewEvent),
}

/// `context` is `None` while the overlay takes no input. `current_binding` is
/// the generation of the keyboard hook's binds.
pub(super) fn key_outcome(
    input: InputKey,
    context: Option<Context>,
    current_binding: u64,
) -> KeyOutcome {
    let Some(context) = context else {
        return KeyOutcome::Swallow;
    };
    // A reload has replaced the binds that mapped this key.
    if input
        .binding
        .is_some_and(|binding| binding != current_binding)
    {
        return KeyOutcome::Swallow;
    }
    let navigate = |direction| {
        Some(OverviewEvent::Navigate {
            direction,
            generation: context.generation,
            binding_generation: input.binding,
        })
    };
    let event = match input.key {
        key if key == VK_LEFT.0 => navigate(OverviewDirection::Left),
        key if key == VK_RIGHT.0 => navigate(OverviewDirection::Right),
        key if key == VK_UP.0 => navigate(OverviewDirection::Up),
        key if key == VK_DOWN.0 => navigate(OverviewDirection::Down),
        key if key == VK_RETURN.0 || key == VK_ESCAPE.0 => Some(OverviewEvent::Close {
            cycle: context.cycle,
        }),
        key @ VK_1..=VK_9 => Some(OverviewEvent::FocusWorkspace(usize::from(key - VK_1))),
        key @ (OVERVIEW_MOVE_UP | OVERVIEW_MOVE_DOWN) => {
            context
                .focused_window
                .map(|window_id| OverviewEvent::MoveWindow {
                    window_id,
                    forward: key == OVERVIEW_MOVE_DOWN,
                    generation: context.generation,
                    binding_generation: input.binding,
                })
        }
        OVERVIEW_NOOP => None,
        _ => return KeyOutcome::Pass,
    };
    event.map_or(KeyOutcome::Swallow, KeyOutcome::Event)
}

/// The axis a wheel message moves along, and its delta signed so that positive
/// points up or right. Shift turns a vertical wheel sideways, up being left.
pub(super) fn wheel_motion(horizontal: bool, shift: bool, delta: i32) -> (Axis, i32) {
    match (horizontal, shift) {
        (true, _) => (Axis::Horizontal, delta),
        (false, true) => (Axis::Horizontal, -delta),
        (false, false) => (Axis::Vertical, delta),
    }
}

/// One event per step, for steps signed as in [`wheel_motion`].
pub(super) fn wheel_events(
    axis: Axis,
    steps: i32,
    generation: u32,
) -> impl Iterator<Item = OverviewEvent> {
    let event = match axis {
        Axis::Horizontal => OverviewEvent::Navigate {
            direction: if steps > 0 {
                OverviewDirection::Right
            } else {
                OverviewDirection::Left
            },
            generation,
            binding_generation: None,
        },
        Axis::Vertical => OverviewEvent::StepWorkspace { forward: steps < 0 },
    };
    (0..steps.unsigned_abs()).map(move |_| event)
}

pub(super) fn click_event(hit: Option<Hit>, middle: bool, cycle: u64) -> Option<OverviewEvent> {
    match (hit, middle) {
        (Some(Hit::Window { window_id }), true) => Some(OverviewEvent::CloseWindow(window_id)),
        (_, true) => None,
        (Some(Hit::Window { window_id } | Hit::Tab { window_id }), false) => {
            Some(OverviewEvent::ActivateWindow(window_id))
        }
        (Some(Hit::Workspace { workspace_index }), false) => Some(OverviewEvent::SwitchWorkspace {
            monitor_id: None,
            workspace_index,
        }),
        (None, false) => Some(OverviewEvent::Close { cycle }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BINDING: u64 = 5;
    const OPEN: Context = Context {
        cycle: 3,
        generation: 7,
        focused_window: Some(42),
    };

    fn native(key: u16) -> InputKey {
        InputKey { key, binding: None }
    }

    fn mapped(key: u16, binding: u64) -> InputKey {
        InputKey {
            key,
            binding: Some(binding),
        }
    }

    fn press(input: InputKey) -> KeyOutcome {
        key_outcome(input, Some(OPEN), BINDING)
    }

    #[test]
    fn arrows_navigate_with_the_generations_they_were_pressed_under() {
        let navigate = |direction, binding_generation| {
            KeyOutcome::Event(OverviewEvent::Navigate {
                direction,
                generation: 7,
                binding_generation,
            })
        };
        assert_eq!(
            press(native(VK_LEFT.0)),
            navigate(OverviewDirection::Left, None)
        );
        assert_eq!(
            press(native(VK_RIGHT.0)),
            navigate(OverviewDirection::Right, None)
        );
        assert_eq!(
            press(native(VK_UP.0)),
            navigate(OverviewDirection::Up, None)
        );
        assert_eq!(
            press(mapped(VK_DOWN.0, BINDING)),
            navigate(OverviewDirection::Down, Some(BINDING))
        );
    }

    #[test]
    fn digits_enter_and_escape() {
        assert_eq!(
            press(native(0x31)),
            KeyOutcome::Event(OverviewEvent::FocusWorkspace(0))
        );
        assert_eq!(
            press(native(0x39)),
            KeyOutcome::Event(OverviewEvent::FocusWorkspace(8))
        );
        for key in [VK_RETURN.0, VK_ESCAPE.0] {
            assert_eq!(
                press(native(key)),
                KeyOutcome::Event(OverviewEvent::Close { cycle: 3 })
            );
        }
    }

    #[test]
    fn moves_need_a_focused_window() {
        let up = mapped(OVERVIEW_MOVE_UP, BINDING);
        for (input, forward) in [(up, false), (mapped(OVERVIEW_MOVE_DOWN, BINDING), true)] {
            assert_eq!(
                press(input),
                KeyOutcome::Event(OverviewEvent::MoveWindow {
                    window_id: 42,
                    forward,
                    generation: 7,
                    binding_generation: Some(BINDING),
                })
            );
        }
        let unfocused = Context {
            focused_window: None,
            ..OPEN
        };
        assert_eq!(
            key_outcome(up, Some(unfocused), BINDING),
            KeyOutcome::Swallow
        );
    }

    #[test]
    fn stale_binds_are_dropped() {
        for key in [VK_LEFT.0, OVERVIEW_MOVE_UP, OVERVIEW_NOOP] {
            assert_eq!(press(mapped(key, BINDING - 1)), KeyOutcome::Swallow);
        }
    }

    #[test]
    fn unrelated_keys_pass_and_noop_is_swallowed() {
        assert_eq!(press(native(0x30)), KeyOutcome::Pass);
        assert_eq!(press(native(0x41)), KeyOutcome::Pass);
        assert_eq!(press(mapped(OVERVIEW_NOOP, BINDING)), KeyOutcome::Swallow);
    }

    #[test]
    fn nothing_gets_through_while_closing() {
        for key in [VK_LEFT.0, VK_ESCAPE.0, 0x31, 0x41] {
            assert_eq!(key_outcome(native(key), None, BINDING), KeyOutcome::Swallow);
        }
    }

    #[test]
    fn wheel_steps_become_one_event_each() {
        let events = |horizontal, shift, delta: i32| -> Vec<_> {
            let (axis, delta) = wheel_motion(horizontal, shift, delta);
            wheel_events(axis, delta / 120, 7).collect()
        };
        let navigate = |direction| OverviewEvent::Navigate {
            direction,
            generation: 7,
            binding_generation: None,
        };
        let step = |forward| OverviewEvent::StepWorkspace { forward };
        assert_eq!(events(false, false, 240), [step(false), step(false)]);
        assert_eq!(events(false, false, -120), [step(true)]);
        assert_eq!(
            events(true, false, 120),
            [navigate(OverviewDirection::Right)]
        );
        assert_eq!(
            events(true, true, -120),
            [navigate(OverviewDirection::Left)]
        );
        assert_eq!(
            events(false, true, 120),
            [navigate(OverviewDirection::Left)]
        );
        assert_eq!(events(false, false, 0), []);
    }

    #[test]
    fn clicks_act_on_what_they_hit() {
        let window = Some(Hit::Window { window_id: 42 });
        let tab = Some(Hit::Tab { window_id: 43 });
        let workspace = Some(Hit::Workspace { workspace_index: 2 });
        let left = |hit| click_event(hit, false, 3);
        let middle = |hit| click_event(hit, true, 3);
        assert_eq!(left(window), Some(OverviewEvent::ActivateWindow(42)));
        assert_eq!(left(tab), Some(OverviewEvent::ActivateWindow(43)));
        assert_eq!(
            left(workspace),
            Some(OverviewEvent::SwitchWorkspace {
                monitor_id: None,
                workspace_index: 2,
            })
        );
        assert_eq!(left(None), Some(OverviewEvent::Close { cycle: 3 }));
        assert_eq!(middle(window), Some(OverviewEvent::CloseWindow(42)));
        assert_eq!(middle(tab), None);
        assert_eq!(middle(workspace), None);
        assert_eq!(middle(None), None);
    }
}
