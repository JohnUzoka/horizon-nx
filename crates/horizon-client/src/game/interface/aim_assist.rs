//! Aiming help with a controller: a finger on the screen turns the view (`touch::drag`), and
//! Aim Assist (`aim`) eases it near a hostile mob or locks it onto one, in the player's own
//! worlds only.

use super::{Game, Screen};
use horizon_client::aim::{self, Aim, Weapon};
use horizon_client::gamepad::AimAssist;
use horizon_client::mobs::{Mob, Species};
use horizon_client::touch::drag::Lift;
use horizon_core::geometry::Vec3;
use horizon_gameplay::mob_level::MobLevel;
use std::time::Instant;
use winit::event::{MouseButton, Touch, TouchPhase};

/// What Aim Assist aims at: a mob that fights back, and of the ones that leave players alone, only
/// once angry (its arms or its attack raised).
fn hostile(m: &Mob) -> bool {
    m.is_enemy()
        && m.alive()
        && !m.removed
        && !m.is_invisible()
        && (!matches!(m.species(), Species::Enderman | Species::ZombifiedPiglin) || m.ai.aggressive)
}

impl Game<'_> {
    /// Whether a finger or the lock-on may move the view: the world is being played, no screen
    /// or wheel over it.
    fn aim_plays(&self) -> bool {
        self.screen == Screen::Playing
            && self.title.is_none()
            && self.player.is_some()
            && !self.pause
            && !self.screen_over_playing()
            && !self.replay.playing()
            && !self.pad_radial_captures()
            // Another splitscreen player never holds the pointer.
            && (self.captured || !self.keyboard_mouse)
    }

    /// The Switch's touch screen in play. True when a new finger is taken: the click the Switch
    /// makes of it (its winit patch) is then not the game's.
    pub(in crate::game) fn world_touch(&mut self, touch: Touch) -> bool {
        let at = [touch.location.x as f32, touch.location.y as f32];
        match touch.phase {
            TouchPhase::Started => {
                return self.aim_plays() && self.drag_look.start(touch.id, at, Instant::now());
            }
            TouchPhase::Moved => {
                let [right, down] = self.drag_look.moved(touch.id, at);
                if (right != 0.0 || down != 0.0) && self.aim_plays() {
                    let pad = &self.settings.controller;
                    // At the default look sensitivity a drag across the screen turns half round.
                    let degrees = 360.0 * f64::from(pad.look_sensitivity);
                    let turn = [
                        f64::from(right) * degrees * if pad.invert_x { -1.0 } else { 1.0 },
                        f64::from(down) * degrees * if pad.invert_y { -1.0 } else { 1.0 },
                    ];
                    let [yaw, pitch] = self.aim_assisted(turn);
                    self.look_turn(yaw / 0.15, pitch / 0.15);
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => match self.drag_look.end(touch.id) {
                Some(Lift::Click) if touch.phase == TouchPhase::Ended && self.aim_plays() => {
                    self.touch_button(true);
                    self.touch_button(false);
                }
                Some(Lift::Release) => self.touch_button(false),
                _ => {}
            },
        }
        false
    }

    /// Once a frame: a finger held still presses the button, as a held mouse button mines.
    pub(in crate::game) fn drag_look_tick(&mut self) {
        if self.drag_look.hold(Instant::now()) && self.aim_plays() {
            self.touch_button(true);
        }
    }

    fn touch_button(&mut self, pressed: bool) {
        if let Err(e) = self.play_mouse(MouseButton::Left, pressed) {
            log::warn!("Horizon: touch: {e}");
        }
    }

    /// Aim Assist acts in the player's own worlds, never on another's server.
    fn aim_allowed(&self) -> bool {
        self.has_singleplayer_server() || self.options.split_own_world
    }

    /// The player's own `[yaw, pitch]` turn in degrees: eased near a target (Gentle), or taken
    /// as a push off the locked one (Lock-on).
    pub(in crate::game) fn aim_assisted(&mut self, turn: [f64; 2]) -> [f64; 2] {
        match self.settings.controller.aim_assist {
            AimAssist::Gentle if turn != [0.0; 2] && self.aim_allowed() => self
                .nearest_hostile(aim::CONE, aim::REACH)
                .map_or(turn, |(_, target)| aim::assist(turn, &target)),
            AimAssist::Lock => {
                self.aim_lock.push(turn);
                turn
            }
            _ => turn,
        }
    }

    /// Once a frame, after the player's own turn: Lock-on takes a hostile mob near the crosshair
    /// while a weapon is held, and keeps the view on it.
    pub(in crate::game) fn aim_lock_tick(&mut self, seconds: f32) {
        let weapon = (self.settings.controller.aim_assist == AimAssist::Lock
            && self.settings.controller.enabled
            // The mouse moved last: the pad's lock is off.
            && self.pad.in_use
            && self.aim_allowed()
            && self.aim_plays()
            && !self.spectator())
        .then(|| self.held().or(self.offhand.as_ref()))
        .flatten()
        .and_then(|stack| Weapon::of(&stack.item, self.using.is_some()));
        let Some(weapon) = weapon else {
            self.aim_lock.release();
            return;
        };
        let seconds = f64::from(seconds.min(0.1));
        if self.aim_lock.target().is_none()
            && self.aim_lock.ready()
            && let Some((id, _)) = self.nearest_hostile(weapon.cone, weapon.reach)
        {
            self.aim_lock.take(id);
        }
        let Some(turn) = self.aim_lock_turn(weapon, seconds) else {
            self.aim_lock.release();
            self.aim_lock.pass(seconds, true);
            return;
        };
        if turn != [0.0; 2] {
            self.turn_player(turn[0] / 0.15, turn[1] / 0.15);
        }
    }

    /// This frame's turn toward the locked mob; None when it is gone or out of reach.
    fn aim_lock_turn(&mut self, weapon: Weapon, seconds: f64) -> Option<[f64; 2]> {
        let Some(id) = self.aim_lock.target() else {
            self.aim_lock.pass(seconds, true);
            return Some([0.0; 2]);
        };
        // Where the frame draws the mob and the eye, between their last two ticks.
        let partial = self.frame_world_partial_tick();
        let p = self.player.as_ref()?;
        let eye = self.previous_position.lerp(p.position, partial);
        let eye = Vec3::new(eye.x, eye.y + f64::from(p.dimensions.eye_height), eye.z);
        let m = self
            .mobs
            .iter()
            .find(|m| m.id == id)
            .filter(|m| hostile(m))?;
        let offset = m.bounds().center();
        let behind = m.position.lerp(m.previous, 1.0 - partial);
        let point = Vec3::new(
            behind.x + offset.x - m.position.x,
            behind.y + offset.y - m.position.y,
            behind.z + offset.z - m.position.z,
        );
        let velocity = [
            m.position.x - m.previous.x,
            m.position.y - m.previous.y,
            m.position.z - m.previous.z,
        ];
        let away =
            (point.x - eye.x).powi(2) + (point.y - eye.y).powi(2) + (point.z - eye.z).powi(2);
        if away > (weapon.reach + 2.0).powi(2) {
            return None;
        }
        let visible = self.mob_world().line_of_sight(eye, point);
        self.aim_lock.pass(seconds, visible);
        self.aim_lock.target()?;

        let mut at = [point.x, point.y, point.z];
        let mut lob = None;
        if let Some(speed) = weapon.speed {
            // A shot leaves from just under the eye; lead the mob by the shot's flight.
            let from = [eye.x, eye.y - 0.1, eye.z];
            let mut ticks = 0.0;
            for _ in 0..3 {
                at = [
                    point.x + velocity[0] * ticks,
                    point.y + velocity[1] * ticks,
                    point.z + velocity[2] * ticks,
                ];
                let flat = (at[0] - from[0]).hypot(at[2] - from[2]);
                let Some((pitch, flight)) = aim::lob(flat, at[1] - from[1], speed) else {
                    break;
                };
                (lob, ticks) = (Some(pitch), flight);
            }
        }
        let [x, y, z] = [at[0] - eye.x, at[1] - eye.y, at[2] - eye.z];
        let yaw = aim::wrap((-x).atan2(z).to_degrees() - f64::from(self.yaw));
        let pitch = lob.unwrap_or_else(|| (-y).atan2(x.hypot(z)).to_degrees());
        Some(
            self.aim_lock
                .follow([yaw, pitch - f64::from(self.pitch)], seconds),
        )
    }

    /// The hostile mob in sight nearest the crosshair within `cone` degrees and `reach` blocks.
    fn nearest_hostile(&self, cone: f64, reach: f64) -> Option<(u32, Aim)> {
        let (eye, view) = self.aim()?;
        let from = Vec3::new(eye[0], eye[1], eye[2]);
        let world = self.mob_world();
        let mut best: Option<(u32, Aim)> = None;
        for m in self.mobs.iter().filter(|m| hostile(m)) {
            let c = m.bounds().center();
            let away = (c.x - from.x).powi(2) + (c.y - from.y).powi(2) + (c.z - from.z).powi(2);
            if away > reach * reach {
                continue;
            }
            let Some(target) = aim::toward(eye, view, [c.x, c.y, c.z]) else {
                continue;
            };
            // The sight line is the costly test: only for one nearer the crosshair.
            if target.angle < best.map_or(cone, |b| b.1.angle) && world.line_of_sight(from, c) {
                best = Some((m.id, target));
            }
        }
        best
    }
}
