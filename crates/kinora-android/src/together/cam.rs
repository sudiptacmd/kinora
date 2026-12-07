//! The camera side of the Together room: turning the camera on and off under the room policy, the roster with camera
//! state for the tiles, and which cameras the user chose not to receive. Pixels and threads live in `crate::camera`.
//!
//! Kotlin calls these through `camera_jni` on its own schedule (a poll of `cam_state` about three times a second),
//! so none of this touches the room poll JSON.

use kinora_core::rt::{CamState, CameraEngine, CameraEvent, MicState, ParticipantId};
use serde_json::{Value, json};

use super::{Player, Together};
use crate::camera::CamRoom;
use crate::player::lock;

impl Together {
    /// The camera pipes for this room, created the first time they are needed (a room that has a participant id).
    fn cam_room(&mut self) -> Option<&mut CamRoom> {
        if self.cam.room.is_none() {
            let me = self.me?;
            let room = Player::room(self)?;
            self.cam.room = Some(CamRoom::new(room, me));
        }
        self.cam.room.as_mut()
    }

    /// Whether the room policy lets me send a camera (the host is exempt, like on the desktop).
    fn cam_permitted(&self) -> Result<(), String> {
        if self.host.is_some() {
            return Ok(());
        }
        let (Some(room), Some(me)) = (Player::room(self), self.me) else {
            return Err("Join a room first.".into());
        };
        let snapshot = room.subscribe();
        let snapshot = snapshot.borrow();
        if !snapshot.state.policy.allow_cam {
            return Err("The host has turned cameras off.".into());
        }
        let blocked = snapshot
            .participants
            .iter()
            .find(|p| p.id == me)
            .and_then(|p| p.policy)
            .is_some_and(|p| !p.allow_cam);
        if blocked {
            return Err("The host has turned your camera off.".into());
        }
        Ok(())
    }

    fn cam_stop(&mut self) {
        if let Some(room) = &self.cam.room {
            room.engine.stop();
            room.forget(room.me);
        }
        self.cam.on = false;
    }
}

impl Player {
    /// Turn my camera on or off. Returns why it could not be turned on. Kotlin starts Camera2 only after this
    /// returned `None` and stops it as soon as the state says the camera is off.
    pub(crate) fn cam_set(&self, on: bool) -> Option<String> {
        let mut tg = lock(&self.together);
        if !on {
            if tg.cam.on {
                tg.cam_stop();
                Self::advertise(&tg);
            }
            return None;
        }
        if tg.cam.on {
            return None;
        }
        if let Err(why) = tg.cam_permitted() {
            return Some(why);
        }
        let Some(cam) = tg.cam_room() else {
            return Some("The camera needs a room with a newer Kinora host.".into());
        };
        // Encoder problems (no VP8 in this build) surface here, before the camera is opened.
        if let Err(error) = cam.engine.start(None) {
            return Some(format!("Could not start the camera. {error}"));
        }
        tg.cam.on = true;
        tg.cam.error = None;
        Self::advertise(&tg);
        None
    }

    /// The cameras (participant ids) the user does not want to receive; they are unsubscribed.
    pub(crate) fn cam_hide(&self, hidden: &[u8]) {
        let mut tg = lock(&self.together);
        let hidden: Vec<ParticipantId> = hidden.iter().map(|id| ParticipantId(*id)).collect();
        tg.cam.hidden.clone_from(&hidden);
        if let Some(cam) = tg.cam_room() {
            cam.set_hidden(hidden);
        }
    }

    /// The camera view of the room as JSON: who is in it with which devices, whether my camera may and does run.
    pub(crate) fn cam_state(&self) -> String {
        let mut tg = lock(&self.together);
        let Some(room) = Self::room(&tg) else {
            return json!({"room": false}).to_string();
        };
        let Some(me) = tg.me else {
            return json!({"room": true, "available": false}).to_string();
        };
        tg.cam_room();
        let permission = tg.cam_permitted();
        if tg.cam.on {
            let mut problem = permission.as_ref().err().cloned();
            let events: Vec<CameraEvent> = tg
                .cam
                .room
                .as_ref()
                .map(|c| c.engine.events().try_iter().collect())
                .unwrap_or_default();
            for event in events {
                problem = problem.or(match event {
                    CameraEvent::Error(error) => Some(format!("The camera stopped. {error}")),
                    CameraEvent::DeviceLost => Some("Your camera was disconnected.".to_owned()),
                    _ => None,
                });
            }
            if let Some(problem) = problem {
                tg.cam.error = Some(problem);
                tg.cam_stop();
                Self::advertise(&tg);
            }
        }
        let snapshot = room.subscribe();
        let snapshot = snapshot.borrow().clone();
        let people: Vec<Value> = snapshot
            .participants
            .iter()
            .map(|p| {
                json!({
                    "id": p.id.0,
                    "name": p.profile.name,
                    "host": p.id.is_host(),
                    "you": p.id == me,
                    "cam": p.media.cam == CamState::On,
                    "mic": match p.media.mic {
                        MicState::Live => "live",
                        MicState::Muted => "muted",
                        MicState::Off => "off",
                    },
                    "speaking": p.media.speaking,
                    "legacy": p.legacy,
                    "camAllowed": snapshot.state.policy.allow_cam
                        && p.policy.is_none_or(|policy| policy.allow_cam),
                })
            })
            .collect();
        // Pictures of people who left or switched their camera off are not kept.
        let now_on: Vec<ParticipantId> = snapshot
            .participants
            .iter()
            .filter(|p| p.media.cam == CamState::On && p.id != me)
            .map(|p| p.id)
            .collect();
        let gone: Vec<ParticipantId> = tg
            .cam
            .seen_on
            .iter()
            .copied()
            .filter(|id| !now_on.contains(id))
            .collect();
        if let Some(cam) = &tg.cam.room {
            for id in gone {
                cam.forget(id);
            }
        }
        tg.cam.seen_on = now_on;
        let legacy = snapshot.participants.iter().any(|p| p.id == me && p.legacy);
        let paused = tg.cam.on && room.camera_paused();
        let error = tg.cam.error.take();
        json!({
            "room": true,
            "available": tg.cam.room.is_some() && !legacy,
            "me": me.0,
            "host": tg.host.is_some(),
            "on": tg.cam.on,
            "allowed": permission.is_ok(),
            "reason": permission.err(),
            "paused": paused,
            "error": error,
            "people": people,
        })
        .to_string()
    }
}
