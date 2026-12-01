//! Walking and driving navigation: a route from IGN or Transitous (`route`), turned into
//! instructions (`maneuvers`), followed fix by fix (`session`), guided on screen (`ui`).
//!
//! [`NavigationController`] holds the trip being guided. `HomePage` provides it; the Directions
//! sheet's Walk and Drive tabs start it (`ui::RoutePreview`), and `ui::NavigationBanner` follows
//! the location readings while it runs: progress, re-routing, the map, the banner.

pub mod along;
pub mod cameras;
pub mod elevation;
pub(crate) mod geo;
pub mod maneuvers;
pub mod profile_view;
pub mod route;
pub mod session;
pub mod streets;
pub mod sun;
pub mod ui;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use freya::prelude::*;
use map_component::{
    IconGlyph, Insets, MapController, MapItem, MapLayer, MapRotation, OverlayPath, RouteOverlay,
    UserLocation,
    util::{tiles::background_delay, viewport::lonlat_to_world},
};
use tokio::sync::{Notify, mpsc};
use torin::geometry::CursorPoint;

use crate::{
    components::transit::Endpoint,
    location::{self, Fix, Heading, HeadingAccuracy},
    mobile::{self, Haptic, chime, haptic, keep_screen_on, set_guidance},
};

use self::{
    cameras::with_danger_zones,
    elevation::with_climbs,
    geo::{bearing, point_at},
    maneuvers::{ManeuverKind, instruction_text},
    route::{
        Profile, Route, RouteOptions, Way, Waypoints, fetch_route, fetch_rentals,
        fetch_rest_of_rental, with_speed_limits, with_ways,
    },
    session::{Progress, Status, Tuning, Update},
};

const ROUTE_COLOR: Color = Color::from_rgb(26, 115, 232);
/// Zoom following a walk starts at (closer if the map already is).
const FOLLOW_ZOOM: f32 = 17.0;
/// Driving: the zoom followed at a crawl, and at motorway speed and beyond.
const DRIVE_ZOOM_SLOW: f32 = 17.0;
const DRIVE_ZOOM_FAST: f32 = 14.5;
/// Speeds (m/s) between which the driving zoom eases from slow to fast.
const DRIVE_SLOW_MPS: f64 = 5.0;
const DRIVE_FAST_MPS: f64 = 30.0;
/// The driving zoom only follows the speed once it's this far from the target: small speed
/// changes don't keep the map breathing in and out.
const DRIVE_ZOOM_STEP: f32 = 0.4;
/// Heading-up (driving, cycling): the position sits this share of the free map's height below
/// its middle, so more of the road ahead shows than of the road behind.
const HEADING_UP_DROP: f32 = 0.2;
/// Each fix turns the map this share of the way to the new heading: a bend eases round over a
/// few fixes instead of snapping. Without motion sensors only (see [`Session::mount_offset`]).
const HEADING_EASING: f32 = 0.6;
/// Each sensor heading (~20 a second) turns the map this share of the way: smooth, yet only a
/// fraction of a second behind.
const SENSOR_EASING: f32 = 0.35;
/// Driving, each dead reckoning step (see [`RECKON_EVERY`]) turns the map this share of the way
/// to the route's heading where the car is carried to: round a bend as the car goes round it.
const RECKON_EASING: f32 = 0.15;
/// Each fix that measures it moves the learnt mount offset this share of the way.
const OFFSET_LEARNING: f32 = 0.25;
/// The offset is only measured moving at least this fast (m/s), on a stretch of route straight
/// to within [`STRAIGHT_DEG`] over [`STRAIGHT_SPAN_M`] either side: the vehicle then surely
/// faces along the route.
const LEARN_MIN_SPEED: f64 = 3.0;
const STRAIGHT_DEG: f32 = 10.0;
const STRAIGHT_SPAN_M: f64 = 20.0;
/// Driving towards a turn, the map zooms in from this far…
const APPROACH_FROM_M: f64 = 350.0;
/// …to [`APPROACH_ZOOM`] by this far, so the junction's shape shows.
const APPROACH_NEAR_M: f64 = 120.0;
const APPROACH_ZOOM: f32 = 17.5;
/// …and stays there until this far past the turn (a roundabout: past its exit).
const HOLD_AFTER_M: f64 = 40.0;
/// Faster than this (m/s) is on the move, for closing the route overview (see
/// [`Session::overview`]): above a walking pace driving or riding, above standing on foot.
fn moving(profile: Profile, speed_mps: Option<f64>) -> bool {
    let threshold = match profile {
        Profile::Walk => 0.8,
        Profile::Bike | Profile::Car => 2.5,
    };
    speed_mps.is_some_and(|speed| speed >= threshold)
}
/// A chime over the speed limit, at most this often.
const CHIME_EVERY_S: f64 = 30.0;
/// Over the limit in a speed camera danger zone, a chime this often.
const ZONE_CHIME_EVERY_S: f64 = 10.0;
/// Over the limit by more than this (km/h) is speeding: speedometers read high, GPS a bit
/// either way.
pub const SPEEDING_MARGIN_KMH: u32 = 3;
/// Screen kept clear of the banner and bottom bar when centring on the walker.
const BANNER_HEIGHT: f32 = 140.0;
const BOTTOM_BAR_HEIGHT: f32 = 96.0;
/// Between fixes the traveller is moved on along the route this often (see [`Reckoning`]).
const RECKON_EVERY: Duration = Duration::from_millis(50);
/// Moved on for at most this long after a fix: past it, the fixes have stopped coming (a tunnel,
/// lost signal) and the banner's distances, only updated by fixes, would fall behind the arrow.
const RECKON_MAX_S: f64 = 3.0;
/// Driving or riding with no usable fix for longer (a tunnel, a deep cutting), the traveller is
/// carried on along the route at their last speed for up to this long, the instructions
/// following (see [`NavigationController::reckon`]).
const OUTAGE_MAX_S: f64 = 180.0;
/// During such an outage, the banner and progress are brought up to the carried position this
/// often.
const OUTAGE_STEP_S: f64 = 1.0;
/// A fix less accurate than this (metres) is no fix at all: underground, phones keep sending
/// wild ones, which put the car off its route and re-routed it — the wrong way.
fn poor_fix(profile: Profile, accuracy_m: Option<f32>) -> bool {
    let limit = match profile {
        Profile::Walk => return false,
        Profile::Bike => 30.0,
        Profile::Car => 40.0,
    };
    accuracy_m.is_some_and(|accuracy| accuracy > limit)
}
/// After an outage, the first fixes can't re-route for this long: they settle at a tunnel's
/// mouth.
const OUTAGE_GRACE_S: f64 = 8.0;
/// Slower than this (m/s) is standing: GPS speed jitters around zero at a standstill, which
/// would creep the arrow on and pull it back at each fix.
const RECKON_MIN_SPEED: f64 = 0.5;
/// A new fix landing off where the arrow was carried to is caught up with over this long (about
/// the time to the next fix), not jumped to…
const CORRECTION_S: f64 = 1.0;
/// …unless it's this far off (metres), which is jumped to.
const CORRECTION_SNAP_M: f64 = 40.0;

/// The trip being guided.
#[derive(Clone, PartialEq)]
pub struct Session {
    pub route: Rc<Route>,
    pub destination: Endpoint,
    pub progress: Progress,
    /// After the latest fix; `None` until the first one.
    pub update: Option<Update>,
    pub rerouting: bool,
    pub arrived: bool,
    /// When the latest re-route was asked for (seconds since the Unix epoch).
    pub rerouted_at: Option<f64>,
    /// The map keeps centring on the walker (until they pan it away).
    pub following: bool,
    /// The point the map turns about (see `MapRotation::pivot`), where the latest centring put
    /// the traveller.
    pub pivot: Option<(f32, f32)>,
    /// The motion sensors' latest heading: where the phone faces.
    pub device_heading: Option<f32>,
    /// Degrees to add to the phone's heading for the vehicle's: a phone in a mount may not face
    /// quite straight ahead. Learnt from the route's direction while driving straight (see
    /// [`LEARN_MIN_SPEED`]); until then none — the phone is taken to face the way of travel, so
    /// the map turns with it from the start, standing still included.
    pub mount_offset: Option<f32>,
    /// The traveller's speed, metres per second: the fix's measured one, else from their
    /// progress along the route.
    pub speed_mps: Option<f64>,
    /// How far the compass is trusted (see `location::Heading::accuracy`), for the banner's
    /// calibration hint.
    pub compass: Option<HeadingAccuracy>,
    /// What re-routes keep off.
    pub options: RouteOptions,
    /// Showing the whole remaining route (see [`NavigationController::toggle_overview`]):
    /// `Some(moving)`, whether the traveller is on the move — it closes when they set off.
    pub overview: Option<bool>,
    /// Over the speed limit at the latest fix, and when it last chimed for it.
    pub speeding: bool,
    pub chimed_at: Option<f64>,
    /// The map is in its night theme (see `theme::MapTheme`): the guidance goes dark too.
    pub night: bool,
    /// The instruction the guidance notification shows, by index.
    pub notified: Option<usize>,
    /// Stops still ahead, in order: re-routes go by them.
    pub stops: Vec<Endpoint>,
    /// Stops on the current route already reached (its [`ManeuverKind::Waypoint`]s passed).
    pub stops_passed: usize,
    /// Not on the route yet, on the way to where it starts (a car park, a pedestrian street the
    /// router can't start in): metres to it. Not off the route meanwhile: a re-route would only
    /// start there again.
    pub joining_m: Option<f64>,
    /// The latest fix, `(lat, lon)`: where a re-route asked for by hand starts.
    pub position: Option<(f64, f64)>,
    /// No usable fix for a while (see [`OUTAGE_MAX_S`]): the position is carried on along the
    /// route, and the banner says so.
    pub gps_lost: bool,
    /// The first fixes after an outage can't re-route until then (see [`OUTAGE_GRACE_S`]).
    pub grace_until: Option<f64>,
    /// The speed camera danger zone the car is in, by index in the route's (see `cameras`).
    pub zone: Option<usize>,
    /// How the trip went, for its summary on arrival.
    pub log: TripLog,
}

impl Session {
    /// The speed (km/h), the limit where the traveller is (driving, on the route), and whether
    /// they're over it.
    pub fn speed_status(&self) -> (Option<u32>, Option<u16>, bool) {
        let kmh = self.speed_mps.map(|mps| (mps * 3.6).round() as u32);
        let limit = match self.update {
            Some(update)
                if self.route.profile == Profile::Car && update.status == Status::OnRoute =>
            {
                // In a danger zone, the cameras' limit when the road's isn't known.
                self.route.speed_limit_at(update.along_m).or_else(|| {
                    self.zone
                        .and_then(|index| self.route.danger_zones.get(index))
                        .and_then(|zone| zone.limit_kmh)
                })
            }
            _ => None,
        };
        let over = matches!((kmh, limit), (Some(kmh), Some(limit))
            if kmh > u32::from(limit) + SPEEDING_MARGIN_KMH);
        (kmh, limit, over)
    }

    /// Where the traveller is, `(lat, lon)`: the latest fix, else (before the first one) where
    /// the route has them — its start, until a fix comes.
    pub fn here(&self) -> (f64, f64) {
        self.position.unwrap_or_else(|| {
            let along = self.update.map_or(0.0, |update| update.along_m);
            let (lon, lat) = point_at(&self.route.points, &self.route.along, along);
            (lat, lon)
        })
    }

    /// The stops still ahead, in order, each with the metres and seconds from here to it along
    /// the route. The route's stops (its [`ManeuverKind::Waypoint`]s not yet passed) are the
    /// list's in the same order, except while a re-route is on its way: reordered, the route
    /// still goes the old way, so the stops get no time until the new one comes.
    pub fn stops_ahead(&self) -> Vec<(Endpoint, Option<(f64, f64)>)> {
        let along = self.update.map_or(0.0, |update| update.along_m);
        let next = self.update.map_or(0, |update| update.maneuver);
        let pace = self.route.pace();
        let mut waypoints = self
            .route
            .maneuvers
            .iter()
            .skip(next)
            .filter(|maneuver| maneuver.kind == ManeuverKind::Waypoint)
            .map(|maneuver| (self.route.along_at(maneuver) - along).max(0.0));
        self.stops
            .iter()
            .map(|stop| {
                let ahead = waypoints.next().filter(|_| !self.rerouting);
                (stop.clone(), ahead.map(|metres| (metres, metres / pace)))
            })
            .collect()
    }

    /// The text the guidance notification shows for instruction `index`.
    fn notification(&self, index: usize) -> String {
        if self.arrived {
            return format!("You've arrived at {}", self.destination.name);
        }
        let maneuvers = &self.route.maneuvers;
        maneuvers
            .get(index.min(maneuvers.len().saturating_sub(1)))
            .map(|maneuver| instruction_text(maneuver, &self.destination.name))
            .unwrap_or_else(|| format!("To {}", self.destination.name))
    }
}

/// Points the position arrow `bearing` degrees from north: heading-up, the map's own heading,
/// so the arrow stays pointing up however the map turns.
fn point_arrow(map: &mut MapController, bearing: f32) {
    let location = *map.user_location.peek();
    if let Some(mut location) = location {
        location.bearing = Some(bearing);
        map.set_user_location(Some(location));
    }
}

/// Seconds since the Unix epoch.
fn ui_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// `to - from` in degrees, the short way round: within ±180.
fn angle_diff(from: f32, to: f32) -> f32 {
    (to - from + 540.0).rem_euclid(360.0) - 180.0
}

/// Dead reckoning: the traveller carried on along the route at their speed between fixes, so the
/// arrow, the map under it and the start of the route line glide instead of hopping once a
/// second. On the route only; off it, the arrow sits on each fix.
#[derive(Clone)]
struct Reckoning {
    route: Rc<Route>,
    /// Metres along the route matched at the latest fix, and when (seconds since the epoch).
    along: f64,
    at: f64,
    /// Metres per second carried on at.
    speed_mps: f64,
    /// Where the arrow was when the fix came, less where the fix put it: shrunk to nothing over
    /// [`CORRECTION_S`], so the arrow eases onto the fix's track.
    correction: f64,
    /// Metres along the route last shown: the arrow doesn't go back (unless snapped).
    shown: f64,
    accuracy_m: Option<f32>,
    insets: mobile::Insets,
    /// When progress was last brought up to the carried position during an outage.
    outage_step: f64,
}

impl Reckoning {
    /// Metres along the route to show at `now`.
    fn along_at(&self, now: f64) -> f64 {
        // Driving or riding, carried on through an outage; on foot, only between fixes.
        let cap = if self.route.profile == Profile::Walk { RECKON_MAX_S } else { OUTAGE_MAX_S };
        let elapsed = (now - self.at).clamp(0.0, cap);
        let left = (1.0 - elapsed / CORRECTION_S).max(0.0);
        let total = *self.route.along.last().unwrap_or(&0.0);
        (self.along + self.speed_mps * elapsed + self.correction * left)
            .max(self.shown)
            .min(total)
    }
}

#[derive(Clone)]
pub struct NavigationController {
    pub session: State<Option<Session>>,
    pub map: MapController,
    /// The "along your route" panel open (fuel, chargers, car parks), if any.
    pub panel: State<Option<along::AlongKind>>,
    /// A stop (or new destination) on offer, its detour worked out, waiting for the traveller
    /// to take it or not (see [`Self::offer_stop`]).
    pub offer: State<Option<StopOffer>>,
    offers: mpsc::UnboundedSender<OfferRequest>,
    /// The fuel its prices are for: remembered.
    pub fuel: State<along::Fuel>,
    /// The next map tap adds a stop there (see [`Self::add_stop`]).
    pub picking_stop: State<bool>,
    /// The list of the turns still ahead is open (a tap on the banner).
    pub turn_list: State<bool>,
    /// The list of the stops ahead is open (a tap on the bottom bar's time).
    pub stops_open: State<bool>,
    /// The places the stop panel lists, pinned on the map by index (see `ALONG_LAYER`).
    pub along_places: State<Rc<Vec<along::AlongPlace>>>,
    reroute: mpsc::UnboundedSender<(f64, f64)>,
    /// Routes to fetch the speed limits of, for the trip under way.
    limits: mpsc::UnboundedSender<Rc<Route>>,
    /// Where the latest centring left the map: a different centre means the user panned. Not in
    /// [`Session`]: dead reckoning re-centres 20 times a second, which mustn't re-render all that
    /// reads the session.
    followed_to: Rc<Cell<Option<CursorPoint>>>,
    /// Carrying the traveller on between fixes, while on the route (see [`Reckoning`]).
    reckoning: Rc<RefCell<Option<Reckoning>>>,
    /// Wakes the dead reckoning task when reckoning starts.
    reckon_wake: Rc<Notify>,
    /// The heading the map is turned to (heading-up profiles), eased from fix to fix, dead
    /// reckoning step to step, or sensor heading to sensor heading. Out of [`Session`] like
    /// [`Self::followed_to`].
    map_heading: Rc<Cell<Option<f32>>>,
    /// Driving and cycling: the map turned to the way of travel, else north up (on foot it's
    /// always north up). Remembered between trips (see [`Self::set_direction_up`]).
    pub direction_up: State<bool>,
}

impl PartialEq for NavigationController {
    fn eq(&self, other: &Self) -> bool {
        self.session == other.session
            && self.map == other.map
            && self.reroute.same_channel(&other.reroute)
            && self.limits.same_channel(&other.limits)
            && self.panel == other.panel
            && self.fuel == other.fuel
            && self.picking_stop == other.picking_stop
            && self.turn_list == other.turn_list
            && self.stops_open == other.stops_open
            && self.along_places == other.along_places
            && Rc::ptr_eq(&self.followed_to, &other.followed_to)
            && Rc::ptr_eq(&self.reckoning, &other.reckoning)
            && Rc::ptr_eq(&self.map_heading, &other.map_heading)
            && self.direction_up == other.direction_up
    }
}

impl NavigationController {
    /// A hook — call it directly from a component's `render()` body (`HomePage`).
    pub fn new(map: MapController) -> Self {
        let session = use_state(|| None::<Session>);
        let reroute = use_hook({
            let map = map.clone();
            move || {
                let (sender, receiver) = mpsc::unbounded_channel();
                // In this hook's scope: the task lives as long as the page.
                spawn(reroute_task(receiver, session, map));
                sender
            }
        });
        let reckoning = use_hook(|| Rc::new(RefCell::new(None::<Reckoning>)));
        let offer = use_state(|| None::<StopOffer>);
        // In this hook's scope, not a tapped row's: the row may be gone when the route comes.
        let offers = use_hook(move || {
            let (sender, receiver) = mpsc::unbounded_channel();
            spawn(offer_task(receiver, offer));
            sender
        });
        let limits = use_hook({
            let reckoning = reckoning.clone();
            move || {
                let (sender, receiver) = mpsc::unbounded_channel();
                spawn(limits_task(receiver, session, reckoning));
                sender
            }
        });
        let controller = Self {
            session,
            map,
            reroute,
            limits,
            panel: use_state(|| None),
            offer,
            offers,
            fuel: use_state(along::Fuel::load),
            picking_stop: use_state(|| false),
            turn_list: use_state(|| false),
            stops_open: use_state(|| false),
            along_places: use_state(|| Rc::new(Vec::new())),
            followed_to: use_hook(|| Rc::new(Cell::new(None))),
            reckoning,
            reckon_wake: use_hook(|| Rc::new(Notify::new())),
            map_heading: use_hook(|| Rc::new(Cell::new(None))),
            direction_up: use_state(Orientation::load_direction_up),
        };
        use_hook({
            let mut nav = controller.clone();
            move || {
                // Asleep while there's nothing to carry on (no trip, off the route, arrived).
                spawn(async move {
                    loop {
                        if nav.reckoning.borrow().is_none() {
                            nav.reckon_wake.notified().await;
                        }
                        background_delay(RECKON_EVERY).await;
                        nav.reckon(ui_now());
                    }
                });
            }
        });
        controller
    }

    pub fn is_active(&self) -> bool {
        self.session.read().is_some()
    }

    /// Starts guiding `route` to `destination`, re-routing with `options`: location on (kept
    /// coming in the background), screen kept awake.
    pub fn start(
        &mut self,
        route: Route,
        destination: Endpoint,
        stops: Vec<Endpoint>,
        options: RouteOptions,
    ) {
        location::set_tracking(true);
        // Driving, the map turns with the car's movement, not the phone's: a phone turned in
        // its mount, or in a hand, would turn the map with it. No sensors needed.
        location::set_heading_tracking(route.profile != Profile::Car);
        location::simulate_route(route.points.clone(), simulated_speed(route.profile), true);
        keep_screen_on(true);
        haptic(Haptic::Toggle);
        draw_remaining(&mut self.map, &route, 0.0, None, None);
        // Shops and cafés are noise at the wheel.
        self.map.set_pois(route.profile == Profile::Walk);
        let route = Rc::new(route);
        let _ = self.limits.send(route.clone());
        self.reckoning.replace(None);
        self.followed_to.set(None);
        self.map_heading.set(None);
        self.session.set(Some(Session {
            route,
            destination,
            progress: Progress::default(),
            update: None,
            rerouting: false,
            arrived: false,
            rerouted_at: None,
            following: true,
            pivot: None,
            device_heading: None,
            mount_offset: None,
            speed_mps: None,
            compass: None,
            options,
            overview: None,
            speeding: false,
            chimed_at: None,
            night: *self.map.night.peek(),
            notified: None,
            stops,
            joining_m: None,
            stops_passed: 0,
            position: None,
            gps_lost: false,
            grace_until: None,
            zone: None,
            log: TripLog::default(),
        }));
        if let Some(session) = self.session.peek().as_ref() {
            set_guidance(Some(&session.notification(0)));
            draw_stops(&mut self.map, session, None);
        }
    }

    /// Ends the trip: north back up, the arrow back to the location control's dot (on its next
    /// fix). Location stays on: the dot is still useful, and the location control turns it off.
    pub fn stop(&mut self) {
        location::stop_simulation();
        location::set_heading_tracking(false);
        set_guidance(None);
        keep_screen_on(false);
        self.map.set_route_overlay(None);
        self.map.set_rotation(None);
        self.map.set_pois(true);
        self.panel.set(None);
        self.offer.set(None);
        self.picking_stop.set(false);
        self.turn_list.set(false);
        self.stops_open.set(false);
        self.map.remove_layer(STOPS_LAYER);
        set_layer_visible(&mut self.map, PLANNER_ENDPOINTS_LAYER, true);
        self.map.set_user_location(None);
        self.reckoning.replace(None);
        self.followed_to.set(None);
        self.map_heading.set(None);
        self.session.set(None);
    }

    /// Turns the map to the way of travel while driving or cycling (`true`), or keeps north up —
    /// at once, and for the next trips.
    pub fn set_direction_up(&mut self, on: bool) {
        Orientation { direction_up: on }.save();
        self.direction_up.set(on);
        if !on {
            self.map_heading.set(None);
            self.map.set_rotation(None);
        }
    }

    /// Whether a `profile` trip turns the map to the way of travel.
    fn heads_up(&self, profile: Profile) -> bool {
        profile != Profile::Walk && *self.direction_up.peek()
    }

    /// Centres on the walker again after they panned away, or from the overview.
    pub fn recenter(&mut self, insets: mobile::Insets) {
        if let Some(session) = self.session.write().as_mut() {
            session.following = true;
            session.overview = None;
            self.followed_to.set(None);
        }
        self.follow_now(insets);
    }

    /// Shows the whole remaining route, north up — until toggled off (or the re-centre chip),
    /// or until the traveller sets off: from standing, at once; already moving, after a stop.
    /// Toggled off, following again.
    pub fn toggle_overview(&mut self, insets: mobile::Insets) {
        if self.session.peek().as_ref().is_some_and(|trip| trip.overview.is_some()) {
            self.end_overview(insets);
            return;
        }
        self.frame_trip(insets, insets.bottom + BOTTOM_BAR_HEIGHT, &[], true);
    }

    /// Back to following from the overview (see [`Self::frame_trip`]).
    pub fn end_overview(&mut self, insets: mobile::Insets) {
        let ended = if let Some(trip) = self.session.write().as_mut()
            && trip.overview.is_some()
        {
            trip.overview = None;
            trip.following = true;
            self.followed_to.set(None);
            true
        } else {
            false
        };
        if ended {
            self.follow_now(insets);
        }
    }

    /// Back on the traveller at once, where the arrow is, at the zoom and turn the fixes would
    /// give: following otherwise waits for the next fix, and standing still (or with a fix
    /// only now and then) the map stayed on the whole trip while the button went off.
    fn follow_now(&mut self, insets: mobile::Insets) {
        let (route, update, position) = {
            let session = self.session.peek();
            let Some(trip) = session.as_ref().filter(|trip| trip.following && !trip.arrived)
            else {
                return;
            };
            let carried = self
                .reckoning
                .borrow()
                .as_ref()
                .filter(|reckoning| Rc::ptr_eq(&reckoning.route, &trip.route))
                .map(|reckoning| {
                    point_at(&reckoning.route.points, &reckoning.route.along, reckoning.shown)
                });
            let Some(position) = carried.or(trip.position.map(|(lat, lon)| (lon, lat))) else {
                return;
            };
            (trip.route.clone(), trip.update, position)
        };
        let zoom = *self.map.zoom.peek();
        let zoom = match (route.profile, update) {
            (Profile::Car, Some(update)) => drive_zoom(
                update.speed_mps,
                update.to_next_m,
                route.maneuvers.get(update.maneuver),
                false,
                zoom,
            ),
            _ => zoom.max(FOLLOW_ZOOM),
        };
        let heading_up = self.heads_up(route.profile);
        let pivot = centre_on(&mut self.map, &self.followed_to, position, zoom, heading_up, insets);
        if let Some(trip) = self.session.write().as_mut() {
            trip.pivot = Some(pivot);
        }
        // Turned as the fixes left it; the next one eases on from there.
        if heading_up && let Some(bearing) = self.map_heading.get() {
            self.map.set_rotation(Some(MapRotation { bearing, pivot }));
        }
    }

    /// The overview: north up, framing the route still ahead (`with_route`) and `places`
    /// (`(lon, lat)`: stops on offer), in the map left by the banner and `cover_bottom` (the
    /// bottom bar, or the stop panel over it). Ends as [`Self::toggle_overview`] says.
    pub fn frame_trip(
        &mut self,
        insets: mobile::Insets,
        cover_bottom: f32,
        places: &[(f64, f64)],
        with_route: bool,
    ) {
        let mut guard = self.session.write();
        let Some(trip) = guard.as_mut() else {
            return;
        };
        trip.following = false;
        if trip.overview.is_none() {
            trip.overview = Some(moving(trip.route.profile, trip.speed_mps));
        }
        let along = trip.update.map_or(0.0, |update| update.along_m);
        let mut points = if with_route {
            stretch(&trip.route, along, *trip.route.along.last().unwrap_or(&0.0))
        } else {
            vec![point_at(&trip.route.points, &trip.route.along, along)]
        };
        points.extend_from_slice(places);
        let remaining = points;
        let bounds = remaining.iter().fold(None, |bounds, &(lon, lat)| {
            let (x, y) = lonlat_to_world(lon, lat);
            Some(match bounds {
                None => ((x, y), (x, y)),
                Some(((min_x, min_y), (max_x, max_y))) => {
                    ((f64::min(min_x, x), f64::min(min_y, y)), (f64::max(max_x, x), f64::max(max_y, y)))
                }
            })
        });
        self.map.set_rotation(None);
        if let Some(bounds) = bounds {
            self.map.glide_to_world_bounds(
                bounds,
                Insets {
                    top: insets.top + BANNER_HEIGHT + 24.0,
                    bottom: cover_bottom + 24.0,
                    left: 24.0,
                    right: 24.0,
                },
                17.0,
            );
        }
    }

    /// Takes a location fix (`now`: seconds since the Unix epoch): progress, haptics, arrival,
    /// the remaining route on the map, following the walker, re-routing when off the route.
    pub(crate) fn on_fix(&mut self, fix: Fix, now: f64, insets: mobile::Insets) {
        let direction_up = *self.direction_up.peek();
        let off_route = {
            let mut guard = self.session.write();
            let Some(walk) = guard.as_mut().filter(|walk| !walk.arrived) else {
                return;
            };
            // A wild fix (underground) is none: the position keeps being carried on.
            if walk.update.is_some() && poor_fix(walk.route.profile, fix.accuracy_m) {
                return;
            }
            // The signal's back: its first fixes settle before they can re-route.
            if walk.gps_lost {
                walk.gps_lost = false;
                walk.grace_until = Some(now + OUTAGE_GRACE_S);
            }
            let course = fix
                .bearing
                .zip(fix.speed_mps)
                .map(|(bearing, speed)| (bearing, f64::from(speed)));
            let update = walk
                .progress
                .update_with_course(&walk.route, (fix.lon, fix.lat), now, course);
            walk.update = Some(update);
            walk.position = Some((fix.lat, fix.lon));
            let start = walk.route.points.first().copied().unwrap_or((fix.lon, fix.lat));
            let to_start = geo::distance_m((fix.lon, fix.lat), start);
            walk.joining_m = (!walk.progress.joined() && to_start <= JOIN_MAX_M).then_some(to_start);
            walk.speed_mps = fix
                .speed_mps
                .map(f64::from)
                .or((update.speed_mps > 0.0).then_some(update.speed_mps));
            let (speed, profile) = (walk.speed_mps, walk.route.profile);
            let on_route = (update.status == Status::OnRoute).then_some(update.along_m);
            walk.log.add((fix.lon, fix.lat), on_route, now, speed, profile);
            match update.status {
                Status::Arrived => {
                    walk.arrived = true;
                    keep_screen_on(false);
                    location::stop_simulation();
                    haptic(Haptic::Toggle);
                }
                _ if update.advanced || update.warn => haptic(Haptic::Select),
                _ => {}
            }
            // Stops reached drop off the list re-routes go by.
            let passed: Vec<usize> = walk.route.maneuvers
                [..update.maneuver.min(walk.route.maneuvers.len())]
                .iter()
                .filter(|maneuver| maneuver.kind == ManeuverKind::Waypoint)
                .map(|maneuver| maneuver.at.min(walk.route.points.len() - 1))
                .collect();
            if passed.len() > walk.stops_passed {
                // Each stop reached is the one nearest its waypoint, not the list's first: just
                // reordered, with the re-route still on its way, the route goes the old order.
                for &at in &passed[walk.stops_passed..] {
                    let (lon, lat) = walk.route.points[at];
                    let off = |stop: &Endpoint| geo::distance_m((lon, lat), (stop.lon, stop.lat));
                    let nearest = (0..walk.stops.len())
                        .min_by(|&a, &b| off(&walk.stops[a]).total_cmp(&off(&walk.stops[b])));
                    if let Some(nearest) = nearest {
                        walk.stops.remove(nearest);
                    }
                }
                walk.stops_passed = passed.len();
                haptic(Haptic::Toggle);
                draw_stops(&mut self.map, walk, self.offer.peek().as_ref());
            }
            // The notification follows the instruction (a new text per instruction, not per fix).
            let shown = if walk.arrived { usize::MAX } else { update.maneuver };
            if walk.notified != Some(shown) {
                walk.notified = Some(shown);
                set_guidance(Some(&walk.notification(update.maneuver)));
            }
            // A speed camera danger zone: announced once on entering it.
            let zone = (update.status == Status::OnRoute)
                .then(|| {
                    walk.route.danger_zones.iter().position(|zone| {
                        (zone.start_m..zone.end_m).contains(&update.along_m)
                    })
                })
                .flatten();
            if zone.is_some() && zone != walk.zone {
                chime();
                haptic(Haptic::Select);
                walk.chimed_at = Some(now);
            }
            walk.zone = zone;
            // Speeding: a chime going over the limit, again while staying over, now and then —
            // more often in a danger zone.
            let (_, _, over) = walk.speed_status();
            let every = if zone.is_some() { ZONE_CHIME_EVERY_S } else { CHIME_EVERY_S };
            if over && (!walk.speeding || walk.chimed_at.is_none_or(|at| now - at >= every)) {
                chime();
                walk.chimed_at = Some(now);
            }
            walk.speeding = over;
            // The guidance goes dark with the map (see `theme::use_map_theme`).
            walk.night = *self.map.night.peek();
            // Setting off closes the overview: back to following.
            if let Some(was_moving) = walk.overview {
                let now_moving = moving(walk.route.profile, walk.speed_mps);
                if now_moving && !was_moving {
                    walk.overview = None;
                    walk.following = true;
                    self.followed_to.set(None);
                } else {
                    walk.overview = Some(now_moving);
                }
            }
            let route = walk.route.clone();
            // On the route, carried on from here until the next fix; shown where the arrow
            // already is, eased onto the fix's track (see `Reckoning`).
            let joining = walk.joining_m.is_some();
            let shown_along = if update.status == Status::OnRoute && !joining {
                let speed_mps = walk
                    .speed_mps
                    .filter(|speed| *speed >= RECKON_MIN_SPEED)
                    .unwrap_or(0.0);
                start_reckoning(
                    &self.reckoning,
                    &self.reckon_wake,
                    &route,
                    update.along_m,
                    speed_mps,
                    now,
                    fix.accuracy_m,
                    insets,
                )
            } else {
                self.reckoning.replace(None);
                update.along_m
            };
            draw_remaining(
                &mut self.map,
                &route,
                shown_along,
                (!walk.arrived).then_some(update.maneuver),
                joining.then_some((fix.lon, fix.lat)),
            );

            // Where the traveller is: on the route, the matched point, heading along it (steadier
            // than the fix's own); off it, or on the way to it, the fix itself.
            let on_route = update.status != Status::OffRoute && !joining;
            let (position, heading) = if on_route {
                (
                    point_at(&route.points, &route.along, shown_along),
                    Some(route_heading(&route, shown_along)),
                )
            } else {
                ((fix.lon, fix.lat), fix.bearing)
            };
            // On foot the phone points where its holder looks: the arrow shows it, quicker
            // than the route's or the fix's direction.
            // Heading-up, it's the heading the map is turned to: the arrow points straight up.
            let arrow_heading = match route.profile {
                Profile::Walk => walk.device_heading.or(heading),
                _ => self.map_heading.get().or(heading),
            };
            self.map.set_user_location(Some(
                UserLocation::from_lonlat(position.0, position.1, fix.accuracy_m, arrow_heading)
                    .navigating(),
            ));

            // Heading-up: how the mounted phone sits relative to the vehicle, measured where
            // the route runs straight and the vehicle is surely moving along it.
            if route.profile != Profile::Walk
                && on_route
                && update.speed_mps >= LEARN_MIN_SPEED
                && let Some(device) = walk.device_heading
            {
                let behind = bearing(
                    point_at(&route.points, &route.along, update.along_m - STRAIGHT_SPAN_M),
                    point_at(&route.points, &route.along, update.along_m),
                ) as f32;
                let ahead = bearing(
                    point_at(&route.points, &route.along, update.along_m),
                    point_at(&route.points, &route.along, update.along_m + STRAIGHT_SPAN_M),
                ) as f32;
                if angle_diff(behind, ahead).abs() <= STRAIGHT_DEG {
                    let measured = angle_diff(device, ahead);
                    walk.mount_offset = Some(match walk.mount_offset {
                        Some(offset) => offset + angle_diff(offset, measured) * OFFSET_LEARNING,
                        None => measured,
                    });
                }
            }
            // With motion sensors, they turn the map (`on_heading`), not the fixes — except
            // driving, where the car's movement does.
            let sensor_turned = walk.device_heading.is_some() && route.profile != Profile::Car;

            if walk.following && walk.overview.is_none() {
                if panned(&self.map, &self.followed_to) {
                    walk.following = false;
                } else {
                    let zoom = *self.map.zoom.peek();
                    let first = self.followed_to.get().is_none();
                    let zoom = match route.profile {
                        Profile::Walk | Profile::Bike if first => zoom.max(FOLLOW_ZOOM),
                        Profile::Walk | Profile::Bike => zoom,
                        Profile::Car => {
                            let next = route.maneuvers.get(update.maneuver);
                            // Still at the turn just taken: still zoomed in for it.
                            let held = update
                                .maneuver
                                .checked_sub(1)
                                .and_then(|index| route.maneuvers.get(index))
                                .is_some_and(|taken| {
                                    turning(taken)
                                        && update.along_m < route.done_at(taken) + HOLD_AFTER_M
                                });
                            drive_zoom(update.speed_mps, update.to_next_m, next, held, zoom)
                        }
                    };
                    let heading_up = route.profile != Profile::Walk && direction_up && !joining;
                    let pivot = match route.points.first().copied().filter(|_| joining) {
                        // On the way to the route: the traveller and where it starts both in
                        // sight, north up (the way there is no road to turn the map along).
                        Some(start) => {
                            self.map.set_rotation(None);
                            self.map_heading.set(None);
                            frame_join(&mut self.map, &self.followed_to, position, start, zoom, insets)
                        }
                        None => centre_on(
                            &mut self.map,
                            &self.followed_to,
                            position,
                            zoom,
                            heading_up,
                            insets,
                        ),
                    };
                    walk.pivot = Some(pivot);
                    if heading_up
                        && !sensor_turned
                        && let Some(target) = heading.or(self.map_heading.get())
                    {
                        let eased = match self.map_heading.get() {
                            Some(from) => {
                                (from + angle_diff(from, target) * HEADING_EASING).rem_euclid(360.0)
                            }
                            None => target,
                        };
                        self.map_heading.set(Some(eased));
                        self.map.set_rotation(Some(MapRotation {
                            bearing: eased,
                            pivot,
                        }));
                        point_arrow(&mut self.map, eased);
                    }
                }
            }
            let settling = walk.grace_until.is_some_and(|until| now < until);
            update.status == Status::OffRoute && !settling && !joining
        };
        if off_route {
            self.request_reroute((fix.lat, fix.lon), now);
        }
    }

    /// Between fixes (see [`RECKON_EVERY`]): moves the arrow on along the route, the route line's
    /// start with it, and the map while following — at the zoom and turn the fixes and sensors
    /// set. Only touches the session to read it, so nothing re-renders for it.
    fn reckon(&mut self, now: f64) {
        // No usable fix for a while: progress (the banner's distances, the next instruction,
        // what's left) follows the carried position instead, now and then.
        let outage = {
            let mut reckoning = self.reckoning.borrow_mut();
            reckoning.as_mut().and_then(|reckoning| {
                let lost = now - reckoning.at > RECKON_MAX_S
                    && reckoning.route.profile != Profile::Walk
                    && reckoning.speed_mps > 0.0;
                (lost && now - reckoning.outage_step >= OUTAGE_STEP_S).then(|| {
                    reckoning.outage_step = now;
                    (reckoning.route.clone(), reckoning.along_at(now))
                })
            })
        };
        if let Some((route, carried)) = outage {
            let mut guard = self.session.write();
            if let Some(trip) = guard
                .as_mut()
                .filter(|trip| !trip.arrived && Rc::ptr_eq(&trip.route, &route))
            {
                trip.gps_lost = true;
                let (lon, lat) = point_at(&route.points, &route.along, carried);
                let update = trip.progress.update(&route, (lon, lat), now);
                if update.status != Status::OffRoute {
                    trip.update = Some(update);
                }
            }
        }
        let Some((route, along, accuracy_m, insets)) = ({
            let mut reckoning = self.reckoning.borrow_mut();
            reckoning.as_mut().and_then(|reckoning| {
                let along = reckoning.along_at(now);
                // Standing, or done easing: nothing moves.
                if (along - reckoning.shown).abs() < 0.01 {
                    return None;
                }
                reckoning.shown = along;
                Some((
                    reckoning.route.clone(),
                    along,
                    reckoning.accuracy_m,
                    reckoning.insets,
                ))
            })
        }) else {
            return;
        };
        let (maneuver, following, profile) = {
            let session = self.session.peek();
            let Some(trip) = session
                .as_ref()
                .filter(|trip| !trip.arrived && Rc::ptr_eq(&trip.route, &route))
            else {
                // Re-routed or ended meanwhile: the next fix starts over.
                drop(session);
                self.reckoning.replace(None);
                return;
            };
            (
                trip.update.map(|update| update.maneuver),
                trip.following && trip.overview.is_none(),
                trip.route.profile,
            )
        };
        draw_remaining(&mut self.map, &route, along, maneuver, None);
        let position = point_at(&route.points, &route.along, along);
        // The arrow keeps the bearing the fixes and sensors gave it.
        let bearing = self.map.user_location.peek().and_then(|location| location.bearing);
        self.map.set_user_location(Some(
            UserLocation::from_lonlat(position.0, position.1, accuracy_m, bearing).navigating(),
        ));
        // Panned away: left alone, and the next fix stops following.
        if !following || panned(&self.map, &self.followed_to) {
            return;
        }
        let zoom = *self.map.zoom.peek();
        let heading_up = self.heads_up(profile);
        let pivot = centre_on(
            &mut self.map,
            &self.followed_to,
            position,
            zoom,
            heading_up,
            insets,
        );
        // Driving, the map turns as the car is carried round the route (see `on_heading`).
        if profile == Profile::Car && heading_up {
            let target = route_heading(&route, along);
            let eased = match self.map_heading.get() {
                Some(from) => (from + angle_diff(from, target) * RECKON_EASING).rem_euclid(360.0),
                None => target,
            };
            self.map_heading.set(Some(eased));
            self.map.set_rotation(Some(MapRotation {
                bearing: eased,
                pivot,
            }));
            point_arrow(&mut self.map, eased);
        }
    }

    /// Takes a motion-sensor heading (where the phone faces, degrees from true north): turns a
    /// heading-up map with it, offset by how the phone sits in its mount, ~20 times a second
    /// between the once-a-second fixes; on foot, points the position arrow.
    pub(crate) fn on_heading(&mut self, heading: Heading) {
        // Driving, the car's movement turns the map, not the phone (see `start`): ignored
        // without touching the session, so nothing re-renders for it.
        if self
            .session
            .peek()
            .as_ref()
            .is_none_or(|trip| trip.route.profile == Profile::Car)
        {
            return;
        }
        let mut guard = self.session.write();
        let Some(trip) = guard.as_mut().filter(|trip| !trip.arrived) else {
            return;
        };
        trip.compass = Some(heading.accuracy);
        // An unreliable compass can be any way off: the fixes turn the map meanwhile.
        if heading.accuracy == HeadingAccuracy::Unreliable {
            trip.device_heading = None;
            return;
        }
        let device = heading.degrees;
        trip.device_heading = Some(device);
        // North up (on foot, or chosen): the sensors point the arrow, not the map.
        if trip.route.profile == Profile::Walk || !*self.direction_up.peek() {
            let location = *self.map.user_location.peek();
            if let Some(mut location) = location {
                location.bearing = Some(device);
                self.map.set_user_location(Some(location));
            }
            return;
        }
        let Some(pivot) = trip.pivot else {
            return;
        };
        let offset = trip.mount_offset.unwrap_or(0.0);
        if !trip.following {
            return;
        }
        let target = (device + offset).rem_euclid(360.0);
        let eased = match self.map_heading.get() {
            Some(from) => (from + angle_diff(from, target) * SENSOR_EASING).rem_euclid(360.0),
            None => target,
        };
        self.map_heading.set(Some(eased));
        self.map.set_rotation(Some(MapRotation {
            bearing: eased,
            pivot,
        }));
        point_arrow(&mut self.map, eased);
    }

    /// Offers `stop` before adding it: the trip through it (or to it, as the new `destination`)
    /// is worked out and shown, with what it costs, for the traveller to take
    /// ([`Self::accept_offer`]) or not ([`Self::decline_offer`]). Without a position yet, or on
    /// a bike-share trip, there's nothing to compare with: added at once, as before.
    pub fn offer_stop(&mut self, stop: Endpoint, detail: Option<String>, destination: bool) {
        let request = self.session.peek().as_ref().and_then(|trip| {
            let from = trip.position.filter(|_| trip.route.rental.is_none())?;
            let mut stops: Vec<(String, (f64, f64))> = trip
                .stops
                .iter()
                .map(|stop| (stop.name.clone(), (stop.lat, stop.lon)))
                .collect();
            let destination_at = (trip.destination.lat, trip.destination.lon);
            let slot = cheapest_slot(from, &trip.stops, destination_at, &stop);
            let to = if destination {
                (stop.lat, stop.lon)
            } else {
                stops.insert(slot, (stop.name.clone(), (stop.lat, stop.lon)));
                destination_at
            };
            Some((
                OfferRequest {
                    stop: stop.clone(),
                    waypoints: Waypoints::new(from, &stops, to),
                    profile: trip.route.profile,
                    options: trip.options,
                },
                slot,
                trip.stops.clone(),
            ))
        });
        let Some((request, slot, among)) = request else {
            if destination {
                self.set_destination(stop);
            } else {
                self.add_stop(stop);
            }
            return;
        };
        let picked = *self.picking_stop.peek();
        self.picking_stop.set(false);
        self.offer.set(Some(StopOffer {
            stop,
            detail,
            destination,
            picked,
            slot,
            among,
            route: OfferRoute::Loading,
        }));
        let _ = self.offers.send(request);
    }

    /// Takes the stop on offer: added (or made the destination), and the trip re-routed.
    pub fn accept_offer(&mut self) {
        let Some(offer) = self.offer.peek().clone() else {
            return;
        };
        self.offer.set(None);
        if offer.destination {
            self.set_destination(offer.stop);
        } else {
            // Where the detour shown went by it, unless the stops changed since (one reached).
            let same = self.session.peek().as_ref().is_some_and(|trip| trip.stops == offer.among);
            self.insert_stop(offer.stop, same.then_some(offer.slot));
        }
    }

    /// Leaves the stop on offer: back to the list it came from, or to picking on the map.
    pub fn decline_offer(&mut self) {
        let picked = self.offer.peek().as_ref().is_some_and(|offer| offer.picked);
        self.offer.set(None);
        if picked {
            self.picking_stop.set(true);
        }
    }

    /// Goes by `stop` on the way: re-routed through it at once. It goes where it adds least
    /// to the trip (see [`cheapest_slot`]), not always next.
    pub fn add_stop(&mut self, stop: Endpoint) {
        self.insert_stop(stop, None);
    }

    /// [`Self::add_stop`], at `slot` in the stops ahead when it's already been worked out.
    fn insert_stop(&mut self, stop: Endpoint, slot: Option<usize>) {
        {
            let mut guard = self.session.write();
            let Some(trip) = guard.as_mut() else {
                return;
            };
            let destination = (trip.destination.lat, trip.destination.lon);
            let slot = slot
                .filter(|slot| *slot <= trip.stops.len())
                .unwrap_or_else(|| cheapest_slot(trip.here(), &trip.stops, destination, &stop));
            trip.stops.insert(slot, stop);
        }
        self.panel.set(None);
        self.picking_stop.set(false);
        self.stops_changed();
    }

    /// Moves the stop ahead at `index` one place earlier (`later` false) or later: re-routed at
    /// once. It stays before the destination.
    pub fn move_stop(&mut self, index: usize, later: bool) {
        {
            let mut guard = self.session.write();
            let Some(trip) = guard.as_mut() else {
                return;
            };
            let other = if later { index + 1 } else { index.wrapping_sub(1) };
            if index >= trip.stops.len() || other >= trip.stops.len() {
                return;
            }
            trip.stops.swap(index, other);
        }
        self.stops_changed();
    }

    /// Drops the stop ahead at `index`: re-routed at once, straight on to the next one (or the
    /// destination).
    pub fn remove_stop(&mut self, index: usize) {
        {
            let mut guard = self.session.write();
            let Some(trip) = guard.as_mut() else {
                return;
            };
            if index >= trip.stops.len() {
                return;
            }
            trip.stops.remove(index);
        }
        self.stops_changed();
    }

    /// After the stops ahead changed: their pins renumbered, and a route through them from
    /// where the traveller is. The new route only has the stops still ahead, so its passed
    /// stops count from none again (see `reroute_task`).
    fn stops_changed(&mut self) {
        let from = {
            let guard = self.session.peek();
            let Some(trip) = guard.as_ref() else {
                return;
            };
            draw_stops(&mut self.map, trip, self.offer.peek().as_ref());
            trip.here()
        };
        self.reroute_now(from);
    }

    /// Draws the stop pins again, numbered with a stop on offer counted in (or not, once it's
    /// gone): the offer's card calls it as the offer comes and goes.
    pub fn redraw_stops(&mut self) {
        if let Some(trip) = self.session.peek().as_ref() {
            draw_stops(&mut self.map, trip, self.offer.peek().as_ref());
        }
    }

    /// Heads for `destination` instead (a car park near the one set): re-routed at once.
    pub fn set_destination(&mut self, destination: Endpoint) {
        let from = {
            let mut guard = self.session.write();
            let Some(trip) = guard.as_mut() else {
                return;
            };
            trip.destination = destination;
            trip.notified = None;
            trip.position
        };
        self.redraw_stops();
        self.panel.set(None);
        if let Some(from) = from {
            self.reroute_now(from);
        }
    }

    /// A new route from `from` now, however recently the last one came.
    fn reroute_now(&mut self, from: (f64, f64)) {
        if let Some(session) = self.session.write().as_mut() {
            session.rerouting = true;
            session.rerouted_at = Some(ui_now());
        }
        let _ = self.reroute.send(from);
    }

    /// Asks for a new route from `from` (`(lat, lon)`), unless one was asked for recently.
    fn request_reroute(&mut self, from: (f64, f64), now: f64) {
        let mut session = self.session.write();
        let Some(session) = session.as_mut() else {
            return;
        };
        let every = Tuning::of(session.route.profile).reroute_every_s;
        if session.rerouting || session.rerouted_at.is_some_and(|at| now - at < every) {
            return;
        }
        session.rerouting = true;
        session.rerouted_at = Some(now);
        log::info!("[navigation] off course, re-routing");
        let _ = self.reroute.send(from);
    }
}

/// The way `route` runs `along` metres along it: towards a point a little ahead, steadier than a
/// fix's own course.
fn route_heading(route: &Route, along: f64) -> f32 {
    bearing(
        point_at(&route.points, &route.along, along),
        point_at(&route.points, &route.along, along + 25.0),
    ) as f32
}

/// The map moved since the latest centring (`followed_to`): the user panned it.
fn panned(map: &MapController, followed_to: &Cell<Option<CursorPoint>>) -> bool {
    followed_to
        .get()
        .is_some_and(|at| *map.center.peek() != at)
}

/// Centres the map on `position` (`(lon, lat)`) at `zoom`, clear of the banner and bottom bar —
/// heading-up, lower than the free map's middle, the road ahead above — and records it in
/// `followed_to`. Returns where on screen the position sits: the point the map turns about.
fn centre_on(
    map: &mut MapController,
    followed_to: &Cell<Option<CursorPoint>>,
    position: (f64, f64),
    zoom: f32,
    heading_up: bool,
    insets: mobile::Insets,
) -> (f32, f32) {
    let size = map.viewport_size.peek().size;
    let top = insets.top + BANNER_HEIGHT;
    let bottom = insets.bottom + BOTTOM_BAR_HEIGHT;
    let drop = if heading_up {
        2.0 * HEADING_UP_DROP * (size.height - top - bottom).max(0.0)
    } else {
        0.0
    };
    let point = lonlat_to_world(position.0, position.1);
    map.fit_world_bounds(
        (point, point),
        Insets {
            top: top + drop,
            bottom,
            ..Insets::default()
        },
        zoom,
    );
    followed_to.set(Some(*map.center.peek()));
    (
        size.width / 2.0,
        top + drop + (size.height - top - drop - bottom).max(0.0) / 2.0,
    )
}

/// Frames the traveller at `position` and the route's `start` (`(lon, lat)`) together, clear of
/// the banner and the bottom bar, no closer than `zoom`, and records it in `followed_to` (as
/// [`centre_on`]). Returns the map's middle: the point it would turn about.
fn frame_join(
    map: &mut MapController,
    followed_to: &Cell<Option<CursorPoint>>,
    position: (f64, f64),
    start: (f64, f64),
    zoom: f32,
    insets: mobile::Insets,
) -> (f32, f32) {
    let (a, b) = (lonlat_to_world(position.0, position.1), lonlat_to_world(start.0, start.1));
    map.fit_world_bounds(
        ((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1))),
        Insets {
            top: insets.top + BANNER_HEIGHT + JOIN_MARGIN,
            bottom: insets.bottom + BOTTOM_BAR_HEIGHT + JOIN_MARGIN,
            left: JOIN_MARGIN,
            right: JOIN_MARGIN,
        },
        zoom,
    );
    followed_to.set(Some(*map.center.peek()));
    let size = map.viewport_size.peek().size;
    (size.width / 2.0, size.height / 2.0)
}

/// Room around the traveller and the route's start while on the way to it (see [`frame_join`]).
const JOIN_MARGIN: f32 = 48.0;

/// Carries the traveller on from `along` metres on `route`, matched by a fix at `now`, at
/// `speed_mps`, and wakes the dead reckoning task. Returns where to show them now: where the
/// arrow already was, if it was being carried along this route and isn't too far off.
#[allow(clippy::too_many_arguments)]
fn start_reckoning(
    reckoning: &RefCell<Option<Reckoning>>,
    wake: &Notify,
    route: &Rc<Route>,
    along: f64,
    speed_mps: f64,
    now: f64,
    accuracy_m: Option<f32>,
    insets: mobile::Insets,
) -> f64 {
    let mut reckoning = reckoning.borrow_mut();
    let shown = reckoning
        .as_ref()
        .filter(|reckoning| Rc::ptr_eq(&reckoning.route, route))
        .map(|reckoning| reckoning.along_at(now))
        .filter(|shown| (shown - along).abs() <= CORRECTION_SNAP_M)
        .unwrap_or(along);
    *reckoning = Some(Reckoning {
        route: route.clone(),
        along,
        at: now,
        speed_mps,
        correction: shown - along,
        shown,
        accuracy_m,
        insets,
        outage_step: now,
    });
    wake.notify_one();
    shown
}

/// Fetches each re-route asked for, and swaps it in (or gives up quietly, trying again later).
/// A stop on offer (see [`NavigationController::offer_stop`]).
#[derive(Clone)]
pub struct StopOffer {
    pub stop: Endpoint,
    /// A line under its name: the address, or what it is.
    pub detail: Option<String>,
    /// Offered as the new destination (a car park near it), not as a stop on the way.
    pub destination: bool,
    /// Picked on the map: going back picks again.
    picked: bool,
    /// Where among the stops ahead it goes (see [`cheapest_slot`]), as the detour shown has
    /// it, and those stops then: taken, it goes there if they're still the same.
    pub slot: usize,
    among: Vec<Endpoint>,
    pub route: OfferRoute,
}

/// The trip through a stop on offer.
#[derive(Clone)]
pub enum OfferRoute {
    Loading,
    Ready(Rc<Route>),
    Failed,
}

struct OfferRequest {
    stop: Endpoint,
    waypoints: Waypoints,
    profile: Profile,
    options: RouteOptions,
}

/// Works out the trip through each stop offered, for as long as it's still the one on offer.
async fn offer_task(
    mut requests: mpsc::UnboundedReceiver<OfferRequest>,
    mut offer: State<Option<StopOffer>>,
) {
    while let Some(request) = requests.recv().await {
        let result = fetch_route(request.profile, request.waypoints, request.options).await;
        let mut current = offer.write();
        // Taken, left, or another one offered meanwhile.
        let Some(shown) = current.as_mut().filter(|shown| shown.stop == request.stop) else {
            continue;
        };
        shown.route = match result {
            Ok(route) => OfferRoute::Ready(Rc::new(route)),
            Err(err) => {
                log::warn!("[navigation] detour failed: {err:?}");
                OfferRoute::Failed
            }
        };
    }
}

async fn reroute_task(
    mut requests: mpsc::UnboundedReceiver<(f64, f64)>,
    mut session: State<Option<Session>>,
    mut map: MapController,
) {
    // A re-route to fetch again at once (see below), before the next one asked for.
    let mut again: Option<(f64, f64)> = None;
    loop {
        let from = match again.take() {
            Some(from) => from,
            None => match requests.recv().await {
                Some(from) => from,
                None => break,
            },
        };
        let Some((destination, profile, options, stops, rental, along)) =
            session.peek().as_ref().map(|s| {
                (
                    s.destination.clone(),
                    s.route.profile,
                    s.options,
                    s.stops.clone(),
                    s.route.rental.clone(),
                    s.update.map_or(0.0, |update| update.along_m),
                )
            })
        else {
            continue;
        };
        let asked_stops = stops.clone();
        let stops: Vec<(String, (f64, f64))> = stops
            .iter()
            .map(|stop| (stop.name.clone(), (stop.lat, stop.lon)))
            .collect();
        let to = (destination.lat, destination.lon);
        let waypoints = Waypoints::new(from, &stops, to);
        let fetched = match &rental {
            // Bike-share, the bike left: walking the rest.
            Some(rental) if along > rental.dropoff_m => {
                fetch_route(Profile::Walk, waypoints, options).await
            }
            // Riding it: on to where it's left, not to another bike.
            Some(rental) if along > rental.pickup_m => {
                fetch_rest_of_rental(from, rental, to, options).await
            }
            // Walking to it: the same operator's bikes, the nearest now.
            Some(rental) => fetch_rentals(from, to).await.map(|mut routes| {
                let same = routes.iter().position(|route| {
                    route.rental.as_ref().is_some_and(|other| other.operator == rental.operator)
                });
                routes.swap_remove(same.unwrap_or(0))
            }),
            None => fetch_route(profile, waypoints, options).await,
        };
        let result = match fetched {
            Ok(route) => Ok(enrich(route).await),
            Err(err) => Err(err),
        };
        let mut current = session.write();
        // Ended meanwhile, or another walk started.
        let Some(walk) = current
            .as_mut()
            .filter(|walk| walk.destination == destination)
        else {
            continue;
        };
        // The stops changed while it was worked out (reordered, dropped, added, one reached):
        // it no longer goes by them. A newer request already asked for has them; else it's
        // fetched again, from where the traveller is now.
        if walk.stops != asked_stops {
            if requests.is_empty() {
                again = Some(walk.position.unwrap_or(from));
            }
            continue;
        }
        walk.rerouting = false;
        match result {
            Ok(route) => {
                log::info!(
                    "[navigation] re-routed: {:.0} m, {:?}",
                    route.distance_m,
                    route.source
                );
                // The simulated traveller follows the new route, as a real one would.
                location::simulate_route(route.points.clone(), simulated_speed(route.profile), false);
                draw_remaining(&mut map, &route, 0.0, None, None);
                walk.route = Rc::new(route);
                walk.progress = Progress::default();
                walk.update = None;
                walk.zone = None;
                // The new route only has the stops still ahead, in their order now.
                walk.stops_passed = 0;
                draw_stops(&mut map, walk, None);
            }
            Err(err) => log::warn!("[navigation] re-route failed: {err:?}"),
        }
    }
}

/// The zoom to follow a car at: out with its speed, in again approaching a turn (`next`, in
/// `to_next_m`) so the junction's shape shows — not for staying on (keeping to a lane,
/// merging), where the road ahead matters more. `zoom` is kept unless it's
/// [`DRIVE_ZOOM_STEP`] off.
fn drive_zoom(
    speed_mps: f64,
    to_next_m: f64,
    next: Option<&maneuvers::Maneuver>,
    held: bool,
    zoom: f32,
) -> f32 {
    let fast = ((speed_mps - DRIVE_SLOW_MPS) / (DRIVE_FAST_MPS - DRIVE_SLOW_MPS)).clamp(0.0, 1.0)
        as f32;
    let by_speed = DRIVE_ZOOM_SLOW + (DRIVE_ZOOM_FAST - DRIVE_ZOOM_SLOW) * fast;
    let turning = next.is_some_and(turning);
    let target = if held {
        by_speed.max(APPROACH_ZOOM)
    } else if turning && to_next_m < APPROACH_FROM_M {
        let near = ((APPROACH_FROM_M - to_next_m) / (APPROACH_FROM_M - APPROACH_NEAR_M))
            .clamp(0.0, 1.0) as f32;
        by_speed.max(by_speed + (APPROACH_ZOOM - by_speed) * near)
    } else {
        by_speed
    };
    if (zoom - target).abs() >= DRIVE_ZOOM_STEP {
        target
    } else {
        zoom
    }
}

/// Whether `maneuver` is a real turn, which the map zooms in for — not keeping to a lane,
/// merging, going straight on.
fn turning(maneuver: &maneuvers::Maneuver) -> bool {
    !matches!(
        maneuver.kind,
        ManeuverKind::Depart
            | ManeuverKind::Arrive
            | ManeuverKind::Continue
            | ManeuverKind::KeepLeft
            | ManeuverKind::KeepRight
            | ManeuverKind::Merge
            | ManeuverKind::Waypoint
            | ManeuverKind::PickUp
            | ManeuverKind::DropOff
    )
}

/// The speed the desktop simulation travels a `profile` route at, metres per second.
fn simulated_speed(profile: Profile) -> f64 {
    match profile {
        Profile::Walk => 1.4,
        Profile::Bike => 5.0,
        // ~65 km/h: quick enough to see the zoom and warnings at work.
        Profile::Car => 18.0,
    }
}

/// Metres of route the turn arrow covers before and after an instruction, by profile.
fn arrow_span(profile: Profile) -> (f64, f64) {
    match profile {
        Profile::Walk => (18.0, 12.0),
        Profile::Bike => (30.0, 20.0),
        Profile::Car => (60.0, 35.0),
    }
}

/// The stretch of `route` from `from` to `to` metres along it.
fn stretch(route: &Route, from: f64, to: f64) -> Vec<(f64, f64)> {
    let first = route.along.partition_point(|distance| *distance <= from);
    let last = route.along.partition_point(|distance| *distance < to);
    std::iter::once(point_at(&route.points, &route.along, from))
        .chain(route.points[first.min(last)..last].iter().copied())
        .chain(std::iter::once(point_at(&route.points, &route.along, to)))
        .collect()
}

/// What a route is followed with beyond its path, each a bonus fetched when missing: driving,
/// speed limits then camera danger zones (a zone's length goes by the road's limit where the
/// camera list has none); cycling, what it rides on and its climbs. Each skips the other
/// profile.
async fn enrich(route: Route) -> Route {
    let route = with_danger_zones(with_speed_limits(route).await).await;
    with_climbs(with_ways(route).await).await
}

/// The map's orientation while guiding, remembered in `<data dir>/rusty_map/orientation.json`.
#[derive(serde::Serialize, serde::Deserialize)]
struct Orientation {
    direction_up: bool,
}

impl Orientation {
    fn path() -> Option<std::path::PathBuf> {
        dirs::data_dir().map(|dir| dir.join("rusty_map").join("orientation.json"))
    }

    /// As last chosen; direction up when never chosen.
    fn load_direction_up() -> bool {
        Self::path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .is_none_or(|saved| saved.direction_up)
    }

    fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(self)
            && let Err(err) = std::fs::write(&path, text)
        {
            log::warn!("[navigation] couldn't save the orientation: {err}");
        }
    }
}

/// Fetches what each route sent (a trip just started) is followed with (see [`enrich`]), and
/// puts it on the trip's route if it's still that one.
async fn limits_task(
    mut requests: mpsc::UnboundedReceiver<Rc<Route>>,
    mut session: State<Option<Session>>,
    reckoning: Rc<RefCell<Option<Reckoning>>>,
) {
    while let Some(route) = requests.recv().await {
        if route.profile == Profile::Walk {
            continue;
        }
        let with_limits = enrich((*route).clone()).await;
        if with_limits.speed_limits.len() == route.speed_limits.len()
            && with_limits.danger_zones.len() == route.danger_zones.len()
            && with_limits.ways.len() == route.ways.len()
            && with_limits.climbs.len() == route.climbs.len()
        {
            continue;
        }
        let mut current = session.write();
        if let Some(trip) = current
            .as_mut()
            .filter(|trip| Rc::ptr_eq(&trip.route, &route))
        {
            trip.route = Rc::new(with_limits);
            // The same route: carrying on along it goes on.
            if let Some(reckoning) = reckoning
                .borrow_mut()
                .as_mut()
                .filter(|reckoning| Rc::ptr_eq(&reckoning.route, &route))
            {
                reckoning.route = trip.route.clone();
            }
        }
    }
}

/// Where `stop` goes among `stops` on the way from `from` to `to` (all `(lat, lon)`), by its
/// index: in the gap it lengthens least as the crow flies (the cheapest insertion). A station
/// just past the next stop goes after it, not before it with the trip doubling back.
fn cheapest_slot(from: (f64, f64), stops: &[Endpoint], to: (f64, f64), stop: &Endpoint) -> usize {
    // `geo` takes `(lon, lat)`.
    let places: Vec<(f64, f64)> = std::iter::once((from.1, from.0))
        .chain(stops.iter().map(|stop| (stop.lon, stop.lat)))
        .chain(std::iter::once((to.1, to.0)))
        .collect();
    let new = (stop.lon, stop.lat);
    places
        .windows(2)
        .map(|gap| {
            geo::distance_m(gap[0], new) + geo::distance_m(new, gap[1])
                - geo::distance_m(gap[0], gap[1])
        })
        .enumerate()
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .map_or(0, |(slot, _)| slot)
}

/// The layer of the guided trip's stop pins and its destination's (see [`draw_stops`]).
pub const STOPS_LAYER: u64 = 0x7374_6f70; // "stop"
/// The planner's own layer marking its start, stops and destination
/// (`transit::controller::ENDPOINTS_LAYER`): hidden while guiding, as it doesn't follow the stops
/// reordered, dropped or reached on the way — [`STOPS_LAYER`] does.
const PLANNER_ENDPOINTS_LAYER: u64 = 0x7472_6970; // "trip"
/// The pins' size, screen pixels.
const STOP_PIN: f32 = 30.0;
/// The stops' and the destination's colours, as the planner marks them
/// (`transit::controller::STOP_COLOR`, `END_COLOR`).
const STOP_COLOR: Color = Color::from_rgb(242, 153, 0);
const END_COLOR: Color = Color::from_rgb(217, 48, 37);

/// Shows or hides the map layer `id`, if it's there.
fn set_layer_visible(map: &mut MapController, id: u64, visible: bool) {
    let layer = map
        .layers
        .peek()
        .iter()
        .find(|layer| layer.id == id && layer.visible != visible)
        .map(|layer| (**layer).clone());
    if let Some(mut layer) = layer {
        layer.visible = visible;
        map.set_layer(layer);
    }
}

/// Pins the trip's stops ahead on the map, numbered 1, 2, … in the order they come (as the list
/// of stops has them), and its destination. With a stop on `offer`, the stops after where it
/// would go count it in: its own pin carries its number (see `ui::StopOfferCard`).
fn draw_stops(map: &mut MapController, trip: &Session, offer: Option<&StopOffer>) {
    set_layer_visible(map, PLANNER_ENDPOINTS_LAYER, false);
    let offered = offer.filter(|offer| !offer.destination).map(|offer| offer.slot);
    let mut items: Vec<MapItem> = trip
        .stops
        .iter()
        .enumerate()
        .map(|(index, stop)| {
            let shift = usize::from(offered.is_some_and(|slot| index >= slot));
            let number = (index + 1 + shift).min(usize::from(u16::MAX)) as u16;
            MapItem::icon_lonlat(
                index as u64 + 1,
                stop.lon,
                stop.lat,
                IconGlyph::Number(number),
                0.0,
                STOP_COLOR,
                STOP_PIN,
            )
        })
        .collect();
    items.insert(
        0,
        MapItem::icon_lonlat(
            0,
            trip.destination.lon,
            trip.destination.lat,
            IconGlyph::Dot,
            0.0,
            END_COLOR,
            STOP_PIN,
        ),
    );
    // Removed first, so it's added last: over any layer drawn since (a detour on offer).
    map.remove_layer(STOPS_LAYER);
    map.set_layer(MapLayer::new(STOPS_LAYER, items));
}

/// Draws what's left of `route` from `along` metres on, and an arrow through the turn of
/// instruction `next` (its index in the route's maneuvers) — none for setting off or arriving.
/// `joining` (`(lon, lat)`): the traveller on the way to the route's start, a dotted line to it,
/// as the walks of a bike-share trip.
fn draw_remaining(
    map: &mut MapController,
    route: &Route,
    along: f64,
    next: Option<usize>,
    joining: Option<(f64, f64)>,
) {
    let total = *route.along.last().unwrap_or(&0.0);
    let mut paths = route_paths(route, along, 6.0);
    if let (Some(here), Some(&start)) = (joining, route.points.first()) {
        paths.push(OverlayPath::from_lonlat(&[here, start], ROUTE_COLOR, 6.0, true));
    }
    // Speed camera danger zones still ahead, over the route (never the cameras' own points).
    for zone in route.danger_zones.iter().filter(|zone| zone.end_m > along) {
        let from = zone.start_m.max(along);
        if zone.end_m - from > 1.0 {
            paths.push(OverlayPath::from_lonlat(
                &stretch(route, from, zone.end_m),
                DANGER_ZONE_COLOR,
                6.0,
                false,
            ));
        }
    }
    if let Some(maneuver) = next.and_then(|index| route.maneuvers.get(index))
        && !matches!(maneuver.kind, ManeuverKind::Depart | ManeuverKind::Arrive)
    {
        let at = route.along_at(maneuver);
        let (before, after) = arrow_span(route.profile);
        let from = (at - before).max(along);
        // A roundabout's arrow goes the whole way round, out of its exit.
        let to = (route.done_at(maneuver) + after).min(total);
        if to - from > 1.0 {
            paths.push(
                OverlayPath::from_lonlat(&stretch(route, from, to), ARROW_CASING, 7.0, false)
                    .as_arrow(),
            );
        }
    }
    map.set_route_overlay(Some(RouteOverlay {
        paths,
        stops: Vec::new(),
    }));
}

/// How a trip went, from its fixes: shown on arrival.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TripLog {
    /// The first fix's time.
    pub started_at: Option<f64>,
    /// The latest counted fix: its time, where it was `(lon, lat)`, and metres along the route
    /// when on it.
    last: Option<(f64, (f64, f64), Option<f64>)>,
    pub distance_m: f64,
    /// Time spent moving (not at lights or a café), seconds.
    pub moving_s: f64,
}

/// Further than this from the route's start before ever being on it, the traveller is off
/// route (somewhere else altogether), not on the way to it: re-routed from where they are.
const JOIN_MAX_M: f64 = 1_000.0;

/// Fixes closer than this are the same place (the GPS wanders a few metres standing still).
const LOG_JITTER_M: f64 = 3.0;
/// Further along the route than this since the last fix is a new route (a re-route starts
/// again from 0) or a wild fix, not progress.
const LOG_MAX_STEP_M: f64 = 200.0;

impl TripLog {
    /// A fix at `place` (`(lon, lat)`), `along` metres along the route when on it. On the
    /// route, the distance is progress along it: fix to fix, the GPS's sideways wander would
    /// add a third to a ride.
    fn add(
        &mut self,
        place: (f64, f64),
        along: Option<f64>,
        now: f64,
        speed_mps: Option<f64>,
        profile: Profile,
    ) {
        self.started_at.get_or_insert(now);
        let Some((then, last_place, last_along)) = self.last else {
            self.last = Some((now, place, along));
            return;
        };
        let progress = along
            .zip(last_along)
            .map(|(along, last)| along - last)
            .filter(|step| (0.0..LOG_MAX_STEP_M).contains(step));
        let step = progress.unwrap_or_else(|| geo::distance_m(last_place, place));
        if step < LOG_JITTER_M {
            // Not moved: the last place stays, so slow progress still adds up.
            if moving(profile, speed_mps) {
                self.moving_s += now - then;
            }
            self.last = Some((now, last_place, last_along.or(along)));
            return;
        }
        if step < LOG_MAX_STEP_M {
            self.distance_m += step;
            if moving(profile, speed_mps) || step / (now - then).max(0.1) > 0.8 {
                self.moving_s += now - then;
            }
        }
        self.last = Some((now, place, along));
    }

    /// Average speed while moving, m/s.
    pub fn moving_speed(&self) -> Option<f64> {
        (self.moving_s >= 30.0).then(|| self.distance_m / self.moving_s)
    }
}

/// The colour a [`Way`] is drawn and listed in: greens for cycle paths and lanes, the route's
/// own blue for quiet roads, brown for unpaved, red for busy roads.
pub fn way_color(way: Way) -> Color {
    match way {
        Way::CyclePath => Color::from_rgb(22, 140, 72),
        Way::CycleLane => Color::from_rgb(110, 190, 70),
        Way::Quiet => ROUTE_COLOR,
        Way::Unpaved => Color::from_rgb(150, 100, 50),
        Way::Busy => Color::from_rgb(220, 50, 40),
    }
}

/// `route` from `along` metres on, as drawn: the route's blue, its stretches of [`Way`] over it
/// (a ride's), and for bike-share, the walks to and from the bike dotted instead.
pub(super) fn route_paths(route: &Route, along: f64, width: f32) -> Vec<OverlayPath> {
    let total = *route.along.last().unwrap_or(&0.0);
    let Some(rental) = &route.rental else {
        let mut paths =
            vec![OverlayPath::from_lonlat(&stretch(route, along, total), ROUTE_COLOR, width, false)];
        paths.extend(way_paths(route, along, width));
        return paths;
    };
    [
        (along, rental.pickup_m, true),
        (along.max(rental.pickup_m), rental.dropoff_m, false),
        (along.max(rental.dropoff_m), total, true),
    ]
    .into_iter()
    .filter(|(from, to, _)| to - from > 1.0)
    .map(|(from, to, walk)| {
        OverlayPath::from_lonlat(&stretch(route, from, to), ROUTE_COLOR, width, walk)
    })
    .collect()
}

/// `route` from `along` metres on, as one path per stretch of [`Way`] other than quiet roads
/// (those are the route's blue, drawn under them). None when its ways aren't known.
pub(super) fn way_paths(route: &Route, along: f64, width: f32) -> Vec<OverlayPath> {
    let total = *route.along.last().unwrap_or(&0.0);
    route
        .ways
        .iter()
        .enumerate()
        .filter(|(_, (_, way))| *way != Way::Quiet)
        .filter_map(|(index, (start, way))| {
            let end = route.ways.get(index + 1).map_or(total, |(next, _)| *next).min(total);
            let from = start.max(along);
            (end - from > 1.0).then(|| {
                OverlayPath::from_lonlat(&stretch(route, from, end), way_color(*way), width, false)
            })
        })
        .collect()
}

/// Speed camera danger zones over the route: amber.
pub const DANGER_ZONE_COLOR: Color = Color::from_rgb(245, 166, 35);

/// The turn arrow's outline: a deeper blue than the route under it.
const ARROW_CASING: Color = Color::from_rgb(13, 71, 161);
