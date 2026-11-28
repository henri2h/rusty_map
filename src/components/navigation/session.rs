//! Following a route as fixes arrive: where on it the traveller is, the next instruction and
//! how far it is, whether they've left the route or arrived, and when to warn of the next turn.
//! Distances scale with the profile: a car covers 25 m between two fixes on a main road, a
//! bike 5 m, a walker 1.4 m.

use super::{
    geo::{distance_m, project_on_segment},
    route::{Profile, Route},
};

/// The distances and delays following a route uses, by how it's travelled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// Within this of the next instruction, it's done: the one after shows.
    pub advance_m: f64,
    /// Further than this from the route is off it…
    pub off_route_m: f64,
    /// …for this many fixes in a row, or this long.
    pub off_route_fixes: u32,
    pub off_route_s: f64,
    /// Within this of the end is there.
    pub arrive_m: f64,
    /// Moving further than this along the route since the last fix costs a candidate match: a
    /// route passing close to itself (out and back along a street) would otherwise let a fix
    /// snap to the wrong pass, metres away along the route but centimetres closer.
    pub free_jump_m: f64,
    /// Metres of distance from the route charged per metre jumped beyond `free_jump_m`.
    pub jump_cost: f64,
    /// At most one re-route this often (seconds): the routers are shared services.
    pub reroute_every_s: f64,
    /// Distances before an instruction at which it's announced, farthest first (beyond the
    /// moment the instruction becomes the next one).
    pub warnings_m: &'static [f64],
}

impl Tuning {
    pub const fn of(profile: Profile) -> Self {
        match profile {
            Profile::Walk => Self {
                advance_m: 10.0,
                off_route_m: 35.0,
                off_route_fixes: 2,
                off_route_s: 15.0,
                arrive_m: 20.0,
                free_jump_m: 50.0,
                jump_cost: 0.2,
                reroute_every_s: 30.0,
                warnings_m: &[],
            },
            Profile::Bike => Self {
                advance_m: 15.0,
                off_route_m: 40.0,
                off_route_fixes: 2,
                off_route_s: 10.0,
                arrive_m: 25.0,
                free_jump_m: 70.0,
                jump_cost: 0.2,
                reroute_every_s: 20.0,
                warnings_m: &[150.0, 40.0],
            },
            Profile::Car => Self {
                advance_m: 30.0,
                off_route_m: 50.0,
                off_route_fixes: 2,
                off_route_s: 6.0,
                arrive_m: 40.0,
                // Up to ~45 m/s between fixes a second apart, with margin.
                free_jump_m: 120.0,
                jump_cost: 0.2,
                reroute_every_s: 10.0,
                warnings_m: &[1000.0, 300.0, 60.0],
            },
        }
    }
}

/// Speeds are smoothed over about this many fixes.
const SPEED_SMOOTHING: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    OnRoute,
    OffRoute,
    Arrived,
}

/// Where the walker is, after a fix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Update {
    pub status: Status,
    /// Index in the route's maneuvers of the next instruction to follow.
    pub maneuver: usize,
    /// The next instruction changed with this fix.
    pub advanced: bool,
    pub to_next_m: f64,
    pub remaining_m: f64,
    pub remaining_s: f64,
    /// Metres along the route of the matched point.
    pub along_m: f64,
    /// Smoothed speed along the route, metres per second; 0 until two fixes are in.
    pub speed_mps: f64,
    /// The next instruction is to be announced now: it's within one of its warning distances
    /// for the first time (see [`Tuning::warnings_m`]).
    pub warn: bool,
}

/// Matching state carried from fix to fix.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// Segment (from point `segment` to `segment + 1`) last matched; `None` before the first fix.
    segment: Option<usize>,
    /// Metres along the route last matched.
    along: f64,
    maneuver: usize,
    off_fixes: u32,
    /// When (seconds, any clock) the walker was first seen off the route.
    off_since: Option<f64>,
    /// The previous fix on the route: when, and metres along it — for the speed.
    last_on_route: Option<(f64, f64)>,
    speed_mps: f64,
    /// The instruction warnings were counted for, and how many of its warning distances are
    /// announced (or were already passed when it became the next one).
    warned: Option<(usize, usize)>,
}

impl Progress {
    /// Takes the fix at `position` (`(lon, lat)`), seen at `now` seconds.
    pub fn update(&mut self, route: &Route, position: (f64, f64), now: f64) -> Update {
        let tuning = Tuning::of(route.profile);
        let (segment, distance, along) = self.match_position(route, &tuning, position);

        let off = distance > tuning.off_route_m;
        if off {
            self.off_fixes += 1;
            self.off_since.get_or_insert(now);
        } else {
            self.off_fixes = 0;
            self.off_since = None;
            self.segment = Some(segment);
            self.along = along;
            if let Some((then, along_then)) = self.last_on_route {
                let elapsed = now - then;
                if elapsed > 0.0 {
                    let speed = ((along - along_then) / elapsed).max(0.0);
                    self.speed_mps += (speed - self.speed_mps) / SPEED_SMOOTHING;
                }
            }
            self.last_on_route = Some((now, along));
        }
        let off_route = off
            && (self.off_fixes >= tuning.off_route_fixes
                || self
                    .off_since
                    .is_some_and(|since| now - since >= tuning.off_route_s));

        // While off it, the last point matched on the route stands.
        let along = if off { self.along } else { along };
        let previous = self.maneuver;
        // The next instruction: the first ahead of the walker by more than the advance margin.
        self.maneuver = route
            .maneuvers
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, maneuver)| route.along_at(maneuver) > along + tuning.advance_m)
            .map_or(route.maneuvers.len().saturating_sub(1), |(index, _)| index)
            .max(previous);

        let total = *route.along.last().unwrap_or(&0.0);
        let remaining_m = (total - along).max(0.0);
        let at_end =
            distance_m(position, *route.points.last().unwrap_or(&position)) < tuning.arrive_m;
        let status = if at_end || (!off && remaining_m < tuning.arrive_m) {
            Status::Arrived
        } else if off_route {
            Status::OffRoute
        } else {
            Status::OnRoute
        };
        let to_next_m = route
            .maneuvers
            .get(self.maneuver)
            .map_or(0.0, |maneuver| (route.along_at(maneuver) - along).max(0.0));

        // Warned of anew for each instruction, from the first distance not already passed when
        // it became the next one: a turn 200 m after the last isn't announced at 1 km.
        let advanced = self.maneuver != previous;
        let due = tuning
            .warnings_m
            .iter()
            .take_while(|warning| to_next_m <= **warning)
            .count();
        let warned = match self.warned {
            Some((maneuver, warned)) if maneuver == self.maneuver => warned,
            _ => due,
        };
        let warn = !off && status == Status::OnRoute && due > warned;
        self.warned = Some((self.maneuver, warned.max(due)));

        Update {
            status,
            maneuver: self.maneuver,
            advanced,
            to_next_m,
            remaining_m,
            remaining_s: remaining_m / route.pace(),
            along_m: along,
            speed_mps: self.speed_mps,
            warn,
        }
    }

    /// The best match of `position` on the route: its segment, distance from it, and metres
    /// along the route. The closest point, except that after the first fix, a jump far ahead
    /// or back along the route costs extra (see [`Tuning::free_jump_m`]) — while on it; off it, the
    /// walker may rejoin anywhere.
    fn match_position(
        &self,
        route: &Route,
        tuning: &Tuning,
        position: (f64, f64),
    ) -> (usize, f64, f64) {
        let tracking = self.segment.is_some() && self.off_fixes == 0;
        let mut best = (0, f64::INFINITY, 0.0);
        let mut best_score = f64::INFINITY;
        for index in 0..route.points.len().saturating_sub(1) {
            let (a, b) = (route.points[index], route.points[index + 1]);
            let (distance, t) = project_on_segment(position, a, b);
            let along = route.along[index] + (route.along[index + 1] - route.along[index]) * t;
            let jump = (along - self.along).abs() - tuning.free_jump_m;
            let score = if tracking && jump > 0.0 {
                distance + jump * tuning.jump_cost
            } else {
                distance
            };
            if score < best_score {
                best_score = score;
                best = (index, distance, along);
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::navigation::{
        geo::cumulative,
        maneuvers::{Maneuver, ManeuverKind},
        route::RouteSource,
    };

    /// A straight road north from (2.0, 48.0), `length_m` long, with one turn at `turn_m`.
    fn road(profile: Profile, length_m: f64, turn_m: f64) -> Route {
        const M_PER_DEG: f64 = 111_320.0;
        let points: Vec<(f64, f64)> = (0..=(length_m / 10.0) as usize)
            .map(|i| (2.0, 48.0 + i as f64 * 10.0 / M_PER_DEG))
            .collect();
        let along = cumulative(&points);
        let turn_at = along.partition_point(|a| *a < turn_m);
        let maneuver = |kind, at| Maneuver {
            kind,
            street: None,
            at,
            distance_m: 0.0,
            heading: 0.0,
            exit: None,
        };
        Route {
            profile,
            maneuvers: vec![
                maneuver(ManeuverKind::Depart, 0),
                maneuver(ManeuverKind::Right, turn_at),
                maneuver(ManeuverKind::Arrive, points.len() - 1),
            ],
            distance_m: *along.last().unwrap(),
            duration_s: *along.last().unwrap() / 20.0,
            points,
            along,
            source: RouteSource::Ign,
        }
    }

    /// Where `metres` along [`road`] is, nudged `side` metres east.
    fn at(metres: f64, side: f64) -> (f64, f64) {
        const M_PER_DEG: f64 = 111_320.0;
        (
            2.0 + side / (M_PER_DEG * 48f64.to_radians().cos()),
            48.0 + metres / M_PER_DEG,
        )
    }

    /// Driving at 25 m/s towards a turn 3 km ahead: warned once at each of 1 km, 300 m and
    /// 60 m, and the speed is picked up from the fixes.
    #[test]
    fn car_warns_at_each_distance_once() {
        let route = road(Profile::Car, 5000.0, 3000.0);
        let mut progress = Progress::default();
        let mut warned_at = Vec::new();
        let mut last = None;
        for second in 0..=118 {
            let metres = second as f64 * 25.0;
            let update = progress.update(&route, at(metres, 3.0), second as f64);
            assert_eq!(update.status, Status::OnRoute, "at {metres} m");
            if update.warn {
                warned_at.push(update.to_next_m.round());
            }
            last = Some(update);
        }
        // Fixes come 25 m apart: each warning at the first fix within its distance.
        assert_eq!(warned_at.len(), 3, "warned {warned_at:?}");
        for (warned, distance) in warned_at.iter().zip([1000.0, 300.0, 60.0]) {
            assert!(*warned <= distance && *warned >= distance - 25.0, "warned {warned_at:?}");
        }
        let last = last.unwrap();
        assert!((last.speed_mps - 25.0).abs() < 1.0, "{}", last.speed_mps);
    }

    /// A car 40 m off the road (a slip road alongside) is still on route; a walker isn't.
    #[test]
    fn off_route_distance_follows_profile() {
        let car = road(Profile::Car, 2000.0, 1500.0);
        let walk = road(Profile::Walk, 2000.0, 1500.0);
        let (mut car_progress, mut walk_progress) = (Progress::default(), Progress::default());
        let (mut car_status, mut walk_status) = (Status::OnRoute, Status::OnRoute);
        for second in 0..4 {
            let position = at(100.0 + second as f64 * 5.0, 40.0);
            car_status = car_progress.update(&car, position, second as f64).status;
            walk_status = walk_progress.update(&walk, position, second as f64).status;
        }
        assert_eq!(car_status, Status::OnRoute);
        assert_eq!(walk_status, Status::OffRoute);
    }

    /// Walks have no warnings beyond the instruction coming up.
    #[test]
    fn walk_has_no_distance_warnings() {
        let route = road(Profile::Walk, 500.0, 300.0);
        let mut progress = Progress::default();
        for second in 0..200 {
            let update = progress.update(&route, at(second as f64 * 1.4, 2.0), second as f64);
            assert!(!update.warn);
        }
    }
}
