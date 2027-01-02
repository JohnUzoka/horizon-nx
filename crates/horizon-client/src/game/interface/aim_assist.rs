//! Aiming help with a controller: a finger on the screen turns the view (`touch::drag`), and
//! the gentle aim assist (`aim`) eases it near a hostile mob.

use super::{Game, Screen};
use horizon_client::aim::{self, Aim};
use horizon_client::touch::drag::Lift;
use horizon_core::geometry::Vec3;
use horizon_gameplay::mob_level::MobLevel;
use std::time::Instant;
use winit::event::{MouseButton, Touch, TouchPhase};

impl Game<'_> {
    /// Whether a finger on the screen is on the world being played, not on a menu.
    fn touch_plays(&self) -> bool {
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
                return self.touch_plays() && self.drag_look.start(touch.id, at, Instant::now());
            }
            TouchPhase::Moved => {
                let [right, down] = self.drag_look.moved(touch.id, at);
                if (right != 0.0 || down != 0.0) && self.touch_plays() {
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
                Some(Lift::Click) if touch.phase == TouchPhase::Ended && self.touch_plays() => {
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
        if self.drag_look.hold(Instant::now()) && self.touch_plays() {
            self.touch_button(true);
        }
    }

    fn touch_button(&mut self, pressed: bool) {
        if let Err(e) = self.play_mouse(MouseButton::Left, pressed) {
            log::warn!("Horizon: touch: {e}");
        }
    }

    /// The player's `[yaw, pitch]` turn in degrees, eased by Aim Assist when it is on and the
    /// world is the player's own (never on another's server).
    pub(in crate::game) fn aim_assisted(&self, turn: [f64; 2]) -> [f64; 2] {
        if !self.settings.controller.aim_assist
            || turn == [0.0; 2]
            || !(self.has_singleplayer_server() || self.options.split_own_world)
        {
            return turn;
        }
        self.assist_target()
            .map_or(turn, |target| aim::assist(turn, &target))
    }

    /// The hostile mob in sight nearest the crosshair, within the assist's cone and reach.
    fn assist_target(&self) -> Option<Aim> {
        let (eye, view) = self.aim()?;
        let from = Vec3::new(eye[0], eye[1], eye[2]);
        let world = self.mob_world();
        let mut best: Option<Aim> = None;
        for m in self.mobs.iter() {
            if !m.is_enemy() || !m.alive() || m.removed || m.is_invisible() {
                continue;
            }
            let c = m.bounds().center();
            let away = (c.x - from.x).powi(2) + (c.y - from.y).powi(2) + (c.z - from.z).powi(2);
            if away > aim::REACH * aim::REACH {
                continue;
            }
            let Some(target) = aim::toward(eye, view, [c.x, c.y, c.z]) else {
                continue;
            };
            // The sight line is the costly test: only for one nearer the crosshair.
            if target.angle < best.map_or(aim::CONE, |b| b.angle) && world.line_of_sight(from, c) {
                best = Some(target);
            }
        }
        best
    }
}
