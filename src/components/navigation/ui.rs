//! On screen: the Walk and Drive tabs' route preview with its Start button ([`RoutePreview`]),
//! and, while a trip is guided, the instruction banner ([`NavigationBanner`]), the bottom bar
//! ([`NavigationBar`]), the speed and its limit ([`SpeedPanel`]) and the re-centre chip
//! ([`RecenterChip`]).

use crate::components::theme;
use std::{
    hash::{Hash, Hasher},
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

use freya::{icons::lucide, prelude::*};
use map_component::{IconGlyph, MapItem, MapLayer, OverlayPath, RouteOverlay};
use torin::{content::Content, position::Position, prelude::Direction};

use crate::{
    components::transit::{
        Endpoint, SOURCES_URL, clock_time, duration_text, show_on_map, status_line,
    },
    location::{self, Reading},
    mobile::{Haptic, TOUCH, haptic, is_back, tap_padding, text_size, use_screen},
};

use super::{
    NavigationController, ROUTE_COLOR,
    along::{
        AlongKind, AlongPlace, Fuel, add_delays, add_fuel_brands, chargers_along, fuel_along,
        parking_near, search_places,
    },
    geo::point_at,
    maneuvers::{
        Lane, LaneDirection, ManeuverKind, distance_text, instruction_text, lane_icon,
        icon_for, maneuver_icon,
    },
    profile_view::ElevationProfile,
    route::{
        IGN_SOURCE_URL, Profile, Route, RouteOptions, RouteSource, VALHALLA_SOURCE_URL, Waypoints,
        fetch_routes,
    },
};

const BANNER: Color = Color::from_rgb(24, 128, 56);
const BANNER_OFF: Color = Color::from_rgb(95, 99, 104);
/// At night: deeper, not to glare.
const BANNER_NIGHT: Color = Color::from_rgb(14, 77, 34);
const BANNER_OFF_NIGHT: Color = Color::from_rgb(55, 58, 62);
/// The bottom bar at night.
const BAR_NIGHT: Color = Color::from_rgb(32, 33, 36);
/// The bottom bar's round buttons' size.
const BAR_BUTTON: f32 = 52.0;
/// The time left, as other apps colour it.
const ARRIVAL_GREEN: Color = Color::from_rgb(24, 128, 56);
/// Ending the trip.
const END_RED: Color = Color::from_rgb(211, 47, 47);
const LINK: Color = Color::from_rgb(26, 115, 232);

fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn icon(svg: bytes::Bytes, color: Color, size: f32) -> SvgViewer {
    SvgViewer::new(svg)
        .width(Size::px(size))
        .height(Size::px(size))
        .color(color)
}

// ─── Route preview (Directions, Walk and Drive tabs) ─────────────────────────

#[derive(Clone, PartialEq)]
enum Load {
    Loading,
    /// The best route, then any alternatives (driving).
    Ready(Vec<Route>),
    Failed,
}

/// The `profile` route from `from` to `to`, keeping off what `options` says (driving): on the
/// map, its time and length, its instructions, Start. Driving, up to two alternatives as well,
/// one tap away.
#[derive(PartialEq)]
pub struct RoutePreview {
    pub from: Endpoint,
    pub to: Endpoint,
    /// Stops on the way, in order.
    pub stops: Vec<Endpoint>,
    pub profile: Profile,
    pub options: RouteOptions,
}

impl Component for RoutePreview {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let scroll = use_consume::<SheetScroll>();
        let mut nav = use_consume::<NavigationController>();
        let state = use_state(|| Load::Loading);
        let mut selected = use_state(|| 0usize);

        let (profile, options) = (self.profile, self.options);
        use_hook({
            let (from, to) = (self.from.clone(), self.to.clone());
            let stops: Vec<(String, (f64, f64))> = self
                .stops
                .iter()
                .map(|stop| (stop.name.clone(), (stop.lat, stop.lon)))
                .collect();
            let mut state = state;
            let mut map = nav.map.clone();
            move || {
                spawn(async move {
                    // Valhalla's: driving and cycling.
                    let alternatives = profile != Profile::Walk;
                    let waypoints =
                        Waypoints::new((from.lat, from.lon), &stops, (to.lat, to.lon));
                    match fetch_routes(profile, waypoints, options, alternatives).await
                    {
                        Ok(routes) => {
                            show_on_map(&mut map, preview_overlay(&routes, 0));
                            state.set(Load::Ready(routes));
                        }
                        Err(err) => {
                            log::warn!("[navigation] {profile:?} route failed: {err:?}");
                            state.set(Load::Failed);
                        }
                    }
                    map.platform.request_redraw();
                });
            }
        });

        let chosen = *selected.read();
        let body: Vec<Element> = match &*state.read() {
            Load::Loading => vec![status_line(
                CircularLoader::new().size(16.0).into_element(),
                match profile {
                    Profile::Walk => "Finding a walking route…",
                    Profile::Bike => "Finding a cycling route…",
                    Profile::Car => "Finding a driving route…",
                },
            )],
            Load::Failed => vec![status_line(
                icon(lucide::circle_alert(), theme::text_faint(), 16.0).into_element(),
                match profile {
                    Profile::Walk => "Couldn't find a walking route",
                    Profile::Bike => "Couldn't find a cycling route",
                    Profile::Car => "Couldn't find a driving route",
                },
            )],
            Load::Ready(routes) => {
                let chosen = chosen.min(routes.len() - 1);
                let route = &routes[chosen];
                let mut body = Vec::new();
                if routes.len() > 1 {
                    let fastest = routes
                        .iter()
                        .map(|route| route.duration_s)
                        .fold(f64::INFINITY, f64::min);
                    let mut map = nav.map.clone();
                    let all = routes.clone();
                    body.push(alternatives_row(routes, chosen, fastest, move |index| {
                        haptic(Haptic::Select);
                        selected.set(index);
                        show_on_map(&mut map, preview_overlay(&all, index));
                    }));
                }
                body.push(summary(route));
                body.push({
                    let route = route.clone();
                    let destination = self.to.clone();
                    let stops = self.stops.clone();
                    // The one thing this sheet is for: the app's strong blue, a thumb tall.
                    rect()
                        .width(Size::fill())
                        .height(Size::px(if TOUCH { 52.0 } else { 40.0 }))
                        .corner_radius(26.0f32)
                        .background(START_BLUE)
                        .shadow((0.0f32, 2.0f32, 6.0f32, 0.0f32, Color::from_argb(60, 0, 0, 0)))
                        .horizontal()
                        .main_align(Alignment::Center)
                        .cross_align(Alignment::Center)
                        .spacing(8.0)
                        .margin((0.0f32, 0.0f32, 8.0f32, 0.0f32))
                        .cursor(CursorIcon::Pointer)
                        .on_press(move |_: Event<PressEventData>| {
                            haptic(Haptic::Press);
                            nav.start(route.clone(), destination.clone(), stops.clone(), options)
                        })
                        .child(icon(lucide::navigation(), Color::WHITE, 18.0))
                        .child(
                            label()
                                .text("Start")
                                .font_size(text_size(16.0))
                                .font_weight(FontWeight::BOLD)
                                .color(Color::WHITE),
                        )
                        .into_element()
                });
                // Climbs matter on foot and in the saddle; a car doesn't mind them.
                if profile != Profile::Car {
                    body.push(
                        ElevationProfile {
                            points: Rc::new(route.points.clone()),
                            length_m: route.distance_m,
                        }
                        .into_element(),
                    );
                }
                body.extend(route.maneuvers.iter().map(|maneuver| {
                    step_row(
                        icon_for(maneuver),
                        &instruction_text(maneuver, &self.to.name),
                        &maneuver.roads,
                        maneuver.towards.as_deref(),
                        maneuver.distance_m,
                    )
                }));
                body
            }
        };

        let source = match &*state.read() {
            Load::Ready(routes) => routes.get(chosen).or(routes.first()).map(|route| route.source),
            _ => None,
        };
        scroll
            .track(ScrollView::new())
            .height(Size::fill())
            .direction(Direction::vertical())
            .margin((12.0f32, 0.0f32, 0.0f32, 0.0f32))
            .child(scroll.marker())
            .children(body)
            .child({
                // The router that answered, credited.
                let (text, url) = match (source, profile) {
                    (Some(RouteSource::Ign), Profile::Walk) => {
                        ("Route: IGN Géoplateforme · elevation: IGN", IGN_SOURCE_URL)
                    }
                    (Some(RouteSource::Ign), Profile::Car) => {
                        ("Route: IGN Géoplateforme", IGN_SOURCE_URL)
                    }
                    (Some(RouteSource::Valhalla), Profile::Bike) => (
                        "Route: Valhalla (FOSSGIS) · © OpenStreetMap contributors · elevation: IGN",
                        VALHALLA_SOURCE_URL,
                    ),
                    (Some(RouteSource::Valhalla), _) => (
                        "Route: Valhalla (FOSSGIS) · © OpenStreetMap contributors",
                        VALHALLA_SOURCE_URL,
                    ),
                    (_, Profile::Walk | Profile::Bike) => (
                        "Route: Transitous · data sources · elevation: IGN",
                        SOURCES_URL,
                    ),
                    (_, Profile::Car) => ("Route: Transitous · data sources", SOURCES_URL),
                };
                rect()
                    .cursor(CursorIcon::Pointer)
                    .margin((8.0f32, 0.0f32, 16.0f32, 0.0f32))
                    .on_press(move |_: Event<PressEventData>| crate::mobile::open_url(url))
                    .child(label().text(text).font_size(text_size(11.0)).color(LINK))
            })
    }

    fn render_key(&self) -> DiffKey {
        let mut hasher = std::hash::DefaultHasher::new();
        for endpoint in [&self.from, &self.to].into_iter().chain(&self.stops) {
            endpoint.name.hash(&mut hasher);
            ((endpoint.lat * 1e6) as i64).hash(&mut hasher);
            ((endpoint.lon * 1e6) as i64).hash(&mut hasher);
        }
        self.profile.hash(&mut hasher);
        self.options.hash(&mut hasher);
        DiffKey::U64(hasher.finish())
    }
}

/// The road a route mostly takes, to tell alternatives apart: the one its longest stretch
/// is on.
fn main_road(route: &Route) -> Option<&str> {
    route
        .maneuvers
        .iter()
        .filter(|maneuver| maneuver.street.is_some())
        .max_by(|a, b| a.distance_m.total_cmp(&b.distance_m))
        .and_then(|maneuver| maneuver.street.as_deref())
}

/// The routes side by side, the `chosen` one outlined: time (and how much slower than the
/// `fastest`), length, and the road it mostly takes. `on_pick` gets the tapped one's index.
fn alternatives_row(
    routes: &[Route],
    chosen: usize,
    fastest: f64,
    on_pick: impl FnMut(usize) + Clone + 'static,
) -> Element {
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        .spacing(8.0)
        .margin((0.0f32, 0.0f32, 12.0f32, 0.0f32))
        .children(routes.iter().enumerate().map(|(index, route)| {
            let is_chosen = index == chosen;
            let slower = ((route.duration_s - fastest) / 60.0).round() as i64;
            let mut on_pick = on_pick.clone();
            rect()
                .width(Size::flex(1.0))
                .vertical()
                .spacing(2.0)
                .padding((tap_padding(6.0), 10.0))
                .corner_radius(12.0f32)
                .background(if is_chosen { theme::accent_tint() } else { theme::surface() })
                .border(
                    Border::new()
                        .fill(if is_chosen { ROUTE_COLOR } else { theme::divider() })
                        .width(if is_chosen { 2.0 } else { 1.0 })
                        .alignment(BorderAlignment::Inner),
                )
                .cursor(CursorIcon::Pointer)
                .on_press(move |_: Event<PressEventData>| on_pick(index))
                .child(
                    label()
                        .text(duration_text(route.duration_s as i64))
                        .font_size(text_size(15.0))
                        .font_weight(FontWeight::BOLD)
                        .color(if is_chosen { ROUTE_COLOR } else { theme::text() }),
                )
                .child(
                    label()
                        .text(if route.duration_s <= fastest {
                            format!("Fastest · {}", distance_text(route.distance_m))
                        } else if slower >= 1 {
                            format!("+{slower} min · {}", distance_text(route.distance_m))
                        } else {
                            format!("+<1 min · {}", distance_text(route.distance_m))
                        })
                        .font_size(text_size(11.0))
                        .color(theme::text_muted())
                        .max_lines(1)
                        .text_overflow(TextOverflow::Ellipsis),
                )
                .maybe_child(main_road(route).map(|road| {
                    label()
                        .text(format!("via {road}"))
                        .font_size(text_size(11.0))
                        .color(theme::text_faint())
                        .max_lines(1)
                        .text_overflow(TextOverflow::Ellipsis)
                        .into_element()
                }))
                .into_element()
        }))
        .into_element()
}

/// The `chosen` route over the others, which show grey behind it.
fn preview_overlay(routes: &[Route], chosen: usize) -> RouteOverlay {
    let mut paths: Vec<OverlayPath> = routes
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != chosen)
        .map(|(_, route)| OverlayPath::from_lonlat(&route.points, ALTERNATIVE_COLOR, 5.0, false))
        .collect();
    if let Some(route) = routes.get(chosen) {
        paths.push(OverlayPath::from_lonlat(&route.points, ROUTE_COLOR, 5.0, false));
    }
    RouteOverlay {
        paths,
        stops: Vec::new(),
    }
}

/// Routes not chosen, on the map.
const ALTERNATIVE_COLOR: Color = Color::from_rgb(150, 160, 175);

/// "38 min · 3.8 km · arrive 14:32".
fn summary(route: &Route) -> Element {
    let arrive = now_s() as i64 + route.duration_s as i64;
    rect()
        .horizontal()
        .cross_align(Alignment::Center)
        .spacing(8.0)
        .margin((4.0f32, 2.0f32, 12.0f32, 2.0f32))
        .child(icon(
            match route.profile {
                Profile::Walk => lucide::footprints(),
                Profile::Bike => lucide::bike(),
                Profile::Car => lucide::car(),
            },
            theme::text_muted(),
            18.0,
        ))
        .child(
            label()
                .text(duration_text(route.duration_s as i64))
                .font_size(text_size(16.0))
                .font_weight(FontWeight::BOLD)
                .color(theme::text()),
        )
        .child(
            label()
                .text(format!(
                    "· {} · arrive {}",
                    distance_text(route.distance_m),
                    clock_time(arrive)
                ))
                .font_size(text_size(13.0))
                .color(theme::text_muted()),
        )
        .into_element()
}

/// One instruction in the preview list, with what the signposts there say under it.
fn step_row(
    svg: bytes::Bytes,
    text: &str,
    roads: &[String],
    towards: Option<&str>,
    distance_m: f64,
) -> Element {
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        .cross_align(Alignment::Center)
        .spacing(12.0)
        .padding((tap_padding(9.0), 2.0))
        // A line between rows, not a box round each.
        .border(
            Border::new()
                .fill(theme::divider())
                .width(BorderWidth {
                    top: 0.0,
                    right: 0.0,
                    bottom: 1.0,
                    left: 0.0,
                })
                .alignment(BorderAlignment::Inner),
        )
        .child(icon(svg, theme::text_muted(), 20.0))
        .child(
            rect()
                .vertical()
                .width(Size::flex(1.0))
                .spacing(3.0)
                .child(
                    label()
                        .text(text.to_string())
                        .font_size(text_size(14.0))
                        .color(theme::text()),
                )
                // The road numbers, as plates like the signs'.
                .maybe_child((!roads.is_empty()).then(|| {
                    rect()
                        .horizontal()
                        .spacing(4.0)
                        .children(roads.iter().take(3).map(|road| road_plate(road)))
                        .into_element()
                }))
                .maybe_child(towards.map(|towards| {
                    label()
                        .text(format!("Towards {towards}"))
                        .font_size(text_size(11.0))
                        .color(theme::text_muted())
                        .max_lines(1)
                        .text_overflow(TextOverflow::Ellipsis)
                        .into_element()
                })),
        )
        .maybe_child((distance_m >= 1.0).then(|| {
            label()
                .text(distance_text(distance_m))
                .font_size(text_size(12.0))
                .color(theme::text_faint())
                .into_element()
        }))
        .into_element()
}

// ─── While guiding ───────────────────────────────────────────────────────────

// Three siblings rendered straight into `HomePage` (banner, bottom bar, re-centre chip), not
// one component wrapping them: a wrapping element would sit in the page's flow under the
// full-height map, taking the absolutely positioned parts off-screen.

/// Follows the location readings while a walk is guided (see `NavigationController::on_fix`),
/// and shows the next instruction across the top. Nothing while no walk is guided.
#[derive(PartialEq)]
pub struct NavigationBanner {}

impl Component for NavigationBanner {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        // Hooks before the early return: their count must not change between renders.
        let screen = use_screen();
        let nav = use_consume::<NavigationController>();
        let reading = location::use_reading();
        use_side_effect({
            let mut nav = nav.clone();
            move || {
                if let Reading::Fix(fix) = *reading.read() {
                    let insets = screen.insets;
                    nav.on_fix(fix, now_s(), insets);
                }
            }
        });
        let heading = location::use_heading();
        use_side_effect({
            let mut nav = nav.clone();
            move || {
                if let Some(heading) = *heading.read() {
                    nav.on_heading(heading);
                }
            }
        });

        let session = nav.session.read().clone();
        let Some(walk) = session else {
            return rect().into_element();
        };

        // The next instruction, how far it is, which lanes lead there, what the signs say, and
        // the one after when it follows close behind.
        let (svg, text, distance, lanes, towards, then, roads) = if walk.arrived {
            (
                maneuver_icon(ManeuverKind::Arrive),
                format!("You've arrived at {}", walk.destination.name),
                None,
                Vec::new(),
                None,
                None,
                Vec::new(),
            )
        } else {
            let index = walk.update.map_or(0, |update| update.maneuver);
            let maneuver = &walk.route.maneuvers[index.min(walk.route.maneuvers.len() - 1)];
            let distance = walk
                .update
                .map_or(maneuver.distance_m, |update| update.to_next_m);
            // Only once near, and only when some lanes are wrong ones: all-valid lanes say
            // nothing.
            let lanes = if distance <= LANES_SHOWN_WITHIN_M
                && maneuver.lanes.iter().any(|lane| !lane.valid)
            {
                maneuver.lanes.clone()
            } else {
                Vec::new()
            };
            let then = walk
                .route
                .maneuvers
                .get(index + 1)
                .filter(|_| maneuver.distance_m <= then_within(walk.route.profile))
                .map(|next| (icon_for(next), instruction_text(next, &walk.destination.name)));
            (
                icon_for(maneuver),
                instruction_text(maneuver, &walk.destination.name),
                Some(distance),
                lanes,
                maneuver.towards.clone(),
                then,
                maneuver.roads.clone(),
            )
        };
        let (banner_color, banner_off) = if walk.night {
            (BANNER_NIGHT, BANNER_OFF_NIGHT)
        } else {
            (BANNER, BANNER_OFF)
        };
        let off_route = walk
            .update
            .is_some_and(|update| update.status == super::session::Status::OffRoute);
        let (subtitle, background) = if walk.rerouting {
            (Some("Rerouting…"), banner_off)
        } else if off_route {
            (Some("Off route"), banner_off)
        } else if walk.update.is_none() && !walk.arrived {
            (Some("Waiting for your location…"), banner_color)
        } else if walk.gps_lost && !walk.arrived {
            (Some("No GPS signal: estimating your position"), banner_color)
        } else if !walk.arrived
            && walk
                .compass
                .is_some_and(|accuracy| accuracy <= location::HeadingAccuracy::Low)
        {
            (
                Some("Compass inaccurate: wave the phone in a figure 8 to calibrate it"),
                banner_color,
            )
        } else {
            (None, banner_color)
        };

        let main = rect()
            .width(Size::fill())
            .padding((12.0 + screen.insets.top, 16.0, 14.0, 16.0))
            .horizontal()
            .content(Content::flex())
            .cross_align(Alignment::Center)
            .spacing(14.0)
            .child(icon(svg, Color::WHITE, 36.0))
            .child(
                rect()
                    .vertical()
                    .width(Size::flex(1.0))
                    .spacing(2.0)
                    .maybe_child(distance.map(|metres| {
                        label()
                            .text(distance_text(metres))
                            .font_size(text_size(22.0))
                            .font_weight(FontWeight::BOLD)
                            .color(Color::WHITE)
                            .into_element()
                    }))
                    .child(
                        label()
                            .text(text)
                            .font_size(text_size(16.0))
                            .color(Color::WHITE)
                            .max_lines(2)
                            .text_overflow(TextOverflow::Ellipsis),
                    )
                    // The road numbers it leads onto, as on the signs, then where the signs
                    // point.
                    .maybe_child((!roads.is_empty() || towards.is_some()).then(|| {
                        rect()
                            .horizontal()
                            .cross_align(Alignment::Center)
                            .spacing(6.0)
                            .children(roads.iter().take(2).map(|road| road_plate(road)))
                            .maybe_child(towards.map(|towards| signpost_plate(&towards)))
                            .into_element()
                    }))
                    .maybe_child(subtitle.map(|subtitle| {
                        label()
                            .text(subtitle)
                            .font_size(text_size(12.0))
                            .color(Color::from_argb(220, 255, 255, 255))
                            .into_element()
                    }))
                    .maybe_child((!lanes.is_empty()).then(|| lane_strip(&lanes))),
            );

        let mut turn_list = nav.turn_list;
        rect()
            .position(Position::new_absolute().top(0.).left(0.))
            .width(Size::window_percent(100.))
            .layer(Layer::OverlayLevel(2))
            .corner_radius((0.0f32, 0.0f32, 16.0f32, 16.0f32))
            .overflow(Overflow::Clip)
            .background(background)
            // A tap: every turn still ahead.
            .cursor(CursorIcon::Pointer)
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Press);
                turn_list.toggle();
            })
            .shadow((
                0.0f32,
                2.0f32,
                10.0f32,
                0.0f32,
                Color::from_argb(70, 0, 0, 0),
            ))
            .vertical()
            .child(main)
            .maybe_child(then.map(|(svg, text)| {
                // A darker strip under the banner: the turn right after this one.
                rect()
                    .width(Size::fill())
                    .padding((8.0f32, 16.0f32, 10.0f32, 16.0f32))
                    .background(Color::from_argb(50, 0, 0, 0))
                    .horizontal()
                    .content(Content::flex())
                    .cross_align(Alignment::Center)
                    .spacing(8.0)
                    .child(
                        label()
                            .text("Then")
                            .font_size(text_size(13.0))
                            .font_weight(FontWeight::BOLD)
                            .color(Color::WHITE),
                    )
                    .child(icon(svg, Color::WHITE, 20.0))
                    .child(
                        label()
                            .text(text)
                            .width(Size::flex(1.0))
                            .font_size(text_size(13.0))
                            .color(Color::from_argb(230, 255, 255, 255))
                            .max_lines(1)
                            .text_overflow(TextOverflow::Ellipsis),
                    )
                    .into_element()
            }))
            .into_element()
    }
}

/// The turn after the next one shows under the banner when it's this close behind it.
fn then_within(profile: Profile) -> f64 {
    match profile {
        Profile::Walk => 40.0,
        Profile::Bike => 80.0,
        Profile::Car => 200.0,
    }
}

/// What the signposts say, as a plate like theirs: blue for a motorway's, white otherwise.
fn signpost_plate(towards: &str) -> Element {
    let motorway = towards.starts_with('A') && towards[1..].starts_with(|c: char| c.is_ascii_digit());
    let (background, foreground) = if motorway {
        (MOTORWAY_SIGN, Color::WHITE)
    } else {
        (Color::WHITE, SIGN_TEXT)
    };
    rect()
        .margin((4.0f32, 0.0f32, 2.0f32, 0.0f32))
        .padding((3.0f32, 8.0f32))
        .corner_radius(6.0f32)
        .background(background)
        // A white plate stays a plate on a white page.
        .border(
            Border::new()
                .fill(Color::from_argb(if motorway { 0 } else { 70 }, 0, 0, 0))
                .width(1.0)
                .alignment(BorderAlignment::Inner),
        )
        .child(
            label()
                .text(towards.to_string())
                .font_size(text_size(13.0))
                .font_weight(FontWeight::BOLD)
                .color(foreground)
                .max_lines(1)
                .text_overflow(TextOverflow::Ellipsis),
        )
        .into_element()
}

/// The black on road signs (they stay white, night or day, as on the road).
const SIGN_TEXT: Color = Color::from_rgb(32, 33, 36);
/// A road number as French signs show it: red for motorways (A) and national roads (N),
/// yellow for departmental ones (D), green for European routes (E), blue for metropolitan
/// ones (M), white otherwise.
fn road_plate(road: &str) -> Element {
    let (background, foreground) = match road.chars().next() {
        Some('A') | Some('N') => (Color::from_rgb(200, 32, 38), Color::WHITE),
        Some('D') => (Color::from_rgb(250, 204, 21), SIGN_TEXT),
        Some('E') => (Color::from_rgb(0, 128, 72), Color::WHITE),
        Some('M') => (Color::from_rgb(0, 120, 190), Color::WHITE),
        _ => (Color::WHITE, SIGN_TEXT),
    };
    rect()
        .padding((1.0f32, 6.0f32))
        .corner_radius(4.0f32)
        .background(background)
        // A white plate (a communal road's) stays a plate on a white page.
        .border(
            Border::new()
                .fill(Color::from_argb(70, 0, 0, 0))
                .width(1.0)
                .alignment(BorderAlignment::Inner),
        )
        .child(
            label()
                .text(road.to_string())
                .font_size(text_size(11.0))
                .font_weight(FontWeight::BOLD)
                .color(foreground),
        )
        .into_element()
}

/// The Start button's blue: the same day or night, the app's call to action.
const START_BLUE: Color = Color::from_rgb(26, 115, 232);

/// French motorway signs' blue.
const MOTORWAY_SIGN: Color = Color::from_rgb(0, 82, 160);

/// Every turn still ahead, over the map (a tap on the banner opens it; its ✕, or back,
/// closes it): each with how far it is from here, its road numbers and signs, the next one
/// highlighted.
#[derive(PartialEq)]
pub struct TurnList {}

impl Component for TurnList {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let nav = use_consume::<NavigationController>();
        let open = *nav.turn_list.read();
        let session = nav.session.read().clone();
        let (true, Some(trip)) = (open, session) else {
            return rect().into_element();
        };
        let along = trip.update.map_or(0.0, |update| update.along_m);
        let next = trip.update.map_or(0, |update| update.maneuver);
        let remaining_s = trip.update.map_or(trip.route.duration_s, |update| update.remaining_s);
        let remaining_m = trip.update.map_or(trip.route.distance_m, |update| update.remaining_m);
        let mut turn_list = nav.turn_list;
        let rows = trip.route.maneuvers.iter().enumerate().skip(next.max(1)).map(|(index, maneuver)| {
            let ahead = (trip.route.along_at(maneuver) - along).max(0.0);
            let is_next = index == next;
            rect()
                .horizontal()
                .content(Content::flex())
                .width(Size::fill())
                .cross_align(Alignment::Center)
                .spacing(14.0)
                .padding((tap_padding(10.0), 14.0))
                .background(if is_next { theme::accent_tint() } else { Color::TRANSPARENT })
                .border(
                    Border::new()
                        .fill(theme::divider())
                        .width(BorderWidth { top: 0.0, right: 0.0, bottom: 1.0, left: 0.0 })
                        .alignment(BorderAlignment::Inner),
                )
                .child(icon(icon_for(maneuver), if is_next { LINK } else { theme::text() }, 26.0))
                .child(
                    rect()
                        .vertical()
                        .width(Size::flex(1.0))
                        .spacing(3.0)
                        .child(
                            label()
                                .text(instruction_text(maneuver, &trip.destination.name))
                                .font_size(text_size(15.0))
                                .font_weight(if is_next { FontWeight::BOLD } else { FontWeight::NORMAL })
                                .color(theme::text()),
                        )
                        .maybe_child((!maneuver.roads.is_empty() || maneuver.towards.is_some()).then(|| {
                            rect()
                                .horizontal()
                                .cross_align(Alignment::Center)
                                .spacing(6.0)
                                .children(maneuver.roads.iter().take(2).map(|road| road_plate(road)))
                                .maybe_child(maneuver.towards.as_deref().map(signpost_plate))
                                .into_element()
                        })),
                )
                .child(
                    label()
                        .text(distance_text(ahead))
                        .font_size(text_size(14.0))
                        .font_weight(FontWeight::BOLD)
                        .color(if is_next { LINK } else { theme::text_muted() }),
                )
                .into_element()
        });
        rect()
            .position(Position::new_absolute().top(0.).left(0.))
            .width(Size::window_percent(100.))
            .height(Size::window_percent(100.))
            .layer(Layer::OverlayLevel(3))
            .background(theme::surface())
            .vertical()
            // Back is the bottom bar's (see `NavigationBar`): it closes this first.
            .child(
                rect()
                    .width(Size::fill())
                    .horizontal()
                    .content(Content::flex())
                    .cross_align(Alignment::Center)
                    .spacing(12.0)
                    .padding((14.0 + screen.insets.top, 16.0, 14.0, 16.0))
                    .background(theme::surface())
                    .border(
                        Border::new()
                            .fill(theme::divider())
                            .width(BorderWidth { top: 0.0, right: 0.0, bottom: 1.0, left: 0.0 })
                            .alignment(BorderAlignment::Inner),
                    )
                    .child(
                        rect()
                            .vertical()
                            .width(Size::flex(1.0))
                            .child(
                                label()
                                    .text("Directions")
                                    .font_size(text_size(18.0))
                                    .font_weight(FontWeight::BOLD)
                                    .color(theme::text()),
                            )
                            .child(
                                label()
                                    .text(format!(
                                        "{} · {} to {}",
                                        duration_text(remaining_s as i64),
                                        distance_text(remaining_m),
                                        trip.destination.name
                                    ))
                                    .font_size(text_size(13.0))
                                    .color(theme::text_muted())
                                    .max_lines(1)
                                    .text_overflow(TextOverflow::Ellipsis),
                            ),
                    )
                    .child(
                        rect()
                            .padding(tap_padding(8.0))
                            .corner_radius(20.0f32)
                            .background(theme::surface_alt())
                            .cursor(CursorIcon::Pointer)
                            .on_press(move |_: Event<PressEventData>| {
                                haptic(Haptic::Press);
                                turn_list.set(false);
                            })
                            .child(icon(lucide::x(), theme::text_muted(), 20.0)),
                    ),
            )
            .child(
                ScrollView::new()
                    .width(Size::fill())
                    .height(Size::fill())
                    .direction(Direction::vertical())
                    .children(rows)
                    .child(rect().height(Size::px(16.0 + screen.insets.bottom))),
            )
            .into_element()
    }
}

/// The map layer pinning the stop panel's places (see `NavigationController::along_places`).
pub const ALONG_LAYER: u64 = 0x616c_6f6e; // "alon"

/// Room the guidance banner takes at the top, kept clear by panels rising with the keyboard.
const BANNER_CLEARANCE: f32 = 150.0;

/// Lanes are shown this close to the instruction they lead to.
const LANES_SHOWN_WITHIN_M: f64 = 1500.0;

/// The lanes ahead, left to right, as their markings' arrows: the ones to take bright, the
/// others faded.
fn lane_strip(lanes: &[Lane]) -> Element {
    rect()
        .horizontal()
        .spacing(2.0)
        .margin((6.0f32, 0.0f32, 0.0f32, 0.0f32))
        .padding((4.0f32, 6.0f32))
        .corner_radius(8.0f32)
        .background(Color::from_argb(60, 0, 0, 0))
        .children(lanes.iter().map(|lane| {
            let direction = lane
                .taken
                .filter(|_| lane.valid)
                .or_else(|| lane.directions.first().copied())
                .unwrap_or(LaneDirection::Straight);
            let color = if lane.valid {
                Color::WHITE
            } else {
                Color::from_argb(90, 255, 255, 255)
            };
            rect()
                .padding((2.0f32, 4.0f32))
                .child(icon(lane_icon(direction), color, 22.0))
                .into_element()
        }))
        .into_element()
}

/// Time and distance left, and End (Done on arrival); back ends the walk too.
#[derive(PartialEq)]
pub struct NavigationBar {}

impl Component for NavigationBar {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let nav = use_consume::<NavigationController>();
        let session = nav.session.read().clone();
        let Some(walk) = session else {
            return rect().into_element();
        };
        let remaining_m = walk
            .update
            .map_or(walk.route.distance_m, |update| update.remaining_m);
        let remaining_s = walk
            .update
            .map_or(walk.route.duration_s, |update| update.remaining_s);
        // Big enough to read at a glance and hit without looking long: the time left large, the
        // rest under it, round buttons a thumb's width.
        let (headline, detail) = if walk.arrived {
            ("Arrived".to_string(), walk.destination.name.clone())
        } else {
            (
                duration_text(remaining_s as i64),
                format!(
                    "{} · arrive {}",
                    distance_text(remaining_m),
                    clock_time(now_s() as i64 + remaining_s as i64)
                ),
            )
        };
        let (surface, text_color, muted) = if walk.night {
            (BAR_NIGHT, Color::WHITE, Color::from_rgb(170, 174, 180))
        } else {
            (Color::WHITE, theme::text(), theme::text_muted())
        };
        let mut end = nav.clone();
        let mut back = nav.clone();
        let mut overview = nav.clone();
        let insets = screen.insets;
        let round = |svg: bytes::Bytes, background: Color, foreground: Color| {
            rect()
                .width(Size::px(BAR_BUTTON))
                .height(Size::px(BAR_BUTTON))
                .corner_radius(BAR_BUTTON / 2.0)
                .background(background)
                .center()
                .cursor(CursorIcon::Pointer)
                .child(icon(svg, foreground, 24.0))
        };
        let bottom = rect()
            .position(Position::new_absolute().bottom(0.).left(0.))
            .width(Size::window_percent(100.))
            .layer(Layer::OverlayLevel(2))
            .padding((14.0, 16.0, 16.0 + screen.insets.bottom, 20.0))
            .corner_radius((20.0f32, 20.0f32, 0.0f32, 0.0f32))
            .background(surface)
            .shadow((
                0.0f32,
                -2.0f32,
                12.0f32,
                0.0f32,
                Color::from_argb(60, 0, 0, 0),
            ))
            .horizontal()
            .content(Content::flex())
            .cross_align(Alignment::Center)
            .spacing(12.0)
            .on_global_key_down(move |e: Event<KeyboardEventData>| {
                // Back closes the turn list when it's open (one handler, so the two can't race),
                // else ends the trip.
                if is_back(&e.key) && *back.turn_list.peek() {
                    back.turn_list.set(false);
                } else if is_back(&e.key) {
                    back.stop();
                }
            })
            .child(
                rect()
                    .vertical()
                    .width(Size::flex(1.0))
                    .child(
                        label()
                            .text(headline)
                            .font_size(text_size(22.0))
                            .font_weight(FontWeight::BOLD)
                            .color(if walk.arrived { text_color } else { ARRIVAL_GREEN })
                            .max_lines(1),
                    )
                    .child(
                        label()
                            .text(detail)
                            .font_size(text_size(14.0))
                            .color(muted)
                            .max_lines(1)
                            .text_overflow(TextOverflow::Ellipsis),
                    ),
            )
            .maybe_child((!walk.arrived).then(|| {
                // Stops on the way (any place, fuel, chargers): lit while their panel is open.
                let open = nav.panel.read().is_some_and(|kind| kind != AlongKind::Parking);
                let (background, foreground) = match (open, walk.night) {
                    (true, _) => (LINK, Color::WHITE),
                    (false, true) => (Color::from_rgb(60, 64, 67), Color::WHITE),
                    (false, false) => (theme::surface_alt(), theme::text()),
                };
                let mut panel = nav.panel;
                round(lucide::map_pin_plus(), background, foreground)
                    .on_press(move |_: Event<PressEventData>| {
                        haptic(Haptic::Toggle);
                        let next = if open { None } else { Some(AlongKind::Place) };
                        panel.set(next);
                    })
                    .into_element()
            }))
            .maybe_child((!walk.arrived).then(|| {
                // On while the overview shows: lit, and a second tap closes it.
                let showing = walk.overview.is_some();
                let (background, foreground) = match (showing, walk.night) {
                    (true, _) => (LINK, Color::WHITE),
                    (false, true) => (Color::from_rgb(60, 64, 67), Color::WHITE),
                    (false, false) => (theme::surface_alt(), theme::text()),
                };
                round(lucide::route(), background, foreground)
                    .on_press(move |_: Event<PressEventData>| {
                        haptic(Haptic::Toggle);
                        overview.toggle_overview(insets);
                    })
                    .into_element()
            }))
            .child(
                round(
                    if walk.arrived {
                        lucide::check()
                    } else {
                        lucide::x()
                    },
                    if walk.arrived { LINK } else { END_RED },
                    Color::WHITE,
                )
                .on_press(move |_: Event<PressEventData>| {
                    haptic(Haptic::Press);
                    end.stop();
                }),
            );

        bottom.into_element()
    }
}

/// Panned away while guided: a way back to following.
#[derive(PartialEq)]
pub struct RecenterChip {}

impl Component for RecenterChip {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let mut nav = use_consume::<NavigationController>();
        // Not over the stop panel: closing it re-centres anyway.
        let show = nav
            .session
            .read()
            .as_ref()
            .is_some_and(|walk| !walk.following && !walk.arrived)
            && nav.panel.read().is_none();
        if !show {
            return rect().into_element();
        }
        rect()
            .position(
                Position::new_absolute()
                    .bottom(BOTTOM_BAR_CLEARANCE + screen.insets.bottom)
                    .right(12.),
            )
            .layer(Layer::OverlayLevel(2))
            .padding((tap_padding(8.0), 14.0))
            .corner_radius(20.0f32)
            .background(theme::surface())
            .shadow((
                0.0f32,
                1.0f32,
                6.0f32,
                0.0f32,
                Color::from_argb(70, 0, 0, 0),
            ))
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(6.0)
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Press);
                nav.recenter();
            })
            .child(icon(lucide::locate_fixed(), LINK, 16.0))
            .child(
                label()
                    .text("Re-centre")
                    .font_size(text_size(13.0))
                    .color(LINK),
            )
            .into_element()
    }
}

/// Driving and cycling: the current speed, bottom-left over the bottom bar, and driving, the
/// road's speed limit beside it as a sign — the speed in red once it's over.
#[derive(PartialEq)]
pub struct SpeedPanel {}

impl Component for SpeedPanel {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let nav = use_consume::<NavigationController>();
        let session = nav.session.read().clone();
        let Some(trip) = session.filter(|trip| trip.route.profile != Profile::Walk && !trip.arrived)
        else {
            return rect().into_element();
        };
        if nav.panel.read().is_some() {
            return rect().into_element();
        }
        let (kmh, limit, over) = trip.speed_status();
        let (surface, figure, unit) = match (over, trip.night) {
            (true, _) => (OVER_LIMIT, Color::WHITE, Color::WHITE),
            (false, true) => (BAR_NIGHT, Color::WHITE, Color::from_rgb(170, 174, 180)),
            (false, false) => (Color::WHITE, theme::text(), theme::text_muted()),
        };
        // In a speed camera danger zone: how much of it is left (never where the camera is).
        let zone_left = trip.zone.zip(trip.update).and_then(|(index, update)| {
            trip.route
                .danger_zones
                .get(index)
                .map(|zone| (zone.end_m - update.along_m).max(0.0))
        });

        rect()
            .position(
                Position::new_absolute()
                    .bottom(BOTTOM_BAR_CLEARANCE + screen.insets.bottom)
                    .left(12.),
            )
            .layer(Layer::OverlayLevel(2))
            .spacing(8.0)
            .maybe_child(zone_left.map(danger_zone_pill))
            .child(speed_row(kmh, limit, (surface, figure, unit)))
            .into_element()
    }
}

/// "Danger zone", and how far it goes on: a speed camera somewhere ahead in it.
fn danger_zone_pill(left_m: f64) -> Element {
    rect()
        .horizontal()
        .cross_align(Alignment::Center)
        .spacing(6.0)
        .padding((6.0f32, 12.0f32))
        .corner_radius(16.0f32)
        .background(super::DANGER_ZONE_COLOR)
        .shadow((0.0f32, 1.0f32, 6.0f32, 0.0f32, Color::from_argb(70, 0, 0, 0)))
        .child(icon(lucide::triangle_alert(), SIGN_TEXT, 16.0))
        .child(
            label()
                .text(format!("Danger zone · {}", distance_text(left_m)))
                .font_size(text_size(14.0))
                .font_weight(FontWeight::BOLD)
                .color(SIGN_TEXT),
        )
        .into_element()
}

/// The current speed, and the limit sign beside it.
fn speed_row(
    kmh: Option<u32>,
    limit: Option<u16>,
    (surface, figure, unit): (Color, Color, Color),
) -> Element {
    rect()
        .horizontal()
        .cross_align(Alignment::Center)
        .spacing(8.0)
        .child(
            rect()
                .width(Size::px(SPEED_SIZE))
                .height(Size::px(SPEED_SIZE))
                .corner_radius(SPEED_SIZE / 2.0)
                .background(surface)
                .shadow((0.0f32, 1.0f32, 6.0f32, 0.0f32, Color::from_argb(70, 0, 0, 0)))
                .center()
                .child(
                    label()
                        .text(kmh.map_or("–".to_string(), |kmh| kmh.to_string()))
                        .font_size(text_size(20.0))
                        .font_weight(FontWeight::BOLD)
                        .color(figure),
                )
                .child(
                    label()
                        .text("km/h")
                        .font_size(text_size(10.0))
                        .color(unit),
                ),
        )
        .maybe_child(limit.map(|limit| {
            // A French limit sign: red ring, black figure on white.
            rect()
                .width(Size::px(LIMIT_SIZE))
                .height(Size::px(LIMIT_SIZE))
                .corner_radius(LIMIT_SIZE / 2.0)
                .background(Color::WHITE)
                .border(
                    Border::new()
                        .fill(OVER_LIMIT)
                        .width(5.0)
                        .alignment(BorderAlignment::Inner),
                )
                .shadow((0.0f32, 1.0f32, 6.0f32, 0.0f32, Color::from_argb(70, 0, 0, 0)))
                .center()
                .child(
                    label()
                        .text(limit.to_string())
                        .font_size(text_size(17.0))
                        .font_weight(FontWeight::BOLD)
                        .color(SIGN_TEXT),
                )
                .into_element()
        }))
        .into_element()
}

const SPEED_SIZE: f32 = 58.0;
const LIMIT_SIZE: f32 = 50.0;
/// The speed over the limit, and the limit sign's ring.
const OVER_LIMIT: Color = Color::from_rgb(211, 47, 47);

/// The road being travelled, in a pill at the bottom of the map, over the bottom bar: the way
/// to tell, between turns, that it's still the right one.
#[derive(PartialEq)]
pub struct RoadPill {}

impl Component for RoadPill {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let nav = use_consume::<NavigationController>();
        let session = nav.session.read().clone();
        let road = session.as_ref().and_then(|trip| {
            let update = trip.update.filter(|update| {
                update.status == super::session::Status::OnRoute && !trip.arrived
            })?;
            trip.route.road_at(update.along_m).map(str::to_string)
        });
        let (Some(road), Some(trip)) = (road, session) else {
            return rect().into_element();
        };
        if nav.panel.read().is_some() {
            return rect().into_element();
        }
        let (background, foreground) = if trip.night {
            (BAR_NIGHT, Color::WHITE)
        } else {
            (Color::WHITE, theme::text())
        };
        rect()
            .position(
                Position::new_absolute()
                    .bottom(BOTTOM_BAR_CLEARANCE + screen.insets.bottom + 6.0)
                    .left(0.),
            )
            .width(Size::window_percent(100.))
            .layer(Layer::OverlayLevel(2))
            .main_align(Alignment::Center)
            .horizontal()
            .child(
                rect()
                    .max_width(Size::px(ROAD_PILL_MAX))
                    .padding((6.0f32, 14.0f32))
                    .corner_radius(16.0f32)
                    .background(background)
                    .shadow((0.0f32, 1.0f32, 6.0f32, 0.0f32, Color::from_argb(70, 0, 0, 0)))
                    .child(
                        label()
                            .text(road)
                            .font_size(text_size(14.0))
                            .font_weight(FontWeight::BOLD)
                            .color(foreground)
                            .max_lines(1)
                            .text_overflow(TextOverflow::Ellipsis),
                    ),
            )
            .into_element()
    }
}

/// The road pill's widest: clear of the speed on its left and the re-centre chip on its right.
const ROAD_PILL_MAX: f32 = 140.0;

/// The re-centre chip sits this far above the window's bottom edge, over the bottom bar.
const BOTTOM_BAR_CLEARANCE: f32 = 96.0;

// ─── Along the route ─────────────────────────────────────────────────────────

/// Stops on the way, over the bottom bar: any place (searched for, or picked on the map),
/// and driving, fuel stations (with the price of the remembered fuel) and chargers along the
/// route — each with its brand and the time it adds — or car parks near the destination. A tap
/// goes there: the next stop, or for a car park, the new destination.
#[derive(PartialEq)]
pub struct AlongPanel {}

impl Component for AlongPanel {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let nav = use_consume::<NavigationController>();
        let query = use_state(String::new);
        // Closed: its pins off the map, and back to following the car (its lists showed the
        // whole trip, see `AlongList`).
        let mut was_open = use_state(|| false);
        use_side_effect({
            let mut nav = nav.clone();
            move || {
                let open = nav.panel.read().is_some() || *nav.picking_stop.read();
                if open == *was_open.peek() {
                    return;
                }
                was_open.set(open);
                if !open {
                    nav.map.remove_layer(ALONG_LAYER);
                    nav.along_places.set(Rc::new(Vec::new()));
                    nav.end_overview();
                }
            }
        });
        let kind = *nav.panel.read();
        let fuel = *nav.fuel.read();
        let picking = *nav.picking_stop.read();
        let session = nav.session.read().clone();
        let Some(trip) = session else {
            return rect().into_element();
        };
        if picking {
            return pick_stop_banner(nav.picking_stop, screen.insets.top).into_element();
        }
        let Some(kind) = kind else {
            return rect().into_element();
        };
        let along = trip.update.map_or(0.0, |update| update.along_m);
        let destination = (trip.destination.lat, trip.destination.lon);
        let position = trip
            .position
            .unwrap_or_else(|| {
                let (lon, lat) = point_at(&trip.route.points, &trip.route.along, along);
                (lat, lon)
            });
        let driving = trip.route.profile == Profile::Car;

        let mut panel = nav.panel;
        let mut fuel_state = nav.fuel;
        let tab = |label_text: &'static str, svg: bytes::Bytes, this: AlongKind| {
            let selected = kind == this;
            rect()
                .horizontal()
                .cross_align(Alignment::Center)
                .spacing(6.0)
                .padding((tap_padding(5.0), 11.0))
                .corner_radius(16.0f32)
                .background(if selected { LINK } else { theme::surface_alt() })
                .cursor(CursorIcon::Pointer)
                .on_press(move |_: Event<PressEventData>| {
                    if !selected {
                        haptic(Haptic::Toggle);
                        panel.set(Some(this));
                    }
                })
                .child(icon(svg, if selected { Color::WHITE } else { theme::text() }, 15.0))
                .child(
                    label()
                        .text(label_text)
                        .font_size(text_size(13.0))
                        .font_weight(FontWeight::BOLD)
                        .color(if selected { Color::WHITE } else { theme::text() }),
                )
                .into_element()
        };
        let mut tabs: Vec<Element> = Vec::new();
        if kind == AlongKind::Parking {
            tabs.push(icon(lucide::square_parking(), theme::text(), 18.0).into_element());
            tabs.push(
                label()
                    .text("Parking near your destination")
                    .font_size(text_size(15.0))
                    .font_weight(FontWeight::BOLD)
                    .color(theme::text())
                    .into_element(),
            );
        } else {
            tabs.push(tab("Stop", lucide::map_pin_plus(), AlongKind::Place));
            if driving {
                tabs.push(tab("Fuel", lucide::fuel(), AlongKind::Fuel));
                tabs.push(tab("Charging", lucide::plug_zap(), AlongKind::Charging));
            }
        }
        let header = rect()
            .horizontal()
            .content(Content::flex())
            .width(Size::fill())
            .cross_align(Alignment::Center)
            .spacing(6.0)
            .children(tabs)
            .child(rect().width(Size::flex(1.0)))
            .child(
                rect()
                    .padding(tap_padding(6.0))
                    .corner_radius(16.0f32)
                    .cursor(CursorIcon::Pointer)
                    .on_press(move |_: Event<PressEventData>| panel.set(None))
                    .child(icon(lucide::x(), theme::text_muted(), 18.0)),
            );
        let fuels = (kind == AlongKind::Fuel).then(|| {
            rect()
                .horizontal()
                .spacing(6.0)
                .margin((8.0f32, 0.0f32, 0.0f32, 0.0f32))
                .children(Fuel::ALL.into_iter().map(|option| {
                    let selected = option == fuel;
                    rect()
                        .padding((tap_padding(3.0), 9.0))
                        .corner_radius(12.0f32)
                        .background(if selected { theme::accent_tint() } else { theme::surface_alt() })
                        .cursor(CursorIcon::Pointer)
                        .on_press(move |_: Event<PressEventData>| {
                            if !selected {
                                haptic(Haptic::Toggle);
                                option.save();
                                fuel_state.set(option);
                            }
                        })
                        .child(
                            label()
                                .text(option.label())
                                .font_size(text_size(12.0))
                                .color(if selected { theme::accent() } else { theme::text_muted() }),
                        )
                        .into_element()
                }))
                .into_element()
        });
        // Any place: a search box, and picking on the map.
        let search = (kind == AlongKind::Place).then(|| {
            let mut picking_stop = nav.picking_stop;
            let mut panel = nav.panel;
            let mut framing = nav.clone();
            let insets = screen.insets;
            rect()
                .vertical()
                .width(Size::fill())
                .spacing(6.0)
                .margin((8.0f32, 0.0f32, 0.0f32, 0.0f32))
                .child(
                    Input::new(query)
                        .placeholder("Search for a stop…")
                        .width(Size::fill())
                        .leading(icon(lucide::search(), theme::text_faint(), 16.0)),
                )
                .child(
                    rect()
                        .horizontal()
                        .cross_align(Alignment::Center)
                        .spacing(6.0)
                        .padding((tap_padding(3.0), 2.0))
                        .cursor(CursorIcon::Pointer)
                        .on_press(move |_: Event<PressEventData>| {
                            haptic(Haptic::Press);
                            // The whole trip, to pick where along it.
                            framing.frame_trip(
                                insets,
                                insets.bottom + BOTTOM_BAR_CLEARANCE,
                                &[],
                                true,
                            );
                            panel.set(None);
                            picking_stop.set(true);
                        })
                        .child(icon(lucide::crosshair(), theme::accent(), 16.0))
                        .child(
                            label()
                                .text("Pick on the map")
                                .font_size(text_size(13.0))
                                .color(theme::accent()),
                        ),
                )
                .into_element()
        });

        // Typing a stop's name: just above the keyboard (which covers the bottom bar), and no
        // taller than the room left under the banner.
        let keyboard = screen.insets.keyboard;
        let (bottom, max_height) = if keyboard > 0.0 {
            (
                keyboard + 8.0,
                screen.window_less(keyboard + 8.0 + screen.insets.top + BANNER_CLEARANCE),
            )
        } else {
            (
                BOTTOM_BAR_CLEARANCE + screen.insets.bottom,
                Size::window_percent(52.),
            )
        };
        rect()
            .position(Position::new_absolute().bottom(bottom).left(8.))
            .width(screen.window_less(16.0))
            .max_height(max_height)
            .layer(Layer::OverlayLevel(2))
            .padding(12.0f32)
            .corner_radius(16.0f32)
            // Scrolled rows stay inside the card, not drawn over the map.
            .overflow(Overflow::Clip)
            .background(theme::surface())
            .shadow((0.0f32, 2.0f32, 12.0f32, 0.0f32, Color::from_argb(70, 0, 0, 0)))
            .vertical()
            .child(header)
            .maybe_child(fuels)
            .maybe_child(search)
            .child(AlongList {
                kind,
                fuel,
                keyboard_up: keyboard > 0.0,
                query: query.read().trim().to_string(),
                route: trip.route.clone(),
                along: (along / 500.0).floor() * 500.0,
                position,
                destination,
            })
            .into_element()
    }
}

/// Picking a stop on the map: what to do, and a way out, across the top.
fn pick_stop_banner(mut picking: State<bool>, top: f32) -> Rect {
    rect()
        .position(Position::new_absolute().top(12.0 + top).left(12.))
        .layer(Layer::OverlayLevel(2))
        .horizontal()
        .cross_align(Alignment::Center)
        .spacing(10.0)
        .padding((8.0f32, 14.0f32))
        .corner_radius(20.0f32)
        .background(Color::from_rgb(32, 33, 36))
        .shadow((0.0f32, 2.0f32, 10.0f32, 0.0f32, Color::from_argb(80, 0, 0, 0)))
        .child(icon(lucide::crosshair(), Color::WHITE, 16.0))
        .child(
            label()
                .text("Tap the map to add a stop")
                .font_size(text_size(13.0))
                .color(Color::WHITE),
        )
        .child(
            rect()
                .padding((4.0f32, 10.0f32))
                .corner_radius(14.0f32)
                .background(Color::from_argb(60, 255, 255, 255))
                .cursor(CursorIcon::Pointer)
                .on_press(move |_: Event<PressEventData>| picking.set(false))
                .child(label().text("Cancel").font_size(text_size(12.0)).color(Color::WHITE)),
        )
}

#[derive(Clone, PartialEq)]
enum AlongLoad {
    Idle,
    Loading,
    Ready(Vec<AlongPlace>),
    Failed,
}

/// The places of one kind, fetched once (keyed by kind, fuel or search, and roughly where on
/// the route), then filled in with brands and added times as those come.
#[derive(PartialEq)]
struct AlongList {
    kind: AlongKind,
    fuel: Fuel,
    /// The keyboard is up: the list gets the little room left.
    keyboard_up: bool,
    /// [`AlongKind::Place`]: what's searched for.
    query: String,
    route: Rc<Route>,
    /// Metres along the route, rounded: a new list every half kilometre at most.
    along: f64,
    /// Where the traveller is, `(lat, lon)`.
    position: (f64, f64),
    destination: (f64, f64),
}

/// A search waits this long after the last keystroke.
const STOP_SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(400);

impl Component for AlongList {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let nav = use_consume::<NavigationController>();
        let state = use_state(|| AlongLoad::Loading);
        // Found: pinned on the map, which shows the whole trip with them — where along it each
        // is — in the part the panel leaves (car parks: around the destination).
        use_side_effect({
            let mut nav = nav.clone();
            let kind = self.kind;
            move || {
                let AlongLoad::Ready(places) = &*state.read() else {
                    return;
                };
                let color = match kind {
                    AlongKind::Fuel => Color::from_rgb(230, 124, 0),
                    AlongKind::Charging => Color::from_rgb(24, 128, 56),
                    AlongKind::Place | AlongKind::Parking => LINK,
                };
                let items = places
                    .iter()
                    .take(20)
                    .enumerate()
                    .map(|(index, place)| {
                        MapItem::icon_lonlat(
                            index as u64,
                            place.lon,
                            place.lat,
                            IconGlyph::Dot,
                            0.0,
                            color,
                            22.0,
                        )
                    })
                    .collect();
                nav.map.set_layer(MapLayer::new(ALONG_LAYER, items));
                nav.along_places.set(Rc::new(places.iter().take(20).cloned().collect()));
                if places.is_empty() {
                    return;
                }
                let points: Vec<(f64, f64)> =
                    places.iter().take(20).map(|place| (place.lon, place.lat)).collect();
                let height = nav.map.viewport_size.peek().size.height;
                let cover = BOTTOM_BAR_CLEARANCE + screen.insets.bottom + height * 0.5;
                nav.frame_trip(screen.insets, cover, &points, kind != AlongKind::Parking);
            }
        });
        use_hook({
            let (kind, fuel, query, route, along, position, destination) = (
                self.kind,
                self.fuel,
                self.query.clone(),
                self.route.clone(),
                self.along,
                self.position,
                self.destination,
            );
            let mut state = state;
            move || {
                if kind == AlongKind::Place && query.chars().count() < 2 {
                    state.set(AlongLoad::Idle);
                    return;
                }
                spawn(async move {
                    let result = match kind {
                        AlongKind::Place => {
                            map_component::util::tiles::background_delay(STOP_SEARCH_DEBOUNCE)
                                .await;
                            search_places(query, position.0, position.1).await
                        }
                        AlongKind::Fuel => fuel_along(route.clone(), along, fuel).await,
                        AlongKind::Charging => chargers_along(route.clone(), along).await,
                        AlongKind::Parking => parking_near(destination.0, destination.1).await,
                    };
                    let mut places = match result {
                        Ok(places) => places,
                        Err(err) => {
                            log::warn!("[along] {kind:?} failed: {err:?}");
                            state.set(AlongLoad::Failed);
                            return;
                        }
                    };
                    // The list at once; brands and added times as they come.
                    state.set(AlongLoad::Ready(places.clone()));
                    if !matches!(kind, AlongKind::Fuel | AlongKind::Charging) || places.is_empty() {
                        return;
                    }
                    if kind == AlongKind::Fuel {
                        add_fuel_brands(&mut places).await;
                        state.set(AlongLoad::Ready(places.clone()));
                    }
                    add_delays(&mut places, route, along, position).await;
                    state.set(AlongLoad::Ready(places));
                });
            }
        });
        let kind = self.kind;
        let source = match kind {
            AlongKind::Fuel => Some((
                "Prices: prix-carburants.gouv.fr · brands © OpenStreetMap",
                super::along::FUEL_SOURCE_URL,
            )),
            AlongKind::Charging => Some(("Chargers: QualiCharge", crate::components::charging::api::SOURCE_URL)),
            AlongKind::Parking => Some(("© OpenStreetMap contributors", VALHALLA_SOURCE_URL)),
            AlongKind::Place => None,
        };
        let body: Vec<Element> = match &*state.read() {
            AlongLoad::Idle => Vec::new(),
            AlongLoad::Loading => vec![status_line(
                CircularLoader::new().size(16.0).into_element(),
                if kind == AlongKind::Place { "Searching…" } else { "Looking along your route…" },
            )],
            AlongLoad::Failed => vec![status_line(
                icon(lucide::circle_alert(), theme::text_faint(), 16.0).into_element(),
                "Couldn't load them",
            )],
            AlongLoad::Ready(places) if places.is_empty() => vec![status_line(
                icon(lucide::search(), theme::text_faint(), 16.0).into_element(),
                match kind {
                    AlongKind::Parking => "No car park found nearby",
                    AlongKind::Place => "Nothing found",
                    _ => "None close to your route ahead",
                },
            )],
            AlongLoad::Ready(places) => {
                let cheapest = places
                    .iter()
                    .filter_map(|place| place.price)
                    .fold(f64::INFINITY, f64::min);
                places
                    .iter()
                    .take(20)
                    .map(|place| along_row(place, kind, cheapest, nav.clone()))
                    .collect()
            }
        };
        ScrollView::new()
            .width(Size::fill())
            .height(Size::auto())
            .max_height(Size::window_percent(if self.keyboard_up { 18. } else { 34. }))
            .margin((8.0f32, 0.0f32, 0.0f32, 0.0f32))
            .direction(Direction::vertical())
            .children(body)
            .maybe_child(source.map(|(text, url)| {
                rect()
                    .cursor(CursorIcon::Pointer)
                    .margin((6.0f32, 0.0f32, 0.0f32, 0.0f32))
                    .on_press(move |_: Event<PressEventData>| crate::mobile::open_url(url))
                    .child(label().text(text).font_size(text_size(11.0)).color(LINK))
                    .into_element()
            }))
    }

    fn render_key(&self) -> DiffKey {
        let mut hasher = std::hash::DefaultHasher::new();
        (self.kind as u8).hash(&mut hasher);
        (self.fuel as u8).hash(&mut hasher);
        self.query.hash(&mut hasher);
        if self.kind != AlongKind::Place {
            (self.along as i64).hash(&mut hasher);
            (Rc::as_ptr(&self.route) as usize).hash(&mut hasher);
        }
        DiffKey::U64(hasher.finish())
    }
}

/// One place to stop at: who runs it, where it is and what it costs in time, its price; a
/// tap goes there.
fn along_row(place: &AlongPlace, kind: AlongKind, cheapest: f64, mut nav: NavigationController) -> Element {
    let title = place.brand.clone().unwrap_or_else(|| place.name.clone());
    let mut facts: Vec<String> = Vec::new();
    match kind {
        AlongKind::Parking => facts.push(format!("{} from your destination", distance_text(place.off_m))),
        AlongKind::Place => facts.push(format!("{} away", distance_text(place.off_m))),
        AlongKind::Fuel | AlongKind::Charging => {
            facts.push(format!("in {}", distance_text(place.ahead_m)));
            match place.delay_s {
                Some(delay) if delay < 60.0 => facts.push("+<1 min".to_string()),
                Some(delay) => facts.push(format!("+{} min", (delay / 60.0).round() as i64)),
                None => facts.push(format!("{} off route", distance_text(place.off_m))),
            }
        }
    }
    if kind == AlongKind::Charging {
        facts.insert(0, place.detail.clone());
    }
    // The address, when the brand took the title (or for a place found by search).
    let address = match kind {
        AlongKind::Fuel | AlongKind::Charging => place.brand.as_ref().map(|_| place.name.clone()),
        AlongKind::Place | AlongKind::Parking => Some(place.detail.clone()).filter(|detail| !detail.is_empty()),
    };
    let best = place.price.is_some_and(|price| price <= cheapest);
    let endpoint = Endpoint {
        name: title.clone(),
        lat: place.lat,
        lon: place.lon,
    };
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        .cross_align(Alignment::Center)
        .spacing(10.0)
        .padding((tap_padding(7.0), 2.0))
        .border(
            Border::new()
                .fill(theme::divider())
                .width(BorderWidth { top: 1.0, right: 0.0, bottom: 0.0, left: 0.0 })
                .alignment(BorderAlignment::Inner),
        )
        .cursor(CursorIcon::Pointer)
        .on_press(move |_: Event<PressEventData>| {
            haptic(Haptic::Select);
            match kind {
                AlongKind::Parking => nav.set_destination(endpoint.clone()),
                _ => nav.add_stop(endpoint.clone()),
            }
        })
        .child(
            rect()
                .vertical()
                .width(Size::flex(1.0))
                .child(
                    label()
                        .text(title)
                        .font_size(text_size(14.0))
                        .font_weight(FontWeight::BOLD)
                        .color(theme::text())
                        .max_lines(1)
                        .text_overflow(TextOverflow::Ellipsis),
                )
                .maybe_child(address.map(|address| {
                    label()
                        .text(address)
                        .font_size(text_size(12.0))
                        .color(theme::text_muted())
                        .max_lines(1)
                        .text_overflow(TextOverflow::Ellipsis)
                        .into_element()
                }))
                .child(
                    label()
                        .text(facts.join(" · "))
                        .font_size(text_size(12.0))
                        .color(theme::text_muted())
                        .max_lines(1)
                        .text_overflow(TextOverflow::Ellipsis),
                ),
        )
        .maybe_child(place.price.map(|price| {
            label()
                .text(format!("{price:.3} €"))
                .font_size(text_size(15.0))
                .font_weight(FontWeight::BOLD)
                .color(if best { ARRIVAL_GREEN } else { theme::text() })
                .into_element()
        }))
        .child(icon(
            if kind == AlongKind::Parking {
                lucide::navigation()
            } else {
                lucide::map_pin_plus()
            },
            theme::accent(),
            18.0,
        ))
        .into_element()
}

/// Driving, close to the destination: a chip to find somewhere to park around it.
#[derive(PartialEq)]
pub struct ParkingChip {}

/// The parking chip shows this close to the destination.
const PARKING_WITHIN_M: f64 = 1_500.0;

impl Component for ParkingChip {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let nav = use_consume::<NavigationController>();
        let near = nav.session.read().as_ref().is_some_and(|trip| {
            trip.route.profile == Profile::Car
                && !trip.arrived
                && trip
                    .update
                    .is_some_and(|update| update.remaining_m <= PARKING_WITHIN_M)
        });
        if !near || nav.panel.read().is_some() {
            return rect().into_element();
        }
        let mut panel = nav.panel;
        rect()
            .position(
                Position::new_absolute()
                    .bottom(BOTTOM_BAR_CLEARANCE + screen.insets.bottom + 52.0)
                    .right(12.),
            )
            .layer(Layer::OverlayLevel(2))
            .padding((tap_padding(8.0), 14.0))
            .corner_radius(20.0f32)
            .background(theme::surface())
            .shadow((0.0f32, 1.0f32, 6.0f32, 0.0f32, Color::from_argb(70, 0, 0, 0)))
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(6.0)
            .cursor(CursorIcon::Pointer)
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Press);
                panel.set(Some(AlongKind::Parking));
            })
            .child(icon(lucide::square_parking(), LINK, 16.0))
            .child(
                label()
                    .text("Parking")
                    .font_size(text_size(13.0))
                    .color(LINK),
            )
            .into_element()
    }
}
