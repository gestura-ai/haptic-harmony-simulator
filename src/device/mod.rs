//! A simulated device, built from a device file.
//!
//! [`SimDevice`] is the whole device in one place: the wearer's side
//! ([`press`](SimDevice::press), [`turn`](SimDevice::turn),
//! [`set_charger`](SimDevice::set_charger), …) and the host's side
//! ([`read`](SimDevice::read), [`write`](SimDevice::write), …). It does no
//! I/O and has its own clock, so a test can run an hour of battery in a
//! millisecond and always get the same answer.
//!
//! [`SimHost`](host::SimHost) runs one in real time, and
//! [`SimLink`](host::SimLink) connects to it as an app would.

pub mod control;
pub mod engine;
pub mod front;
pub mod haptic;
pub mod host;
#[cfg(feature = "native-ble")]
pub mod native;
pub mod power;
pub mod server;

use std::collections::{BTreeMap, BTreeSet};

use gestura_device::descriptor;
use gestura_device::profile::{ControlKind, Pattern};
use gestura_device::{
    AttError, Characteristic, DeviceDescriptor, DeviceProfile, Gesture, MAX_VALUE,
};
use gestura_protocol::{
    AckPayload, AckStatus, BatterySnapshot, DegradedMode, DeviceEvent, DeviceStateSnapshot,
    ProtocolEnvelope, ProtocolMessageKind, RingConfig, SensorSample, TrustState, gesture_label,
};
use serde::{Deserialize, Serialize};

use crate::trust::{PrivilegedAction, TrustPolicy};
use engine::{Engine, GenericEngine, Motion, Recognized, Touch};
use front::Front;
use power::{Charger, HapticLimit, PowerModel};

/// One connected host.
pub type Central = u32;

const SENSOR_STEP_MS: u64 = 10;
const SNAPSHOT_EVERY_MS: u64 = 30_000;

/// What happens when a host needs a bond and has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pairing {
    /// Pair there and then, as phones and computers do.
    #[default]
    Automatic,
    /// Refuse until [`SimDevice::pair`] is called.
    Manual,
}

/// Who may play haptics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    /// What a device does: any bonded host.
    #[default]
    Bonded,
    /// Stricter than a device, for testing hosts: also needs
    /// [`SimDevice::enroll`] and a battery that isn't low.
    Enrolled,
}

/// Something worth showing to the person at the simulator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SimEvent {
    Gesture {
        gesture: String,
        confidence: f32,
        /// How many hosts were listening.
        sent_to: usize,
    },
    /// The device acted as a Bluetooth remote for a paired host.
    RemoteKey {
        key: String,
    },
    Haptic {
        pattern: Pattern,
        duration_ms: u32,
        reduced: bool,
    },
    HapticRefused {
        reason: String,
    },
    Connected {
        central: Central,
    },
    Disconnected {
        central: Central,
    },
    Bonded {
        central: Central,
    },
    Settings {
        sensitivity_percent: u8,
        raw_stream: bool,
        gesture_mask: u8,
        remote_control: bool,
    },
    /// A notification bigger than the connection can carry.
    TooBig {
        bytes: usize,
        limit: usize,
    },
    PoweredOff,
    PoweredOn,
}

/// What came out of the device since the last [`SimDevice::drain`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Output {
    pub notifications: Vec<(Central, Characteristic, Vec<u8>)>,
    pub events: Vec<SimEvent>,
}

/// Why the wearer's side of a call went nowhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    NoSuchControl(String),
    /// The control is of another kind.
    CantDoThat(String),
    CantMake(Gesture),
    Off,
}

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSuchControl(id) => write!(f, "this device has no control \"{id}\""),
            Self::CantDoThat(id) => write!(f, "\"{id}\" doesn't work that way"),
            Self::CantMake(g) => write!(f, "this device can't make a {}", g.label()),
            Self::Off => f.write_str("the battery is empty"),
        }
    }
}

impl std::error::Error for InputError {}

/// Why a host couldn't connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectError {
    /// The device has all the hosts it can take.
    Full,
    Off,
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Full => "the device is already connected to all the hosts it can take",
            Self::Off => "the device is off",
        })
    }
}

impl std::error::Error for ConnectError {}

#[derive(Debug, Default)]
struct Peer {
    mtu: u16,
    bonded: bool,
    enrolled: bool,
    subscribed: BTreeSet<Characteristic>,
    prepared: Option<(Characteristic, Vec<u8>)>,
    command: haptic::Pieces,
    descriptor_chunk: u16,
}

pub struct SimDevice {
    profile: DeviceProfile,
    engine: Box<dyn Engine>,
    front: Front,
    power: PowerModel,
    pub pairing: Pairing,
    pub policy: Policy,
    revoked: Option<String>,
    sensor_fault: bool,
    motion: Motion,
    config: [u8; 4],
    now_ms: u64,
    active_until_ms: u64,
    playing_until_ms: u64,
    /// One named pattern and one waveform can wait for the one that plays.
    waiting_pattern: Option<haptic::Command>,
    waiting_waveform: Option<haptic::Command>,
    next_sensor_ms: u64,
    next_stream_ms: u64,
    next_snapshot_ms: u64,
    batch: Vec<SensorSample>,
    batch_start_ms: u64,
    reported_percent: u8,
    reported_charging: bool,
    off: bool,
    messages: u64,
    gestures: u64,
    next_central: Central,
    peers: BTreeMap<Central, Peer>,
    out: Output,
}

impl SimDevice {
    /// Uses the generic engine.
    pub fn new(profile: DeviceProfile) -> Self {
        let engine = Box::new(GenericEngine::new(profile.recognizer.clone()));
        Self::with_engine(profile, engine)
    }

    pub fn with_engine(profile: DeviceProfile, mut engine: Box<dyn Engine>) -> Self {
        let mut config = RingConfig::default().to_bytes();
        config[3] = profile.wire.remote_control.into();
        engine.configure(RingConfig::from_bytes(&config));
        let power = PowerModel::new(&profile.power);
        let mut device = Self {
            front: Front::new(&profile),
            reported_percent: power.percent(),
            reported_charging: power.is_charging(),
            power,
            profile,
            engine,
            pairing: Pairing::default(),
            policy: Policy::default(),
            revoked: None,
            sensor_fault: false,
            motion: Motion::REST,
            config,
            now_ms: 0,
            active_until_ms: 0,
            playing_until_ms: 0,
            waiting_pattern: None,
            waiting_waveform: None,
            next_sensor_ms: 0,
            next_stream_ms: 0,
            next_snapshot_ms: SNAPSHOT_EVERY_MS,
            batch: Vec::new(),
            batch_start_ms: 0,
            off: false,
            messages: 0,
            gestures: 0,
            next_central: 1,
            peers: BTreeMap::new(),
            out: Output::default(),
        };
        device.wake();
        device
    }

    pub fn profile(&self) -> &DeviceProfile {
        &self.profile
    }

    pub fn engine_name(&self) -> String {
        self.engine.name()
    }

    pub fn now_ms(&self) -> u64 {
        self.now_ms
    }

    pub fn power(&self) -> &PowerModel {
        &self.power
    }

    pub fn config(&self) -> RingConfig {
        RingConfig::from_bytes(&self.config)
    }

    pub fn is_off(&self) -> bool {
        self.off
    }

    pub fn is_active(&self) -> bool {
        self.now_ms < self.active_until_ms
    }

    pub fn centrals(&self) -> impl Iterator<Item = (Central, bool)> {
        self.peers.iter().map(|(id, peer)| (*id, peer.bonded))
    }

    /// Everything that came out since the last call.
    pub fn drain(&mut self) -> Output {
        std::mem::take(&mut self.out)
    }

    // ---- The wearer's side ----

    /// Puts a finger down. `at` runs from 0 to 1 along a slider.
    pub fn press(&mut self, control: &str, at: f32) -> Result<(), InputError> {
        let index = self.pressable(control)?;
        if self.front.is_down(index) {
            return self.slide(control, at);
        }
        if self.numb(index) {
            return Ok(());
        }
        self.wake();
        let touch = self
            .front
            .press(index, &self.profile.controls[index], self.now_ms, at);
        self.touch(touch);
        Ok(())
    }

    /// Moves a finger that is down.
    pub fn slide(&mut self, control: &str, at: f32) -> Result<(), InputError> {
        let index = self.pressable(control)?;
        if self.numb(index) {
            return Ok(());
        }
        self.wake();
        if let Some(touch) = self.front.slide(index, &self.profile, self.now_ms, at) {
            self.touch(touch);
        }
        Ok(())
    }

    pub fn release(&mut self, control: &str) -> Result<(), InputError> {
        let index = self.pressable(control)?;
        if let Some(touch) = self.front.release(index, &self.profile, self.now_ms) {
            self.wake();
            self.touch(touch);
        }
        Ok(())
    }

    /// Turns an encoder; clockwise is positive.
    pub fn turn(&mut self, control: &str, steps: i32) -> Result<(), InputError> {
        let index = self.find(control)?;
        if self.profile.controls[index].kind != ControlKind::Encoder {
            return Err(InputError::CantDoThat(control.into()));
        }
        self.wake();
        // More than this in one go is a mistake, not a turn.
        let found = self.engine.turn(self.now_ms, steps.clamp(-100, 100));
        self.recognized(found);
        Ok(())
    }

    /// Moves the device until told otherwise.
    pub fn set_motion(&mut self, motion: Motion) {
        if motion != self.motion {
            self.wake();
        }
        self.motion = motion;
    }

    /// Makes one gesture the way a person would, through the sensors, letting
    /// the time it takes pass. Returns what the device made of it, which is
    /// nothing if the host switched that gesture off.
    pub fn perform(&mut self, gesture: Gesture) -> Result<Vec<String>, InputError> {
        if self.off {
            return Err(InputError::Off);
        }
        let (control, kind) = self
            .profile
            .controls
            .iter()
            .find(|c| self.profile.makes(c, gesture))
            .map(|c| (c.id.clone(), c.kind))
            .ok_or(InputError::CantMake(gesture))?;
        let limits = self.profile.recognizer.clone();
        let before = self.out.events.len();
        // An earlier tap must not become half of this one.
        self.advance(u64::from(limits.double_tap_ms) + 50);
        match (gesture, kind) {
            (Gesture::RotateCw | Gesture::RotateCcw, ControlKind::Motion) => {
                let sign = if gesture == Gesture::RotateCw { 1 } else { -1 };
                self.set_motion(Motion {
                    gyro_mdps: [sign * 2 * limits.rotate_mdps as i32, 0, 0],
                    ..Motion::REST
                });
                self.advance(u64::from(limits.rotate_min_ms) + 2 * SENSOR_STEP_MS);
                self.set_motion(Motion::REST);
            }
            (Gesture::RotateCw, _) => self.turn(&control, 1)?,
            (Gesture::RotateCcw, _) => self.turn(&control, -1)?,
            (Gesture::Tap, _) => self.tap(&control)?,
            (Gesture::DoubleTap, _) => {
                self.tap(&control)?;
                self.advance(u64::from(limits.double_tap_ms) / 3);
                self.tap(&control)?;
            }
            (Gesture::Hold, _) => {
                self.press(&control, 0.5)?;
                self.advance(u64::from(limits.hold_ms) + 200);
                self.release(&control)?;
            }
            (Gesture::SwipeLeft | Gesture::SwipeRight, _) => {
                let reversed = self.profile.control(&control).is_some_and(|c| c.reversed);
                let up = (gesture == Gesture::SwipeRight) != reversed;
                let at = |share: f32| if up { share } else { 1.0 - share };
                self.press(&control, at(0.1))?;
                for step in 1..=8 {
                    self.advance(20);
                    self.slide(&control, at(0.1 + 0.1 * step as f32))?;
                }
                self.release(&control)?;
            }
        }
        // Long enough for a tap to be sure it isn't a double tap.
        self.advance(u64::from(limits.double_tap_ms) + 50);
        Ok(self.out.events[before..]
            .iter()
            .filter_map(|e| match e {
                SimEvent::Gesture { gesture, .. } => Some(gesture.clone()),
                _ => None,
            })
            .collect())
    }

    fn tap(&mut self, control: &str) -> Result<(), InputError> {
        self.press(control, 0.5)?;
        self.advance(60);
        self.release(control)
    }

    pub fn set_battery_percent(&mut self, percent: f32) {
        self.power.set_percent(percent);
        self.power_changed();
    }

    pub fn set_charger(&mut self, charger: Charger) {
        self.power.charger = charger;
        self.power_changed();
    }

    pub fn set_temperature(&mut self, celsius: f32) {
        self.power.temperature_c = celsius;
        self.power_changed();
    }

    pub fn set_sensor_fault(&mut self, fault: bool) {
        self.sensor_fault = fault;
    }

    /// Lets time pass.
    pub fn advance(&mut self, ms: u64) {
        let end = self.now_ms + ms;
        while self.now_ms < end {
            let stream = self.streaming().then_some(self.next_stream_ms);
            let haptic_waiting = self.waiting_pattern.is_some() || self.waiting_waveform.is_some();
            let next = [
                Some(self.next_sensor_ms),
                Some(self.next_snapshot_ms),
                haptic_waiting.then_some(self.playing_until_ms),
                stream,
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(end)
            .clamp(self.now_ms + 1, end);
            let (active, connected) = (self.is_active(), !self.peers.is_empty());
            if !self.off {
                self.power.advance(next - self.now_ms, active, connected);
            } else if self.power.is_charging() {
                self.power.advance(next - self.now_ms, false, false);
            }
            self.now_ms = next;
            self.power_changed();
            self.play_next();
            if self.now_ms >= self.next_sensor_ms {
                self.next_sensor_ms = self.now_ms + SENSOR_STEP_MS;
                self.read_sensors();
            }
            if self.now_ms >= self.next_stream_ms {
                self.sample_stream();
            }
            if self.now_ms >= self.next_snapshot_ms {
                self.next_snapshot_ms += SNAPSHOT_EVERY_MS;
                self.send_snapshot();
            }
        }
    }

    // ---- The host's side ----

    /// Connects a host that negotiated this MTU (capped at the device's).
    pub fn connect(&mut self, mtu: u16) -> Result<Central, ConnectError> {
        if self.off {
            return Err(ConnectError::Off);
        }
        if self.peers.len() >= usize::from(self.profile.wire.max_connections) {
            return Err(ConnectError::Full);
        }
        let central = self.next_central;
        self.next_central += 1;
        self.peers.insert(
            central,
            Peer {
                mtu: mtu.clamp(23, self.profile.wire.max_mtu),
                ..Peer::default()
            },
        );
        self.out.events.push(SimEvent::Connected { central });
        Ok(central)
    }

    /// Trust ends with the connection, and so does the raw stream setting, as
    /// on the ring.
    pub fn disconnect(&mut self, central: Central) {
        if self.peers.remove(&central).is_some() {
            self.batch.clear();
            if self.peers.is_empty() {
                self.config[1] = 0;
            }
            self.out.events.push(SimEvent::Disconnected { central });
        }
    }

    pub fn mtu(&self, central: Central) -> Option<u16> {
        self.peers.get(&central).map(|p| p.mtu)
    }

    pub fn set_mtu(&mut self, central: Central, mtu: u16) -> Option<u16> {
        let mtu = mtu.clamp(23, self.profile.wire.max_mtu);
        self.peers.get_mut(&central).map(|p| {
            p.mtu = mtu;
            mtu
        })
    }

    /// Bonds a host. Does nothing once the device is revoked.
    pub fn pair(&mut self, central: Central) {
        if self.revoked.is_none()
            && let Some(peer) = self.peers.get_mut(&central)
            && !peer.bonded
        {
            peer.bonded = true;
            self.out.events.push(SimEvent::Bonded { central });
        }
    }

    /// Marks a bonded host as enrolled, for [`Policy::Enrolled`].
    pub fn enroll(&mut self, central: Central) {
        self.pair(central);
        if let Some(peer) = self.peers.get_mut(&central) {
            peer.enrolled = peer.bonded;
        }
    }

    /// Withdraws trust from every host, for good.
    pub fn revoke(&mut self, reason: impl Into<String>) {
        self.revoked = Some(reason.into());
        for peer in self.peers.values_mut() {
            peer.bonded = false;
            peer.enrolled = false;
            peer.subscribed.remove(&Characteristic::RawStream);
        }
    }

    pub fn has(&self, characteristic: Characteristic) -> bool {
        characteristic.present_on(&self.profile)
    }

    pub fn read(
        &mut self,
        central: Central,
        characteristic: Characteristic,
    ) -> Result<Vec<u8>, AttError> {
        self.allowed(central, characteristic, |p| p.read)
            .map_err(|e| e.unwrap_or(AttError::ReadNotPermitted))?;
        let text = |s: &str| Ok(s.as_bytes().to_vec());
        match characteristic {
            Characteristic::BatteryLevel => Ok(vec![self.power.percent()]),
            Characteristic::StateSnapshot => Ok(self.snapshot(central)),
            Characteristic::Config => Ok(self.config.to_vec()),
            Characteristic::Descriptor => {
                let json = DeviceDescriptor::from(&self.profile).to_bytes();
                descriptor::chunk(&json, self.peers[&central].descriptor_chunk)
                    .ok_or(AttError::InvalidOffset)
            }
            Characteristic::Manufacturer => text(&self.profile.vendor),
            Characteristic::Model => text(&self.profile.model),
            Characteristic::HardwareRevision => text(&self.profile.hardware_revision),
            Characteristic::FirmwareRevision => text(&self.profile.firmware_version),
            _ => Err(AttError::ReadNotPermitted),
        }
    }

    /// One write request, of at most the MTU less 3. A longer haptic command
    /// goes as several, which the device joins; see PROTOCOL.md, "Long
    /// commands".
    pub fn write(
        &mut self,
        central: Central,
        characteristic: Characteristic,
        bytes: &[u8],
    ) -> Result<(), AttError> {
        let mtu = self.mtu(central).ok_or(AttError::AttributeNotFound)?;
        if bytes.len() > usize::from(mtu) - 3 {
            return Err(AttError::InvalidAttributeLength);
        }
        self.write_part(central, characteristic, 0, bytes)
    }

    /// One write, or one part of it, from a radio that hands over a long write
    /// part by part and doesn't say when it ends.
    pub fn write_part(
        &mut self,
        central: Central,
        characteristic: Characteristic,
        offset: usize,
        bytes: &[u8],
    ) -> Result<(), AttError> {
        if characteristic != Characteristic::HapticCommand {
            return if offset == 0 {
                self.write_whole(central, characteristic, bytes)
            } else {
                Err(AttError::InvalidOffset)
            };
        }
        self.may_write(central, characteristic)?;
        if bytes.is_empty() {
            return Err(AttError::InvalidAttributeLength);
        }
        let now_ms = self.now_ms;
        let peer = self
            .peers
            .get_mut(&central)
            .ok_or(AttError::AttributeNotFound)?;
        match peer.command.add(now_ms, offset, bytes) {
            haptic::Joined::Incomplete => Ok(()),
            haptic::Joined::Whole(command) => self.play(central, &command),
            haptic::Joined::OutOfOrder => Err(AttError::InvalidOffset),
            haptic::Joined::TooLong => {
                self.refuse(0, AckStatus::Error, haptic::WAVEFORM_TOO_LARGE.into());
                Err(AttError::ValueNotAllowed)
            }
        }
    }

    /// Queues one piece of a long write, which ends at 512 bytes. Pieces must
    /// follow on; one that doesn't throws the whole queue away.
    pub fn prepare_write(
        &mut self,
        central: Central,
        characteristic: Characteristic,
        offset: usize,
        bytes: &[u8],
    ) -> Result<(), AttError> {
        let peer = self
            .peers
            .get_mut(&central)
            .ok_or(AttError::AttributeNotFound)?;
        if bytes.len() > usize::from(peer.mtu) - 5 {
            peer.prepared = None;
            return Err(AttError::InvalidAttributeLength);
        }
        let mut queue = match peer.prepared.take() {
            Some((c, queue)) if c == characteristic => queue,
            _ => Vec::new(),
        };
        if offset != queue.len() {
            return Err(AttError::InvalidOffset);
        }
        if offset + bytes.len() > MAX_VALUE {
            return Err(AttError::InvalidAttributeLength);
        }
        queue.extend_from_slice(bytes);
        peer.prepared = Some((characteristic, queue));
        Ok(())
    }

    pub fn execute_write(&mut self, central: Central) -> Result<(), AttError> {
        match self.peers.get_mut(&central).and_then(|p| p.prepared.take()) {
            Some((characteristic, bytes)) => self.write_part(central, characteristic, 0, &bytes),
            None => Ok(()),
        }
    }

    pub fn subscribe(
        &mut self,
        central: Central,
        characteristic: Characteristic,
    ) -> Result<(), AttError> {
        self.allowed(central, characteristic, |p| p.notify || p.indicate)
            .map_err(|e| e.unwrap_or(AttError::WriteNotPermitted))?;
        if let Some(peer) = self.peers.get_mut(&central) {
            peer.subscribed.insert(characteristic);
        }
        if characteristic == Characteristic::RawStream {
            self.wake();
            self.next_stream_ms = self.now_ms;
        }
        Ok(())
    }

    pub fn unsubscribe(&mut self, central: Central, characteristic: Characteristic) {
        if let Some(peer) = self.peers.get_mut(&central) {
            peer.subscribed.remove(&characteristic);
        }
    }

    // ---- Inside ----

    fn find(&self, control: &str) -> Result<usize, InputError> {
        if self.off {
            return Err(InputError::Off);
        }
        self.profile
            .controls
            .iter()
            .position(|c| c.id == control)
            .ok_or_else(|| InputError::NoSuchControl(control.into()))
    }

    fn pressable(&self, control: &str) -> Result<usize, InputError> {
        let index = self.find(control)?;
        match self.profile.controls[index].kind {
            ControlKind::TouchPad | ControlKind::TouchSlider | ControlKind::Button => Ok(index),
            ControlKind::Encoder | ControlKind::Motion => {
                Err(InputError::CantDoThat(control.into()))
            }
        }
    }

    /// Whether this one can't feel anything, because the touch sensor failed.
    fn numb(&self, index: usize) -> bool {
        self.sensor_fault && self.profile.controls[index].kind != ControlKind::Button
    }

    fn wake(&mut self) {
        let idle_after_ms = self
            .profile
            .power
            .battery()
            .map_or(u64::MAX, |b| u64::from(b.loads_ua.idle_after_s) * 1000);
        self.active_until_ms = self.now_ms.saturating_add(idle_after_ms);
    }

    fn touch(&mut self, touch: Touch) {
        let found = self.engine.touch(self.now_ms, touch);
        self.recognized(found);
    }

    fn read_sensors(&mut self) {
        if self.off {
            return;
        }
        let moves = self
            .profile
            .controls
            .iter()
            .any(|c| c.kind == ControlKind::Motion);
        let mut found = Vec::new();
        if moves && !self.sensor_fault {
            found.extend(self.engine.motion(self.now_ms, self.motion));
        }
        found.extend(self.engine.tick(self.now_ms));
        self.recognized(found);
    }

    fn recognized(&mut self, found: Vec<Recognized>) {
        for one in found {
            let label = gesture_label(&one.event.gesture);
            // An engine can know gestures this device doesn't have.
            let Some(gesture) =
                Gesture::from_label(label).filter(|g| self.profile.gestures.contains(g))
            else {
                continue;
            };
            let bytes = one.wire.unwrap_or_else(|| {
                let sequence = self.gestures;
                self.envelope(sequence, DeviceEvent::Gesture(one.event.clone()))
            });
            self.gestures += 1;
            let sent_to = self.notify(Characteristic::GestureEvent, |_| bytes.clone());
            self.out.events.push(SimEvent::Gesture {
                gesture: label.into(),
                confidence: one.event.confidence,
                sent_to,
            });
            // Remote keys go out encrypted, so only a paired host gets them.
            let paired = self.centrals().any(|(_, bonded)| bonded);
            if paired && self.config().hid_enabled && self.profile.wire.remote_control {
                self.out.events.push(SimEvent::RemoteKey {
                    key: remote_key(gesture).into(),
                });
            }
        }
    }

    fn envelope(&mut self, sequence: u64, payload: DeviceEvent) -> Vec<u8> {
        self.messages += 1;
        let envelope = ProtocolEnvelope {
            protocol_version: self.profile.wire.protocol_version.clone(),
            message_kind: ProtocolMessageKind::Event,
            message_id: format!("sim-{}", self.messages),
            sequence,
            timestamp_ms: self.now_ms,
            payload,
        };
        serde_json::to_vec(&envelope).expect("an envelope is plain data")
    }

    /// Sends to every subscribed host and says how many got it.
    fn notify(
        &mut self,
        characteristic: Characteristic,
        mut bytes: impl FnMut(Central) -> Vec<u8>,
    ) -> usize {
        let mut sent = 0;
        for (&central, peer) in &self.peers {
            if !peer.subscribed.contains(&characteristic) {
                continue;
            }
            let bytes = bytes(central);
            let limit = usize::from(peer.mtu) - 3;
            if bytes.len() > limit {
                self.out.events.push(SimEvent::TooBig {
                    bytes: bytes.len(),
                    limit,
                });
                continue;
            }
            self.out
                .notifications
                .push((central, characteristic, bytes));
            sent += 1;
        }
        sent
    }

    fn power_changed(&mut self) {
        if self.power.is_flat() && !self.off {
            self.off = true;
            self.front.clear();
            self.waiting_pattern = None;
            self.waiting_waveform = None;
            for central in self.peers.keys().copied().collect::<Vec<_>>() {
                self.disconnect(central);
            }
            self.out.events.push(SimEvent::PoweredOff);
        } else if self.off && !self.power.is_flat() {
            self.off = false;
            self.wake();
            self.out.events.push(SimEvent::PoweredOn);
        }
        let percent = self.power.percent();
        if percent != self.reported_percent {
            self.reported_percent = percent;
            self.notify(Characteristic::BatteryLevel, |_| vec![percent]);
        }
        let charging = self.power.is_charging();
        if charging != self.reported_charging {
            self.reported_charging = charging;
            self.send_snapshot();
        }
    }

    fn trust(&self, central: Central) -> TrustState {
        match self.peers.get(&central) {
            _ if self.revoked.is_some() => TrustState::Revoked,
            Some(peer) if peer.enrolled => TrustState::Enrolled,
            Some(peer) if peer.bonded => TrustState::Bonded,
            _ => TrustState::Discovered,
        }
    }

    fn degraded(&self) -> Vec<DegradedMode> {
        let mut modes = Vec::new();
        if self.power.is_low() {
            modes.push(DegradedMode::LowBattery);
        }
        if self.sensor_fault {
            modes.push(DegradedMode::SensorFault);
        }
        modes
    }

    /// `Err` with the reason a haptic from this host is refused.
    fn may_play(&self, central: Central) -> Result<(), String> {
        match self.policy {
            Policy::Bonded if self.trust(central) >= TrustState::Bonded => {
                if let Some(reason) = &self.revoked {
                    return Err(reason.clone());
                }
                Ok(())
            }
            Policy::Bonded => Err(haptic::NOT_BONDED.into()),
            Policy::Enrolled => {
                let decision = TrustPolicy {
                    trust_state: self.trust(central),
                    degraded_modes: self.degraded(),
                    firmware_compatible: true,
                    revocation_reason: self.revoked.clone(),
                }
                .evaluate(PrivilegedAction::HapticCommand);
                if decision.allowed {
                    Ok(())
                } else {
                    Err(decision.reason.unwrap_or_default())
                }
            }
        }
    }

    fn snapshot(&mut self, central: Central) -> Vec<u8> {
        let (active, connected) = (self.is_active(), !self.peers.is_empty());
        let state = DeviceStateSnapshot {
            battery: BatterySnapshot {
                level_percent: self.power.percent(),
                is_charging: self.power.is_charging(),
                voltage: f32::from(self.power.millivolts()) / 1000.0,
                temperature_celsius: self.power.temperature_c,
                health: "unknown".into(),
                time_remaining_minutes: self.power.minutes_left(active, connected),
            },
            trust_state: self.trust(central),
            degraded_modes: self.degraded(),
            firmware_version: self.profile.firmware_version.clone(),
            protocol_version: self.profile.wire.protocol_version.clone(),
            revocation_reason: self.revoked.clone(),
            privileged_actions_enabled: self.may_play(central).is_ok(),
        };
        self.envelope(0, DeviceEvent::StateSnapshot(state))
    }

    fn send_snapshot(&mut self) {
        let snapshots: BTreeMap<_, _> = self
            .peers
            .keys()
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .map(|c| (c, self.snapshot(c)))
            .collect();
        self.notify(Characteristic::StateSnapshot, |c| snapshots[&c].clone());
    }

    /// Checks that a host may use a characteristic this way, pairing it if
    /// that is what it takes. `Err(None)` means the property is missing.
    fn allowed(
        &mut self,
        central: Central,
        characteristic: Characteristic,
        way: impl Fn(gestura_device::Properties) -> bool,
    ) -> Result<(), Option<AttError>> {
        let properties = characteristic.properties();
        if !self.has(characteristic) || !self.peers.contains_key(&central) {
            return Err(Some(AttError::AttributeNotFound));
        }
        if !way(properties) {
            return Err(None);
        }
        if properties.bonded {
            if self.pairing == Pairing::Automatic {
                self.pair(central);
            }
            if !self.peers[&central].bonded {
                return Err(Some(AttError::InsufficientAuthentication));
            }
        }
        Ok(())
    }

    fn may_write(
        &mut self,
        central: Central,
        characteristic: Characteristic,
    ) -> Result<(), AttError> {
        self.allowed(central, characteristic, |p| p.write)
            .map_err(|error| {
                if characteristic == Characteristic::HapticCommand && self.has(characteristic) {
                    self.refuse(0, AckStatus::Denied, haptic::NOT_BONDED.into());
                }
                error.unwrap_or(AttError::WriteNotPermitted)
            })
    }

    fn write_whole(
        &mut self,
        central: Central,
        characteristic: Characteristic,
        bytes: &[u8],
    ) -> Result<(), AttError> {
        self.may_write(central, characteristic)?;
        match characteristic {
            Characteristic::Config => self.configure(bytes),
            Characteristic::Descriptor => {
                let index = <[u8; 2]>::try_from(bytes)
                    .map(u16::from_le_bytes)
                    .map_err(|_| AttError::InvalidAttributeLength)?;
                if let Some(peer) = self.peers.get_mut(&central) {
                    peer.descriptor_chunk = index;
                }
                Ok(())
            }
            Characteristic::OtaUpdate => Err(AttError::RequestNotSupported),
            _ => Err(AttError::WriteNotPermitted),
        }
    }

    /// One to four bytes; the ones left out keep their value, and so do the
    /// two switches when written as 0xFF.
    fn configure(&mut self, bytes: &[u8]) -> Result<(), AttError> {
        if bytes.is_empty() || bytes.len() > self.config.len() {
            return Err(AttError::InvalidAttributeLength);
        }
        self.wake();
        for (i, &byte) in bytes.iter().enumerate() {
            if !(matches!(i, 1 | 3) && byte == 0xFF) {
                self.config[i] = byte;
            }
        }
        let config = self.config();
        self.engine.configure(config);
        if !config.raw_stream_opt_in {
            self.batch.clear();
        }
        self.next_stream_ms = self.now_ms;
        self.out.events.push(SimEvent::Settings {
            sensitivity_percent: engine::sensitivity_percent(config),
            raw_stream: config.raw_stream_opt_in,
            gesture_mask: config.gesture_mask,
            remote_control: config.hid_enabled,
        });
        Ok(())
    }

    fn play(&mut self, central: Central, bytes: &[u8]) -> Result<(), AttError> {
        let haptics = self
            .profile
            .haptics
            .clone()
            .ok_or(AttError::AttributeNotFound)?;
        self.wake();
        let command = match haptic::decode(bytes, &haptics) {
            Ok(command) => command,
            Err(refused) => {
                self.refuse(refused.sequence, AckStatus::Error, refused.reason.into());
                return Err(AttError::ValueNotAllowed);
            }
        };
        if let Err(reason) = self.may_play(central) {
            self.refuse(command.sequence, AckStatus::Denied, reason);
            return Err(AttError::ValueNotAllowed);
        }
        let waveform = command.pattern == Pattern::Waveform;
        let refused = match self.power.haptic_limit() {
            HapticLimit::BatteryLow => Some(haptic::BATTERY_TOO_LOW),
            HapticLimit::TooCold => Some(haptic::TOO_COLD),
            _ if !command.playable => Some(haptic::NOT_PLAYABLE),
            _ if waveform && self.waiting_waveform.is_some() => Some(haptic::ANOTHER_WAITING),
            HapticLimit::Full | HapticLimit::Reduced => None,
        };
        if let Some(reason) = refused {
            // The command was fine, so the write succeeds; the ack says why
            // nothing was felt.
            self.refuse(command.sequence, AckStatus::Denied, reason.into());
            return Ok(());
        }
        let sequence = command.sequence;
        if waveform {
            self.waiting_waveform = Some(command);
        } else {
            self.waiting_pattern = Some(command);
        }
        self.play_next();
        self.ack(sequence, AckStatus::Ok, None);
        Ok(())
    }

    /// Starts what is waiting once the last one is over.
    fn play_next(&mut self) {
        while self.now_ms >= self.playing_until_ms {
            let next = self.waiting_pattern.take();
            let Some(command) = next.or_else(|| self.waiting_waveform.take()) else {
                return;
            };
            let limit = self.power.haptic_limit();
            if matches!(limit, HapticLimit::BatteryLow | HapticLimit::TooCold) {
                continue;
            }
            self.power.spend_haptic();
            self.playing_until_ms = self.now_ms + u64::from(command.duration_ms);
            self.out.events.push(SimEvent::Haptic {
                pattern: command.pattern,
                duration_ms: command.duration_ms,
                reduced: limit == HapticLimit::Reduced,
            });
        }
    }

    fn refuse(&mut self, sequence: u64, status: AckStatus, reason: String) {
        self.out.events.push(SimEvent::HapticRefused {
            reason: reason.clone(),
        });
        self.ack(sequence, status, Some(reason));
    }

    fn ack(&mut self, sequence: u64, status: AckStatus, reason: Option<String>) {
        let bytes = self.envelope(
            0,
            DeviceEvent::Ack(AckPayload {
                sequence,
                status,
                reason,
            }),
        );
        self.notify(Characteristic::StateSnapshot, |_| bytes.clone());
    }

    fn streaming(&self) -> bool {
        !self.off
            && !self.sensor_fault
            && !self.profile.streams.is_empty()
            && self.config().raw_stream_opt_in
            && self.is_active()
            && self
                .peers
                .values()
                .any(|p| p.subscribed.contains(&Characteristic::RawStream))
    }

    fn sample_stream(&mut self) {
        let Some(stream) = self.profile.streams.first().cloned() else {
            self.next_stream_ms = u64::MAX;
            return;
        };
        let period_ms = 1000 / u64::from(stream.rate_hz);
        self.next_stream_ms = self.now_ms + period_ms;
        if !self.streaming() {
            // Going idle sends what there is.
            self.flush_stream(period_ms);
            return;
        }
        if self.batch.is_empty() {
            self.batch_start_ms = self.now_ms;
        }
        let (slider_pos, touched) = self.front.stream(&self.profile);
        let [ax_mg, ay_mg, az_mg] = self.motion.accel_mg.map(clamp16);
        let [gx_ddps, gy_ddps, gz_ddps] = self.motion.gyro_mdps.map(|r| clamp16(r / 100));
        self.batch.push(SensorSample {
            ax_mg,
            ay_mg,
            az_mg,
            gx_ddps,
            gy_ddps,
            gz_ddps,
            slider_pos,
            touched,
        });
        if self.batch.len() >= usize::from(stream.batch) {
            self.flush_stream(period_ms);
        }
    }

    fn flush_stream(&mut self, period_ms: u64) {
        if self.batch.is_empty() {
            return;
        }
        let touch_valid = self
            .profile
            .controls
            .iter()
            .any(|c| matches!(c.kind, ControlKind::TouchPad | ControlKind::TouchSlider));
        let frame = encode_frame(
            self.batch_start_ms as u32,
            period_ms as u8,
            touch_valid,
            &self.batch,
        );
        self.batch.clear();
        self.notify(Characteristic::RawStream, |_| frame.clone());
    }
}

/// Raw stream frame, version 1: 8 bytes of header, then 16 a sample.
pub fn encode_frame(
    t0_ms: u32,
    period_ms: u8,
    touch_valid: bool,
    samples: &[SensorSample],
) -> Vec<u8> {
    let mut out = vec![1, u8::from(touch_valid)];
    out.extend(t0_ms.to_le_bytes());
    out.extend([samples.len() as u8, period_ms]);
    for s in samples {
        for value in [s.ax_mg, s.ay_mg, s.az_mg, s.gx_ddps, s.gy_ddps, s.gz_ddps] {
            out.extend(value.to_le_bytes());
        }
        out.extend(s.slider_pos.to_le_bytes());
        out.extend([u8::from(s.touched), 0]);
    }
    out
}

fn clamp16(value: i32) -> i16 {
    value.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

/// The key the ring presses as a Bluetooth remote.
fn remote_key(gesture: Gesture) -> &'static str {
    match gesture {
        Gesture::Tap => "play_pause",
        Gesture::DoubleTap | Gesture::SwipeRight => "next",
        Gesture::SwipeLeft => "previous",
        Gesture::RotateCw => "volume_up",
        Gesture::RotateCcw => "volume_down",
        Gesture::Hold => "voice_command",
    }
}
