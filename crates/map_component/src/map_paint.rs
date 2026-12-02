use std::{cell::RefCell, rc::Rc, sync::Arc, time};

use freya::{
    engine::prelude::{FilterMode, Image, MipmapMode, Paint, PaintStyle, Rect, SamplingOptions},
    prelude::*,
};
use torin::geometry::{CursorPoint, Size2D};

use crate::style::{StyleLayer, StyleSpec};

use super::util::{
    cache::{
        TileCache, TileState, ZoomDepCache, cell_children, cell_level, cell_lookup,
        find_loaded_ancestor, visible_cells, zoom_dep_bucket, zoom_dep_lookup,
    },
    labels::{self, IconCandidate, LabelAnimator, PlacedLabel},
    renderer::CompiledTile,
    sprites::{PoiGroup, SpriteSheet},
    tiles::TileKey,
    viewport::{MapRotation, Viewport},
};

/// Target frame time. The label pass draws fewer labels once a frame has already spent this much
/// (see `labels::draw_labels`'s `frame_hot`); doubles as the pan-update throttle interval (see
/// `last_pan_update` in `map_input`).
pub const FRAME_BUDGET: time::Duration = time::Duration::from_millis(16);

/// The canvas of a rect background's paint callback (the only kind the map paints in).
pub(crate) fn canvas_of<'a>(context: &'a FillRenderContext) -> &'a freya::engine::prelude::Canvas {
    match &context.target {
        RenderTarget::Background { canvas, .. } => canvas,
        RenderTarget::TextStyle(_) => unreachable!("the map paints a rect background"),
    }
}

/// Draws one full frame: background, then every visible tile — compiled bitmap plus its baked
/// line overlay, over-zoom cells, or ancestor placeholder, whichever the tile's state allows —
/// then labels. Read-only over the caches (aside from LRU recency bookkeeping); anything that
/// *spawns* work must run from input handlers instead (see `cache::ensure_tile_bakes`).
pub fn paint_map(
    context: &mut FillRenderContext,
    tile_cache: &TileCache,
    zoom_dep_cache: &ZoomDepCache,
    style: &Arc<StyleSpec>,
    center: CursorPoint,
    zoom_val: f32,
    // The map's turn, see `MapController::rotation`.
    rotation: Option<MapRotation>,
    // Points-of-interest icons drawn, see `MapController::pois`.
    show_pois: bool,
    // Only this kind of place's icons drawn, see `MapController::poi_group`.
    poi_group: Option<PoiGroup>,
    placed_labels: &RefCell<Vec<PlacedLabel>>,
    label_animator: &RefCell<LabelAnimator>,
    sprite_sheet: Option<Rc<SpriteSheet>>,
    platform: &PlatformWindow,
    hovered_screen: Option<CursorPoint>,
    // World position (see `Viewport::screen_to_world`) of a search-result pin to draw, when the
    // selected place isn't an already-visible POI icon — see `MapController::marker_world`.
    marker_world: Option<(f64, f64)>,
    route_overlay: Option<&crate::overlay::RouteOverlay>,
    // The user's location (world position) and the half-size in px of its marker, which labels
    // keep clear of.
    user_location: Option<((f64, f64), f32)>,
) {
    let time_start = time::Instant::now();
    let zoom = zoom_val as f64;
    let viewport = Viewport::new(center, zoom_val, style.max_real_zoom).rotated(rotation);
    let screen_size = Size2D::new(context.size.width, context.size.height);
    // What the screen shows of map space: the screen itself, or more when turned.
    let map_area = viewport.map_area(screen_size);

    for layer in &style.layers {
        if let StyleLayer::Background(bg) = layer {
            let mut paint = Paint::default();
            paint.set_color(bg.color);
            canvas_of(context).draw_rect(
                Rect::from_wh(context.size.width, context.size.height),
                &paint,
            );
        }
    }

    let (tile_x_min, tile_x_max, tile_y_min, tile_y_max) = viewport.tile_range(screen_size);
    let image_paint = Paint::default();

    // `get` (not `peek`) so tiles currently on screen count as recently used and aren't the first
    // evicted once the cache is full.
    let mut cache = tile_cache.borrow_mut();

    let mut tiles_time = time::Duration::ZERO;
    let mut tiles_drawn = 0usize;
    // Gaps this frame, for the `[holes]` log: tiles with nothing to draw, tiles drawn without
    // their lines, over-zoom cells drawn without theirs.
    let (mut blank_tiles, mut bare_tiles, mut bare_cells) = (0usize, 0usize, 0usize);

    // Loaded tiles kept alive past the tile loop so their labels can feed the label pass (the
    // `Rc` clone is cheap; the borrow of `cache` ends with the loop). Tuple: (tile, screen_x,
    // screen_y, on-screen tile size) — the size is per-entry because ancestor tiles standing in
    // for still-loading ones are drawn `2^levels` larger than the current zoom's tiles.
    let mut label_tiles: Vec<LabelTile> = Vec::new();

    // Ancestors contributing labels this frame — several pending tiles share one ancestor, and
    // its labels must be pushed only once.
    // Keyed by grid column, not `TileKey`: at low zoom the repeating world shows the same
    // ancestor more than once, each copy with its labels.
    let mut label_ancestors_seen: rustc_hash::FxHashSet<(u32, i64, u32)> =
        rustc_hash::FxHashSet::default();

    // Tiles are laid out in map space; a turned map draws them all under one turned canvas.
    let turned = viewport.canvas_rotation();
    if let Some(((pivot_x, pivot_y), degrees)) = turned {
        let canvas = canvas_of(context);
        canvas.save();
        canvas.translate((pivot_x, pivot_y));
        canvas.rotate(degrees, None);
        canvas.translate((-pivot_x, -pivot_y));
    }

    for tile_y in tile_y_min..tile_y_max {
        for tile_x in tile_x_min..tile_x_max {
            let Some(key) = viewport.tile_key(tile_x, tile_y) else {
                continue;
            };
            let (screen_x, screen_y) = viewport.screen_pos(tile_x, tile_y);
            let time_start_tile = time::Instant::now();

            canvas_of(context).save();
            canvas_of(context).translate((screen_x, screen_y));

            let mut path_tag = "none";
            // Per-phase timing so a slow tile can be attributed: the main draw (blit/replay) vs
            // the per-frame `zoom_dependent` overlay, plus the picture's op count when the
            // expensive live-vector path runs (correlates replay cost with tile density).
            let mut zoom_dep_time = time::Duration::ZERO;
            let mut zoom_dep_count = 0usize;
            let mut zoom_dep_tag = "none";
            let mut cell_stats: Option<CellStats> = None;

            match cache.get(&key) {
                Some(TileState::Loaded(tile)) => {
                    // Own the `Rc` (cheap) instead of holding `tile` borrowed from `cache` — the
                    // heavy-overzoom branch below needs `&mut cache` again (for
                    // `find_loaded_ancestor`'s fallback lookup), which would otherwise conflict
                    // with this same borrow still being alive for the `zoom_dependent` loop later
                    // in this arm.
                    let tile = tile.clone();
                    if !tile.labels.is_empty() || !tile.pois.is_empty() {
                        label_tiles.push((tile.clone(), screen_x, screen_y, viewport.tile_px));
                    }
                    if let Some(level) = cell_level(viewport.tile_px) {
                        // Over-zoom: drawn from baked cells, base and lines together — see
                        // `cache::cell_level`.
                        path_tag = "cells";
                        cell_stats = Some(draw_cells(
                            context,
                            &tile,
                            key,
                            level,
                            zoom_dep_bucket(zoom_val),
                            (screen_x, screen_y),
                            viewport.tile_px,
                            map_area,
                            &image_paint,
                            zoom_dep_cache,
                        ));
                    } else {
                        // Common case: many tiles on screen, moderate zoom — blitting the
                        // pre-rasterized bitmap (scaled to the tile's current on-screen size via
                        // this destination rect) is far cheaper than re-rasterizing every style
                        // layer's paths every frame. Linear sampling keeps continuous zoom's
                        // fractional scaling smooth rather than blocky.
                        path_tag = "bitmap-blit";
                        blit_tile_image(context, &tile.image, viewport.tile_px, &image_paint);

                        // Lines (and the rare zoom-dependent-color layer) aren't in `tile.image`:
                        // they're baked per zoom bucket by `cache::ensure_tile_bakes`.
                        let zoom_dep_start = time::Instant::now();
                        zoom_dep_count = tile.zoom_dependent.len();
                        zoom_dep_tag = draw_zoom_dependent(
                            context,
                            &tile,
                            key,
                            zoom,
                            zoom_dep_cache,
                            viewport.tile_px,
                        );
                        zoom_dep_time = zoom_dep_start.elapsed();
                        bare_tiles += usize::from(zoom_dep_tag == "missing");
                        // (`"fallback"` = the tile's own rough lines, see `CompiledTile::lines`.)
                    }
                }
                // Not loaded yet (or failed) — fall back to the nearest already-loaded ancestor
                // tile (and its fallback lines), cropped to this tile's quadrant and stretched to
                // fill, so zooming in shows a blurry-but-correct preview instead of a blank flash
                // while the real tile fetches.
                _ => {
                    // Evicted while on screen (or never asked for): only `ensure_view` fetches.
                    if !tile_cache.is_waiting(&key) {
                        zoom_dep_cache.request_view_refresh();
                    }
                    // Zooming out, the coarser tiles are rarely cached but the finer ones just
                    // looked at are: draw those over the (blurry or absent) ancestor, so the map
                    // doesn't flash empty until the new level loads.
                    let ancestor = find_loaded_ancestor(&mut cache, viewport.zoom_z, key.1, key.2);
                    let had_ancestor = ancestor.is_some();
                    if let Some((ancestor, levels)) = ancestor {
                        path_tag = "unloaded-ancestor";
                        // Its lines only from close by: stretched further, they turn into blobs.
                        let lines = ancestor.lines.as_ref().filter(|_| levels <= 2);
                        for image in std::iter::once(&ancestor.image).chain(lines) {
                            draw_ancestor_fallback(
                                context,
                                image,
                                key.1,
                                key.2,
                                levels,
                                viewport.tile_px,
                                &image_paint,
                            );
                        }

                        // Borrow the ancestor's *labels* too: without this, crossing an integer
                        // zoom level makes every label vanish for the moment all tiles are
                        // pending, then reappear once compiled — visible flicker on zoom-in.
                        // The ancestor's places are the same places; the label pass's dedup and
                        // collision absorb any overlap with already-loaded neighbors' labels.
                        let ancestor_key =
                            (viewport.zoom_z - levels, tile_x >> levels, key.2 >> levels);
                        if !ancestor.labels.is_empty() && label_ancestors_seen.insert(ancestor_key)
                        {
                            // The ancestor spans 2^levels current tiles; anchor its top-left at
                            // the screen position of the first tile it covers.
                            // `tile_x`, not the wrapped `key.1`: this copy of the world.
                            let (anc_screen_x, anc_screen_y) = viewport.screen_pos(
                                (tile_x >> levels) << levels,
                                ((key.2 >> levels) as i64) << levels,
                            );
                            label_tiles.push((
                                ancestor,
                                anc_screen_x,
                                anc_screen_y,
                                viewport.tile_px * (1 << levels) as f32,
                            ));
                        }
                    }
                    let drew_children = draw_loaded_descendants(
                        context,
                        &mut cache,
                        key,
                        style.max_real_zoom,
                        DESCENDANT_FALLBACK_LEVELS,
                        (screen_x, screen_y),
                        viewport.tile_px,
                        &image_paint,
                        // Their labels only when there's no ancestor's to show already.
                        (!had_ancestor).then_some(&mut label_tiles),
                    );
                    if drew_children && !had_ancestor {
                        path_tag = "unloaded-children";
                    }
                    blank_tiles += usize::from(!drew_children && !had_ancestor);
                }
            }

            canvas_of(context).restore();
            bare_cells += cell_stats.map_or(0, |c| c.bare);

            let tile_time = time_start_tile.elapsed();
            tiles_time += tile_time;
            tiles_drawn += 1;
            let dt_tile = tile_time.as_millis();
            if dt_tile > 1 && log::log_enabled!(log::Level::Debug) {
                // `draw` is the main path (blit / picture replay / ancestor); `zoom-dep` is the
                // per-frame overlay — a slow "bitmap-blit" tile with high zoom-dep time means the
                // overlay paths, not the blit, are the cost.
                let draw_ms = (tile_time - zoom_dep_time).as_millis();
                let zoom_dep_ms = zoom_dep_time.as_millis();
                let detail = match cell_stats {
                    Some(c) => format!(
                        "{} cells: exact {}, stale {}, ancestor {}, missing {}",
                        c.exact + c.stale + c.ancestor + c.missing,
                        c.exact,
                        c.stale,
                        c.ancestor,
                        c.missing
                    ),
                    None => format!(
                        "draw {draw_ms} ms, zoom-dep {zoom_dep_tag} {zoom_dep_ms} ms / {zoom_dep_count} layers"
                    ),
                };
                log::debug!(
                    "  [tile {tile_x},{tile_y},{zoom:.3}] {path_tag}: {dt_tile} ms ({detail})"
                );
            }
        }
    }

    if turned.is_some() {
        canvas_of(context).restore();
    }

    // Trip/journey overlay: over the tiles, under the labels so stop and street names stay
    // readable. Placed on screen point by point (turned with the map), not under the canvas
    // turn: its stop rings stay round, and its widths screen-sized.
    // Its paths on screen go on to the label pass, which draws street names along them to
    // read on the line.
    let route_bands = route_overlay
        .map(|overlay| {
            crate::overlay::draw_overlay(
                canvas_of(context),
                overlay,
                &viewport,
                (context.size.width, context.size.height),
            )
        })
        .unwrap_or_default();

    // Label pass: screen-space text over the finished tiles. `drop(cache)` first — the pass
    // doesn't need the tile cache, and holding the borrow would be a needless hazard.
    drop(cache);
    let labels_start = time::Instant::now();
    let frame_hot = time_start.elapsed() >= FRAME_BUDGET;
    let mut candidates = Vec::new();

    // Collected in map space over the whole area the screen shows (shifted so it starts at 0,
    // as the culling expects), then turned onto the screen; text stays upright.
    let (area_x, area_y) = (map_area.0, map_area.1);
    for (tile, tile_screen_x, tile_screen_y, tile_px) in &label_tiles {
        labels::collect_candidates(
            &tile.labels,
            style,
            zoom,
            *tile_screen_x - area_x,
            *tile_screen_y - area_y,
            *tile_px,
            map_area.2 - area_x,
            map_area.3 - area_y,
            None,
            &mut candidates,
        );
    }
    let screen_angle = viewport.screen_angle();
    for candidate in &mut candidates {
        let (x, y) = viewport.to_screen_space((
            candidate.screen_x + area_x,
            candidate.screen_y + area_y,
        ));
        candidate.screen_x = x;
        candidate.screen_y = y;
        if screen_angle != 0.0 && candidate.avail_px != f32::MAX {
            let turned = (candidate.angle + screen_angle + std::f32::consts::PI)
                .rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            candidate.angle = crate::util::renderer::readable_angle(turned);
        }
    }

    // POI icon candidates: same projection as labels, only at street-level zooms.
    let mut icon_candidates: Vec<IconCandidate> = Vec::new();
    if show_pois && zoom >= style.icon_min_zoom && sprite_sheet.is_some() {
        for (tile, tile_screen_x, tile_screen_y, tile_px) in &label_tiles {
            for poi in &tile.pois {
                // The neighbour tile's (see `labels::in_tile`).
                if !labels::in_tile(poi.x, poi.y) {
                    continue;
                }
                let (screen_x, screen_y) = viewport.to_screen_space((
                    tile_screen_x + poi.x * tile_px,
                    tile_screen_y + poi.y * tile_px,
                ));
                if screen_x < -32.0
                    || screen_y < -32.0
                    || screen_x > context.size.width + 32.0
                    || screen_y > context.size.height + 32.0
                {
                    continue;
                }
                icon_candidates.push(IconCandidate {
                    poi,
                    screen_x,
                    screen_y,
                });
            }
        }
    }

    let candidate_count = candidates.len();
    // Identities placed last frame: they win ties this frame so the visible set stays stable
    // through continuous zoom/pan instead of churning.
    let previously_placed: rustc_hash::FxHashSet<u64> = placed_labels
        .borrow()
        .iter()
        .map(|placed| labels::label_identity(&placed.text, placed.style_index))
        .collect();
    let mut animator = label_animator.borrow_mut();
    let placed = labels::draw_labels(
        canvas_of(context),
        style,
        candidates,
        zoom,
        frame_hot,
        &previously_placed,
        &mut animator,
        &viewport,
        icon_candidates,
        poi_group,
        sprite_sheet.as_deref(),
        &user_location
            .map(|((world_x, world_y), half)| {
                let (x, y) = viewport.world_to_screen(world_x, world_y);
                Rect::from_ltrb(x - half, y - half, x + half, y + half)
            })
            .into_iter()
            .collect::<Vec<_>>(),
        &route_bands,
    );
    // Fades in flight need further frames — keep repainting until they settle (opacities clamp,
    // so this always terminates).
    if animator.is_animating() {
        platform.request_redraw();
    }
    drop(animator);

    // Hover highlight: a ring just outside the pin whichever icon the cursor was last found over
    // (computed by `on_mouse_move` against the *previous* frame's `placed_labels` — one frame
    // stale, same as the tap hit-test, and imperceptible since the pointer moves far slower than
    // paint runs). Stroked, not filled, so it sits around the opaque pin circle rather than
    // covering it.
    if let Some(pos) = hovered_screen
        && let Some(hit) = placed.iter().rev().find(|p| {
            p.sprite.is_some()
                && pos.x as f32 >= p.rect.left
                && pos.x as f32 <= p.rect.right
                && pos.y as f32 >= p.rect.top
                && pos.y as f32 <= p.rect.bottom
        })
    {
        let mut halo_paint = Paint::default();
        halo_paint.set_style(PaintStyle::Stroke);
        halo_paint.set_stroke_width(3.0);
        halo_paint.set_color(Color::from_argb(180, 66, 62, 82));
        halo_paint.set_anti_alias(true);
        let center = (hit.rect.center_x(), hit.rect.center_y());
        canvas_of(context)
            .draw_circle(center, labels::ICON_PIN_RADIUS_PX + 3.0, &halo_paint);
    }

    // Search-result pin: a dropped marker for a geocoded place that has no icon already drawn on
    // the map (see `MapController::marker_world`). Recomputed from world coordinates every
    // frame, same as label ghosts, so it tracks pan/zoom without needing its own state.
    if let Some((world_x, world_y)) = marker_world {
        let (screen_x, screen_y) = viewport.world_to_screen(world_x, world_y);
        draw_search_pin(context, screen_x, screen_y);
    }

    let labels_ms = labels_start.elapsed().as_millis();
    let placed_count = placed.len();
    *placed_labels.borrow_mut() = placed;

    if blank_tiles + bare_tiles + bare_cells > 0 {
        log::debug!(
            "[holes] z{zoom:.2}: {blank_tiles} blank tiles, {bare_tiles} tiles without lines, \
             {bare_cells} cells without lines"
        );
    }

    let dt = time_start.elapsed().as_millis();
    if dt > 1 && log::log_enabled!(log::Level::Debug) {
        // `other` = frame time not spent inside per-tile drawing: background rect, tile-range
        // math, cache borrows, and any canvas overhead outside the per-tile save/restore blocks.
        let other_ms = dt
            .saturating_sub(tiles_time.as_millis())
            .saturating_sub(labels_ms);
        log::debug!(
            "Rendering done, {dt} ms ({tiles_drawn} tiles {} ms, \
             labels {placed_count}/{candidate_count} {labels_ms} ms, other {other_ms} ms)",
            tiles_time.as_millis()
        );
    }
}

/// Teardrop-style pin for a dropped search-result marker — deliberately distinct from the round
/// POI pin (`labels::ICON_PIN_*`) so a geocoded address never looks like an already-cataloged
/// business.
fn draw_search_pin(context: &mut FillRenderContext, screen_x: f32, screen_y: f32) {
    const RADIUS: f32 = 9.0;

    let mut fill = Paint::default();
    fill.set_anti_alias(true);
    fill.set_color(Color::from_rgb(217, 48, 37));
    canvas_of(context)
        .draw_circle((screen_x, screen_y - RADIUS), RADIUS, &fill);

    let mut point = freya::engine::prelude::PathBuilder::new();
    point.move_to((screen_x - RADIUS * 0.62, screen_y - RADIUS * 0.55));
    point.line_to((screen_x + RADIUS * 0.62, screen_y - RADIUS * 0.55));
    point.line_to((screen_x, screen_y + RADIUS * 0.7));
    point.close();
    canvas_of(context).draw_path(&point.detach(), &fill);

    let mut hole = Paint::default();
    hole.set_anti_alias(true);
    hole.set_color(Color::WHITE);
    canvas_of(context)
        .draw_circle((screen_x, screen_y - RADIUS), RADIUS * 0.4, &hole);
}

/// Draws `tile`'s `zoom_dependent` layers by reading `zoom_dep_cache` — never spawns work itself
/// (that's `cache::ensure_tile_bakes`'s job, called from input handlers and on tile
/// load). Blits the current zoom bucket's bake when ready, otherwise the nearest ready bucket's
/// stretched (line widths off by a pixel or two until the exact bake lands). Never strokes the
/// paths live: that cost 30–110ms *per tile* on dense tiles, stalling whole frames for every
/// bucket a zoom gesture entered before its bake finished. With no bake at all yet (a tile that
/// just loaded), the overlay is skipped for that frame — its bake was already kicked off on load
/// and requests a redraw when done. Returns a short tag for the per-tile timing log.
fn draw_zoom_dependent(
    context: &mut FillRenderContext,
    tile: &CompiledTile,
    key: TileKey,
    zoom: f64,
    zoom_dep_cache: &ZoomDepCache,
    tile_px: f32,
) -> &'static str {
    if tile.zoom_dependent.is_empty() {
        return "none";
    }

    let Some((image, stale)) = zoom_dep_lookup(zoom_dep_cache, key, zoom_dep_bucket(zoom as f32))
    else {
        zoom_dep_cache.request_view_refresh();
        let Some(lines) = &tile.lines else {
            return "missing";
        };
        blit_tile_image(context, lines, tile_px, &Paint::default());
        return "fallback";
    };
    if stale {
        zoom_dep_cache.request_view_refresh();
    }

    blit_tile_image(context, &image, tile_px, &Paint::default());
    if stale { "stale" } else { "exact" }
}

/// How one over-zoomed tile's visible cells were drawn this frame, for the timing log.
#[derive(Default, Clone, Copy)]
struct CellStats {
    exact: usize,
    stale: usize,
    ancestor: usize,
    missing: usize,
    /// Of `missing`, those drawn without any lines (no `CompiledTile::lines` either).
    bare: usize,
}

/// Draws an over-zoomed tile's visible cells (canvas already translated to the tile's screen
/// origin). Each cell uses the best ready bake `cache::cell_lookup` finds — exact, another zoom
/// bucket's, or a coarser ancestor cell cropped to it. With none at all, the tile's compiled
/// bitmap stands in (blurry, no lines), overlaid with any finer child cells already baked; the
/// real bake was requested by the input handler that changed the view and redraws when done.
#[allow(clippy::too_many_arguments)]
fn draw_cells(
    context: &mut FillRenderContext,
    tile: &CompiledTile,
    key: TileKey,
    level: u32,
    bucket: i32,
    (screen_x, screen_y): (f32, f32),
    tile_px: f32,
    map_area: (f32, f32, f32, f32),
    paint: &Paint,
    zoom_dep_cache: &ZoomDepCache,
) -> CellStats {
    let mut stats = CellStats::default();
    let cell = tile_px / (1u32 << level) as f32;
    for (cx, cy) in visible_cells(screen_x, screen_y, tile_px, level, map_area) {
        let dest = Rect::from_xywh(cx as f32 * cell, cy as f32 * cell, cell, cell);
        canvas_of(context).save();
        canvas_of(context).clip_rect(dest, None, None);
        match cell_lookup(zoom_dep_cache, key, bucket, level, cx, cy) {
            Some(hit) => {
                if hit.level < level {
                    stats.ancestor += 1;
                } else if hit.stale {
                    stats.stale += 1;
                } else {
                    stats.exact += 1;
                }
                if hit.level < level || hit.stale {
                    zoom_dep_cache.request_view_refresh();
                }
                // The found cell's own on-screen rect; for an ancestor, larger than `dest` and
                // cropped by the clip.
                let hit_size = cell * (1u32 << (level - hit.level)) as f32;
                draw_image_at(
                    context,
                    &hit.image,
                    Rect::from_xywh(
                        hit.cx as f32 * hit_size,
                        hit.cy as f32 * hit_size,
                        hit_size,
                        hit_size,
                    ),
                    paint,
                );
            }
            None => {
                stats.missing += 1;
                zoom_dep_cache.request_view_refresh();
                blit_tile_image(context, &tile.image, tile_px, paint);
                match &tile.lines {
                    Some(lines) => blit_tile_image(context, lines, tile_px, paint),
                    None => stats.bare += 1,
                }
                let child = cell / 2.0;
                for (image, x, y) in cell_children(zoom_dep_cache, key, bucket, level, cx, cy) {
                    draw_image_at(
                        context,
                        &image,
                        Rect::from_xywh(x as f32 * child, y as f32 * child, child, child),
                        paint,
                    );
                }
            }
        }
        canvas_of(context).restore();
    }
    stats
}

/// Draws `image` stretched into `dest`, with linear sampling.
fn draw_image_at(context: &mut FillRenderContext, image: &Image, dest: Rect, paint: &Paint) {
    canvas_of(context).draw_image_rect_with_sampling_options(
        image,
        None,
        dest,
        SamplingOptions::new(FilterMode::Linear, MipmapMode::None),
        paint,
    );
}

/// A tile whose labels the label pass places: `(tile, screen x, screen y, on-screen size)`.
type LabelTile = (Rc<CompiledTile>, f32, f32, f32);

/// How many zoom levels finer [`draw_loaded_descendants`] looks: a quick pinch-out spans that.
const DESCENDANT_FALLBACK_LEVELS: u32 = 3;

/// Draws whichever finer tiles under `key` are loaded (down to `levels` deeper, never past
/// `max_real_zoom`), each shrunk into its part of the `tile_px` square at the canvas origin — the
/// zoom-out counterpart of [`draw_ancestor_fallback`]. Their labels go into `label_tiles` when
/// given. `true` when any was drawn.
#[allow(clippy::too_many_arguments)]
fn draw_loaded_descendants(
    context: &mut FillRenderContext,
    cache: &mut lru::LruCache<TileKey, TileState>,
    (z, x, y): TileKey,
    max_real_zoom: u32,
    levels: u32,
    (screen_x, screen_y): (f32, f32),
    tile_px: f32,
    paint: &Paint,
    mut label_tiles: Option<&mut Vec<LabelTile>>,
) -> bool {
    if levels == 0 || z >= max_real_zoom {
        return false;
    }
    let half = tile_px / 2.0;
    let mut drew = false;
    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let child = (z + 1, 2 * x + dx, 2 * y + dy);
        let (ox, oy) = (dx as f32 * half, dy as f32 * half);
        canvas_of(context).save();
        canvas_of(context).translate((ox, oy));
        // `get`, not `peek`: a stand-in on screen counts as used, so it isn't evicted first.
        if let Some(TileState::Loaded(tile)) = cache.get(&child).cloned() {
            blit_tile_image(context, &tile.image, half, paint);
            if let Some(lines) = &tile.lines {
                blit_tile_image(context, lines, half, paint);
            }
            if let Some(label_tiles) = label_tiles.as_deref_mut()
                && (!tile.labels.is_empty() || !tile.pois.is_empty())
            {
                label_tiles.push((tile.clone(), screen_x + ox, screen_y + oy, half));
            }
            drew = true;
        } else {
            drew |= draw_loaded_descendants(
                context,
                cache,
                child,
                max_real_zoom,
                levels - 1,
                (screen_x + ox, screen_y + oy),
                half,
                paint,
                label_tiles.as_deref_mut(),
            );
        }
        canvas_of(context).restore();
    }
    drew
}

/// Blits a tile bitmap stretched to the tile's current on-screen size, with linear sampling so
/// continuous zoom's fractional scaling stays smooth rather than blocky.
fn blit_tile_image(context: &mut FillRenderContext, image: &Image, tile_px: f32, paint: &Paint) {
    canvas_of(context).draw_image_rect_with_sampling_options(
        image,
        None,
        Rect::from_wh(tile_px, tile_px),
        SamplingOptions::new(FilterMode::Linear, MipmapMode::None),
        paint,
    );
}

/// Draws `image` (an ancestor tile `levels` zoom levels coarser than the tile actually being
/// painted) cropped to the quadrant `(tile_x, tile_y)` occupies within that ancestor, stretched to
/// fill a `tile_px`-sized square — the same "zoomed-in blurry parent" placeholder every slippy map
/// viewer shows while a finer tile is still loading. Achieved by drawing the *whole* ancestor
/// image scaled up by `2^levels` (so one quadrant fills the destination) and clipping to the
/// destination rect, rather than via `draw_image_rect`'s `src` cropping parameter — the vendored
/// freya's `freya_engine::prelude` doesn't currently re-export `SrcRectConstraint`.
fn draw_ancestor_fallback(
    context: &mut FillRenderContext,
    image: &Image,
    tile_x: u32,
    tile_y: u32,
    levels: u32,
    tile_px: f32,
    paint: &Paint,
) {
    let scale = (1u32 << levels) as f32;
    let mask = (1u32 << levels) - 1;
    let full_size = tile_px * scale;
    let offset_x = (tile_x & mask) as f32 * tile_px;
    let offset_y = (tile_y & mask) as f32 * tile_px;

    canvas_of(context).save();
    canvas_of(context)
        .clip_rect(Rect::from_wh(tile_px, tile_px), None, None);
    canvas_of(context).draw_image_rect_with_sampling_options(
        image,
        None,
        Rect::from_xywh(-offset_x, -offset_y, full_size, full_size),
        SamplingOptions::new(FilterMode::Linear, MipmapMode::None),
        paint,
    );
    canvas_of(context).restore();
}
