//! Driving a simulated device from outside: the window, the keyboard, a test
//! script or a WebSocket all send these same requests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use gestura_device::{DeviceProfile, Gesture, Overlay, ProfileRegistry};
use serde::{Deserialize, Serialize};

use super::engine::GenericEngine;
#[cfg(feature = "device-core")]
use super::firmware::FirmwareEngine;
use super::host::SimHost;
use super::power::Charger;
use super::{Pairing, Policy, SimDevice};

/// Where a device comes from, and the choices made for it.
#[derive(Debug, Clone)]
pub struct DeviceSource {
    /// The device file's text.
    json: String,
    overlays: Vec<Overlay>,
    pub options: BTreeMap<String, String>,
    pub pairing: Pairing,
    pub policy: Policy,
    /// Use the generic engine even where the firmware's own could run.
    pub generic_engine: bool,
}

impl DeviceSource {
    /// `name` is a file, a built-in id, or the short end of one: `b1`.
    pub fn open(name: &str, overlays: &[PathBuf]) -> Result<Self> {
        let json = if Path::new(name).is_file() {
            read(Path::new(name))?
        } else {
            builtin(name)?.to_string()
        };
        let overlays = overlays
            .iter()
            .map(|path| {
                Overlay::from_json(&read(path)?)
                    .with_context(|| format!("in the overlay {}", path.display()))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            json,
            overlays,
            options: BTreeMap::new(),
            pairing: Pairing::default(),
            policy: Policy::default(),
            generic_engine: false,
        })
    }

    pub fn from_json(json: impl Into<String>) -> Self {
        Self {
            json: json.into(),
            overlays: Vec::new(),
            options: BTreeMap::new(),
            pairing: Pairing::default(),
            policy: Policy::default(),
            generic_engine: false,
        }
    }

    pub fn profile(&self) -> Result<DeviceProfile> {
        Ok(DeviceProfile::resolve(
            &self.json,
            &self.overlays,
            &self.options,
        )?)
    }

    pub fn build(&self) -> Result<SimDevice> {
        let mut device = with_best_engine(self.profile()?, self.generic_engine);
        device.pairing = self.pairing;
        device.policy = self.policy;
        Ok(device)
    }
}

/// The ring gets its own firmware code where that was compiled in.
fn with_best_engine(profile: DeviceProfile, generic: bool) -> SimDevice {
    #[cfg(feature = "device-core")]
    if !generic
        && profile.id == "gestura.b1"
        && let Some(engine) = FirmwareEngine::claim()
    {
        return SimDevice::with_engine(profile, Box::new(engine));
    }
    let _ = generic;
    let engine = GenericEngine::new(profile.recognizer.clone());
    SimDevice::with_engine(profile, Box::new(engine))
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))
}

fn builtin(name: &str) -> Result<&'static str> {
    use gestura_device::registry::{B1, DESK_DIAL};
    let registry = ProfileRegistry::builtin();
    let wanted = name.to_ascii_lowercase();
    let found = registry
        .iter()
        .find(|p| p.id == wanted || p.id.split('.').nth(1) == Some(&wanted));
    match found.map(|p| p.id.as_str()) {
        Some("gestura.b1") => Ok(B1),
        Some("example.desk_dial") => Ok(DESK_DIAL),
        _ => bail!(
            "no device file or built-in device called \"{name}\". Built in: {}",
            registry
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// The device file, as resolved.
    Profile,
    Status,
    /// A whole gesture, by label.
    Gesture {
        gesture: String,
    },
    Press {
        control: String,
        #[serde(default = "middle")]
        at: f32,
    },
    Slide {
        control: String,
        at: f32,
    },
    Release {
        control: String,
    },
    Turn {
        control: String,
        steps: i32,
    },
    Battery {
        percent: f32,
    },
    Charger {
        state: Charger,
    },
    Temperature {
        celsius: f32,
    },
    SensorFault {
        on: bool,
    },
    /// Bonds every connected host.
    Pair,
    /// Bonds and enrolls every connected host.
    Enroll,
    Revoke {
        reason: String,
    },
    /// Picks an option and restarts the device with it.
    Option {
        option: String,
        choice: String,
    },
}

fn middle() -> f32 {
    0.5
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub engine: String,
    pub uptime_ms: u64,
    pub off: bool,
    pub active: bool,
    pub hosts: usize,
    pub bonded_hosts: usize,
    /// `None` with no battery.
    pub battery_percent: Option<f32>,
    pub battery_mv: u16,
    pub charger: Charger,
    pub charging: bool,
    pub not_charging_because: Option<String>,
    pub minutes_left: Option<u32>,
    pub temperature_c: f32,
    pub sensitivity_percent: u8,
    pub gesture_mask: u8,
    pub raw_stream: bool,
    pub remote_control: bool,
}

/// A running device together with where it came from.
#[derive(Clone)]
pub struct Simulator {
    pub host: SimHost,
    source: std::sync::Arc<std::sync::Mutex<DeviceSource>>,
}

impl Simulator {
    /// Must be called inside a tokio runtime.
    pub fn start(source: DeviceSource) -> Result<Self> {
        Ok(Self {
            host: SimHost::start(source.build()?),
            source: std::sync::Arc::new(std::sync::Mutex::new(source)),
        })
    }

    pub fn status(&self) -> Status {
        self.host.with(|device| {
            let config = device.config();
            let connected = device.centrals().count();
            let power = device.power();
            Status {
                engine: device.engine_name(),
                uptime_ms: device.now_ms(),
                off: device.is_off(),
                active: device.is_active(),
                hosts: connected,
                bonded_hosts: device.centrals().filter(|(_, bonded)| *bonded).count(),
                battery_percent: device
                    .profile()
                    .power
                    .battery()
                    .map(|_| power.exact_percent()),
                battery_mv: power.millivolts(),
                charger: power.charger,
                charging: power.is_charging(),
                not_charging_because: power.not_charging_because().map(Into::into),
                minutes_left: power.minutes_left(device.is_active(), connected > 0),
                temperature_c: power.temperature_c,
                sensitivity_percent: super::engine::sensitivity_percent(config),
                gesture_mask: config.gesture_mask,
                raw_stream: config.raw_stream_opt_in,
                remote_control: config.hid_enabled,
            }
        })
    }

    /// Answers one request. An error's text is meant for the person.
    pub fn handle(&self, request: Request) -> Result<serde_json::Value> {
        let everyone = |device: &SimDevice| device.centrals().map(|(c, _)| c).collect::<Vec<_>>();
        match request {
            Request::Profile => {
                let mut value = self.host.with(|d| serde_json::to_value(d.profile()))?;
                value["chosen"] = serde_json::to_value(&self.lock().options)?;
                return Ok(value);
            }
            Request::Status => {}
            Request::Gesture { gesture } => {
                let gesture = Gesture::from_label(&gesture)
                    .with_context(|| format!("there is no gesture called \"{gesture}\""))?;
                let made = self.host.with(|d| d.perform(gesture))?;
                return Ok(serde_json::json!({ "made": made }));
            }
            Request::Press { control, at } => self.host.with(|d| d.press(&control, at))?,
            Request::Slide { control, at } => self.host.with(|d| d.slide(&control, at))?,
            Request::Release { control } => self.host.with(|d| d.release(&control))?,
            Request::Turn { control, steps } => self.host.with(|d| d.turn(&control, steps))?,
            Request::Battery { percent } => self.host.with(|d| d.set_battery_percent(percent)),
            Request::Charger { state } => self.host.with(|d| d.set_charger(state)),
            Request::Temperature { celsius } => self.host.with(|d| d.set_temperature(celsius)),
            Request::SensorFault { on } => self.host.with(|d| d.set_sensor_fault(on)),
            Request::Pair => self
                .host
                .with(|d| everyone(d).into_iter().for_each(|c| d.pair(c))),
            Request::Enroll => self
                .host
                .with(|d| everyone(d).into_iter().for_each(|c| d.enroll(c))),
            Request::Revoke { reason } => self.host.with(|d| d.revoke(reason)),
            Request::Option { option, choice } => {
                let mut source = self.lock();
                let mut changed = source.clone();
                changed.options.insert(option, choice);
                // Checked first, so a bad choice leaves the device running.
                changed.profile()?;
                self.host.replace(|| {
                    changed
                        .build()
                        .expect("the same source resolved a line ago")
                });
                *source = changed;
            }
        }
        Ok(serde_json::to_value(self.status())?)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DeviceSource> {
        self.source.lock().unwrap_or_else(|e| e.into_inner())
    }
}
