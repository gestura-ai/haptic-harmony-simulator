//! The touch controller: fingers and buttons in, [`Touch`] reports out.

use gestura_device::DeviceProfile;
use gestura_device::profile::{Control, ControlKind};

use super::engine::{Touch, TouchCode};

#[derive(Debug, Clone, Copy)]
struct Finger {
    down_ms: u64,
    start: f32,
    at: f32,
    swiped: bool,
}

/// Tracks one finger per control.
#[derive(Debug, Default)]
pub struct Front {
    fingers: Vec<Option<Finger>>,
}

impl Front {
    pub fn new(profile: &DeviceProfile) -> Self {
        Self {
            fingers: vec![None; profile.controls.len()],
        }
    }

    pub fn is_down(&self, control: usize) -> bool {
        self.fingers[control].is_some()
    }

    /// Lifts every finger without a gesture.
    pub fn clear(&mut self) {
        self.fingers.fill(None);
    }

    pub fn press(&mut self, control: usize, spec: &Control, now_ms: u64, at: f32) -> Touch {
        let at = at.clamp(0.0, 1.0);
        self.fingers[control] = Some(Finger {
            down_ms: now_ms,
            start: at,
            at,
            swiped: false,
        });
        report(control, spec, true, at, TouchCode::None)
    }

    pub fn slide(
        &mut self,
        control: usize,
        profile: &DeviceProfile,
        now_ms: u64,
        at: f32,
    ) -> Option<Touch> {
        let spec = &profile.controls[control];
        let finger = self.fingers[control].as_mut()?;
        finger.at = at.clamp(0.0, 1.0);
        let travel = finger.at - finger.start;
        let limits = &profile.recognizer;
        let swipe = spec.kind == ControlKind::TouchSlider
            && !finger.swiped
            && travel.abs() >= limits.swipe_min_fraction
            && now_ms - finger.down_ms <= u64::from(limits.swipe_max_ms);
        finger.swiped |= swipe;
        let code = match (swipe, (travel > 0.0) != spec.reversed) {
            (false, _) => TouchCode::None,
            (true, true) => TouchCode::SwipeRight,
            (true, false) => TouchCode::SwipeLeft,
        };
        Some(report(control, spec, true, finger.at, code))
    }

    pub fn release(
        &mut self,
        control: usize,
        profile: &DeviceProfile,
        now_ms: u64,
    ) -> Option<Touch> {
        let spec = &profile.controls[control];
        let finger = self.fingers[control].take()?;
        let still = (finger.at - finger.start).abs() < profile.recognizer.swipe_min_fraction;
        let quick = now_ms - finger.down_ms <= u64::from(profile.recognizer.tap_max_ms);
        let code = if senses_taps(spec) && still && quick && !finger.swiped {
            TouchCode::Tap
        } else {
            TouchCode::None
        };
        Some(report(control, spec, false, finger.at, code))
    }

    /// What the raw stream says about touch: slider position, and touched.
    pub fn stream(&self, profile: &DeviceProfile) -> (u16, bool) {
        let slider = profile
            .controls
            .iter()
            .position(|c| c.kind == ControlKind::TouchSlider);
        let position = slider
            .and_then(|i| Some(position(&profile.controls[i], self.fingers[i]?.at)))
            .unwrap_or(0);
        let touched = profile
            .controls
            .iter()
            .zip(&self.fingers)
            .any(|(c, f)| f.is_some() && c.kind != ControlKind::Button);
        (position, touched)
    }
}

pub fn senses_taps(spec: &Control) -> bool {
    match spec.kind {
        ControlKind::TouchPad | ControlKind::Button => true,
        ControlKind::TouchSlider => spec.taps,
        ControlKind::Encoder | ControlKind::Motion => false,
    }
}

fn position(spec: &Control, at: f32) -> u16 {
    (at * f32::from(spec.resolution.unwrap_or(0))).round() as u16
}

fn report(control: usize, spec: &Control, touched: bool, at: f32, code: TouchCode) -> Touch {
    Touch {
        control,
        touched,
        position: position(spec, at),
        code,
        taps: senses_taps(spec),
    }
}
