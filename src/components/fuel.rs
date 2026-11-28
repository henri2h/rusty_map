//! Fuel stations as a map layer (beside the EV chargers'): those in view, with the price of the
//! remembered fuel (see `navigation::along::Fuel`), coloured from cheapest to dearest among
//! them, from the government's live feed (`prix-carburants`); their brands from OpenStreetMap.
//! A tap shows the station's prices in the drawer.

use std::{rc::Rc, time::Duration};

use freya::prelude::*;
use map_component::{
    IconGlyph, MapController, MapItem, MapLayer,
    util::{
        tiles::{FetchError, background_delay, client},
        viewport::{Viewport, world_to_lonlat},
    },
};

use crate::components::{
    navigation::{
        NavigationController,
        along::{FUEL_API, Fuel},
        geo::distance_m,
    },
    place::PlaceController,
    search::util::search,
    transit::on_background,
};

/// The map layer's id (see `MapController::set_layer`).
pub const FUEL_LAYER: u64 = 0x6675_656c; // "fuel"
/// Stations are only looked up this close in: further out, a view holds thousands.
const MIN_ZOOM: f32 = 11.0;
/// Prices are written beside the stations from this zoom.
const PRICES_ZOOM: f32 = 13.0;
/// A moved view is looked up once it's settled this long.
const SETTLE: Duration = Duration::from_millis(600);
/// At most this many stations in view.
const LIMIT: u32 = 100;

/// One station, as the feed and OpenStreetMap describe it.
#[derive(Clone, Debug, PartialEq)]
pub struct FuelStation {
    pub id: u64,
    pub lat: f64,
    pub lon: f64,
    pub address: String,
    pub town: String,
    /// Fuels sold, with their price (€/L) and when it was last changed.
    pub prices: Vec<(Fuel, f64, Option<String>)>,
    pub brand: Option<String>,
    /// Open round the clock (an automated pump).
    pub automat: bool,
}

impl FuelStation {
    pub fn price(&self, fuel: Fuel) -> Option<f64> {
        self.prices
            .iter()
            .find(|(sold, _, _)| *sold == fuel)
            .map(|(_, price, _)| *price)
    }

    pub fn title(&self) -> String {
        self.brand.clone().unwrap_or_else(|| "Fuel station".to_string())
    }
}

/// The layer's state, provided as context by `HomePage`.
#[derive(Clone, Copy, PartialEq)]
pub struct FuelStations {
    /// The layer is shown (the map toggle).
    pub enabled: State<bool>,
    /// The stations last found in view.
    pub list: State<Rc<Vec<FuelStation>>>,
}

impl FuelStations {
    /// A hook — call it directly from a component's `render()` body.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            enabled: use_state(|| false),
            list: use_state(|| Rc::new(Vec::new())),
        }
    }

    /// The station behind a map item id (its index in [`Self::list`]).
    pub fn by_item(&self, id: u64) -> Option<FuelStation> {
        self.list.peek().get(id as usize).cloned()
    }
}

/// While mounted (the toggle is on): looks up the stations in view as it moves and draws them.
/// Renders nothing.
#[derive(PartialEq)]
pub struct FuelLayer {
    pub stations: FuelStations,
    pub map: MapController,
    pub places: PlaceController,
}

impl Component for FuelLayer {
    fn render(&self) -> impl IntoElement {
        let nav = use_consume::<NavigationController>();
        let fuel = nav.fuel;
        let task = use_state::<Option<TaskHandle>>(|| None);
        // Each settled view: its stations.
        use_side_effect({
            let map = self.map.clone();
            let mut list = self.stations.list;
            let mut task = task;
            move || {
                let (center, zoom) = (*map.center.read(), *map.zoom.read());
                if let Some(handle) = task.peek().as_ref() {
                    handle.cancel();
                }
                if zoom < MIN_ZOOM {
                    list.set(Rc::new(Vec::new()));
                    return;
                }
                let size = map.viewport_size.peek().size;
                let viewport = Viewport::new(center, zoom, map.style.borrow().max_real_zoom);
                let corner = |x: f32, y: f32| {
                    let (wx, wy) = viewport.screen_to_world(x, y);
                    world_to_lonlat(wx, wy)
                };
                let (west, north) = corner(0.0, 0.0);
                let (east, south) = corner(size.width, size.height);
                task.set(Some(spawn(async move {
                    background_delay(SETTLE).await;
                    match stations_in((south, west, north, east)).await {
                        Ok(found) => list.set(Rc::new(found)),
                        Err(err) => log::warn!("[fuel] stations failed: {err:?}"),
                    }
                })));
            }
        });
        // Drawn: dots from green (cheapest in view) to red, and prices once close enough.
        use_side_effect({
            let list = self.stations.list;
            let mut map = self.map.clone();
            move || {
                let list = list.read().clone();
                let fuel = *fuel.read();
                let zoom = *map.zoom.read();
                let prices: Vec<f64> = list.iter().filter_map(|station| station.price(fuel)).collect();
                let (low, high) = prices
                    .iter()
                    .fold((f64::MAX, f64::MIN), |(low, high), price| (low.min(*price), high.max(*price)));
                let mut items = Vec::new();
                for (index, station) in list.iter().enumerate() {
                    let price = station.price(fuel);
                    let color = match price {
                        Some(price) if high > low => price_color((price - low) / (high - low)),
                        Some(_) => price_color(0.0),
                        None => Color::from_rgb(120, 124, 130),
                    };
                    items.push(MapItem::icon_lonlat(
                        index as u64,
                        station.lon,
                        station.lat,
                        IconGlyph::Dot,
                        0.0,
                        color,
                        20.0,
                    ));
                    if zoom >= PRICES_ZOOM
                        && let Some(price) = price
                    {
                        // Just under the dot.
                        items.push(MapItem::label_lonlat(
                            station.lon,
                            station.lat - 0.00018 * 2f64.powf(16.0 - zoom as f64),
                            format!("{price:.3}"),
                            color,
                            12.0,
                        ));
                    }
                }
                map.set_layer(MapLayer::new(FUEL_LAYER, items));
            }
        });
        use_drop({
            let mut map = self.map.clone();
            move || map.remove_layer(FUEL_LAYER)
        });
        rect()
    }
}

/// From green (`share` 0, the cheapest) through amber to red (1, the dearest).
fn price_color(share: f64) -> Color {
    let share = share.clamp(0.0, 1.0);
    let (from, to, t) = if share < 0.5 {
        ((24.0, 128.0, 56.0), (230.0, 150.0, 0.0), share * 2.0)
    } else {
        ((230.0, 150.0, 0.0), (197.0, 34.0, 31.0), share * 2.0 - 1.0)
    };
    let mix = |a: f64, b: f64| (a + (b - a) * t).round() as u8;
    Color::from_rgb(mix(from.0, to.0), mix(from.1, to.1), mix(from.2, to.2))
}

/// The stations within `(south, west, north, east)`, with their brands.
async fn stations_in(
    (south, west, north, east): (f64, f64, f64, f64),
) -> Result<Vec<FuelStation>, FetchError> {
    let filter = format!("in_bbox(geom, {south}, {west}, {north}, {east})");
    let json: serde_json::Value = on_background(async move {
        let response = client()
            .get(FUEL_API)
            .query(&[("where", filter), ("limit", LIMIT.to_string())])
            .send()
            .await
            .map_err(FetchError::Network)?;
        if !response.status().is_success() {
            return Err(FetchError::Http(response.status().as_u16()));
        }
        let text = response.text().await.map_err(FetchError::Network)?;
        serde_json::from_str(&text).map_err(|_| FetchError::InvalidData)
    })
    .await?;
    let mut stations: Vec<FuelStation> = json["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|record| {
            let lon = record["geom"]["lon"].as_f64()?;
            let lat = record["geom"]["lat"].as_f64()?;
            let prices = Fuel::ALL
                .into_iter()
                .filter_map(|fuel| {
                    let price = record[fuel.field()].as_f64()?;
                    let updated = record[fuel.field().replace("_prix", "_maj")]
                        .as_str()
                        .map(|date| date.chars().take(10).collect());
                    Some((fuel, price, updated))
                })
                .collect();
            Some(FuelStation {
                id: record["id"].as_u64().unwrap_or_default(),
                lat,
                lon,
                address: record["adresse"].as_str().unwrap_or_default().to_string(),
                town: record["ville"].as_str().unwrap_or_default().to_string(),
                prices,
                brand: None,
                automat: record["horaires_automate_24_24"].as_str() == Some("Oui"),
            })
        })
        .collect();
    // Brands: the OpenStreetMap fuel stations in the same view, by position.
    if !stations.is_empty() {
        let center = ((west + east) / 2.0, (south + north) / 2.0);
        if let Ok(found) =
            search::search_category(&["amenity.fuel"], ((west, south), (east, north)), center).await
        {
            for station in &mut stations {
                station.brand = found
                    .iter()
                    .filter(|result| !result.name.is_empty())
                    .map(|result| (distance_m((result.lon, result.lat), (station.lon, station.lat)), result))
                    .filter(|(distance, _)| *distance <= 150.0)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, result)| result.name.clone());
            }
        }
    }
    Ok(stations)
}
