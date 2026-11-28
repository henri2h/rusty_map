//! Screen-pixel ↔ tile-coordinate conversion and the zoom model: which integer zoom level's real
//! tiles are shown, how big they are on screen, and how pan/zoom gestures map back onto the
//! stable `center` state. Pure math — no caches, no I/O, no freya component types.

use torin::geometry::{CursorPoint, Size2D};

use super::{renderer::TILE_SIZE, tiles::TileKey};

/// How many zoom levels up `find_loaded_ancestor` will search for a stand-in tile. Bounded so a
/// missing tile deep in unexplored territory doesn't fall all the way back to a near-blank,
/// heavily-cropped world tile — past a handful of levels the crop is so tiny/blurry it's no more
/// useful than just showing nothing until the real tile arrives.
pub const MAX_FALLBACK_LEVELS: u32 = 6;

/// User-facing zoom ceiling for a source whose deepest real zoom is `max_real_zoom` (the style's
/// `StyleSpec::max_real_zoom`, itself derived from the vector source's `maxzoom`). Past
/// `max_real_zoom`, `zoom_z` (see `Viewport`) stays pinned there while `zoom` keeps climbing, so
/// `tile_px` keeps growing past its normal bounded range — the same deepest real tile just gets
/// drawn bigger. Bounded by `MAX_FALLBACK_LEVELS`: a tile this far over the real max would ask
/// `find_loaded_ancestor` to look up more levels than it searches, which would show blank instead
/// of a magnified deepest-real-zoom tile.
pub fn max_zoom_ui(max_real_zoom: u32) -> f32 {
    max_real_zoom as f32 + MAX_FALLBACK_LEVELS as f32
}

/// Real slippy-map tile covering Paris, at `ORIGIN_ZOOM`, used as the anchor for `center`'s
/// (0, 0) — the grid itself still isn't real lat/lon-referenced, but anchoring it here means
/// panning around the initial view requests real tiles around Paris instead of an arbitrary spot
/// on the globe.
const ORIGIN_TILE_X: f64 = 261.0;
const ORIGIN_TILE_Y: f64 = 178.0;
const ORIGIN_ZOOM: f64 = 9.0;

/// Normalized "world" tile coordinates (`0..1`, standard Web Mercator tile fractions at z0) for a
/// lon/lat pair — the same coordinate space [`Viewport::screen_to_world`]/`world_to_screen`
/// operate in, so a geocoded search result's marker can be anchored and redrawn across pan/zoom
/// the same way fading label ghosts already are.
pub fn lonlat_to_world(lon: f64, lat: f64) -> (f64, f64) {
    let lat_rad = lat.to_radians();
    let x = (lon + 180.0) / 360.0;
    let y = (1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / std::f64::consts::PI) / 2.0;
    (x, y)
}

/// Inverse of [`lonlat_to_world`]. The world repeats sideways, so any `world_x` maps back onto
/// `-180..180`.
pub fn world_to_lonlat(world_x: f64, world_y: f64) -> (f64, f64) {
    let lon = world_x.rem_euclid(1.0) * 360.0 - 180.0;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * world_y))
        .sinh()
        .atan()
        .to_degrees();
    (lon, lat)
}

/// The `center` (zoom-independent pan position — see [`Viewport`]) that puts `(lon, lat)` at the
/// map's origin, used to recenter on a geocoded search result.
pub fn lonlat_to_center(lon: f64, lat: f64) -> CursorPoint {
    let (world_x, world_y) = lonlat_to_world(lon, lat);
    let scale = 2f64.powf(ORIGIN_ZOOM);
    CursorPoint::new(
        world_x * scale - ORIGIN_TILE_X,
        world_y * scale - ORIGIN_TILE_Y,
    )
}

/// The world's width in `center` units (`ORIGIN_ZOOM` tiles).
const WORLD_CENTER_UNITS: f64 = (1u32 << ORIGIN_ZOOM as u32) as f64;

/// `center` moved onto the primary copy of the sideways-repeating world, the same place on the
/// map: panning past the antimeridian carries on into the other side instead of off the grid.
pub fn wrap_center(center: CursorPoint) -> CursorPoint {
    CursorPoint::new(
        (ORIGIN_TILE_X + center.x).rem_euclid(WORLD_CENTER_UNITS) - ORIGIN_TILE_X,
        center.y,
    )
}

/// `to` (a `center`-space point) moved by whole worlds to the copy nearest `from`, so moving from
/// one to the other takes the short way — across the antimeridian rather than around the globe.
pub fn nearest_copy(from: CursorPoint, to: CursorPoint) -> CursorPoint {
    let half = WORLD_CENTER_UNITS / 2.0;
    CursorPoint::new(
        from.x + (to.x - from.x + half).rem_euclid(WORLD_CENTER_UNITS) - half,
        to.y,
    )
}

/// Inverse of [`lonlat_to_center`] — the current view's rough center as lon/lat, used to bias
/// search results toward what's currently on screen.
pub fn center_to_lonlat(center: CursorPoint) -> (f64, f64) {
    let scale = 2f64.powf(ORIGIN_ZOOM);
    world_to_lonlat(
        (ORIGIN_TILE_X + center.x) / scale,
        (ORIGIN_TILE_Y + center.y) / scale,
    )
}

/// The map turned on screen: `bearing` (degrees clockwise from north) points up, the map
/// turning about `pivot` (map-element pixels) — which stays where it would be unturned. Heading-up
/// navigation turns about the followed position, so following and turning don't fight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapRotation {
    pub bearing: f32,
    pub pivot: (f32, f32),
}

/// Everything needed to convert between screen pixels and real tile coordinates for one frame or
/// event, derived fresh from `center` (a *zoom-independent* pan position — an offset from the
/// origin tile, in `ORIGIN_ZOOM` tile units) and the current continuous `zoom`.
///
/// Deliberately not built by incrementally rescaling a pixel offset as zoom changes: doing that
/// previously needed a separate, *lossy* integer bit-shift to relocate the origin tile to each
/// new zoom level (`ORIGIN_TILE_X >> (9 - z)`, silently dropping a fractional tile each time),
/// which caused a real position jump exactly when the integer zoom level changed (small in tile
/// units, but tiles are huge at low zoom, so the dropped fraction was a very real distance).
/// Recomputing everything from the stable `center` with one exact float multiply each time has
/// nothing to accumulate error into.
pub struct Viewport {
    /// The integer zoom level whose real tiles are currently fetched/drawn.
    pub zoom_z: u32,
    /// On-screen pixel size of one real tile at `zoom_z`. Bounded to ~362..724px *below*
    /// `MAX_REAL_ZOOM` (not `TILE_SIZE * 2^(zoom - MIN_ZOOM)` spanning the whole zoom range: an
    /// unbounded scale would shrink on-screen tiles to a handful of pixels at low zoom — small
    /// enough that many of them land on the very same real tile, redrawing its content over and
    /// over, tiled edge to edge). Past `MAX_REAL_ZOOM` this grows unbounded instead, since `zoom_z`
    /// is pinned there while `zoom` keeps climbing — deliberate, this is what digitally magnifies
    /// the deepest real tile for over-zoom instead of requesting tiles the server doesn't have.
    pub tile_px: f32,
    /// Exact scale from `ORIGIN_ZOOM` tile units to `zoom_z` tile units (`2^(zoom_z - ORIGIN_ZOOM)`).
    origin_scale: f64,
    /// Real, possibly-fractional tile-space coordinate of `center`.
    center_real_x: f64,
    center_real_y: f64,
    /// Set by [`Self::rotated`]: the pivot, and the cosine and sine of the screen's turn
    /// (`-bearing`). Tiles are laid out unturned ("map space", see [`Self::screen_pos`]) and
    /// drawn under a turned canvas ([`Self::canvas_rotation`]); every screen-facing conversion
    /// turns.
    rotation: Option<((f32, f32), f32, f32, f32)>,
}

impl Viewport {
    pub fn new(center: CursorPoint, zoom: f32, max_real_zoom: u32) -> Self {
        let center = wrap_center(center);
        let zoom_z = zoom.round().min(max_real_zoom as f32);
        let tile_px = TILE_SIZE * 2f32.powf(zoom - zoom_z);
        let origin_scale = 2f64.powi(zoom_z as i32 - ORIGIN_ZOOM as i32);

        Viewport {
            zoom_z: zoom_z as u32,
            tile_px,
            origin_scale,
            center_real_x: (ORIGIN_TILE_X + center.x) * origin_scale,
            center_real_y: (ORIGIN_TILE_Y + center.y) * origin_scale,
            rotation: None,
        }
    }

    /// This viewport turned by `rotation` (unchanged for `None`, or a bearing of 0).
    pub fn rotated(mut self, rotation: Option<MapRotation>) -> Self {
        self.rotation = rotation
            .filter(|rotation| rotation.bearing.rem_euclid(360.0) != 0.0)
            .map(|rotation| {
                let (sin, cos) = (-rotation.bearing).to_radians().sin_cos();
                (rotation.pivot, rotation.bearing, cos, sin)
            });
        self
    }

    /// The canvas turn tiles are drawn under: pivot and degrees (clockwise on screen).
    pub fn canvas_rotation(&self) -> Option<((f32, f32), f32)> {
        self.rotation
            .map(|(pivot, bearing, _, _)| (pivot, -bearing))
    }

    /// How much the screen is turned from north-up, in radians clockwise: for turning things
    /// drawn upright in map space (a line label's angle) onto the screen.
    pub fn screen_angle(&self) -> f32 {
        self.rotation
            .map_or(0.0, |(_, bearing, _, _)| (-bearing).to_radians())
    }

    /// A map-space point (as [`Self::screen_pos`] lays tiles out) where it shows on screen.
    pub fn to_screen_space(&self, (x, y): (f32, f32)) -> (f32, f32) {
        match self.rotation {
            None => (x, y),
            Some(((px, py), _, cos, sin)) => {
                let (dx, dy) = (x - px, y - py);
                (px + dx * cos - dy * sin, py + dx * sin + dy * cos)
            }
        }
    }

    /// Inverse of [`Self::to_screen_space`]: the map-space point under screen point `(x, y)`.
    pub fn to_map_space(&self, (x, y): (f32, f32)) -> (f32, f32) {
        match self.rotation {
            None => (x, y),
            Some(((px, py), _, cos, sin)) => {
                let (dx, dy) = (x - px, y - py);
                (px + dx * cos + dy * sin, py - dx * sin + dy * cos)
            }
        }
    }

    /// The map-space box the screen of `viewport_size` shows: the screen itself unturned, else
    /// the box around the turned screen's corners. `(min_x, min_y, max_x, max_y)`.
    pub fn map_area(&self, viewport_size: Size2D) -> (f32, f32, f32, f32) {
        let (w, h) = (viewport_size.width, viewport_size.height);
        if self.rotation.is_none() {
            return (0.0, 0.0, w, h);
        }
        let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].map(|c| self.to_map_space(c));
        corners.iter().fold(
            (f32::MAX, f32::MAX, f32::MIN, f32::MIN),
            |(min_x, min_y, max_x, max_y), &(x, y)| {
                (min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y))
            },
        )
    }

    pub fn tile_range(&self, viewport_size: Size2D) -> (i64, i64, i64, i64) {
        let (min_x, min_y, max_x, max_y) = self.map_area(viewport_size);
        let tile_px = self.tile_px as f64;

        (
            (self.center_real_x + min_x as f64 / tile_px).floor() as i64,
            (self.center_real_x + max_x as f64 / tile_px).ceil() as i64,
            (self.center_real_y + min_y as f64 / tile_px).floor() as i64,
            (self.center_real_y + max_y as f64 / tile_px).ceil() as i64,
        )
    }

    /// The tile at grid position `(tile_x, tile_y)`. The world repeats sideways, so `tile_x` wraps
    /// round (past the last column comes the first again); `None` above or below the grid, where
    /// there is no tile — clamping instead drew the edge tile several times over.
    pub fn tile_key(&self, tile_x: i64, tile_y: i64) -> Option<TileKey> {
        let max = 1i64 << self.zoom_z;
        if tile_y < 0 || tile_y >= max {
            return None;
        }
        Some((self.zoom_z, tile_x.rem_euclid(max) as u32, tile_y as u32))
    }

    /// Grid column of the copy of tile column `tile_x` (as in a [`TileKey`]) the view shows: the
    /// one from the view's left edge onwards. Inverse of [`Self::tile_key`]'s wrapping.
    pub fn view_tile_x(&self, tile_x: u32) -> i64 {
        let left = self.center_real_x.floor() as i64;
        left + (tile_x as i64 - left).rem_euclid(1i64 << self.zoom_z)
    }

    /// `world_x` moved by whole worlds onto the copy nearest the view (from a quarter world left
    /// of its left edge), so a marker or route past the antimeridian is drawn where it's seen.
    fn view_world_x(&self, world_x: f64) -> f64 {
        let left = self.center_real_x / 2f64.powi(self.zoom_z as i32);
        left - 0.25 + (world_x - left + 0.25).rem_euclid(1.0)
    }

    /// Where tile `(tile_x, tile_y)`'s top-left corner lies in map space: on screen when the map
    /// isn't turned, else under [`Self::canvas_rotation`].
    pub fn screen_pos(&self, tile_x: i64, tile_y: i64) -> (f32, f32) {
        (
            (tile_x as f64 - self.center_real_x) as f32 * self.tile_px,
            (tile_y as f64 - self.center_real_y) as f32 * self.tile_px,
        )
    }

    /// Screen pixels → zoom-independent world coordinates (tile units at z0). Stable across any
    /// zoom/pan change — used to anchor fading-out label ghosts to the map, not the screen.
    pub fn screen_to_world(&self, screen_x: f32, screen_y: f32) -> (f64, f64) {
        self.map_to_world(self.to_map_space((screen_x, screen_y)))
    }

    /// [`Self::screen_to_world`] from a map-space point (see [`Self::screen_pos`]).
    pub fn map_to_world(&self, (screen_x, screen_y): (f32, f32)) -> (f64, f64) {
        let scale = 2f64.powi(self.zoom_z as i32);
        (
            (self.center_real_x + screen_x as f64 / self.tile_px as f64) / scale,
            (self.center_real_y + screen_y as f64 / self.tile_px as f64) / scale,
        )
    }

    /// Screen pixels per world unit (the whole world's width at the current zoom).
    pub fn world_px(&self) -> f64 {
        2f64.powi(self.zoom_z as i32) * self.tile_px as f64
    }

    /// `points` (world coordinates) on screen, moved together onto the world copy nearest the
    /// view — by the first point's shift, so a line or shape stays in one piece.
    pub fn shape_to_screen(&self, points: &[(f64, f64)]) -> Vec<(f32, f32)> {
        let shift = points
            .first()
            .map_or(0.0, |&(x, _)| self.view_world_x(x) - x);
        points
            .iter()
            .map(|&(x, y)| self.world_to_screen_exact(x + shift, y))
            .collect()
    }

    /// Inverse of [`Self::screen_to_world`] for the current frame's viewport, on the copy of the
    /// world nearest the view (see [`Self::view_world_x`]).
    pub fn world_to_screen(&self, world_x: f64, world_y: f64) -> (f32, f32) {
        self.world_to_screen_exact(self.view_world_x(world_x), world_y)
    }

    /// [`Self::world_to_screen`] without picking a world copy: for the points of one line or
    /// shape, moved together (by their first point's [`Self::view_world_x`] shift) so it isn't
    /// torn apart where points land on different copies.
    fn world_to_screen_exact(&self, world_x: f64, world_y: f64) -> (f32, f32) {
        let scale = 2f64.powi(self.zoom_z as i32);
        self.to_screen_space((
            ((world_x * scale - self.center_real_x) * self.tile_px as f64) as f32,
            ((world_y * scale - self.center_real_y) * self.tile_px as f64) as f32,
        ))
    }

    /// Converts a screen-pixel delta into a `center` delta (still in `ORIGIN_ZOOM` tile units):
    /// a drag on the turned map moves it along the drag on screen.
    pub fn pixels_to_center_delta(&self, dx: f64, dy: f64) -> CursorPoint {
        let (dx, dy) = match self.rotation {
            None => (dx, dy),
            Some((_, _, cos, sin)) => {
                let (cos, sin) = (cos as f64, sin as f64);
                (dx * cos + dy * sin, -dx * sin + dy * cos)
            }
        };
        let scale = self.tile_px as f64 * self.origin_scale;
        CursorPoint::new(dx / scale, dy / scale)
    }

    /// [`Self::zoom_around`] on a map turned by `rotation`: the point under `mouse` on screen
    /// stays under it.
    pub fn zoom_around_rotated(
        center: CursorPoint,
        old_zoom: f32,
        new_zoom: f32,
        mouse: CursorPoint,
        max_real_zoom: u32,
        rotation: Option<MapRotation>,
    ) -> CursorPoint {
        // The turn is about a fixed screen point whatever the zoom: zooming about the mouse's
        // map-space point keeps it where the turn puts it — under the mouse.
        let (x, y) = Viewport::new(center, old_zoom, max_real_zoom)
            .rotated(rotation)
            .to_map_space((mouse.x as f32, mouse.y as f32));
        Self::zoom_around(
            center,
            old_zoom,
            new_zoom,
            CursorPoint::new(x as f64, y as f64),
            max_real_zoom,
        )
    }

    /// The new `center` that keeps the map point currently under `mouse` (element-local pixels)
    /// fixed on screen while zoom changes from `old_zoom` to `new_zoom` — the standard
    /// zoom-toward-the-cursor anchor.
    pub fn zoom_around(
        center: CursorPoint,
        old_zoom: f32,
        new_zoom: f32,
        mouse: CursorPoint,
        max_real_zoom: u32,
    ) -> CursorPoint {
        let old_viewport = Viewport::new(center, old_zoom, max_real_zoom);

        // Real tile-space point (at the *old* zoom level) currently under the mouse.
        let mouse_real_x = old_viewport.center_real_x + mouse.x / old_viewport.tile_px as f64;
        let mouse_real_y = old_viewport.center_real_y + mouse.y / old_viewport.tile_px as f64;

        // Its stable, zoom-independent `center`-space equivalent (never rescaled or truncated —
        // this is what makes the anchor exact across any zoom change).
        let mouse_center_x = mouse_real_x / old_viewport.origin_scale - ORIGIN_TILE_X;
        let mouse_center_y = mouse_real_y / old_viewport.origin_scale - ORIGIN_TILE_Y;

        // Re-derive at the new zoom level, then solve for the `center` that keeps that same point
        // under the mouse.
        let new_viewport_at_origin = Viewport::new(CursorPoint::zero(), new_zoom, max_real_zoom);
        let mouse_real_x_new =
            (mouse_center_x + ORIGIN_TILE_X) * new_viewport_at_origin.origin_scale;
        let mouse_real_y_new =
            (mouse_center_y + ORIGIN_TILE_Y) * new_viewport_at_origin.origin_scale;

        let new_center_real_x = mouse_real_x_new - mouse.x / new_viewport_at_origin.tile_px as f64;
        let new_center_real_y = mouse_real_y_new - mouse.y / new_viewport_at_origin.tile_px as f64;

        CursorPoint::new(
            new_center_real_x / new_viewport_at_origin.origin_scale - ORIGIN_TILE_X,
            new_center_real_y / new_viewport_at_origin.origin_scale - ORIGIN_TILE_Y,
        )
    }
}
