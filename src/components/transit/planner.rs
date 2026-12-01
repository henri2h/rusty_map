//! Journey planner (public transport): start/destination fields — each searchable, or set by
//! tapping the map — then Transitous itineraries, the selected one detailed leg by leg and
//! drawn on the map.

use crate::components::theme;
use crate::components::search::{
    find_places, find_places_along, place_row, stop_kinds, stop_place_row,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use freya::{icons::lucide, prelude::*};

use crate::mobile::{Haptic, TOUCH, haptic, tap_padding, text_size, use_screen};
use map_component::util::{tiles::background_delay, viewport::center_to_lonlat};

use crate::components::{
    favorites::Favorites,
    poi_icon::lucide_icon,
    navigation::{
        route::{BikeType, Profile, RouteOptions},
        ui::RoutePreview,
    },
    search::favorite_chip,
    search::util::search::SearchResult,
    sheet::{Detent, SheetState},
};

use super::{
    api,
    controller::{
        END_COLOR, Endpoint, Field, START_COLOR, STOP_COLOR, TransitController, TravelMode,
    },
    journey::{self, Itinerary},
    trip::{self, TripDetail, journey_overlay},
    ui::{
        ACCENT, LINK, diff_key, duration_text, icon, show_on_map,
        status_line,
    },
    when::{When, WhenPicker},
};

/// Same debounce/minimum as the main search box.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(400);
const MIN_QUERY_LEN: usize = 2;
/// Below this straight-line distance an empty transit plan means "just walk".
const WALKABLE_M: f64 = 1500.0;

fn endpoint_key(endpoint: &Option<Endpoint>) -> Option<(String, i64, i64)> {
    endpoint.as_ref().map(|endpoint| {
        (
            endpoint.name.clone(),
            (endpoint.lat * 1e6) as i64,
            (endpoint.lon * 1e6) as i64,
        )
    })
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// The planner's whole drawer content.
#[derive(PartialEq)]
pub struct Planner {}

impl Component for Planner {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let mut transit = use_consume::<TransitController>();
        let route_options = transit.route_options;
        // Opened for a destination before a fix came: the first one is the start.
        let reading = crate::location::use_reading();
        use_side_effect({
            let mut transit = transit.clone();
            move || match *reading.read() {
                crate::location::Reading::Fix(fix) => transit.start_here(fix),
                crate::location::Reading::Unavailable => {
                    transit.start_awaits_location.set_if_modified(false)
                }
                crate::location::Reading::None => {}
            }
        });
        // In the compact layout's bottom sheet, its grab bar (pull down) and back close it.
        let compact = use_screen().compact;
        let from = transit.from.read().clone();
        let to = transit.to.read().clone();
        let stops = transit.stops.read().clone();
        let active = *transit.active_field.read();
        let picking = *transit.picking.read();

        let when_state = transit.when;
        let when = *when_state.read();
        let mode_state = transit.mode;
        let mode = *mode_state.read();
        // One row under the fields: add a stop (not by public transport), then saved places.
        let shortcuts = shortcut_row(&transit, mode != TravelMode::Transit);
        let trip_open = *transit.trip_open.read();

        let hint = match (active, &from, &to) {
            (Field::From, None, _) | (Field::To, _, None) if !picking => {
                Some("Search, or use ⌖ to pick a point on the map")
            }
            _ => None,
        };

        // The form: hidden while one itinerary's steps take the whole sheet (`trip_open`).
        let form = rect()
            .vertical()
            .width(Size::fill())
            .child(
                rect()
                    .horizontal()
                    .cross_align(Alignment::Center)
                    .spacing(8.0)
                    .margin((0.0f32, 0.0f32, 10.0f32, 0.0f32))
                    .maybe_child((!compact).then(|| {
                        Button::new()
                            .flat()
                            .maybe(!TOUCH, |button| button.compact())
                            .on_press({
                                let mut transit = transit.clone();
                                move |_: Event<PressEventData>| transit.close_planner()
                            })
                            .child(icon(lucide::arrow_left(), theme::text_muted(), 18.0))
                    }))
                    .child(
                        label()
                            .text("Directions")
                            .font_size(text_size(17.0))
                            .font_weight(FontWeight::BOLD)
                            .color(theme::text()),
                    ),
            )
            .child(
                rect()
                    .horizontal()
                    .content(Content::flex())
                    .width(Size::fill())
                    // Top, not centre: suggestions opening under a field mustn't move ⇅.
                    .cross_align(Alignment::Start)
                    .spacing(6.0)
                    .child(
                        rect()
                            .vertical()
                            .width(Size::flex(1.0))
                            .spacing(6.0)
                            .child(EndpointField {
                                field: Field::From,
                                endpoint: from.clone(),
                                active: active == Field::From,
                                picking: picking && active == Field::From,
                            })
                            // Public transport plans from one end to the other only.
                            .children(
                                stops
                                    .iter()
                                    .enumerate()
                                    .filter(|_| mode != TravelMode::Transit)
                                    .map(|(index, stop)| {
                                        stop_row(&transit, index, stop.clone(), active, picking)
                                    }),
                            )
                            .child(EndpointField {
                                field: Field::To,
                                endpoint: to.clone(),
                                active: active == Field::To,
                                picking: picking && active == Field::To,
                            })
                    )
                    .child(
                        Button::new()
                            .flat()
                            .maybe(!TOUCH, |button| button.compact())
                            // Level with the gap between the start and destination fields.
                            .margin((if TOUCH { 30.0 } else { 22.0 }, 0.0, 0.0, 0.0))
                            .on_press(move |_: Event<PressEventData>| transit.swap_endpoints())
                            .child(icon(lucide::arrow_up_down(), theme::text_muted(), 18.0)),
                    ),
            )
            .maybe_child(shortcuts)
            .maybe_child(hint.map(|hint| {
                label()
                    .text(hint)
                    .font_size(text_size(12.0))
                    .color(theme::text_faint())
                    .margin((8.0f32, 0.0f32, 0.0f32, 4.0f32))
                    .into_element()
            }))
            .child(mode_tabs(mode_state, mode))
            .maybe_child(match mode {
                TravelMode::Car => Some(avoid_chips(route_options)),
                TravelMode::Bike => {
                    Some(bike_chips(route_options, stops.iter().any(Option::is_some)))
                }
                _ => None,
            })
            // A walk, a ride or a drive leaves now: no departure time to pick.
            .maybe_child((mode == TravelMode::Transit).then(|| {
                let with_bike = route_options.read().bike_on_transit;
                rect()
                    .vertical()
                    .margin((10.0f32, 0.0f32, 0.0f32, 4.0f32))
                    .child(WhenPicker {
                        when: when_state,
                        allow_arrive: true,
                        icon: true,
                    })
                    // Riding to the stops, and on vehicles that take bikes.
                    .child(
                        rect()
                            .horizontal()
                            .margin((8.0f32, 0.0f32, 0.0f32, 0.0f32))
                            .child(option_chip(route_options, "With my bike", with_bike, |o| {
                                o.bike_on_transit = !o.bike_on_transit
                            })),
                    )
                    .into_element()
            }));

        rect()
            .vertical()
            .width(Size::fill())
            .height(Size::fill())
            .maybe_child((!trip_open).then(|| form.into_element()))
            .maybe_child(match (from, to, mode) {
                (Some(from), Some(to), TravelMode::Transit) => Some(
                    Itineraries {
                        from,
                        to,
                        when,
                        with_bike: route_options.read().bike_on_transit,
                    }
                    .into_element(),
                ),
                (Some(from), Some(to), TravelMode::Walk | TravelMode::Bike | TravelMode::Car) => {
                    let profile = match mode {
                        TravelMode::Bike => Profile::Bike,
                        TravelMode::Car => Profile::Car,
                        _ => Profile::Walk,
                    };
                    Some(
                        rect()
                            .vertical()
                            .width(Size::fill())
                            .height(Size::fill())
                            // Clear of the mode tabs: no departure-time row between them here,
                            // as there is for transit.
                            .padding((16.0f32, 0.0f32, 0.0f32, 0.0f32))
                            .child(RoutePreview {
                                from,
                                to,
                                stops: stops.iter().flatten().cloned().collect(),
                                profile,
                                options: *route_options.read(),
                            })
                            .into_element(),
                    )
                }
                _ => None,
            })
    }
}

/// Where suggestions are measured from, `(lat, lon)`: the device, else the map's middle.
fn search_origin(transit: &TransitController) -> (f64, f64) {
    crate::location::current_fix().map_or_else(
        || {
            let (lon, lat) = center_to_lonlat(*transit.map.center.peek());
            (lat, lon)
        },
        |fix| (fix.lat, fix.lon),
    )
}

/// A stop's field, with a ✕ to drop it (the stops list under the route moves them).
fn stop_row(
    transit: &TransitController,
    index: usize,
    stop: Option<Endpoint>,
    active: Field,
    picking: bool,
) -> Element {
    let mut transit = transit.clone();
    let field = Field::Stop(index);
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        // At the top, by the field: its suggestions open under it and make the row taller.
        .cross_align(Alignment::Start)
        .spacing(4.0)
        .child(
            rect().width(Size::flex(1.0)).child(EndpointField {
                field,
                endpoint: stop,
                active: active == field,
                picking: picking && active == field,
            }),
        )
        .child(
            Button::new()
                .flat()
                .maybe(!TOUCH, |button| button.compact())
                .on_press(move |_: Event<PressEventData>| {
                    haptic(Haptic::Press);
                    transit.remove_stop(index);
                })
                .child(icon(lucide::x(), theme::text_muted(), 16.0)),
        )
        .into_element()
}

/// Transit / Walk / Bike / Drive, side by side: how the journey is planned.
fn mode_tabs(mut state: State<TravelMode>, current: TravelMode) -> Element {
    let tab = |mode: TravelMode, svg: bytes::Bytes, text: &'static str| {
        let selected = mode == current;
        let (background, foreground) = if selected {
            (ACCENT, Color::WHITE)
        } else {
            (theme::surface_alt(), theme::text_muted())
        };
        rect()
            .width(Size::flex(1.0))
            .horizontal()
            .main_align(Alignment::Center)
            .cross_align(Alignment::Center)
            .spacing(5.0)
            .padding((tap_padding(6.0), 4.0))
            .corner_radius(18.0f32)
            .background(background)
            .cursor(CursorIcon::Pointer)
            .on_press(move |_: Event<PressEventData>| {
                if !selected {
                    haptic(Haptic::Toggle);
                    state.set(mode);
                }
            })
            .child(icon(svg, foreground, 15.0))
            .child(
                label()
                    .text(text)
                    .font_size(text_size(13.0))
                    .font_weight(FontWeight::BOLD)
                    .color(foreground),
            )
            .into_element()
    };
    rect()
        .horizontal()
        .content(Content::flex())
        .width(Size::fill())
        .spacing(8.0)
        .margin((10.0f32, 0.0f32, 0.0f32, 0.0f32))
        .child(tab(TravelMode::Transit, lucide::train_front(), "Transit"))
        .child(tab(TravelMode::Walk, lucide::footprints(), "Walk"))
        .child(tab(TravelMode::Bike, lucide::bike(), "Bike"))
        .child(tab(TravelMode::Car, lucide::car(), "Drive"))
        .into_element()
}

/// One option of [`RouteOptions`] as a chip: `change` applied on a tap — remembered, and the
/// route re-planned.
fn option_chip(
    mut options: State<RouteOptions>,
    label_text: &'static str,
    on: bool,
    change: fn(&mut RouteOptions),
) -> Element {
    let (background, foreground, border) = if on {
        (theme::accent_tint(), ACCENT, ACCENT)
    } else {
        (theme::surface(), theme::text_muted(), theme::divider())
    };
    rect()
        .horizontal()
        .cross_align(Alignment::Center)
        .spacing(4.0)
        .padding((tap_padding(4.0), 10.0))
        .corner_radius(14.0f32)
        .background(background)
        .border(
            Border::new()
                .fill(border)
                .width(1.0)
                .alignment(BorderAlignment::Inner),
        )
        .cursor(CursorIcon::Pointer)
        .on_press(move |_: Event<PressEventData>| {
            let mut next = *options.peek();
            change(&mut next);
            if next != *options.peek() {
                haptic(Haptic::Toggle);
                next.save();
                options.set(next);
            }
        })
        .maybe_child(on.then(|| icon(lucide::check(), foreground, 13.0).into_element()))
        .child(
            label()
                .text(label_text)
                .font_size(text_size(12.0))
                .color(foreground),
        )
        .into_element()
}

/// A row of [`option_chip`]s behind a faint `title`.
fn chip_row(title: &'static str, chips: Vec<Element>) -> Element {
    rect()
        .horizontal()
        .cross_align(Alignment::Center)
        .spacing(6.0)
        .margin((10.0f32, 0.0f32, 0.0f32, 2.0f32))
        .child(
            label()
                .text(title)
                .font_size(text_size(12.0))
                .color(theme::text_faint()),
        )
        .children(chips)
        .into_element()
}

/// Driving: what to keep off, as toggles.
fn avoid_chips(options: State<RouteOptions>) -> Element {
    let current = *options.read();
    chip_row(
        "Avoid",
        vec![
            option_chip(options, "Tolls", current.avoid_tolls, |o| o.avoid_tolls = !o.avoid_tolls),
            option_chip(options, "Motorways", current.avoid_motorways, |o| {
                o.avoid_motorways = !o.avoid_motorways
            }),
            option_chip(options, "Ferries", current.avoid_ferries, |o| {
                o.avoid_ferries = !o.avoid_ferries
            }),
        ],
    )
}

/// Cycling: your own bike — its type, with or without assist, and what to keep off — or a
/// bike-share one (the operators' bikes nearby, the router picking).
fn bike_chips(options: State<RouteOptions>, stops: bool) -> Element {
    let current = *options.read();
    let ride = chip_row(
        "Bike",
        vec![
            option_chip(options, "Mine", !current.bike_share, |o| o.bike_share = false),
            option_chip(options, "Bike-share", current.bike_share, |o| o.bike_share = true),
        ],
    );
    if current.bike_share {
        return rect()
            .vertical()
            .child(ride)
            // A shared bike goes straight there (see `route::fetch_routes`).
            .maybe_child(stops.then(|| {
                label()
                    .text("Bike-share trips go straight there: stops are left out.")
                    .font_size(text_size(12.0))
                    .color(theme::text_faint())
                    .margin((8.0f32, 0.0f32, 0.0f32, 4.0f32))
                    .into_element()
            }))
            .into_element();
    }
    let kind = |bike: BikeType, change: fn(&mut RouteOptions)| {
        option_chip(options, bike.label(), current.bike == bike, change)
    };
    rect()
        .vertical()
        .child(ride)
        .child(chip_row(
            "Type",
            vec![
                kind(BikeType::City, |o| o.bike = BikeType::City),
                kind(BikeType::Road, |o| o.bike = BikeType::Road),
                kind(BikeType::Mountain, |o| o.bike = BikeType::Mountain),
                option_chip(options, "E-bike", current.ebike, |o| o.ebike = !o.ebike),
            ],
        ))
        .child(chip_row(
            "Avoid",
            vec![
                option_chip(options, "Hills", current.avoid_hills, |o| {
                    o.avoid_hills = !o.avoid_hills
                }),
                option_chip(options, "Busy roads", current.avoid_busy_roads, |o| {
                    o.avoid_busy_roads = !o.avoid_busy_roads
                }),
            ],
        ))
        .into_element()
}

/// Saved places as chips: one tap fills the active field (start or destination).
fn shortcut_row(transit: &TransitController, stops: bool) -> Option<Element> {
    let list = try_consume_context::<Favorites>()
        .map(|favorites| favorites.list.read().clone())
        .unwrap_or_default();
    if list.is_empty() && !stops {
        return None;
    }
    let add_stop = stops.then(|| {
        let mut transit = transit.clone();
        rect()
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(4.0)
            .padding((tap_padding(5.0), 12.0))
            .corner_radius(16.0f32)
            .background(theme::accent_tint())
            .cursor(CursorIcon::Pointer)
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Press);
                transit.add_stop();
            })
            .child(icon(lucide::plus(), theme::accent(), 15.0))
            .child(
                label()
                    .text("Add stop")
                    .font_size(text_size(13.0))
                    .font_weight(FontWeight::BOLD)
                    .color(theme::accent()),
            )
            .into_element()
    });
    let chips = list.into_iter().map(|favorite| {
        let mut transit = transit.clone();
        let name = favorite.name.clone();
        favorite_chip(&name, favorite.stop, move || {
            transit.stop_picking();
            transit.set_endpoint(Endpoint {
                name: favorite.name.clone(),
                lat: favorite.lat,
                lon: favorite.lon,
            });
        })
    });
    Some(
        ScrollView::new()
            .direction(Direction::horizontal())
            .width(Size::fill())
            .height(Size::auto())
            .show_scrollbar(false)
            .margin((10.0f32, 0.0f32, 0.0f32, 0.0f32))
            .child(
                rect()
                    .horizontal()
                    .cross_align(Alignment::Center)
                    .spacing(6.0)
                    .maybe_child(add_stop)
                    .children(chips),
            )
            .into_element(),
    )
}

/// One endpoint input: shows the chosen place's name, searches as the user types, and offers
/// "pick on map". Keyed by its endpoint, so choosing a place resets the text to that place.
#[derive(PartialEq)]
struct EndpointField {
    field: Field,
    endpoint: Option<Endpoint>,
    active: bool,
    /// Waiting for a map tap to fill this field.
    picking: bool,
}

impl Component for EndpointField {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let transit = use_consume::<TransitController>();
        let query = use_state({
            let name = self.endpoint.as_ref().map(|e| e.name.clone());
            move || name.unwrap_or_default()
        });
        // Each with the metres it adds to the trip, for a stop's category search (see
        // `find_places_along`).
        let results = use_state::<Vec<(SearchResult, Option<f64>)>>(Vec::new);
        let task = use_state::<Option<TaskHandle>>(|| None);
        let field = self.field;
        let input_id = use_a11y();
        let has_text = !query.read().is_empty();
        // Tapped to type: emptied for the new place (the current one shown faintly instead),
        // given back on leaving without choosing one; and on a phone, the sheet rises for it.
        let focus = use_focus(input_id);
        use_side_effect({
            let endpoint = self.endpoint.clone();
            let mut query = query;
            let mut editing = transit.editing;
            move || {
                let focused = focus.read().is_focused();
                let current = endpoint.as_ref().map(|endpoint| endpoint.name.clone());
                if focused {
                    editing.set_if_modified(Some(field));
                    if current.as_deref() == Some(query.peek().as_str()) {
                        query.set(String::new());
                    }
                } else {
                    if *editing.peek() == Some(field) {
                        editing.set(None);
                    }
                    if query.peek().is_empty()
                        && let Some(name) = current
                    {
                        query.set(name);
                    }
                }
            }
        });
        let focused = focus.read().is_focused();
        // Just emptied with its ✕ (and so drawn anew): it takes the keyboard.
        let focus_now = use_hook({
            let mut request = transit.focus_request;
            move || {
                let asked = *request.peek() == Some(field);
                if asked {
                    request.set(None);
                }
                asked
            }
        });

        // Looks `text` up for this field, after the typing pause (`debounce`).
        let search = {
            let mut transit = transit.clone();
            let mut results = results;
            let mut task = task;
            move |text: String, debounce: bool| {
                // Typing means searching, not picking on the map.
                transit.stop_picking();
                transit.active_field.set(field);
                if let Some(handle) = task.peek().as_ref() {
                    handle.cancel();
                }
                if text.trim().chars().count() < MIN_QUERY_LEN {
                    results.set(Vec::new());
                    return;
                }
                let origin = search_origin(&transit);
                // A stop's kind ("Fuel") between the trip's two ends, the least out of the way
                // first; anything else as the main search lists it, nearest first.
                let ends = matches!(field, Field::Stop(_))
                    .then(|| transit.from.peek().clone().zip(transit.to.peek().clone()))
                    .flatten()
                    .map(|(from, to)| ((from.lat, from.lon), (to.lat, to.lon)));
                let map = transit.map.clone();
                task.set(Some(spawn(async move {
                    if debounce {
                        background_delay(SEARCH_DEBOUNCE).await;
                    }
                    let along = match ends {
                        Some((from, to)) => find_places_along(&text, from, to).await,
                        None => None,
                    };
                    let list: Result<Vec<(SearchResult, Option<f64>)>, _> = match along {
                        Some(found) => found.map(|list| {
                            list.into_iter().map(|(result, detour)| (result, Some(detour))).collect()
                        }),
                        None => find_places(text, &map, origin)
                            .await
                            .map(|list| list.into_iter().map(|result| (result, None)).collect()),
                    };
                    if let Ok(list) = list {
                        results.set(list.into_iter().take(6).collect());
                        map.platform.request_redraw();
                    }
                })));
            }
        };
        let on_validate = {
            let mut search = search.clone();
            move |validator: InputValidator| search(validator.text().clone(), true)
        };

        // The device's position shows as such: the location control's icon, in its blue.
        let here = self.endpoint.as_ref().is_some_and(Endpoint::is_here);
        let (dot_svg, dot_color, placeholder) = match field {
            _ if here => (lucide::locate_fixed(), ACCENT, "Start"),
            Field::From if *transit.start_awaits_location.read() => {
                (lucide::locate(), ACCENT, "Finding your location…")
            }
            Field::From => (lucide::circle_dot(), START_COLOR, "Start"),
            Field::To => (lucide::map_pin(), END_COLOR, "Destination"),
            Field::Stop(_) => (lucide::circle(), STOP_COLOR, "Stop"),
        };
        let border = if self.active { ACCENT } else { theme::divider() };

        // Typing into a field: the device's position first (the usual start, or end), then
        // places as the main search lists them, nearest first.
        let origin = search_origin(&transit);
        let sprites = transit.map.sprites.read().clone();
        let here = (focused && !self.endpoint.as_ref().is_some_and(Endpoint::is_here)).then(|| {
            let mut transit = transit.clone();
            let mut results = results;
            let mut query = query;
            let fix = crate::location::current_fix();
            let waiting = fix.is_none();
            rect()
                .horizontal()
                .cross_align(Alignment::Center)
                .spacing(12.0)
                .padding((tap_padding(7.0), 8.0))
                .cursor(CursorIcon::Pointer)
                .on_press(move |_: Event<PressEventData>| {
                    haptic(Haptic::Select);
                    transit.stop_picking();
                    transit.active_field.set(field);
                    results.set(Vec::new());
                    match crate::location::current_fix() {
                        Some(fix) => transit.set_endpoint(Endpoint::here(fix)),
                        // No fix yet: location on, and the field filled once one comes —
                        // emptied meanwhile, its placeholder saying so.
                        None => {
                            query.set(String::new());
                            transit.await_location(field);
                        }
                    }
                })
                .child(
                    rect()
                        .width(Size::px(36.0))
                        .height(Size::px(36.0))
                        .corner_radius(18.0f32)
                        .center()
                        .background(theme::accent_tint())
                        .child(icon(lucide::locate_fixed(), ACCENT, 18.0)),
                )
                .child(
                    rect()
                        .vertical()
                        .child(
                            label()
                                .text(super::controller::YOUR_LOCATION)
                                .font_size(text_size(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .color(theme::text()),
                        )
                        .maybe_child(waiting.then(|| {
                            label()
                                .text("Turns on location")
                                .font_size(text_size(12.0))
                                .color(theme::text_muted())
                                .into_element()
                        })),
                )
                .into_element()
        });
        // A stop's field before anything is typed: the kinds of stop people make on the way,
        // instead of the device's position (a stop is somewhere else).
        let is_stop = matches!(field, Field::Stop(_));
        let kinds = (is_stop && focused && !has_text).then(|| {
            let chip = |(name, category, kind): (&'static str, &'static str, &'static str)| {
                let mut query = query;
                let mut search = search.clone();
                rect()
                    .width(Size::flex(1.0))
                    .horizontal()
                    .main_align(Alignment::Center)
                    .cross_align(Alignment::Center)
                    .spacing(6.0)
                    .padding((tap_padding(6.0), 6.0))
                    .corner_radius(16.0f32)
                    .background(theme::surface_alt())
                    .cursor(CursorIcon::Pointer)
                    .on_press(move |_: Event<PressEventData>| {
                        haptic(Haptic::Select);
                        query.set(category.to_string());
                        search(category.to_string(), false);
                    })
                    // The plain icon in the accent colour: the map's sprites are drawn for the
                    // map, and some are dark on a dark chip.
                    .child(icon(lucide_icon(kind, None), ACCENT, 15.0))
                    .child(
                        label()
                            .text(name)
                            .font_size(text_size(13.0))
                            .font_weight(FontWeight::BOLD)
                            .color(theme::text())
                            .max_lines(1),
                    )
                    .into_element()
            };
            // Two columns: all in sight at once, no row to scroll sideways.
            let kinds: Vec<_> = stop_kinds().collect();
            rect()
                .vertical()
                .width(Size::fill())
                .spacing(6.0)
                .padding(4.0f32)
                .children(kinds.chunks(2).map(|row| {
                    rect()
                        .horizontal()
                        .content(Content::flex())
                        .width(Size::fill())
                        .spacing(6.0)
                        .children(row.iter().copied().map(chip))
                        .into_element()
                }))
                .into_element()
        });
        let here = here.filter(|_| !is_stop);
        let suggestions: Vec<Element> = kinds
            .into_iter()
            .chain(here)
            .chain(results.read().iter().map(|(result, detour)| {
                let mut transit = transit.clone();
                let mut results = results;
                let endpoint = Endpoint {
                    name: result.title().to_string(),
                    lat: result.lat,
                    lon: result.lon,
                };
                let pick = move || {
                    haptic(Haptic::Select);
                    transit.stop_picking();
                    transit.active_field.set(field);
                    transit.set_endpoint(endpoint.clone());
                    results.set(Vec::new());
                };
                match detour {
                    Some(detour) => stop_place_row(result, *detour, sprites.as_deref(), pick),
                    None => place_row(result, origin, sprites.as_deref(), pick),
                }
            }))
            .collect();

        rect()
            .vertical()
            .width(Size::fill())
            .child(
                rect()
                    .horizontal()
                    .content(Content::flex())
                    .width(Size::fill())
                    .cross_align(Alignment::Center)
                    .padding((0.0f32, 2.0f32, 0.0f32, 12.0f32))
                    .corner_radius(12.0f32)
                    .border(
                        Border::new()
                            .fill(border)
                            .width(if self.active { 2.0 } else { 1.0 })
                            .alignment(BorderAlignment::Inner),
                    )
                    .child(icon(dot_svg, dot_color, if TOUCH { 18.0 } else { 16.0 }))
                    .child(
                        rect().width(Size::flex(1.0)).child(
                            Input::new(query)
                                // Being replaced: the place it holds, faintly.
                                .placeholder(match (&self.endpoint, focused) {
                                    (Some(endpoint), true) => endpoint.name.clone(),
                                    _ => placeholder.to_string(),
                                })
                                .flat()
                                // A thumb's height on a phone.
                                .maybe(TOUCH, |input| input.expanded())
                                .a11y_id(input_id)
                                .auto_focus(focus_now)
                                // Typing in it: one tap empties it (tapping it already empties
                                // it for a new place, so not shown otherwise — less clutter).
                                .maybe(has_text && focused, |input| {
                                    let mut transit = transit.clone();
                                    let mut query = query;
                                    let mut results = results;
                                    input.trailing(
                                        rect()
                                            .padding(6.0f32)
                                            .corner_radius(16.0f32)
                                            .cursor(CursorIcon::Pointer)
                                            // The input claims the pointer otherwise.
                                            .on_pointer_down(|e: Event<PointerEventData>| {
                                                e.stop_propagation()
                                            })
                                            .on_press(move |e: Event<PressEventData>| {
                                                e.stop_propagation();
                                                e.prevent_default();
                                                haptic(Haptic::Press);
                                                query.set(String::new());
                                                results.set(Vec::new());
                                                transit.clear_field(field);
                                            })
                                            .child(icon(
                                                lucide::x(),
                                                theme::text_muted(),
                                                if TOUCH { 20.0 } else { 16.0 },
                                            )),
                                    )
                                })
                                .theme_colors(
                                    InputColorsThemePartial::new()
                                        .background(Color::TRANSPARENT)
                                        .focus_background(Color::TRANSPARENT)
                                        .border_fill(Color::TRANSPARENT)
                                        .focus_border_fill(Color::TRANSPARENT)
                                        .color(theme::text())
                                        .placeholder_color(theme::text_faint()),
                                )
                                .width(Size::fill())
                                .on_validate(on_validate),
                        ),
                    )
                    .child({
                        // Toggles map picking for this field; filled while it's on. An icon, not
                        // a padded button: the field's own height is the touch target.
                        let picking = self.picking;
                        let mut transit = transit.clone();
                        rect()
                            .padding(if TOUCH { 9.0f32 } else { 6.0f32 })
                            .corner_radius(18.0f32)
                            .background(if picking { ACCENT } else { Color::TRANSPARENT })
                            .cursor(CursorIcon::Pointer)
                            .on_press(move |_: Event<PressEventData>| {
                                haptic(Haptic::Press);
                                if picking {
                                    transit.stop_picking();
                                } else {
                                    transit.start_picking(field);
                                }
                            })
                            .child(icon(
                                lucide::crosshair(),
                                if picking {
                                    Color::WHITE
                                } else if self.active {
                                    ACCENT
                                } else {
                                    theme::text_faint()
                                },
                                if TOUCH { 20.0 } else { 16.0 },
                            ))
                    }),
            )
            .maybe(!suggestions.is_empty(), |r| {
                r.child(
                    rect()
                        .vertical()
                        .width(Size::fill())
                        .margin((4.0f32, 0.0f32, 0.0f32, 0.0f32))
                        .padding(4.0f32)
                        .corner_radius(10.0f32)
                        .background(theme::surface())
                        .border(
                            Border::new()
                                .fill(theme::divider())
                                .width(1.0)
                                .alignment(BorderAlignment::Inner),
                        )
                        .children(suggestions),
                )
            })
    }

    fn render_key(&self) -> DiffKey {
        let field = match self.field {
            Field::From => 0,
            Field::To => 1,
            Field::Stop(index) => 2 + index,
        };
        diff_key((field, endpoint_key(&self.endpoint)))
    }
}

#[derive(Clone, PartialEq)]
enum PlanLoad {
    Loading,
    Ready(Vec<Itinerary>),
    Failed,
}

/// Itineraries between two set endpoints. Keyed by their positions and `when`, so changing
/// either replans (renaming one, as a map pick's address comes in, doesn't).
#[derive(PartialEq)]
struct Itineraries {
    from: Endpoint,
    to: Endpoint,
    when: When,
    /// Taking a bike along (see `journey::plan`).
    with_bike: bool,
}

impl Component for Itineraries {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        // The sheet's scroll position, for its pull-to-close (see `SheetScroll`).
        let scroll = use_consume::<SheetScroll>();
        // Below full height on a phone, dragging the list moves the sheet instead.
        let compact = use_screen().compact;
        let sheet = use_try_consume::<SheetState>();
        let content_scrolls = !compact || sheet.is_none_or(|sheet| sheet.content_scrolls());
        let transit = use_consume::<TransitController>();
        let state = use_state(|| PlanLoad::Loading);
        let selected = use_state(|| 0usize);
        // With a bike: no vehicle on the way known to take bikes, so these may not.
        let mut unconfirmed = use_state(|| false);

        use_hook({
            let (from, to, when) = (self.from.clone(), self.to.clone(), self.when);
            let with_bike = self.with_bike;
            let mut state = state;
            let mut map = transit.map.clone();
            move || {
                spawn(async move {
                    match journey::plan(
                        (from.lat, from.lon),
                        (to.lat, to.lon),
                        from.name.clone(),
                        to.name.clone(),
                        when,
                        with_bike,
                    )
                    .await
                    {
                        Ok((mut itineraries, bikes_unknown)) => {
                            unconfirmed.set(bikes_unknown);
                            trip::sort(&mut itineraries, when);
                            if let Some(first) = itineraries.first() {
                                show_on_map(&mut map, journey_overlay(first));
                            }
                            state.set(PlanLoad::Ready(itineraries));
                        }
                        Err(err) => {
                            log::warn!("[transit] plan failed: {err:?}");
                            state.set(PlanLoad::Failed);
                        }
                    }
                    map.platform.request_redraw();
                });
            }
        });

        let now = now_unix();
        let current = *selected.read();
        // The chosen itinerary's steps, in place of the list.
        if *transit.trip_open.read()
            && let PlanLoad::Ready(itineraries) = &*state.read()
            && let Some(itinerary) = itineraries.get(current)
        {
            return TripDetail {
                itinerary: itinerary.clone(),
                origin: self.from.name.clone(),
                destination: self.to.name.clone(),
                now,
                content_scrolls,
            }
            .into_element();
        }

        let body: Vec<Element> = match &*state.read() {
            PlanLoad::Loading => (0..3).map(|_| trip::placeholder_card()).collect(),
            PlanLoad::Failed => vec![status_line(
                icon(lucide::circle_alert(), theme::text_faint(), 16.0).into_element(),
                "Couldn't plan this journey",
            )],
            PlanLoad::Ready(itineraries) if itineraries.is_empty() => {
                // A short trip has no public transport because walking beats it: offer the walk
                // rather than a dead end, but leave the switch to the user's tap.
                let straight = crate::components::navigation::geo::distance_m(
                    (self.from.lon, self.from.lat),
                    (self.to.lon, self.to.lat),
                );
                if straight < WALKABLE_M {
                    let mut mode = transit.mode;
                    // Straight line stretched for streets, at a 4.8 km/h pace.
                    let seconds = (straight * 1.3 / (4.8 / 3.6)) as i64;
                    vec![
                        rect()
                            .horizontal()
                            .cross_align(Alignment::Center)
                            .spacing(10.0)
                            .padding((tap_padding(10.0), 12.0))
                            .corner_radius(18.0f32)
                            .background(theme::surface_alt())
                            .cursor(CursorIcon::Pointer)
                            .on_press(move |_: Event<PressEventData>| {
                                haptic(Haptic::Toggle);
                                mode.set(TravelMode::Walk);
                            })
                            .child(icon(lucide::footprints(), ACCENT, 18.0))
                            .child(
                                label()
                                    .text(format!(
                                        "No public transport needed · Walk {}",
                                        duration_text(seconds.max(60))
                                    ))
                                    .font_size(text_size(14.0))
                                    .font_weight(FontWeight::BOLD)
                                    .color(theme::text_muted()),
                            )
                            .into_element(),
                    ]
                } else {
                    vec![status_line(
                        icon(lucide::circle_alert(), theme::text_faint(), 16.0).into_element(),
                        "No public transport route found",
                    )]
                }
            }
            PlanLoad::Ready(itineraries) => {
                let tags = trip::tags(itineraries);
                let note = (*unconfirmed.read()).then(|| {
                    rect()
                        .horizontal()
                        .cross_align(Alignment::Center)
                        .spacing(6.0)
                        .margin((0.0f32, 4.0f32, 10.0f32, 4.0f32))
                        .child(icon(lucide::info(), theme::text_faint(), 14.0))
                        .child(
                            label()
                                .text("Which vehicles take bikes isn't known here: check before boarding.")
                                .font_size(text_size(12.0))
                                .color(theme::text_muted()),
                        )
                        .into_element()
                });
                note.into_iter()
                    .chain(itineraries
                    .iter()
                    .zip(tags)
                    .enumerate()
                    .map(|(index, (itinerary, tag))| {
                        let overlay = journey_overlay(itinerary);
                        let mut selected = selected;
                        let mut transit = transit.clone();
                        let sheet = sheet.filter(|_| compact);
                        trip::itinerary_card(itinerary, tag, index == current, now, move || {
                            selected.set(index);
                            transit.trip_open.set(true);
                            // Opened from the full-height list (phone): down to half height,
                            // so the trip shows on the map above its steps.
                            if let Some(mut sheet) = sheet
                                && sheet.peek_detent() == Detent::Full
                            {
                                sheet.set_detent(Detent::Half);
                            }
                            show_on_map(&mut transit.map, overlay.clone());
                        })
                    }))
                    .collect()
            }
        };

        scroll
            .track(ScrollView::new())
            .drag_scrolling(content_scrolls)
            .height(Size::fill())
            .direction(Direction::vertical())
            .margin((12.0f32, 0.0f32, 0.0f32, 0.0f32))
            .child(scroll.marker())
            .children(body)
            .child(
                rect()
                    .cursor(CursorIcon::Pointer)
                    .margin((8.0f32, 0.0f32, 16.0f32, 0.0f32))
                    .on_press(|_: Event<PressEventData>| crate::mobile::open_url(api::SOURCES_URL))
                    .child(
                        label()
                            .text("Routes: Transitous · data sources")
                            .font_size(text_size(11.0))
                            .color(LINK),
                    ),
            )
            .into_element()
    }

    fn render_key(&self) -> DiffKey {
        let position =
            |endpoint: &Endpoint| ((endpoint.lat * 1e6) as i64, (endpoint.lon * 1e6) as i64);
        diff_key((
            "itineraries",
            position(&self.from),
            position(&self.to),
            self.when,
            self.with_bike,
        ))
    }
}
