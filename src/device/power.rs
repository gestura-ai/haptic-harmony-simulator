//! The battery: charge in, charge out, and the voltage that follows.

use gestura_device::profile::{Battery, Power};
use serde::{Deserialize, Serialize};

/// What the device is sitting on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Charger {
    #[default]
    Off,
    /// On the charger, but not in the spot where it works.
    Misaligned,
    On,
}

/// How strongly a haptic may play right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HapticLimit {
    Full,
    Reduced,
    BatteryLow,
    TooCold,
}

#[derive(Debug, Clone)]
pub struct PowerModel {
    battery: Option<Battery>,
    charge_uah: f64,
    pub charger: Charger,
    pub temperature_c: f32,
}

/// Percent, for a device with no battery to measure.
pub const NO_BATTERY: u8 = 0xFF;

impl PowerModel {
    pub fn new(power: &Power) -> Self {
        let battery = power.battery().cloned();
        let mut model = Self {
            battery,
            charge_uah: 0.0,
            charger: Charger::Off,
            temperature_c: 25.0,
        };
        model.set_percent(85.0);
        model
    }

    fn capacity_uah(&self) -> f64 {
        self.battery
            .as_ref()
            .map_or(1.0, |b| f64::from(b.capacity_mah) * 1000.0)
    }

    pub fn set_percent(&mut self, percent: f32) {
        self.charge_uah = self.capacity_uah() * f64::from(percent.clamp(0.0, 100.0)) / 100.0;
    }

    /// 0 to 100, unrounded.
    pub fn exact_percent(&self) -> f32 {
        (self.charge_uah / self.capacity_uah() * 100.0) as f32
    }

    /// The level the device reports.
    pub fn percent(&self) -> u8 {
        match self.battery {
            Some(_) => self.exact_percent().round() as u8,
            None => NO_BATTERY,
        }
    }

    /// Read off the profile's curve. 0 with no battery.
    pub fn millivolts(&self) -> u16 {
        let Some(battery) = &self.battery else {
            return 0;
        };
        let percent = self.exact_percent();
        let curve = &battery.curve_mv;
        let above = curve
            .iter()
            .position(|p| p.0 >= percent)
            .unwrap_or(curve.len() - 1)
            .max(1);
        let (low, high) = (curve[above - 1], curve[above]);
        let share = (percent - low.0) / (high.0 - low.0);
        (f32::from(low.1) + share * (f32::from(high.1) - f32::from(low.1))).round() as u16
    }

    pub fn is_charging(&self) -> bool {
        let Some(charge) = self.battery.as_ref().and_then(|b| b.charge.as_ref()) else {
            return false;
        };
        let placed = match self.charger {
            Charger::Off => false,
            Charger::Misaligned => !charge.needs_alignment,
            Charger::On => true,
        };
        placed
            && (charge.min_temp_c..=charge.max_temp_c).contains(&self.temperature_c)
            && self.exact_percent() < 100.0
    }

    /// Why a charger that is there does nothing.
    pub fn not_charging_because(&self) -> Option<&'static str> {
        let charge = self.battery.as_ref()?.charge.as_ref()?;
        if self.charger == Charger::Off || self.is_charging() {
            None
        } else if self.charger == Charger::Misaligned && charge.needs_alignment {
            Some("not lined up on the charger")
        } else if self.temperature_c < charge.min_temp_c {
            Some("too cold to charge")
        } else if self.temperature_c > charge.max_temp_c {
            Some("too hot to charge")
        } else {
            Some("full")
        }
    }

    pub fn is_low(&self) -> bool {
        self.battery
            .as_ref()
            .is_some_and(|b| self.percent() <= b.low_percent)
    }

    /// Flat, and nothing is feeding it.
    pub fn is_flat(&self) -> bool {
        self.battery
            .as_ref()
            .is_some_and(|b| !self.is_charging() && self.millivolts() <= b.shutdown_mv)
    }

    pub fn haptic_limit(&self) -> HapticLimit {
        let Some(gate) = self.battery.as_ref().and_then(|b| b.haptic_gate.as_ref()) else {
            return HapticLimit::Full;
        };
        match self.millivolts() {
            _ if self.temperature_c < gate.min_temp_c => HapticLimit::TooCold,
            mv if mv < gate.cutoff_mv => HapticLimit::BatteryLow,
            mv if mv < gate.derate_mv => HapticLimit::Reduced,
            _ => HapticLimit::Full,
        }
    }

    pub fn spend_haptic(&mut self) {
        if let Some(battery) = &self.battery {
            self.charge_uah = (self.charge_uah - f64::from(battery.haptic_uah)).max(0.0);
        }
    }

    /// Lets time pass.
    pub fn advance(&mut self, ms: u64, active: bool, connected: bool) {
        let charging = self.is_charging();
        let Some(battery) = &self.battery else {
            return;
        };
        let loads = &battery.loads_ua;
        let mut load = f64::from(if active { loads.active } else { loads.idle });
        if connected {
            load += f64::from(loads.connected);
        }
        let supply = battery
            .charge
            .as_ref()
            .filter(|_| charging)
            .map_or(0.0, |c| f64::from(c.current_ma) * 1000.0);
        let hours = ms as f64 / 3_600_000.0;
        self.charge_uah =
            (self.charge_uah + (supply - load) * hours).clamp(0.0, self.capacity_uah());
    }

    /// Time left at the present load, or to full on the charger.
    pub fn minutes_left(&self, active: bool, connected: bool) -> Option<u32> {
        let battery = self.battery.as_ref()?;
        let loads = &battery.loads_ua;
        let load = if active { loads.active } else { loads.idle }
            + if connected { loads.connected } else { 0.0 };
        let hours = if self.is_charging() {
            let net = f64::from(battery.charge.as_ref()?.current_ma * 1000.0 - load);
            (net > 0.0).then(|| (self.capacity_uah() - self.charge_uah) / net)?
        } else {
            (load > 0.0).then(|| self.charge_uah / f64::from(load))?
        };
        Some((hours * 60.0).round() as u32)
    }
}
