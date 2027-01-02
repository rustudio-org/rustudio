//! Local OpenXR tracking poses, expressed in Roblox studs in tracking space (0.3 metres per stud).
use rustudio_core::math::Xform;
use glam::{Mat3, Vec3};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
#[derive(Clone, Copy)]
struct Tracking { poses: [Option<Xform>; 3], aims: [Option<Xform>; 2], origin: Xform, controls: Controls }
static TRACKING: Mutex<Option<Tracking>> = Mutex::new(None);
static DEVICE_NAME: Mutex<String> = Mutex::new(String::new());
static ENABLED: AtomicBool = AtomicBool::new(false);
static EVER_ENABLED: AtomicBool = AtomicBool::new(false);
const ID: Xform = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
/// Gamepad-compatible controller state. Button bits follow the player gamepad
/// mapping, with the two sticks expressed in the usual [-1, 1] range.
#[derive(Clone, Copy, Default)]
pub struct Controls { pub buttons: u32, pub sticks: [glam::Vec2; 2] }
pub fn publish_controls(controls: Controls) {
    if let Some(s) = TRACKING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        s.controls = controls;
    }
}
pub fn controls() -> Option<Controls> {
    if !ENABLED.load(Ordering::Acquire) {
        return None;
    }
    TRACKING.lock().unwrap_or_else(|e| e.into_inner()).map(|s| s.controls)
}
/// Publish head, left hand and right hand in that order. Positions are in studs.
pub fn publish(poses: [Option<Xform>; 3]) {
    let mut state = TRACKING.lock().unwrap_or_else(|e| e.into_inner());
    let origin = state.map_or(ID, |s| s.origin);
    let controls = state.map_or(Controls::default(), |s| s.controls);
    let aims = state.map_or([None; 2], |s| s.aims);
    *state = Some(Tracking { poses, aims, origin, controls });
    EVER_ENABLED.store(true, Ordering::Release);
    ENABLED.store(true, Ordering::Release);
}
pub fn publish_aims(aims: [Option<Xform>; 2]) {
    if let Some(s) = TRACKING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { s.aims = aims; }
}
pub fn aim(hand: usize) -> Option<Xform> {
    let state = TRACKING.lock().unwrap_or_else(|e| e.into_inner());
    let s = state.as_ref()?;
    Some(s.origin.to_local(&s.aims.get(hand).copied().flatten()?))
}
pub fn set_device_name(name: String) {
    *DEVICE_NAME.lock().unwrap_or_else(|e| e.into_inner()) = if name.trim().is_empty() { "OpenXR".into() } else { name };
}
pub fn device_name() -> String { DEVICE_NAME.lock().unwrap_or_else(|e| e.into_inner()).clone() }
pub fn clear() {
    *TRACKING.lock().unwrap_or_else(|e| e.into_inner()) = None;
    DEVICE_NAME.lock().unwrap_or_else(|e| e.into_inner()).clear();
    ENABLED.store(false, Ordering::Release);
}
pub fn enabled() -> bool { ENABLED.load(Ordering::Acquire) }
pub fn ever_enabled() -> bool { EVER_ENABLED.load(Ordering::Acquire) }
fn index(name: &str) -> Option<usize> {
    match name { "Head" => Some(0), "LeftHand" => Some(1), "RightHand" => Some(2), _ => None }
}
pub fn pose(name: &str) -> Option<Xform> {
    let state = TRACKING.lock().unwrap_or_else(|e| e.into_inner());
    let s = state.as_ref()?;
    Some(s.origin.to_local(&s.poses[index(name)?]?))
}
/// Tracking-space origin used by both rendering and Luau after recentering.
pub fn origin() -> Xform {
    TRACKING.lock().unwrap_or_else(|e| e.into_inner()).map_or(ID, |s| s.origin)
}
pub fn recenter() {
    let mut state = TRACKING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = state.as_mut() {
        if let Some(head) = s.poses[0] {
            let forward = -head.rot.z_axis;
            let yaw = (-forward.x).atan2(-forward.z);
            s.origin = Xform { pos: head.pos, rot: Mat3::from_rotation_y(yaw) };
        }
    }
}
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tracking_and_recenter() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        publish([Some(Xform { pos: Vec3::new(1.0, 2.0, 3.0), rot: Mat3::IDENTITY }), None, None]);
        assert_eq!(pose("Head").unwrap().pos, Vec3::new(1.0, 2.0, 3.0));
        assert!(pose("LeftHand").is_none());
        recenter();
        assert_eq!(pose("Head").unwrap().pos, Vec3::ZERO);
        let head = Xform { pos: Vec3::new(1.0, 2.0, 3.0),
            rot: Mat3::from_rotation_y(0.7) * Mat3::from_rotation_x(0.3) };
        let left = Xform { pos: Vec3::new(0.5, 1.4, 2.5), rot: Mat3::from_rotation_z(0.4) };
        let right = Xform { pos: Vec3::new(1.5, 1.4, 2.5), rot: Mat3::from_rotation_x(-0.2) };
        publish([Some(head), Some(left), Some(right)]);
        publish_aims([Some(left), Some(right)]);
        recenter();
        for (name, raw) in [("Head", head), ("LeftHand", left), ("RightHand", right)] {
            let actual = pose(name).unwrap();
            let expected = origin().to_local(&raw);
            assert!((actual.pos - expected.pos).length() < 1e-5);
            assert!((actual.rot.z_axis - expected.rot.z_axis).length() < 1e-5);
        }
        assert!((aim(1).unwrap().pos - pose("RightHand").unwrap().pos).length() < 1e-5);
        assert!(pose("Unknown").is_none());
        clear();
        assert!(!enabled());
    }
}
