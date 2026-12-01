//! The car the trips are driven in, as far as the charge on arrival needs it: whether it is
//! electric, its battery and how much it uses. Set in Settings, remembered between launches,
//! and the battery's charge kept as last given (the planner and the stops sheet ask for it).

use freya::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Engine {
    /// Petrol, diesel, LPG…: nothing to work out on arrival.
    #[default]
    Fuel,
    Electric,
}

impl Engine {
    pub const ALL: [Engine; 2] = [Engine::Fuel, Engine::Electric];

    pub fn label(self) -> &'static str {
        match self {
            Self::Fuel => "Fuel",
            Self::Electric => "Electric",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Vehicle {
    pub engine: Engine,
    /// Usable battery, kWh.
    pub battery_kwh: f64,
    /// Mixed driving (town and country roads, about 90 km/h at most), kWh per 100 km: what the
    /// car's own trip computer shows over a few weeks.
    pub consumption: f64,
    /// The battery's charge when the trip sets off, percent.
    pub charge_pct: f64,
    /// Below this on arrival, the trip needs a charge on the way, percent.
    pub reserve_pct: f64,
}

impl Default for Vehicle {
    /// A mid-sized electric car's figures (≈ 60 kWh, 17 kWh/100 km): a sensible start before
    /// the driver sets their own.
    fn default() -> Self {
        Self {
            engine: Engine::Fuel,
            battery_kwh: 60.0,
            consumption: 17.0,
            charge_pct: 80.0,
            reserve_pct: 10.0,
        }
    }
}

/// Steps and bounds for the settings' − / + buttons.
pub const BATTERY_STEP: f64 = 5.0;
pub const BATTERY_RANGE: (f64, f64) = (15.0, 150.0);
pub const CONSUMPTION_STEP: f64 = 0.5;
pub const CONSUMPTION_RANGE: (f64, f64) = (10.0, 35.0);
pub const CHARGE_STEP: f64 = 5.0;

/// Typical consumptions to start from, kWh/100 km.
pub const CONSUMPTION_PRESETS: [(&str, f64); 3] = [("Small", 14.0), ("Family", 17.0), ("SUV", 21.0)];

/// Faster than this, the air's drag makes a car use more than its mixed figure…
const DRAG_FROM_KMH: f64 = 90.0;
/// …this much more per km/h over it (≈ +25 % at 130 km/h).
const DRAG_PER_KMH: f64 = 0.006;

impl Vehicle {
    const FILE: &str = "vehicle.json";

    fn path() -> Option<std::path::PathBuf> {
        dirs::data_dir().map(|dir| dir.join("rusty_map").join(Self::FILE))
    }

    /// As last saved; [`Vehicle::default`] when never saved or unreadable.
    pub fn load() -> Self {
        Self::path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(self) {
            let _ = std::fs::write(path, text);
        }
    }

    pub fn is_electric(&self) -> bool {
        self.engine == Engine::Electric
    }

    /// The battery's charge after `distance_m` driven at an average `pace_mps`, percent (below
    /// zero when it doesn't get there). Faster than [`DRAG_FROM_KMH`] on average, the drag
    /// counts; climbs and the cold don't, so it errs on the hopeful side in winter hills.
    pub fn charge_after(&self, distance_m: f64, pace_mps: f64) -> f64 {
        let kmh = pace_mps * 3.6;
        let drag = 1.0 + DRAG_PER_KMH * (kmh - DRAG_FROM_KMH).max(0.0);
        let used_kwh = self.consumption * drag * distance_m / 100_000.0;
        self.charge_pct - used_kwh / self.battery_kwh * 100.0
    }

    /// Whether arriving with `charge_pct` leaves less than the reserve.
    pub fn short(&self, charge_pct: f64) -> bool {
        charge_pct < self.reserve_pct
    }
}

/// The vehicle, shared by Settings, the planner and the guidance (see [`use_vehicle`]).
#[derive(Clone, Copy, PartialEq)]
pub struct VehicleState(pub State<Vehicle>);

/// Provides the saved vehicle to the page's components; changes are saved as they're made.
pub fn use_provide_vehicle() -> State<Vehicle> {
    let vehicle = use_state(Vehicle::load);
    use_provide_context(move || VehicleState(vehicle));
    vehicle
}

/// The vehicle provided by [`use_provide_vehicle`].
pub fn use_vehicle() -> State<Vehicle> {
    use_consume::<VehicleState>().0
}

/// Changes the vehicle with `change`, and saves it.
pub fn update(mut vehicle: State<Vehicle>, change: impl FnOnce(&mut Vehicle)) {
    let mut next = *vehicle.peek();
    change(&mut next);
    next.save();
    vehicle.set(next);
}
