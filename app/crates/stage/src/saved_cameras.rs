//! Nothing here is synced: where one operator was looking is not a fact about
//! the venue.
//!
//! The pose is the camera's spherical form — target, radius and the two
//! angles — because that is what the orbit controller works in. Storing an eye
//! and a target and deriving the angles back is how a camera drifts.

use std::collections::BTreeMap;

use luma_core::Luma;
use luma_scene::Camera;
use serde::{Deserialize, Serialize};

use crate::{area, area_mut};

const KEY: &str = "camera-poses";

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct Snapshot {
    venues: BTreeMap<String, Pose>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pose {
    target: [f32; 3],
    radius: f32,
    azimuth: f32,
    polar: f32,
}

impl Pose {
    pub(crate) fn of(camera: &Camera) -> Self {
        Self {
            target: camera.target.to_array(),
            radius: camera.radius,
            azimuth: camera.azimuth,
            polar: camera.polar,
        }
    }

    pub(crate) fn applied(self, camera: Camera) -> Camera {
        Camera {
            target: self.target.into(),
            radius: self.radius,
            azimuth: self.azimuth,
            polar: self.polar,
            ..camera
        }
    }
}

pub(crate) type SavedCameras = luma_core::session::Stored<Snapshot>;

pub(crate) fn empty() -> SavedCameras {
    SavedCameras::new(KEY)
}

pub(crate) fn read(stored: Option<&str>) -> SavedCameras {
    SavedCameras::read(KEY, stored)
}

impl Snapshot {
    pub(crate) fn pose(&self, venue_id: &str) -> Option<Pose> {
        self.venues.get(venue_id).copied()
    }
}

pub(crate) fn load(s: &mut Luma) {
    let stored = s.library.get_session_item(KEY);
    s.spawn(stored, |s, stored, _| {
        area_mut(s).saved_cameras = read(stored.ok().flatten().as_deref());
    });
}

pub(crate) fn save_camera(s: &mut Luma) {
    let stage = area(s);
    let Some((venue, pose)) = stage
        .visualizer
        .as_ref()
        .and_then(|visualizer| Some((visualizer.venue_id.clone(), visualizer.settled_pose()?)))
    else {
        return;
    };
    if stage.saved_cameras.value().pose(&venue) == Some(pose) {
        return;
    }
    let mut snapshot = stage.saved_cameras.value().clone();
    snapshot.venues.insert(venue, pose);
    s.store_session(|s| &mut area_mut(s).saved_cameras, snapshot);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pose_round_trips_through_its_stored_form() {
        let camera = Camera {
            target: glam::Vec3::new(1.0, -2.0, 3.0),
            radius: 12.5,
            azimuth: 0.7,
            polar: 1.1,
            ..Camera::default()
        };
        let mut venues = BTreeMap::new();
        venues.insert("club".to_string(), Pose::of(&camera));
        let json = serde_json::to_string(&Snapshot { venues }).unwrap();
        let stored = read(Some(&json));
        let restored = stored
            .value()
            .pose("club")
            .unwrap()
            .applied(Camera::default());
        assert_eq!(restored, camera);
        assert_eq!(stored.value().pose("elsewhere"), None);
    }

    #[test]
    fn the_lens_stays_the_cameras_own() {
        let lens = Camera {
            fov_y_deg: 35.0,
            znear: 0.25,
            ..Camera::default()
        };
        let moved = Pose::of(&Camera::default()).applied(lens);
        assert_eq!(moved.fov_y_deg, 35.0);
        assert_eq!(moved.znear, 0.25);
    }
}
