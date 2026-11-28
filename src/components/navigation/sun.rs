//! Where the sun is, for night mode: its elevation above the horizon at a place and time,
//! accurate to a fraction of a degree (the low-precision formulas of the Astronomical Almanac).

/// Degrees above the horizon (negative: below) of the sun at `(lat, lon)` at `unix_s`.
pub fn elevation(lat: f64, lon: f64, unix_s: f64) -> f64 {
    // Days since J2000.0 (2000-01-01 12:00 UTC).
    let days = unix_s / 86_400.0 - 10_957.5;
    let mean_anomaly = (357.529 + 0.985_600_28 * days).to_radians();
    let mean_longitude = 280.459 + 0.985_647_36 * days;
    let ecliptic_longitude = (mean_longitude
        + 1.915 * mean_anomaly.sin()
        + 0.020 * (2.0 * mean_anomaly).sin())
    .to_radians();
    let obliquity = (23.439 - 0.000_000_36 * days).to_radians();
    let right_ascension = (obliquity.cos() * ecliptic_longitude.sin()).atan2(ecliptic_longitude.cos());
    let declination = (obliquity.sin() * ecliptic_longitude.sin()).asin();
    // Greenwich mean sidereal time, in degrees.
    let sidereal = (280.460_618_37 + 360.985_647_366_29 * days).rem_euclid(360.0);
    let hour_angle = (sidereal + lon).to_radians() - right_ascension;
    let lat = lat.to_radians();
    (lat.sin() * declination.sin() + lat.cos() * declination.cos() * hour_angle.cos())
        .asin()
        .to_degrees()
}

/// The sun this far below the horizon is night for the map: a little after sunset, once the
/// light has gone enough for a bright screen to glare.
const NIGHT_BELOW_DEG: f64 = -2.0;

/// Whether it's dark at `(lat, lon)` at `unix_s`.
pub fn is_night(lat: f64, lon: f64, unix_s: f64) -> bool {
    elevation(lat, lon, unix_s) < NIGHT_BELOW_DEG
}
