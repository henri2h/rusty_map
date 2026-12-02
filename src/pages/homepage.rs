use crate::components::theme;
use std::time::{Duration, Instant};

use freya::{icons::lucide, prelude::*};
use map_component::{
    Insets, MapComponent, MapController, MapTap, TappedFeature, TappedLine, UserLocation,
    util::viewport::{Viewport, lonlat_to_world, world_to_lonlat},
};

use super::{
    favorites::FavoritesPage,
    settings::{SettingsOpen, SettingsPage},
};

use crate::{
    location::{self, Reading},
    mobile::{Haptic, Screen, haptic, is_back, use_provide_screen, use_screen},
};

use crate::components::{
    charging::{ChargerLayer, Chargers},
    fuel::{FUEL_LAYER, FuelLayer, FuelStations},
    favorites::Favorites,
    layers::{BikeLegend, LayersButton, LayersModal, MapLayer},
    map_view::use_remembered_view,
    navigation::{
        NavigationController,
        along::AlongKind,
        ui::{
            ALONG_LAYER, AlongPanel, NavigationBanner, NavigationBar, ParkingChip, RecenterChip,
            StopOfferCard,
            ClimbChip, CompassButton, RoadPill, SpeedPanel, TurnList, compass_face,
        },
    },
    place::PlaceController,
    search::{SearchController, SearchPanel, pick_result},
    transit::{Endpoint, Field, TransitController},
    trips::{ParkedTripChip, RecordingChip, ShownTrip, TripOnMap, TripShown},
};

#[derive(PartialEq)]
pub struct HomePage {}

impl Component for HomePage {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let controller = MapController::new();
        let places = PlaceController::new();
        let search = SearchController::new();
        let transit = TransitController::new(controller.clone());
        let navigation = NavigationController::new(controller.clone());
        use_provide_context({
            let navigation = navigation.clone();
            move || navigation
        });
        // Only start and end re-render the page, not every fix while guided.
        let navigating = use_memo({
            let navigation = navigation.clone();
            move || navigation.is_active()
        });
        let navigating = *navigating.read();
        let favorites = Favorites::new();
        use_provide_context(move || favorites);
        // The saved view first: the Auto theme tells night from day where the map is.
        use_remembered_view(&controller);
        // The kind of place the map was last limited to (see the layers sheet).
        use_hook({
            let mut map = controller.clone();
            move || map.set_poi_group(crate::components::layers::load_poi_group())
        });
        crate::components::theme::use_map_theme(&controller);
        crate::components::vehicle::use_provide_vehicle();
        let chargers = Chargers::new();
        let chargers_on = *chargers.enabled.read();
        let fuel_stations = FuelStations::new();
        let fuel_on = *fuel_stations.enabled.read();
        use_provide_screen(controller.viewport_size);
        let layers_open = use_state(|| false);
        let settings_open = use_state(|| false);
        // The search box's settings button opens it.
        use_provide_context(move || SettingsOpen(settings_open));
        // A recorded trip picked in Settings, drawn on the map.
        let shown_trip = use_state(|| None::<TripShown>);
        use_provide_context(move || ShownTrip(shown_trip));
        // Trip recording left on at the last launch goes on.
        use_hook(crate::recording::resume);
        let bikes_on = controller.bikes;
        let location_mode = use_state(|| LocationMode::Off);
        // Browsing: the map turned with the phone (see `MapCompass`).
        let heading_up = use_state(|| false);
        let layers_map = controller.clone();
        let layers = vec![
            MapLayer {
                name: "Transport",
                icon: lucide::train_front(),
                color: Color::from_rgb(30, 91, 216),
                enabled: controller.transit,
            },
            MapLayer {
                name: "Bikes",
                icon: lucide::bike(),
                color: Color::from_rgb(30, 150, 75),
                enabled: controller.bikes,
            },
            MapLayer {
                name: "Chargers",
                icon: lucide::zap(),
                color: Color::from_rgb(24, 128, 56),
                enabled: chargers.enabled,
            },
            MapLayer {
                name: "Fuel stations",
                icon: lucide::fuel(),
                color: Color::from_rgb(230, 124, 0),
                enabled: fuel_stations.enabled,
            },
        ];
        // Drawer sections (a departure row, a place's Directions button) reach it from deep in
        // the tree.
        use_provide_context({
            let transit = transit.clone();
            move || transit
        });

        // Mirror the selected place's pin onto the map.
        use_side_effect({
            let mut marker = controller.marker_world;
            let platform = controller.platform.clone();
            let selected = places.selected_place;
            move || {
                let world = selected.read().as_ref().and_then(|p| p.marker_world);
                if *marker.peek() != world {
                    marker.set(world);
                    platform.request_redraw();
                }
            }
        });

        rect()
            .child(
                MapComponent::new(controller.clone())
                    .width(Size::percent(100.))
                    .height(Size::percent(100.))
                    // While planning a journey, taps choose its start/destination instead of
                    // selecting things.
                    .on_place_tapped({
                        let mut places = places.clone();
                        let mut search = search.clone();
                        let mut transit = transit.clone();
                        let platform = controller.platform.clone();
                        move |tap: TappedFeature| {
                            if *transit.planner_open.peek() {
                                if *transit.picking.peek() {
                                    haptic(Haptic::Select);
                                    transit.set_endpoint(Endpoint {
                                        name: tap.title.clone(),
                                        lat: tap.lat,
                                        lon: tap.lon,
                                    });
                                }
                                return;
                            }
                            haptic(Haptic::Select);
                            transit.close_view();
                            search.reset(tap.title.clone());
                            places.select_tap(tap, platform.clone());
                        }
                    })
                    // A tap on empty map closes whatever the drawer shows; a long press (or a
                    // right-click) drops a pin there with its coordinates and address. A stray
                    // tap on the map no longer opens a sheet about nowhere in particular.
                    // A fuel station of its layer: its prices in the drawer.
                    .on_item_tapped({
                        let mut places = places.clone();
                        let mut search = search.clone();
                        let mut transit = transit.clone();
                        let along = navigation.clone();
                        move |(layer, item): (u64, u64)| {
                            // A pin of the stop panel's list: the same as tapping its row.
                            if layer == ALONG_LAYER {
                                let mut nav = along.clone();
                                let place = nav.along_places.peek().get(item as usize).cloned();
                                if let Some(place) = place {
                                    haptic(Haptic::Select);
                                    let stop = Endpoint {
                                        name: place.brand.clone().unwrap_or(place.name.clone()),
                                        lat: place.lat,
                                        lon: place.lon,
                                    };
                                    // Under its brand, the station's own name says where it is.
                                    let detail = place
                                        .brand
                                        .as_ref()
                                        .map(|_| place.name.clone())
                                        .or_else(|| Some(place.detail.clone()).filter(|d| !d.is_empty()));
                                    let parking = *nav.panel.peek() == Some(AlongKind::Parking);
                                    nav.offer_stop(stop, detail, parking);
                                }
                                return;
                            }
                            if layer != FUEL_LAYER {
                                return;
                            }
                            let Some(station) = fuel_stations.by_item(item) else {
                                return;
                            };
                            if *transit.planner_open.peek() {
                                if *transit.picking.peek() {
                                    haptic(Haptic::Select);
                                    transit.set_endpoint(Endpoint {
                                        name: station.title(),
                                        lat: station.lat,
                                        lon: station.lon,
                                    });
                                }
                                return;
                            }
                            haptic(Haptic::Select);
                            transit.close_view();
                            search.reset(station.title());
                            places.select_fuel_station(&station);
                        }
                    })
                    .on_marker_tapped({
                        let mut places = places.clone();
                        let mut search = search.clone();
                        let mut transit = transit.clone();
                        move |id: u64| {
                            let Some(charger) = chargers.by_marker(id) else {
                                return;
                            };
                            if *transit.planner_open.peek() {
                                if *transit.picking.peek() {
                                    haptic(Haptic::Select);
                                    transit.set_endpoint(Endpoint {
                                        name: charger.name.clone(),
                                        lat: charger.lat,
                                        lon: charger.lon,
                                    });
                                }
                                return;
                            }
                            haptic(Haptic::Select);
                            transit.close_view();
                            search.reset(charger.name.clone());
                            places.select_charger(&charger);
                        }
                    })
                    // A search result pin: shown like picking its row.
                    .on_pin_tapped({
                        let mut places = places.clone();
                        let mut search = search.clone();
                        let mut transit = transit.clone();
                        let map = controller.clone();
                        move |index: u64| {
                            let Some(result) = search.results.peek().get(index as usize).cloned()
                            else {
                                return;
                            };
                            if *transit.planner_open.peek() {
                                return;
                            }
                            haptic(Haptic::Select);
                            transit.close_view();
                            pick_result(&result, &map, &mut places, &mut search);
                        }
                    })
                    .on_map_tapped({
                        let navigation_for_taps = navigation.clone();
                        let mut places = places.clone();
                        let mut search = search.clone();
                        let mut transit = transit.clone();
                        let platform = controller.platform.clone();
                        move |tap: MapTap| {
                            // Guiding, picking a stop on the map: this is it.
                            let mut nav = navigation_for_taps.clone();
                            if *nav.picking_stop.peek() {
                                haptic(Haptic::Select);
                                nav.offer_stop(
                                    Endpoint {
                                        name: "Stop on the map".to_string(),
                                        lat: tap.lat,
                                        lon: tap.lon,
                                    },
                                    None,
                                    false,
                                );
                                return;
                            }
                            if *transit.planner_open.peek() {
                                if *transit.picking.peek() {
                                    haptic(Haptic::Select);
                                    transit.set_map_point(tap.lat, tap.lon);
                                }
                                return;
                            }
                            transit.close_view();
                            search.reset(String::new());
                            if tap.secondary {
                                haptic(Haptic::Select);
                                places.select_point(
                                    tap.lat,
                                    tap.lon,
                                    search.query,
                                    platform.clone(),
                                );
                            } else {
                                places.clear();
                            }
                        }
                    })
                    .on_line_tapped({
                        let mut places = places.clone();
                        let mut search = search.clone();
                        let mut transit = transit.clone();
                        move |line: TappedLine| {
                            if *transit.planner_open.peek() {
                                if *transit.picking.peek() {
                                    haptic(Haptic::Select);
                                    transit.set_map_point(line.lat, line.lon);
                                }
                                return;
                            }
                            haptic(Haptic::Select);
                            search.reset(String::new());
                            places.clear();
                            transit.show_track(&line);
                        }
                    }),
            )
            .child(ScaleBar {
                zoom: controller.zoom,
                center: controller.center,
                viewport_size: controller.viewport_size,
            })
            .child(Attribution {})
            // The map controls stay off the screen while guiding: fewer things to read, nothing
            // to hit by mistake.
            .maybe_child((!navigating).then(|| {
                LayersButton {
                    layers: layers.clone(),
                    open: layers_open,
                    top: 12.,
                }
                .into_element()
            }))
            // While guiding, the walk follows the location itself (and offers to re-centre).
            .maybe_child((location::AVAILABLE && !navigating).then(|| {
                LocationButton {
                    map: controller.clone(),
                    mode: location_mode,
                    heading_up,
                }
                .into_element()
            }))
            .maybe_child((!navigating).then(|| {
                MapCompass {
                    map: controller.clone(),
                    heading_up,
                }
                .into_element()
            }))
            .maybe_child(chargers_on.then(|| {
                ChargerLayer {
                    chargers,
                    map: controller.clone(),
                    places: places.clone(),
                }
                .into_element()
            }))
            .maybe_child(fuel_on.then(|| {
                FuelLayer {
                    stations: fuel_stations,
                    map: controller.clone(),
                    places: places.clone(),
                }
                .into_element()
            }))
            .maybe_child((!navigating).then(|| {
                FavoritesButton {
                    favorites,
                    places: places.clone(),
                    search: search.clone(),
                    transit: transit.clone(),
                }
                .into_element()
            }))
            .child(PickBanner {
                transit: transit.clone(),
            })
            // Hidden while guiding: the banner and bottom bar take its place.
            .maybe_child((!navigating).then(|| {
                SearchPanel::new(controller.clone(), places.clone(), search.clone(), transit.clone())
                    .into_element()
            }))
            .child(NavigationBanner {})
            .child(NavigationBar {})
            .child(SpeedPanel {})
            .child(RoadPill {})
            .child(ClimbChip {})
            .child(CompassButton {})
            .child(RecenterChip {})
            .child(ParkingChip {})
            .child(AlongPanel {})
            .child(StopOfferCard {})
            .child(TripOnMap {
                map: controller.clone(),
            })
            .child(RecordingChip {})
            .child(ParkedTripChip {
                transit: transit.clone(),
            })
            .child(TurnList {})
            .child(FavoritesPage {
                map: controller,
                places,
                search,
            })
            .child(SettingsPage {
                open: settings_open,
            })
            .maybe_child((!navigating).then(|| BikeLegend { enabled: bikes_on }.into_element()))
            .child(LayersModal {
                layers,
                open: layers_open,
                top: 12.,
                map: layers_map,
            })
    }
}

/// Shown over the map while waiting for a tap to choose a journey's start or destination:
/// says so, and offers a way out (also Escape).
#[derive(PartialEq)]
struct PickBanner {
    transit: TransitController,
}

impl Component for PickBanner {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        // Hooks before the early return: their count must not change between renders.
        let screen = use_screen();
        let picking = *self.transit.picking.read() && *self.transit.planner_open.read();
        let field = *self.transit.active_field.read();
        if !picking {
            return rect().into_element();
        }
        let text = match (field, cfg!(target_os = "android")) {
            (Field::From, false) => "Click the map to choose the start",
            (Field::To, false) => "Click the map to choose the destination",
            (Field::From, true) => "Tap the map to choose the start",
            (Field::To, true) => "Tap the map to choose the destination",
            (Field::Stop(_), false) => "Click the map to choose the stop",
            (Field::Stop(_), true) => "Tap the map to choose the stop",
        };
        // Centered over the part of the map the drawer doesn't cover; above the bottom sheet in
        // the compact layout.
        let left = if screen.compact {
            12.
        } else {
            PICK_BANNER_LEFT
        };
        let mut cancel = self.transit.clone();
        let mut escape = self.transit.clone();

        rect()
            .position(
                Position::new_absolute()
                    .top(14. + screen.insets.top)
                    .left(left),
            )
            .layer(Layer::Overlay)
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(10.0)
            .padding((6.0f32, 6.0f32, 6.0f32, 14.0f32))
            .corner_radius(20.0f32)
            .background(Color::from_rgb(32, 33, 36))
            .shadow((
                0.0f32,
                2.0f32,
                8.0f32,
                0.0f32,
                Color::from_argb(80, 0, 0, 0),
            ))
            .on_global_key_down(move |e: Event<KeyboardEventData>| {
                if is_back(&e.key) {
                    escape.stop_picking();
                }
            })
            .child(
                SvgViewer::new(lucide::crosshair())
                    .width(Size::px(16.))
                    .height(Size::px(16.))
                    .color(Color::WHITE),
            )
            .child(label().text(text).font_size(13.0).color(Color::WHITE))
            .child(
                rect()
                    .padding((4.0f32, 10.0f32))
                    .corner_radius(14.0f32)
                    .background(Color::from_argb(60, 255, 255, 255))
                    .cursor(CursorIcon::Pointer)
                    .on_press(move |_: Event<PressEventData>| cancel.stop_picking())
                    .child(label().text("Cancel").font_size(12.0).color(Color::WHITE)),
            )
            .into_element()
    }
}

/// Left edge of the picking banner: past the drawer (360 px) plus a margin.
const PICK_BANNER_LEFT: f32 = 384.0;

/// Widest the scale bar may grow, in px.
const SCALE_BAR_MAX_PX: f64 = 100.0;

/// Earth's equatorial circumference in metres (the Web Mercator sphere).
const EARTH_CIRCUMFERENCE_M: f64 = 40_075_016.686;

/// Distance scale, bottom-left, as discreet as the attribution: a bar spanning a round distance
/// (1, 2 or 5 × 10ⁿ m) measured at the bottom of the map, where it sits — Mercator stretches
/// with latitude, so the scale holds along that row. Its own component so that reading `zoom`
/// and `center` subscribes only this label: read from `HomePage::render`, every wheel tick would
/// re-render `HomePage` and diff its whole tree, `MapComponent` included.
#[derive(PartialEq)]
struct ScaleBar {
    zoom: State<f32>,
    center: State<CursorPoint>,
    viewport_size: State<Area>,
}

impl Component for ScaleBar {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let zoom = *self.zoom.read();
        let center = *self.center.read();
        let height = self.viewport_size.read().size.height;
        let screen = use_screen();

        // The pixel-to-world mapping doesn't depend on which real zoom level is fetched, so any
        // ceiling at or above the style's does.
        let viewport = Viewport::new(center, zoom, 30);
        let (world_x, world_y) = viewport.screen_to_world(0.0, height);
        let (_, lat) = world_to_lonlat(world_x, world_y);
        let metres_per_px = EARTH_CIRCUMFERENCE_M * lat.to_radians().cos() / viewport.world_px();
        let (metres, width) = scale_step(metres_per_px);

        rect()
            // A small pill floating above the Android navigation bar, not a slab under it.
            .position(
                Position::new_absolute()
                    .bottom(BOTTOM_CHIP_GAP + screen.insets.bottom)
                    .left(BOTTOM_CHIP_GAP),
            )
            .layer(Layer::Overlay)
            .padding((1.0, 6.0, 3.0, 6.0))
            .corner_radius(BOTTOM_CHIP_RADIUS)
            .background(bottom_chip())
            .child(
                label()
                    .text(distance_label(metres))
                    .font_size(10.0)
                    .color(theme::text_muted()),
            )
            .child(
                rect()
                    .width(Size::px(width))
                    .height(Size::px(4.0))
                    .border(
                        Border::new()
                            .fill(theme::text_muted())
                            .width(BorderWidth {
                                top: 0.0,
                                right: 1.5,
                                bottom: 1.5,
                                left: 1.5,
                            })
                            .alignment(BorderAlignment::Inner),
                    ),
            )
    }
}

/// The longest round distance (1, 2 or 5 × 10ⁿ m) that fits in [`SCALE_BAR_MAX_PX`] at
/// `metres_per_px`, and its width in px.
fn scale_step(metres_per_px: f64) -> (f64, f32) {
    let max_m = (metres_per_px * SCALE_BAR_MAX_PX).max(f64::MIN_POSITIVE);
    let magnitude = 10f64.powf(max_m.log10().floor());
    let metres = [5.0, 2.0, 1.0]
        .into_iter()
        .map(|step| step * magnitude)
        .find(|m| *m <= max_m)
        .unwrap_or(magnitude);
    (metres, (metres / metres_per_px) as f32)
}

/// `metres` as the scale bar shows it: metres below a kilometre, kilometres from there.
fn distance_label(metres: f64) -> String {
    if metres >= 1000.0 {
        format!("{} km", metres / 1000.0)
    } else {
        format!("{metres} m")
    }
}

/// Credits for the map data, bottom-right, as the OpenStreetMap (ODbL) and OpenMapTiles licences
/// require. Each name links to its copyright page.
#[derive(PartialEq)]
struct Attribution {}

impl Component for Attribution {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let link = |text: &'static str, url: &'static str| {
            label()
                .text(text)
                .font_size(10.0)
                .color(theme::text_muted())
                .cursor(CursorIcon::Pointer)
                .on_press(move |_: Event<PressEventData>| crate::mobile::open_url(url))
        };

        let screen = use_screen();
        rect()
            .position(
                Position::new_absolute()
                    .bottom(BOTTOM_CHIP_GAP + screen.insets.bottom)
                    .right(BOTTOM_CHIP_GAP),
            )
            .layer(Layer::Overlay)
            .horizontal()
            .spacing(6.0)
            .padding((2.0, 6.0))
            .corner_radius(BOTTOM_CHIP_RADIUS)
            .background(bottom_chip())
            .child(link("© OpenMapTiles", "https://openmaptiles.org/"))
            // "© OpenStreetMap" is the short form the OSMF attribution guidelines accept; the
            // full "contributors" line is on the settings page.
            .child(link("© OpenStreetMap", "https://www.openstreetmap.org/copyright"))
    }
}

/// The scale bar's and the attribution's distance from the map's bottom corners (above the
/// navigation bar), and their corners' radius.
const BOTTOM_CHIP_GAP: f32 = 6.0;
const BOTTOM_CHIP_RADIUS: f32 = 6.0;

/// Behind the scale bar and the attribution: lighter than the buttons' [`theme::chip`], so these
/// fine-print labels don't read as controls.
fn bottom_chip() -> Color {
    theme::chip().with_a(200)
}

/// The map's round buttons down the right edge (layers, favorites, compass): their size, the
/// distance from one's top to the next's, and their icons' size.
pub const MAP_BUTTON: f32 = if crate::mobile::TOUCH { 46.0 } else { 38.0 };
pub const MAP_BUTTON_STEP: f32 = MAP_BUTTON + 10.0;
pub const MAP_ICON: f32 = if crate::mobile::TOUCH { 21.0 } else { 18.0 };

/// Map control opening the favorites page.
#[derive(PartialEq)]
struct FavoritesButton {
    favorites: Favorites,
    places: PlaceController,
    search: SearchController,
    transit: TransitController,
}

impl Component for FavoritesButton {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let mut page_open = self.favorites.page_open;
        let mut places = self.places.clone();
        let mut search = self.search.clone();
        let mut transit = self.transit.clone();
        let screen = use_screen();
        rect()
            .position(
                Position::new_absolute()
                    .top(12. + MAP_BUTTON_STEP + screen.controls_top())
                    .right(12.),
            )
            .layer(Layer::Overlay)
            .width(Size::px(MAP_BUTTON))
            .height(Size::px(MAP_BUTTON))
            .corner_radius(MAP_BUTTON / 2.0)
            .center()
            .background(theme::chip())
            .shadow((
                0.0f32,
                1.0f32,
                4.0f32,
                0.0f32,
                Color::from_argb(60, 0, 0, 0),
            ))
            .cursor(CursorIcon::Pointer)
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(6.0)
            // Closes the drawer first: a transit view open in it would keep the page hidden
            // (see `FavoritesPage`), and the page replaces whatever was being looked at.
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Press);
                transit.close_view();
                transit.close_planner();
                search.reset(String::new());
                places.clear();
                page_open.set(true);
            })
            .a11y_alt("Favorites")
            .child(
                SvgViewer::new(lucide::star())
                    .width(Size::px(MAP_ICON))
                    .height(Size::px(MAP_ICON))
                    .color(Color::from_rgb(242, 153, 0)),
            )
    }
}

/// What the location control does: nothing yet, keep the map centred on the device, or only
/// show the device's dot (after the user panned away while following).
#[derive(Clone, Copy, PartialEq)]
pub enum LocationMode {
    Off,
    Follow,
    Show,
}

/// A second tap this soon after the first makes a double tap.
const DOUBLE_TAP: Duration = Duration::from_millis(350);
/// Zoom a double tap goes to (or this much closer, when already past it).
const FOLLOW_ZOOM: f32 = 16.0;
const FOLLOW_ZOOM_STEP: f32 = 2.0;

/// Map control showing the device's position, bottom-right. A tap centres the map on it and
/// follows it; another tap while following switches north up ↔ the way the phone faces (as
/// the compass does, see [`MapCompass`]). A double tap also zooms in. Panning the map stops
/// following but keeps the dot. Location stays on once started (`MainActivity` pauses it while
/// the app is in the background).
#[derive(PartialEq)]
struct LocationButton {
    map: MapController,
    mode: State<LocationMode>,
    /// The map turned with the phone (shared with [`MapCompass`]).
    heading_up: State<bool>,
}

impl Component for LocationButton {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let mut mode = self.mode;
        let mut heading_up = self.heading_up;
        // Where the last recentre left the map; `None` until the first one since following
        // started.
        let mut followed_to = use_state(|| None::<CursorPoint>);
        // A double tap before the first fix: zoom in once it arrives.
        let mut zoom_on_fix = use_state(|| false);
        let mut last_tap = use_state(|| None::<Instant>);
        let reading = use_location_reading(self.map.clone(), mode, followed_to, zoom_on_fix);
        let current = *mode.read();

        let (svg, color) = match current {
            LocationMode::Off => (lucide::locate(), theme::text_muted()),
            LocationMode::Follow if *heading_up.read() => {
                (lucide::compass(), Color::from_rgb(26, 115, 232))
            }
            LocationMode::Follow => (lucide::locate_fixed(), Color::from_rgb(26, 115, 232)),
            LocationMode::Show => (lucide::locate(), Color::from_rgb(26, 115, 232)),
        };
        let mut map = self.map.clone();

        rect()
            .position(
                Position::new_absolute()
                    .bottom(36. + screen.insets.bottom)
                    .right(12.),
            )
            .layer(Layer::Overlay)
            // The same round button as the controls down the right edge.
            .width(Size::px(MAP_BUTTON))
            .height(Size::px(MAP_BUTTON))
            .center()
            .corner_radius(MAP_BUTTON / 2.0)
            .background(theme::chip())
            .shadow((
                0.0f32,
                1.0f32,
                4.0f32,
                0.0f32,
                Color::from_argb(60, 0, 0, 0),
            ))
            .cursor(CursorIcon::Pointer)
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Toggle);
                let now = Instant::now();
                let double = last_tap
                    .peek()
                    .is_some_and(|at| now.duration_since(at) < DOUBLE_TAP);
                // A third fast tap starts over rather than making another double.
                last_tap.set((!double).then_some(now));

                if current == LocationMode::Off {
                    location::set_tracking(true);
                }
                // Following already (and a single tap): north up ↔ turned with the phone.
                if current == LocationMode::Follow && !double {
                    let on = !*heading_up.peek();
                    set_heading_up(&mut map, &mut heading_up, on);
                }
                mode.set(LocationMode::Follow);
                match *reading.peek() {
                    Reading::Fix(fix) => {
                        let zoom = double.then(|| closer_zoom(&map));
                        follow(&mut map, fix, screen, zoom);
                        followed_to.set(Some(*map.center.peek()));
                    }
                    // Centres on the first fix (see `use_location_reading`).
                    _ => zoom_on_fix.set(double),
                }
            })
            .child(
                SvgViewer::new(svg)
                    .width(Size::px(MAP_ICON))
                    .height(Size::px(MAP_ICON))
                    .color(color),
            )
    }
}

/// Mirrors each reading onto the map: moves the dot, and while following recentres on it —
/// unless the map moved since the last recentre, meaning the user panned away, which drops
/// following to only showing.
fn use_location_reading(
    mut map: MapController,
    mut mode: State<LocationMode>,
    mut followed_to: State<Option<CursorPoint>>,
    mut zoom_on_fix: State<bool>,
) -> State<Reading> {
    let reading = location::use_reading();
    let screen = use_consume::<Memo<Screen>>();
    // Where the map opened, until the first fix: if it is still there then, the app centres on
    // the fix as if the control had been tapped; once the user has moved the map it only shows.
    let mut opened_at = use_state(|| Some(*map.center.peek()));
    use_side_effect(move || match *reading.read() {
        Reading::Fix(fix) => {
            map.set_user_location(Some(UserLocation::from_lonlat(
                fix.lon,
                fix.lat,
                fix.accuracy_m,
                fix.bearing,
            )));
            let mut following = *mode.peek();
            // Located at start (see `MainActivity.onCreate`): follow the dot from where the map
            // opened, else the control only shows it is there.
            if following == LocationMode::Off {
                let untouched = opened_at
                    .peek()
                    .is_some_and(|at| *map.center.peek() == at);
                opened_at.set(None);
                if !untouched {
                    mode.set(LocationMode::Show);
                    return;
                }
                following = LocationMode::Follow;
                mode.set(following);
                // The map opens far out: come down to the streets around the dot.
                if *map.zoom.peek() < FOLLOW_ZOOM {
                    zoom_on_fix.set(true);
                }
            }
            opened_at.set(None);
            if following != LocationMode::Follow {
                return;
            }
            let panned = followed_to
                .peek()
                .is_some_and(|at| *map.center.peek() != at);
            if panned {
                mode.set(LocationMode::Show);
                return;
            }
            let zoom = (*zoom_on_fix.peek()).then(|| closer_zoom(&map));
            if zoom.is_some() {
                zoom_on_fix.set(false);
            }
            follow(&mut map, fix, *screen.peek(), zoom);
            followed_to.set(Some(*map.center.peek()));
        }
        Reading::Unavailable => {
            log::warn!("location unavailable: permission refused or location turned off");
            mode.set(LocationMode::Off);
            followed_to.set(None);
            zoom_on_fix.set(false);
            map.set_user_location(None);
        }
        Reading::None => {
            followed_to.set(None);
            map.set_user_location(None);
        }
    });
    reading
}

/// Turns the map with the phone (`on`), or back to north up: the motion sensors run only
/// meanwhile.
fn set_heading_up(map: &mut MapController, heading_up: &mut State<bool>, on: bool) {
    location::set_heading_tracking(on);
    heading_up.set(on);
    if !on {
        map.set_rotation(None);
    }
}

/// While [`MapCompass`]'s `heading_up`: turns the map with the phone, about the middle of the
/// map (where [`follow`] keeps the device's dot), and points the dot's arrow the same way.
fn use_compass_turning(mut map: MapController, heading_up: State<bool>) {
    let heading = location::use_heading();
    let screen = use_consume::<Memo<Screen>>();
    use_side_effect(move || {
        let Some(heading) = *heading.read() else {
            return;
        };
        if !*heading_up.peek() || heading.accuracy == location::HeadingAccuracy::Unreliable {
            return;
        }
        let size = map.viewport_size.peek().size;
        let insets = screen.peek().insets;
        let pivot = (
            size.width / 2.0,
            insets.top + (size.height - insets.top - insets.bottom).max(0.0) / 2.0,
        );
        map.set_rotation(Some(map_component::MapRotation {
            bearing: heading.degrees,
            pivot,
        }));
        let location = *map.user_location.peek();
        if let Some(mut location) = location {
            location.bearing = Some(heading.degrees);
            map.set_user_location(Some(location));
        }
    });
}

/// The map's compass, under the map controls: its needle points north on the map. A tap
/// switches north up ↔ the map turned the way the phone faces (where the phone has motion
/// sensors); a map turned by two fingers goes back to north first. Without sensors (desktop) it
/// shows only while the map is turned, to turn it back.
#[derive(PartialEq)]
struct MapCompass {
    map: MapController,
    heading_up: State<bool>,
}

impl Component for MapCompass {
    fn render(&self) -> impl IntoElement {
        theme::use_theme();
        let screen = use_screen();
        let mut heading_up = self.heading_up;
        use_compass_turning(self.map.clone(), heading_up);
        // Back from guiding (which stopped the sensors) still turned with the phone: again.
        use_hook(|| {
            if *heading_up.peek() {
                location::set_heading_tracking(true);
            }
        });
        let rotation = *self.map.rotation.read();
        let turned = *heading_up.read();
        if rotation.is_none() && !location::AVAILABLE {
            return rect().into_element();
        }
        let bearing = rotation.map_or(0.0, |rotation| rotation.bearing);
        let mut map = self.map.clone();
        rect()
            .position(
                Position::new_absolute()
                    .top(12. + 2.0 * MAP_BUTTON_STEP + screen.controls_top())
                    .right(12.),
            )
            .layer(Layer::Overlay)
            .cursor(CursorIcon::Pointer)
            .a11y_alt(if turned || rotation.is_some() { "North up" } else { "Turn with the phone" })
            .on_press(move |_: Event<PressEventData>| {
                haptic(Haptic::Press);
                let on = !turned && rotation.is_none() && location::AVAILABLE;
                set_heading_up(&mut map, &mut heading_up, on);
            })
            .child(compass_face(bearing, MAP_BUTTON, MAP_ICON))
            .into_element()
    }
}

/// Where a double tap zooms to: street level from further out, else a bit closer.
fn closer_zoom(map: &MapController) -> f32 {
    let zoom = *map.zoom.peek();
    if zoom < FOLLOW_ZOOM {
        FOLLOW_ZOOM
    } else {
        zoom + FOLLOW_ZOOM_STEP
    }
}

/// Centres the map on `fix`, below the status bar, at `zoom` (capped by the style), else the
/// current one.
fn follow(map: &mut MapController, fix: location::Fix, screen: Screen, zoom: Option<f32>) {
    let zoom = zoom.unwrap_or(*map.zoom.peek());
    let point = lonlat_to_world(fix.lon, fix.lat);
    map.fit_world_bounds(
        (point, point),
        Insets {
            top: screen.insets.top,
            bottom: screen.insets.bottom,
            ..Insets::default()
        },
        zoom,
    );
}
