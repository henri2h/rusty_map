//! The device's position, for the "my location" map control.
//!
//! Android only: `MainActivity` listens to `LocationManager` (the fused provider, else GPS and
//! network) while tracking is on and the activity is in the foreground, and pushes every fix
//! here over JNI as it arrives — no polling. Elsewhere [`AVAILABLE`] is false and the control is
//! hidden.

use std::sync::LazyLock;

use freya::prelude::State;
use tokio::sync::watch;

use crate::mobile::use_watch;

pub const AVAILABLE: bool = cfg!(target_os = "android");

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    /// Meters, 68% confidence.
    pub accuracy_m: Option<f32>,
    /// Degrees clockwise from north, when moving.
    pub bearing: Option<f32>,
    /// Ground speed, metres per second, when measured (GPS Doppler: steadier than positions).
    pub speed_mps: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reading {
    /// Tracking off, or no fix yet.
    None,
    Fix(Fix),
    /// Permission refused, or location turned off in the system settings.
    Unavailable,
}

static READING: LazyLock<watch::Sender<Reading>> =
    LazyLock::new(|| watch::Sender::new(Reading::None));

/// Where the phone faces, from its motion sensors (see [`set_heading_tracking`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Heading {
    /// Degrees clockwise from true north.
    pub degrees: f32,
    /// How far to trust it: the compass behind it drifts out of calibration (a figure-8 wave
    /// recalibrates it), and magnets nearby (a car mount's, a laptop) throw it off.
    pub accuracy: HeadingAccuracy,
}

/// Android's `SensorManager.SENSOR_STATUS_*` for the compass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HeadingAccuracy {
    Unreliable,
    Low,
    Medium,
    High,
}

impl HeadingAccuracy {
    /// From `SENSOR_STATUS_*`: 0 unreliable (and -1, no contact), 1 low, 2 medium, 3 high.
    pub fn from_status(status: i32) -> Self {
        match status {
            3.. => Self::High,
            2 => Self::Medium,
            1 => Self::Low,
            _ => Self::Unreliable,
        }
    }
}

/// The sensors' latest heading; `None` while they're off or haven't spoken.
static HEADING: LazyLock<watch::Sender<Option<Heading>>> =
    LazyLock::new(|| watch::Sender::new(None));

/// The latest fix, if tracking is on and one has come.
pub fn current_fix() -> Option<Fix> {
    match *READING.borrow() {
        Reading::Fix(fix) => Some(fix),
        _ => None,
    }
}

/// The latest reading, re-rendering the caller when it changes.
pub fn use_reading() -> State<Reading> {
    use_watch(&READING)
}

/// The latest sensor heading (see [`HEADING`]), re-rendering the caller ~20 times a second
/// while it turns.
pub fn use_heading() -> State<Option<Heading>> {
    use_watch(&HEADING)
}

/// Starts or stops the motion sensors' heading: Android's fused rotation vector, ~20 Hz, far
/// quicker than GPS's once-a-second course. Navigation only (they cost battery).
pub fn set_heading_tracking(enabled: bool) {
    if !enabled {
        HEADING.send_replace(None);
    }
    #[cfg(target_os = "android")]
    if let Err(e) = android::set_heading_tracking(enabled) {
        log::warn!("location: setHeadingTracking({enabled}) failed: {e}");
    }
}

/// Starts or stops location updates. Starting asks for the permission first if needed; a refusal
/// arrives as [`Reading::Unavailable`].
pub fn set_tracking(enabled: bool) {
    if !enabled {
        READING.send_replace(Reading::None);
    }
    #[cfg(target_os = "android")]
    if let Err(e) = android::set_tracking(enabled) {
        log::warn!("location: setLocationTracking({enabled}) failed: {e}");
    }
}

/// Desktop has no location source: with `RUSTY_MAP_SIMULATE_WALK` set, starting navigation
/// (walking or driving) travels fake fixes along its route instead (see [`simulate_route`]).
pub fn simulating() -> bool {
    !AVAILABLE && std::env::var_os("RUSTY_MAP_SIMULATE_WALK").is_some()
}

/// Bumped to stop a running simulation.
static SIMULATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Travels fake fixes along `points` (`(lon, lat)`) at `speed_mps`, one a second, a few metres
/// off the line — through a "tunnel" of wild fixes from 60% to 66% of the way — with (when
/// `detour`) one 60 m detour from 40% to 50% of the way (enough to go
/// off the route and re-route; a re-route's own simulation goes without, or it would never end). Between fixes, sensor headings 20 times a second, as from a phone mounted
/// [`SIMULATED_MOUNT_DEG`] askew. Replaces any simulation already running. Only when
/// [`simulating`].
pub fn simulate_route(points: Vec<(f64, f64)>, speed_mps: f64, detour: bool) {
    use crate::components::navigation::geo::{bearing, cumulative, point_at};
    use std::sync::atomic::Ordering;

    if !simulating() || points.len() < 2 {
        return;
    }
    let generation = SIMULATION.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        let along = cumulative(&points);
        let length = *along.last().unwrap_or(&0.0);
        let metres_per_degree = 111_320.0;
        let mut walked = 0.0;
        let mut second = 0u32;
        while SIMULATION.load(Ordering::SeqCst) == generation && walked <= length + 10.0 {
            let (lon, lat) = point_at(&points, &along, walked);
            let heading = bearing(
                point_at(&points, &along, walked),
                point_at(&points, &along, walked + 5.0),
            )
            .to_radians();
            // Sideways from the route: GPS-like wobble, plus the detour.
            let detour = if detour && (0.4..0.5).contains(&(walked / length)) {
                60.0
            } else {
                0.0
            };
            let side = 3.0 * (second as f64 * 1.7).sin() + detour;
            let (east, north) = (side * heading.cos(), -side * heading.sin());
            // A tunnel from 60% to 66% of the way: what phones send underground — wild fixes,
            // well behind and heading back.
            let in_tunnel = detour == 0.0 && (0.60..0.66).contains(&(walked / length));
            let (lon, lat, accuracy, course) = if !in_tunnel {
                (lon, lat, 6.0, heading.to_degrees() as f32)
            } else {
                let (back_lon, back_lat) = point_at(&points, &along, (walked - 120.0).max(0.0));
                (back_lon, back_lat, 150.0, (heading.to_degrees() as f32 + 180.0) % 360.0)
            };
            let fix = Fix {
                lat: lat + north / metres_per_degree,
                lon: lon + east / (metres_per_degree * lat.to_radians().cos()),
                accuracy_m: Some(accuracy),
                bearing: Some(course),
                speed_mps: Some(speed_mps as f32),
            };
            crate::recording::on_fix(&fix);
            READING.send_replace(Reading::Fix(fix));
            for step in 0..20 {
                let at = walked + speed_mps * step as f64 / 20.0;
                let facing = bearing(point_at(&points, &along, at), point_at(&points, &along, at + 5.0));
                HEADING.send_replace(Some(Heading {
                    degrees: (facing as f32 + SIMULATED_MOUNT_DEG).rem_euclid(360.0),
                    accuracy: HeadingAccuracy::High,
                }));
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            walked += speed_mps;
            second += 1;
        }
    });
}

/// How far off the direction of travel the simulated phone faces, like one mounted askew in a
/// car: navigation has to learn it.
const SIMULATED_MOUNT_DEG: f32 = 25.0;

/// Stops [`simulate_route`].
pub fn stop_simulation() {
    SIMULATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(target_os = "android")]
mod android {
    use jni::{
        JNIEnv,
        objects::JClass,
        sys::{jdouble, jfloat},
    };

    use super::{Fix, HEADING, Heading, HeadingAccuracy, READING, Reading};

    pub fn set_tracking(enabled: bool) -> jni::errors::Result<()> {
        crate::mobile::call_activity(
            "setLocationTracking",
            "(Z)V",
            &[crate::mobile::Arg::Bool(enabled)],
        )
    }

    pub fn set_heading_tracking(enabled: bool) -> jni::errors::Result<()> {
        crate::mobile::call_activity(
            "setHeadingTracking",
            "(Z)V",
            &[crate::mobile::Arg::Bool(enabled)],
        )
    }

    /// `MainActivity.nativeSetHeading`: where the phone faces, degrees from true north, and the
    /// compass's `SENSOR_STATUS_*`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_rustymap_app_MainActivity_nativeSetHeading(
        _env: JNIEnv,
        _class: JClass,
        degrees: jfloat,
        accuracy: jni::sys::jint,
    ) {
        if degrees.is_finite() {
            HEADING.send_replace(Some(Heading {
                degrees,
                accuracy: HeadingAccuracy::from_status(accuracy),
            }));
        }
    }

    /// `MainActivity.nativeSetLocation`: a new fix. A negative accuracy, or a NaN bearing or
    /// speed, means unknown.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_rustymap_app_MainActivity_nativeSetLocation(
        _env: JNIEnv,
        _class: JClass,
        lat: jdouble,
        lon: jdouble,
        accuracy: jfloat,
        bearing: jfloat,
        speed: jfloat,
    ) {
        let fix = Fix {
            lat,
            lon,
            accuracy_m: (accuracy >= 0.0).then_some(accuracy),
            bearing: (!bearing.is_nan()).then_some(bearing),
            speed_mps: (speed.is_finite() && speed >= 0.0).then_some(speed),
        };
        // Here, not in the UI: it doesn't run while the app is in the background.
        crate::recording::on_fix(&fix);
        READING.send_replace(Reading::Fix(fix));
    }

    /// `MainActivity.nativeLocationUnavailable`: permission refused or location turned off.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_rustymap_app_MainActivity_nativeLocationUnavailable(
        _env: JNIEnv,
        _class: JClass,
    ) {
        READING.send_replace(Reading::Unavailable);
    }
}
