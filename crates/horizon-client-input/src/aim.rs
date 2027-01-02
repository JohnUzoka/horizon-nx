//! Controller aim assist. Gentle: near a target the view turns slower and leans toward it, only
//! while the player turns it. Lock-on: while a weapon is held the view follows a target, leading
//! and arcing ranged shots, until the player pushes off it. Angles are Minecraft's: yaw grows
//! turning right, pitch grows looking down.

/// Angle off the crosshair within which the gentle assist acts, in degrees.
pub const CONE: f64 = 8.0;
/// Furthest gentle target, in blocks.
pub const REACH: f64 = 24.0;
/// Turn speed with the crosshair dead on a target, as a fraction of the player's.
const FRICTION: f64 = 0.65;
/// Lean toward the target, as a fraction of the player's own turn.
const PULL: f64 = 0.18;

/// Lock-on: seconds for the view to close most of the way to its target.
const FOLLOW: f64 = 0.07;
/// Lock-on: fastest the view turns by itself, degrees a second.
const FOLLOW_SPEED: f64 = 600.0;
/// Seconds for the player's push off the target to spring back.
const SPRING: f64 = 0.18;
/// A push this far off the target, in degrees, lets go of it.
const BREAK: f64 = 25.0;
/// Seconds without a new lock after letting go, to turn away or onto another target.
const PAUSE: f64 = 0.4;
/// Seconds a locked target may stay out of sight.
const HIDDEN: f64 = 1.0;

/// Where a target is from the view, in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aim {
    /// The turn that would face it.
    pub yaw: f64,
    pub pitch: f64,
    /// Its angle off the view direction.
    pub angle: f64,
}

/// The `[yaw, pitch]` that looks along `d`.
fn angles(d: [f64; 3]) -> [f64; 2] {
    [
        (-d[0]).atan2(d[2]).to_degrees(),
        (-d[1]).atan2(d[0].hypot(d[2])).to_degrees(),
    ]
}

/// `degrees` brought into -180..180.
pub fn wrap(degrees: f64) -> f64 {
    (degrees + 180.0).rem_euclid(360.0) - 180.0
}

/// `point` seen from `eye` looking along the unit vector `view`. None on the eye itself.
pub fn toward(eye: [f64; 3], view: [f64; 3], point: [f64; 3]) -> Option<Aim> {
    let to: [f64; 3] = std::array::from_fn(|i| point[i] - eye[i]);
    let length = to.iter().map(|d| d * d).sum::<f64>().sqrt();
    if length < 1e-6 {
        return None;
    }
    let [from_yaw, from_pitch] = angles(view);
    let [yaw, pitch] = angles(to);
    let dot = (0..3).map(|i| view[i] * to[i]).sum::<f64>() / length;
    Some(Aim {
        yaw: wrap(yaw - from_yaw),
        pitch: pitch - from_pitch,
        angle: dot.clamp(-1.0, 1.0).acos().to_degrees(),
    })
}

/// The player's `[yaw, pitch]` turn in degrees, slowed and leant toward `aim` the nearer the
/// crosshair is to it. A still view stays still.
pub fn assist(turn: [f64; 2], aim: &Aim) -> [f64; 2] {
    let weight = (1.0 - aim.angle / CONE).clamp(0.0, 1.0);
    let moved = turn[0].hypot(turn[1]);
    if weight == 0.0 || moved == 0.0 {
        return turn;
    }
    let slow = 1.0 - (1.0 - FRICTION) * weight;
    let error = aim.yaw.hypot(aim.pitch);
    // Never past the target.
    let pull = if error > 0.0 {
        (PULL * weight * moved).min(error) / error
    } else {
        0.0
    };
    [
        turn[0] * slow + aim.yaw * pull,
        turn[1] * slow + aim.pitch * pull,
    ]
}

/// What a held item locks on with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weapon {
    /// Furthest target, in blocks.
    pub reach: f64,
    /// How near the crosshair a new target must be, in degrees.
    pub cone: f64,
    /// Blocks a tick a ranged weapon's shot leaves at, fully drawn.
    pub speed: Option<f64>,
}

impl Weapon {
    /// `item` in hand, `using` while it is drawn; None for anything that isn't a weapon.
    pub fn of(item: &str, using: bool) -> Option<Self> {
        let ranged = |speed| Self {
            reach: 48.0,
            cone: 12.0,
            speed: Some(speed),
        };
        let name = item.strip_prefix("minecraft:").unwrap_or(item);
        Some(match name {
            "bow" => ranged(3.0),
            "crossbow" => ranged(3.15),
            "trident" if using => ranged(2.5),
            _ if matches!(name, "trident" | "mace")
                || ["_sword", "_axe", "_spear"]
                    .iter()
                    .any(|s| name.ends_with(s)) =>
            {
                Self {
                    reach: 8.0,
                    cone: 20.0,
                    speed: None,
                }
            }
            _ => return None,
        })
    }
}

/// The height and ticks of an arrow-like shot `flat` blocks out, launched `up` radians above level
/// at `speed`: each tick it moves, keeps 99% of its speed and falls 0.05 faster.
fn flight(flat: f64, up: f64, speed: f64) -> Option<(f64, f64)> {
    let (mut vy, mut vx) = (speed * up.sin(), speed * up.cos());
    let (mut x, mut y) = (0.0, 0.0);
    for tick in 0..200 {
        if x + vx >= flat {
            let part = (flat - x) / vx;
            return Some((y + vy * part, f64::from(tick) + part));
        }
        x += vx;
        y += vy;
        vx *= 0.99;
        vy = vy * 0.99 - 0.05;
    }
    None
}

/// The launch pitch in degrees (negative is up) that takes a shot at `speed` through a point `flat`
/// blocks away and `height` above, by the flatter arc, and its flight ticks. None out of range.
pub fn lob(flat: f64, height: f64, speed: f64) -> Option<(f64, f64)> {
    // Between nearly straight down and 45 degrees up, a higher launch arrives higher.
    let (mut low, mut high) = (-1.55, std::f64::consts::FRAC_PI_4);
    if flight(flat, high, speed).is_none_or(|(y, _)| y < height) {
        return None;
    }
    for _ in 0..30 {
        let mid = (low + high) / 2.0;
        match flight(flat, mid, speed) {
            Some((y, _)) if y >= height => high = mid,
            _ => low = mid,
        }
    }
    flight(flat, high, speed).map(|(_, ticks)| (-high.to_degrees(), ticks))
}

/// The lock-on's state: the target's entity id, and how far the player has pushed off it.
#[derive(Default)]
pub struct Lock {
    target: Option<u32>,
    offset: [f64; 2],
    paused: f64,
    hidden: f64,
}

impl Lock {
    pub fn target(&self) -> Option<u32> {
        self.target
    }

    /// Whether a new target may be taken (not just after letting go).
    pub fn ready(&self) -> bool {
        self.paused <= 0.0
    }

    pub fn take(&mut self, target: u32) {
        *self = Self {
            target: Some(target),
            ..Self::default()
        };
    }

    /// The target is gone, or there is nothing to lock with.
    pub fn release(&mut self) {
        *self = Self {
            paused: self.paused,
            ..Self::default()
        };
    }

    /// The player's own `[yaw, pitch]` turn: the view goes with it and springs back, unless
    /// pushed far enough to let go.
    pub fn push(&mut self, turn: [f64; 2]) {
        if self.target.is_none() {
            return;
        }
        self.offset = [self.offset[0] + turn[0], self.offset[1] + turn[1]];
        if self.offset[0].hypot(self.offset[1]) >= BREAK {
            *self = Self {
                paused: PAUSE,
                ..Self::default()
            };
        }
    }

    /// A frame of `seconds` passed, the target in sight or not. Lets go of one hidden too long.
    pub fn pass(&mut self, seconds: f64, visible: bool) {
        self.paused = (self.paused - seconds).max(0.0);
        let keep = (-seconds / SPRING).exp();
        self.offset = self.offset.map(|o| o * keep);
        self.hidden = if visible { 0.0 } else { self.hidden + seconds };
        if self.hidden > HIDDEN {
            self.release();
        }
    }

    /// How far to turn the view this frame, `aim` being the `[yaw, pitch]` from the view to the
    /// target.
    pub fn follow(&self, aim: [f64; 2], seconds: f64) -> [f64; 2] {
        let error = [aim[0] + self.offset[0], aim[1] + self.offset[1]];
        let length = error[0].hypot(error[1]);
        if self.target.is_none() || length == 0.0 {
            return [0.0; 2];
        }
        let eased = length * (1.0 - (-seconds / FOLLOW).exp());
        let step = eased.min(FOLLOW_SPEED * seconds) / length;
        error.map(|e| e * step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EYE: [f64; 3] = [0.0; 3];
    const AHEAD: [f64; 3] = [0.0, 0.0, 1.0];

    /// A level point 4 blocks away, `yaw` degrees right of +Z.
    fn at(yaw: f64) -> [f64; 3] {
        let (s, c) = yaw.to_radians().sin_cos();
        [-s * 4.0, 0.0, c * 4.0]
    }

    #[test]
    fn near_a_target_the_turn_slows_and_leans_toward_it() {
        let aim = toward(EYE, AHEAD, at(4.0)).unwrap();
        assert!((aim.yaw - 4.0).abs() < 1e-9 && (aim.angle - 4.0).abs() < 1e-9);
        // Turning straight down: yaw moves only by the lean, toward the target.
        let [yaw, pitch] = assist([0.0, 2.0], &aim);
        assert!((yaw - 0.18).abs() < 1e-9, "{yaw}");
        assert!((pitch - 1.65).abs() < 1e-9, "{pitch}");
    }

    #[test]
    fn a_still_view_and_a_far_target_are_left_alone() {
        let near = toward(EYE, AHEAD, at(2.0)).unwrap();
        assert_eq!(assist([0.0, 0.0], &near), [0.0, 0.0]);
        for yaw in [8.5, 90.0, 180.0] {
            let aim = toward(EYE, AHEAD, at(yaw)).unwrap();
            assert_eq!(assist([1.0, -0.5], &aim), [1.0, -0.5], "{yaw}");
        }
    }

    #[test]
    fn a_target_across_the_south_seam_is_the_short_way_round() {
        // Looking 179 degrees right, the target 179 degrees left: two degrees further right.
        let (s, c) = 179f64.to_radians().sin_cos();
        let aim = toward(EYE, [-s, 0.0, c], at(-179.0)).unwrap();
        assert!((aim.yaw - 2.0).abs() < 1e-9, "{}", aim.yaw);
    }

    #[test]
    fn weapons_lock_and_tools_do_not() {
        assert_eq!(Weapon::of("minecraft:bow", false).unwrap().speed, Some(3.0));
        assert_eq!(
            Weapon::of("minecraft:trident", true).unwrap().speed,
            Some(2.5)
        );
        for melee in [
            "minecraft:trident",
            "minecraft:iron_sword",
            "minecraft:stone_axe",
        ] {
            assert_eq!(Weapon::of(melee, false).unwrap().speed, None, "{melee}");
        }
        for other in ["minecraft:iron_pickaxe", "minecraft:bowl", "minecraft:dirt"] {
            assert_eq!(Weapon::of(other, false), None, "{other}");
        }
    }

    #[test]
    fn a_lob_lands_on_its_point_and_gives_up_out_of_range() {
        for (flat, height) in [(30.0, 0.0), (40.0, 5.0), (10.0, -8.0)] {
            let (pitch, ticks) = lob(flat, height, 3.0).unwrap();
            let (y, t) = flight(flat, -pitch.to_radians(), 3.0).unwrap();
            assert!(
                (y - height).abs() < 0.01 && (t - ticks).abs() < 1e-9,
                "{flat}: {y}"
            );
        }
        // A far level shot has to aim up.
        assert!(lob(30.0, 0.0, 3.0).unwrap().0 < -2.0);
        assert_eq!(lob(500.0, 0.0, 3.0), None);
    }

    #[test]
    fn the_view_follows_and_a_small_push_springs_back() {
        let mut lock = Lock::default();
        lock.take(1);
        // Ten frames close most of the way to a target 10 degrees right.
        let mut left = 10.0;
        for _ in 0..10 {
            left -= lock.follow([left, 0.0], 1.0 / 60.0)[0];
        }
        assert!(left.abs() < 1.0, "{left}");
        // Pushed 5 degrees off: the view goes with the push, then returns.
        lock.push([5.0, 0.0]);
        assert_eq!(lock.follow([-5.0, 0.0], 0.0), [0.0, 0.0], "not fought");
        lock.pass(1.0, true);
        assert!(lock.follow([-5.0, 0.0], 1.0 / 60.0)[0] < -0.5, "comes back");
        assert_eq!(lock.target(), Some(1));
    }

    #[test]
    fn a_hard_push_or_a_hidden_target_lets_go() {
        let mut lock = Lock::default();
        lock.take(1);
        lock.push([0.0, 30.0]);
        assert_eq!(lock.target(), None);
        assert!(!lock.ready(), "not at once again");
        lock.pass(0.5, true);
        assert!(lock.ready());

        lock.take(2);
        lock.pass(0.9, false);
        assert_eq!(lock.target(), Some(2));
        lock.pass(0.2, false);
        assert_eq!(lock.target(), None);
    }
}
