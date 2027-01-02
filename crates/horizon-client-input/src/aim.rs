//! Gentle controller aim assist: near a target the view turns slower and leans toward it, only
//! while the player is turning it. Angles are Minecraft's: yaw grows turning right, pitch grows
//! looking down.

/// Angle off the crosshair within which a target counts, in degrees.
pub const CONE: f64 = 8.0;
/// Furthest target, in blocks.
pub const REACH: f64 = 24.0;
/// Turn speed with the crosshair dead on a target, as a fraction of the player's.
const FRICTION: f64 = 0.65;
/// Lean toward the target, as a fraction of the player's own turn.
const PULL: f64 = 0.18;

/// Where a target is from the view, in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aim {
    /// The turn that would face it.
    pub yaw: f64,
    pub pitch: f64,
    /// Its angle off the view direction.
    pub angle: f64,
}

/// `point` seen from `eye` looking along the unit vector `view`. None on the eye itself.
pub fn toward(eye: [f64; 3], view: [f64; 3], point: [f64; 3]) -> Option<Aim> {
    let to: [f64; 3] = std::array::from_fn(|i| point[i] - eye[i]);
    let length = to.iter().map(|d| d * d).sum::<f64>().sqrt();
    if length < 1e-6 {
        return None;
    }
    let angles = |d: [f64; 3]| {
        (
            (-d[0]).atan2(d[2]).to_degrees(),
            (-d[1]).atan2(d[0].hypot(d[2])).to_degrees(),
        )
    };
    let (from_yaw, from_pitch) = angles(view);
    let (yaw, pitch) = angles(to);
    let dot = (0..3).map(|i| view[i] * to[i]).sum::<f64>() / length;
    Some(Aim {
        yaw: (yaw - from_yaw + 180.0).rem_euclid(360.0) - 180.0,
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
}
