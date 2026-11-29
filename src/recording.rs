//! Trip recording, one trip at a time: started in Settings, it keeps every usable fix — in the
//! background and with the screen off too, a foreground service keeping location coming
//! (`MainActivity.setRecording`) — until stopped, from the map's chip or Settings. Each trip is a
//! file under `<data>/rusty_map/trips/`, written point by point as the fixes come, so nothing is
//! lost if the app is killed; the trip under way is remembered, and goes on at the next launch.
//! Settings lists the trips: one can be drawn on the map, shared as GPX, or deleted.
//!
//! Fixes are taken where they arrive ([`on_fix`], from `location`), not from the UI, which
//! doesn't run while the app is in the background.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
};

use freya::prelude::State;
use tokio::sync::watch;

use crate::{
    components::{
        navigation::geo::distance_m,
        transit::when::{day_label, iso_utc, now_unix},
    },
    location::{self, Fix},
    mobile::{self, use_watch},
};

/// Fixes vaguer than this (metres) are left out: indoors, they wander about.
const MAX_ACCURACY_M: f32 = 50.0;
/// A fix this close to the last one kept (metres) adds nothing: standing still.
const MIN_STEP_M: f64 = 5.0;

/// One recorded position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Seconds since the epoch.
    pub t: i64,
    pub lat: f64,
    pub lon: f64,
    pub accuracy_m: Option<f32>,
}

/// A recorded trip, as Settings lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Trip {
    path: PathBuf,
    pub start: i64,
    pub end: i64,
    pub distance_m: f64,
}

/// The trip being recorded, if any.
struct Recorder {
    /// Its file; `None` while not recording.
    file: Option<PathBuf>,
    /// When it started, its last point kept, and its length so far.
    start: i64,
    last: Option<Point>,
    distance_m: f64,
}

impl Recorder {
    const IDLE: Self = Self {
        file: None,
        start: 0,
        last: None,
        distance_m: 0.0,
    };
}

static RECORDER: LazyLock<Mutex<Recorder>> = LazyLock::new(|| Mutex::new(load()));

/// Bumped whenever the trips change (a point kept, a trip started, stopped or deleted), for
/// what shows them to read them again.
static CHANGES: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));

fn recorder() -> MutexGuard<'static, Recorder> {
    RECORDER.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn changed() {
    CHANGES.send_modify(|count| *count += 1);
}

/// Re-renders the caller when the trips change.
pub fn use_changes() -> State<u64> {
    use_watch(&CHANGES)
}

fn trips_dir() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join("rusty_map").join("trips"))
}

fn state_path() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join("rusty_map").join("recording.json"))
}

/// The trip left under way at the last launch, from its file.
fn load() -> Recorder {
    let Some(file) = state_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get("trip")?.as_str().map(PathBuf::from))
    else {
        return Recorder::IDLE;
    };
    let points = read_points(&file);
    // Named by when it started, before its first point.
    let start = file
        .file_stem()
        .and_then(|stem| stem.to_str()?.parse().ok())
        .unwrap_or_else(now_unix);
    Recorder {
        start,
        last: points.last().copied(),
        distance_m: length_m(&points),
        file: Some(file),
    }
}

/// Remembers the trip under way (or none) for the next launch.
fn save(file: Option<&Path>) {
    let Some(path) = state_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let state = serde_json::json!({ "trip": file.map(|file| file.to_string_lossy()) });
    if let Err(err) = fs::write(&path, state.to_string()) {
        log::warn!("[recording] couldn't save the trip under way: {err}");
    }
}

/// Whether a trip is being recorded.
pub fn recording() -> bool {
    recorder().file.is_some()
}

/// The trip under way: when it started, and how far it has gone (metres).
pub fn under_way() -> Option<(i64, f64)> {
    let recorder = recorder();
    recorder.file.as_ref().map(|_| (recorder.start, recorder.distance_m))
}

/// Starts recording a new trip.
pub fn start() {
    let start = now_unix();
    let Some(file) = trips_dir().map(|dir| dir.join(format!("{start}.csv"))) else {
        return;
    };
    save(Some(&file));
    *recorder() = Recorder {
        file: Some(file),
        start,
        last: None,
        distance_m: 0.0,
    };
    apply(true);
    changed();
}

/// Ends the trip under way. One that never went anywhere (a point or none) isn't kept.
pub fn stop() {
    let file = std::mem::replace(&mut *recorder(), Recorder::IDLE).file;
    save(None);
    apply(false);
    if let Some(file) = file
        && read_points(&file).len() < 2
    {
        let _ = fs::remove_file(file);
    }
    changed();
}

/// At launch: a trip left under way goes on.
pub fn resume() {
    if recording() {
        apply(true);
    }
}

/// Recording, location runs (kept coming in the background by the service). Stopped, location
/// is left as it is: the location control may still want it.
fn apply(on: bool) {
    if on {
        location::set_tracking(true);
    }
    mobile::set_recording(on);
}

/// A new fix, from wherever fixes come (the phone's location, the desktop's simulation): kept
/// in the trip under way, if any.
pub fn on_fix(fix: &Fix) {
    let mut recorder = recorder();
    let Some(path) = recorder.file.clone() else {
        return;
    };
    if fix.accuracy_m.is_some_and(|accuracy| accuracy > MAX_ACCURACY_M) {
        return;
    }
    let point = Point {
        t: now_unix(),
        lat: fix.lat,
        lon: fix.lon,
        accuracy_m: fix.accuracy_m,
    };
    let step = recorder
        .last
        .map(|last| distance_m((last.lon, last.lat), (point.lon, point.lat)));
    if step.is_some_and(|step| step < MIN_STEP_M) {
        return;
    }
    match append(&path, point) {
        Ok(()) => {
            recorder.last = Some(point);
            recorder.distance_m += step.unwrap_or(0.0);
            drop(recorder);
            changed();
        }
        Err(err) => log::warn!("[recording] couldn't write {}: {err}", path.display()),
    }
}

/// How long the line through `points` is, in metres.
fn length_m(points: &[Point]) -> f64 {
    points
        .windows(2)
        .map(|pair| distance_m((pair[0].lon, pair[0].lat), (pair[1].lon, pair[1].lat)))
        .sum()
}

/// One line per point: `t,lat,lon,accuracy` (accuracy empty when unknown).
fn append(path: &Path, point: Point) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
    let accuracy = point.accuracy_m.map(|accuracy| format!("{accuracy:.0}")).unwrap_or_default();
    writeln!(file, "{},{:.6},{:.6},{accuracy}", point.t, point.lat, point.lon)
}

fn read_points(path: &Path) -> Vec<Point> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(',');
            Some(Point {
                t: fields.next()?.parse().ok()?,
                lat: fields.next()?.parse().ok()?,
                lon: fields.next()?.parse().ok()?,
                accuracy_m: fields.next().and_then(|field| field.parse().ok()),
            })
        })
        .collect()
}

/// The trip files, newest first (named by their first point's time).
fn trip_files() -> Vec<PathBuf> {
    let Some(entries) = trips_dir().and_then(|dir| fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    let mut files: Vec<(i64, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter_map(|path| {
            let start = path.file_stem()?.to_str()?.parse().ok()?;
            (path.extension()? == "csv").then_some((start, path))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().map(|(_, path)| path).collect()
}

/// The recorded trips, newest first. A trip of a single point (recording turned on, then off
/// before going anywhere) isn't one.
pub fn trips() -> Vec<Trip> {
    trip_files()
        .into_iter()
        .filter_map(|path| {
            let points = read_points(&path);
            let (first, last) = (points.first()?, points.last()?);
            if points.len() < 2 {
                return None;
            }
            Some(Trip {
                start: first.t,
                end: last.t,
                distance_m: length_m(&points),
                path,
            })
        })
        .collect()
}

impl Trip {
    /// Its points as `(lon, lat)`, to draw it.
    pub fn line(&self) -> Vec<(f64, f64)> {
        read_points(&self.path)
            .into_iter()
            .map(|point| (point.lon, point.lat))
            .collect()
    }

    /// `"Today 14:05"`, `"Sat 29 Nov 14:05"`.
    pub fn title(&self) -> String {
        format!(
            "{} {}",
            day_label(self.start, now_unix()),
            crate::components::transit::clock_time(self.start)
        )
    }

    /// `"Sun 29 Nov 2026 14:05"`: for a file that leaves the app, where "Today" means nothing.
    pub fn full_title(&self) -> String {
        // Measured from 1970, the day is never today and always has its year.
        format!(
            "{} {}",
            day_label(self.start, 0),
            crate::components::transit::clock_time(self.start)
        )
    }

    /// The trip as a GPX 1.1 track.
    pub fn gpx(&self) -> String {
        let mut gpx = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <gpx version=\"1.1\" creator=\"Rusty Map\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n",
        );
        gpx.push_str(&format!("<trk><name>Trip {}</name><trkseg>\n", self.full_title()));
        for point in read_points(&self.path) {
            gpx.push_str(&format!(
                "<trkpt lat=\"{:.6}\" lon=\"{:.6}\"><time>{}</time></trkpt>\n",
                point.lat,
                point.lon,
                iso_utc(point.t)
            ));
        }
        gpx.push_str("</trkseg></trk>\n</gpx>\n");
        gpx
    }

    /// Shares it as a GPX file through the system share sheet (desktop: saved to the downloads
    /// folder instead, its path returned).
    pub fn share(&self) -> Option<PathBuf> {
        let name = format!("rusty-map-trip-{}.gpx", self.start);
        let dir = if cfg!(target_os = "android") {
            // Where `MainActivity.shareFile`'s FileProvider serves files from.
            dirs::cache_dir().map(|dir| dir.join("shared"))
        } else {
            dirs::download_dir().or_else(dirs::home_dir)
        }?;
        let path = dir.join(name);
        let written = fs::create_dir_all(&dir).and_then(|()| fs::write(&path, self.gpx()));
        if let Err(err) = written {
            log::warn!("[recording] couldn't write {}: {err}", path.display());
            return None;
        }
        mobile::share_file(&path, "application/gpx+xml", &format!("Trip {}", self.full_title()));
        Some(path)
    }

    /// Whether it's the trip being recorded.
    pub fn under_way(&self) -> bool {
        recorder().file.as_deref() == Some(self.path.as_path())
    }

    /// Deletes it for good; the trip under way stops recording first.
    pub fn delete(&self) {
        if self.under_way() {
            stop();
        }
        if let Err(err) = fs::remove_file(&self.path) {
            log::warn!("[recording] couldn't delete {}: {err}", self.path.display());
        }
        changed();
    }
}
