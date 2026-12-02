//! POI icon sprites: fetches the style's sprite sheet (disk-cached like tiles/styles), and
//! converts its glyphs into crisp, pre-tinted RGBA atlases once at load — the paint loop then
//! just crops and blits per icon. Also sorts POI kinds into the coloured groups the map draws
//! their pins in (see [`PoiGroup`]).

use std::cell::RefCell;

use bytes::Bytes;
use freya::engine::prelude::{
    Color, ColorType, Data, EncodedImageFormat, Image, ImageInfo, Rect, raster_from_data,
};
use rustc_hash::FxHashMap;

use super::tiles::{FetchError, fetch_bytes_cached, fetch_text_cached};

/// Tint of the icons cut out for UI outside the map (see [`SpriteSheet::icon_png`]): dark, as
/// they sit bare on the light sheet next to dark text. The sheet's glyphs are only used as alpha
/// masks, so every colour comes from here.
const UI_TINT: (u8, u8, u8) = (66, 62, 82);

/// Tint of the map's icons: white, drawn over a disc in their group's colour (see [`PoiGroup`]).
const MAP_TINT: (u8, u8, u8) = (255, 255, 255);

pub struct SpriteSheet {
    /// The map's atlas, glyphs in [`MAP_TINT`].
    pub image: Image,
    /// The same atlas in [`UI_TINT`], for [`Self::icon_png`].
    ui_image: Image,
    /// sprite name (e.g. `icon-bakery`) → source rect in `image`.
    pub index: FxHashMap<String, Rect>,
    /// sprite name → its icon cut out of `image` as a PNG (see [`Self::icon_png`]).
    pngs: RefCell<FxHashMap<String, Option<Bytes>>>,
}

impl SpriteSheet {
    pub fn get(&self, name: &str) -> Option<Rect> {
        self.index.get(name).copied()
    }

    /// Resolves a raw POI kind (e.g. `bakery`) to whatever sprite name this sheet actually uses
    /// — different styles' sprite sheets name icons differently: shortbread's basics sheet uses
    /// `icon-bakery`, OpenMapTiles/osm-bright's uses `bakery_11` (Maki naming, size-suffixed).
    /// Returns the matched sheet name (for stable identity/redraw) plus its source rect.
    pub fn resolve(&self, kind: &str) -> Option<(&str, Rect)> {
        [
            format!("icon-{kind}"),
            format!("{kind}_11"),
            format!("{kind}-11"),
            kind.to_string(),
        ]
        .into_iter()
        .find_map(|name| self.index.get_key_value(&name))
        .map(|(name, rect)| (name.as_str(), *rect))
    }

    /// The sprite for a POI of `kind` (OSM tag value) in `class` (its coarser group): its own
    /// sprite, else a close one the sheet has (see [`SPRITE_ALIASES`]), else the class's. `None`
    /// when none fits: the map then draws no icon rather than a generic dot, which said nothing
    /// of the place and only crowded out icons that do (a named place keeps its name label).
    pub fn resolve_poi(&self, kind: &str, class: Option<&str>) -> Option<(&str, Rect)> {
        let alias = |name: &str| {
            SPRITE_ALIASES
                .iter()
                .find(|(kinds, _)| kinds.contains(&name))
                .and_then(|(_, sprite)| self.resolve(sprite))
        };
        self.resolve(kind)
            .or_else(|| alias(kind))
            .or_else(|| class.and_then(|class| self.resolve(class).or_else(|| alias(class))))
    }

    /// The icon the map draws for a POI of this `kind` (falling back to its coarser `class`, as
    /// the label pass does), as a PNG for UI outside the map canvas — a search result row, say —
    /// plus the sprite name to key an image cache by. Cut out once per sprite, then memoized.
    /// `None` when the sheet has no fitting sprite: UI has better generic icons of its own.
    pub fn icon_png(&self, kind: &str, class: Option<&str>) -> Option<(String, Bytes)> {
        let (name, src) = self.resolve_poi(kind, class)?;
        let png = self
            .pngs
            .borrow_mut()
            .entry(name.to_string())
            .or_insert_with(|| {
                let icon = self
                    .ui_image
                    .make_subset(None, src.round(), Default::default())?;
                let data = icon.encode(None, EncodedImageFormat::PNG, None)?;
                Some(Bytes::copy_from_slice(data.as_bytes()))
            })
            .clone()?;
        Some((name.to_string(), png))
    }
}

/// POI kinds (OSM values, or OpenMapTiles classes) drawn with another kind's sprite when the sheet
/// has none of their own — named as [`SpriteSheet::resolve`] takes them (osm-bright's Maki set).
/// The sheet has no scissors, eye, flower or parking glyph: hairdressers, opticians and the like
/// take the shopping bag (their group colour still tells them from a restaurant), florists the
/// garden's tree, car parks the car.
const SPRITE_ALIASES: &[(&[&str], &str)] = &[
    (
        &[
            "convenience",
            "supermarket",
            "greengrocer",
            "deli",
            "butcher",
            "cheese",
            "farm",
            "seafood",
            "frozen_food",
            "marketplace",
        ],
        "grocery",
    ),
    (&["pastry", "confectionery", "chocolate"], "bakery"),
    (&["coffee", "tea"], "cafe"),
    (&["pub", "biergarten", "nightclub"], "bar"),
    (&["wine", "beverages"], "alcohol_shop"),
    (&["food_court"], "fast_food"),
    (
        &["clothes", "shoes", "boutique", "fashion", "bag"],
        "clothing_store",
    ),
    (
        &[
            "hairdresser",
            "barber",
            "beauty",
            "nails",
            "cosmetics",
            "perfumery",
            "massage",
            "tattoo",
            "jewelry",
            "optician",
            "hearing_aids",
            "hardware",
            "doityourself",
            "mobile_phone",
            "electronics",
            "computer",
            "gift",
            "kiosk",
            "tobacco",
            "dry_cleaning",
        ],
        "shop",
    ),
    (&["florist", "garden_centre"], "garden"),
    (&["books", "stationery", "newsagent"], "library"),
    (
        &[
            "doctors",
            "clinic",
            "healthcare",
            "physician",
            "physiotherapist",
            "nurse",
        ],
        "doctor",
    ),
    (&["nursing_home"], "hospital"),
    (&["chemist"], "pharmacy"),
    (&["atm", "bureau_de_change", "money_transfer"], "bank"),
    (
        &[
            "office",
            "estate_agent",
            "insurance",
            "lawyer",
            "accountant",
            "company",
            "employment_agency",
            "travel_agency",
            "notary",
        ],
        "suitcase",
    ),
    (
        &[
            "hotel",
            "hostel",
            "motel",
            "guest_house",
            "apartment",
            "chalet",
        ],
        "lodging",
    ),
    (
        &[
            "car",
            "car_repair",
            "car_parts",
            "car_rental",
            "car_wash",
            "tyres",
            "motorcycle",
            "parking",
            "motorcycle_parking",
        ],
        "car",
    ),
    (&["bicycle_parking"], "bicycle"),
    (&["charging_station"], "fuel"),
    (&["tram_stop"], "rail_light"),
    (&["subway"], "rail_metro"),
    (&["post_box", "post_office", "parcel_locker"], "post"),
    (&["bus_stop", "bus_station"], "bus"),
    (&["artwork", "arts_centre", "gallery"], "art_gallery"),
    (&["memorial", "monument", "statue"], "monument"),
    (&["christian"], "religious_christian"),
    (&["jewish"], "religious_jewish"),
    (&["muslim"], "religious_muslim"),
    (&["toilets"], "toilet"),
    (&["fountain", "water_point"], "drinking_water"),
    (&["townhall"], "town_hall"),
    (&["kindergarten", "university"], "school"),
    (
        &["sports_centre", "fitness_centre", "athletics", "sports"],
        "pitch",
    ),
    (&["swimming_pool"], "swimming"),
    (&["tourism", "viewpoint", "information"], "information"),
];

/// The kind of place a POI is, for the colour of its pin on the map — so a restaurant, a shop
/// and a doctor read apart at a glance even where the small glyphs don't.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PoiGroup {
    FoodDrink,
    Shop,
    Health,
    Transport,
    /// Sport, parks and nature.
    Leisure,
    /// Sights, culture, worship and places to stay.
    Tourism,
    /// Banks, post, public services, schools and anything not above.
    Services,
}

impl PoiGroup {
    /// The group of a POI of `kind` (OSM tag value) in OpenMapTiles `class`: its kind decides
    /// when listed, else its class (`shop` for most shops), else [`Self::Services`].
    pub fn of(kind: &str, class: Option<&str>) -> Self {
        Self::of_kind(kind)
            .or_else(|| class.and_then(Self::of_kind))
            .unwrap_or(Self::Services)
    }

    fn of_kind(kind: &str) -> Option<Self> {
        Some(match kind {
            "restaurant" | "fast_food" | "food_court" | "cafe" | "coffee" | "bar" | "pub"
            | "biergarten" | "beer" | "nightclub" | "ice_cream" | "bakery" | "pastry"
            | "confectionery" | "chocolate" => Self::FoodDrink,
            "pharmacy" | "chemist" | "hospital" | "clinic" | "nursing_home" | "doctors"
            | "doctor" | "physician" | "dentist" | "veterinary" | "healthcare"
            | "physiotherapist" | "nurse" | "optician" | "hearing_aids" => Self::Health,
            "bus" | "bus_stop" | "bus_station" | "railway" | "station" | "halt" | "tram_stop"
            | "subway" | "entrance" | "aerialway" | "ferry_terminal" | "harbor" | "marina"
            | "airport" | "airfield" | "heliport" | "car" | "car_repair" | "car_parts"
            | "car_rental" | "car_wash" | "taxi" | "fuel" | "charging_station" | "parking"
            | "motorcycle_parking" | "bicycle_parking" | "bicycle" | "bicycle_rental"
            | "motorcycle" | "tyres" => Self::Transport,
            "park" | "garden" | "playground" | "pitch" | "stadium" | "sports_centre"
            | "fitness_centre" | "athletics" | "swimming" | "swimming_pool" | "golf"
            | "dog_park" | "picnic_site" | "campsite" | "zoo" | "water_park" | "beach"
            | "nature_reserve" | "mountain" | "peak" => Self::Leisure,
            "museum" | "art_gallery" | "artwork" | "arts_centre" | "gallery" | "theatre"
            | "cinema" | "music" | "attraction" | "viewpoint" | "castle" | "ruins" | "monument"
            | "memorial" | "information" | "aquarium" | "amusement_park" | "theme_park"
            | "place_of_worship" | "christian" | "jewish" | "muslim" | "lodging" | "hotel"
            | "hostel" | "motel" | "guest_house" | "chalet" => Self::Tourism,
            "shop" | "grocery" | "supermarket" | "convenience" | "greengrocer" | "deli"
            | "butcher" | "cheese" | "seafood" | "marketplace" | "alcohol_shop" | "wine"
            | "beverages" | "clothing_store" | "clothes" | "shoes" | "boutique" | "library"
            | "books" | "hairdresser" | "barber" | "beauty" | "nails" | "cosmetics"
            | "perfumery" | "florist" | "garden_centre" | "jewelry" | "hardware"
            | "doityourself" | "laundry" | "dry_cleaning" => Self::Shop,
            "bank" | "atm" | "bureau_de_change" | "post" | "post_box" | "post_office"
            | "town_hall" | "townhall" | "police" | "fire_station" | "school" | "college"
            | "university" | "kindergarten" | "toilets" | "toilet" | "drinking_water"
            | "office" | "embassy" => Self::Services,
            _ => return None,
        })
    }

    /// Every group, in the order the layers sheet lists them.
    pub const ALL: [PoiGroup; 7] = [
        Self::FoodDrink,
        Self::Shop,
        Self::Health,
        Self::Transport,
        Self::Leisure,
        Self::Tourism,
        Self::Services,
    ];

    /// The group's name for people.
    pub fn label(self) -> &'static str {
        match self {
            Self::FoodDrink => "Food & drink",
            Self::Shop => "Shops",
            Self::Health => "Health",
            Self::Transport => "Transport",
            Self::Leisure => "Leisure",
            Self::Tourism => "Sights",
            Self::Services => "Services",
        }
    }

    /// The pin's colour: saturated enough to tell groups apart and to carry a white glyph
    /// (contrast 3.5–5.8 on the day map); a shade darker at night so the pins don't glare
    /// on the dark map.
    pub fn color(self, dark: bool) -> Color {
        let (day, night) = match self {
            Self::FoodDrink => ((224, 99, 28), (196, 88, 26)),
            Self::Shop => ((58, 111, 216), (55, 98, 189)),
            Self::Health => ((214, 52, 74), (188, 48, 67)),
            Self::Transport => ((82, 103, 127), (77, 95, 117)),
            Self::Leisure => ((46, 139, 71), (42, 122, 64)),
            Self::Tourism => ((138, 76, 194), (122, 70, 170)),
            Self::Services => ((107, 116, 128), (95, 103, 115)),
        };
        let (r, g, b) = if dark { night } else { day };
        Color::from_rgb(r, g, b)
    }
}

/// Fetches and builds the sprite sheet for `base_url` (the style JSON's `sprite` field;
/// `.json`/`.png` suffixes select index and atlas). The double-resolution sheet (`@2x`) first:
/// icons are drawn at a fixed size in dp, which is two to three device pixels each on a phone,
/// and the 1x glyphs blown up that much came out blurred. The 1x sheet when that one can't be
/// had (offline before it was ever cached, or a style that has none). Runs its decode/convert
/// work inline — call from a background task, not the UI thread.
pub async fn load_sprites(base_url: &str) -> Result<SpriteSheet, FetchError> {
    match load_sheet(&format!("{base_url}@2x")).await {
        Ok(sheet) => Ok(sheet),
        Err(err) => {
            log::info!("[sprites] no @2x sheet ({err:?}), using the 1x one");
            load_sheet(base_url).await
        }
    }
}

async fn load_sheet(base_url: &str) -> Result<SpriteSheet, FetchError> {
    let index_json = fetch_text_cached(format!("{base_url}.json")).await?;
    let png = fetch_bytes_cached(format!("{base_url}.png")).await?;

    let index = parse_index(&index_json).ok_or(FetchError::InvalidData)?;
    let image = build_atlas(&png, MAP_TINT).ok_or(FetchError::InvalidData)?;
    let ui_image = build_atlas(&png, UI_TINT).ok_or(FetchError::InvalidData)?;

    Ok(SpriteSheet {
        image,
        ui_image,
        index,
        pngs: RefCell::default(),
    })
}

fn parse_index(json: &str) -> Option<FxHashMap<String, Rect>> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let map = v.as_object()?;

    let mut index = FxHashMap::default();
    for (name, entry) in map {
        let x = entry["x"].as_f64()? as f32;
        let y = entry["y"].as_f64()? as f32;
        let w = entry["width"].as_f64()? as f32;
        let h = entry["height"].as_f64()? as f32;
        index.insert(name.clone(), Rect::from_xywh(x, y, w, h));
    }
    Some(index)
}

/// Decodes the sprite PNG and converts its glyphs into a crisp alpha mask tinted `tint`,
/// premultiplied. Two kinds of sheet come through here: SDF ones, whose alpha is a signed
/// distance (0.5 = glyph edge; blitting it raw shows gray fuzzy squares), and osm-bright's,
/// whose dark glyphs sit in a translucent white halo. The coverage takes the lower of an alpha
/// threshold (the SDF edge; drops the halo) and the pixel's darkness (keeps the glyph's own
/// anti-aliased edges, which the threshold alone cut into a jagged outline).
fn build_atlas(png: &Bytes, tint: (u8, u8, u8)) -> Option<Image> {
    let encoded = Image::from_encoded(Data::new_copy(png))?;
    let (width, height) = (encoded.width(), encoded.height());

    // Rasterize into a known-layout surface so pixels can be read back predictably.
    let mut surface = freya::engine::prelude::raster_n32_premul((width, height))?;
    surface.canvas().draw_image(&encoded, (0, 0), None);
    let snapshot = surface.image_snapshot();
    let pixmap = snapshot.peek_pixels()?;
    let src = pixmap.bytes()?;

    let (tint_r, tint_g, tint_b) = tint;
    // The output uses the same native n32 layout as the surface we read from; only the channel
    // *order* differs per platform (BGRA vs RGBA), alpha is last in both.
    let n32_is_bgra = ColorType::N32 == ColorType::BGRA8888;
    // A sheet with no dark opaque pixel at all isn't osm-bright's kind: there darkness says
    // nothing, and only the alpha threshold applies.
    let dark_glyphs = src
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[3] > 200 && px[1] < 128);
    let mut out = vec![0u8; (width * height * 4) as usize];
    for (dst, px) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0)
    {
        let sdf = px[3] as f32 / 255.0;
        // Smoothstep across the SDF edge (0.5) — crisp silhouette with ~1px anti-aliasing.
        let t = ((sdf - 0.47) / 0.09).clamp(0.0, 1.0);
        // Darkness on premultiplied channels: alpha minus the pixel's grey, scaled so
        // osm-bright's glyph grey (68) counts as full. Their halo is near-white, so ~0.
        let grey = (px[0] as f32 + px[1] as f32 + px[2] as f32) / (3.0 * 255.0);
        let darkness = if dark_glyphs {
            ((sdf - grey) / (1.0 - 68.0 / 255.0)).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let coverage = (t * t * (3.0 - 2.0 * t)).min(darkness);
        let alpha = (coverage * 255.0).round() as u8;
        let premul = |c: u8| ((c as f32) * coverage).round() as u8;
        if n32_is_bgra {
            dst[0] = premul(tint_b);
            dst[1] = premul(tint_g);
            dst[2] = premul(tint_r);
        } else {
            dst[0] = premul(tint_r);
            dst[1] = premul(tint_g);
            dst[2] = premul(tint_b);
        }
        dst[3] = alpha;
    }

    let info = ImageInfo::new_n32_premul((width, height), None);
    raster_from_data(&info, Data::new_copy(&out), (width * 4) as usize)
}
