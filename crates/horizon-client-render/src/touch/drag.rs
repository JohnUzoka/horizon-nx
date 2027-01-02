//! One finger on the world while the game is played with a controller (the Switch's screen):
//! dragging turns the view, a short tap clicks, and holding still holds the button (mining).

use super::{DRAG_SLOP, HOLD_DELAY};
use std::time::Instant;

/// The Switch's touch screen is 1280 x 720 whatever the views drawn on it.
const SURFACE: [f32; 2] = [1280.0, 720.0];

/// What a lifted finger does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lift {
    /// A short tap: press and release.
    Click,
    /// It was holding the button: release it.
    Release,
    /// It only dragged.
    Nothing,
}

struct Finger {
    id: u64,
    start: [f32; 2],
    last: [f32; 2],
    since: Instant,
    dragged: bool,
    held: bool,
}

#[derive(Default)]
pub struct DragLook {
    finger: Option<Finger>,
}

impl DragLook {
    /// Takes a finger that landed on the world; false while another one has it.
    pub fn start(&mut self, id: u64, at: [f32; 2], now: Instant) -> bool {
        if self.finger.is_some() {
            return false;
        }
        self.finger = Some(Finger {
            id,
            start: at,
            last: at,
            since: now,
            dragged: false,
            held: false,
        });
        true
    }

    /// How far the view turns for this move, as `[right, down]` fractions of the screen's width.
    /// Nothing until the finger leaves where it landed.
    pub fn moved(&mut self, id: u64, at: [f32; 2]) -> [f32; 2] {
        let Some(finger) = self.finger.as_mut().filter(|f| f.id == id) else {
            return [0.0; 2];
        };
        if !finger.dragged
            && (at[0] - finger.start[0]).hypot(at[1] - finger.start[1]) <= DRAG_SLOP * SURFACE[1]
        {
            return [0.0; 2];
        }
        finger.dragged = true;
        let delta = [
            (at[0] - finger.last[0]) / SURFACE[0],
            (at[1] - finger.last[1]) / SURFACE[0],
        ];
        finger.last = at;
        delta
    }

    /// True once, when a finger has stayed put long enough to hold the button down.
    pub fn hold(&mut self, now: Instant) -> bool {
        match self.finger.as_mut() {
            Some(f) if !f.dragged && !f.held && now.duration_since(f.since) >= HOLD_DELAY => {
                f.held = true;
                true
            }
            _ => false,
        }
    }

    /// The finger lifted; None for one this doesn't have.
    pub fn end(&mut self, id: u64) -> Option<Lift> {
        let finger = self.finger.take_if(|f| f.id == id)?;
        Some(if finger.held {
            Lift::Release
        } else if finger.dragged {
            Lift::Nothing
        } else {
            Lift::Click
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_tap_clicks_and_a_still_finger_holds_the_button() {
        let now = Instant::now();
        let mut look = DragLook::default();
        assert!(look.start(1, [100.0, 100.0], now));
        assert!(!look.start(2, [500.0, 100.0], now), "one finger at a time");
        assert_eq!(look.moved(1, [104.0, 100.0]), [0.0; 2], "inside the slop");
        assert!(!look.hold(now + Duration::from_millis(100)));
        assert_eq!(look.end(2), None);
        assert_eq!(look.end(1), Some(Lift::Click));

        assert!(look.start(3, [100.0, 100.0], now));
        assert!(look.hold(now + HOLD_DELAY));
        assert!(!look.hold(now + 2 * HOLD_DELAY), "pressed once");
        assert_eq!(look.end(3), Some(Lift::Release));
    }

    #[test]
    fn a_drag_turns_the_view_and_neither_clicks_nor_holds() {
        let now = Instant::now();
        let mut look = DragLook::default();
        look.start(1, [100.0, 100.0], now);
        assert_eq!(look.moved(1, [228.0, 100.0]), [0.1, 0.0]);
        assert_eq!(look.moved(1, [228.0, 36.0]), [0.0, -0.05]);
        assert!(!look.hold(now + HOLD_DELAY));
        assert_eq!(look.end(1), Some(Lift::Nothing));
    }
}
