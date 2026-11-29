import com.onthegomap.planetiler.FeatureCollector;
import com.onthegomap.planetiler.FeatureMerge;
import com.onthegomap.planetiler.ForwardingProfile;
import com.onthegomap.planetiler.Planetiler;
import com.onthegomap.planetiler.VectorTile;
import com.onthegomap.planetiler.config.Arguments;
import com.onthegomap.planetiler.geo.TileCoord;
import com.onthegomap.planetiler.reader.SourceFeature;
import com.onthegomap.planetiler.reader.osm.OsmElement;
import com.onthegomap.planetiler.reader.osm.OsmRelationInfo;
import com.onthegomap.planetiler.reader.osm.OsmSourceFeature;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import org.openmaptiles.OpenMapTilesProfile;
import org.openmaptiles.generated.OpenMapTilesSchema;

/**
 * rusty_map's tiles: the OpenMapTiles schema (what the osm-bright style draws) plus extra layers
 * ({@code transit_lines}, {@code poi_details}, {@code bike_ways}, {@code bike_routes}), built in a
 * single Planetiler run into a single archive — one tile source for the whole app.
 *
 * <p>{@code transit_lines}: every stretch of track/road used by public-transport route relations,
 * with {@code mode}, {@code route_count} and, for n = 1..{@value TransitLayer#MAX_ROUTES} (rail
 * first), {@code route_<n>_ref}, {@code route_<n>_colour}, {@code route_<n>_name},
 * {@code route_<n>_network}, {@code route_<n>_mode} and {@code route_<n>_id} (the line's
 * {@code route_master} relation). A line's directions are collapsed into one entry so adjacent
 * stretches merge.
 *
 * <p>{@code poi_details} (z14 only): one point per point of interest carrying its OSM tags, all but
 * names in other languages and mapper bookkeeping (see {@code PoiDetailsLayer.isNoise}),
 * keyed by {@code osm_type}/{@code osm_id} — the same element the OpenMapTiles {@code poi}
 * feature id encodes — so a tapped POI's details need no network request.
 *
 * <p>{@code bike_ways} and {@code bike_routes}: what a cyclist needs that OpenMapTiles drops —
 * see {@link BikeWaysLayer} and {@link BikeRoutesLayer}.
 *
 * <p>Run with {@code java -cp planetiler.jar RustyMapTiles.java --osm_path=... --output=...};
 * see README.md.
 */
public class RustyMapTiles {

  /** Extra layer handler plugged into the OpenMapTiles profile. */
  static class TransitLayer implements ForwardingProfile.OsmRelationPreprocessor,
    ForwardingProfile.FeatureProcessor, ForwardingProfile.LayerPostProcessor {

    static final String LAYER = "transit_lines";
    static final int MAX_ROUTES = 12;
    private static final Set<String> RAIL_MODES =
      Set.of("train", "subway", "light_rail", "tram", "monorail", "funicular");
    private static final Set<String> BUS_MODES = Set.of("bus", "trolleybus");

    private final boolean includeBus;
    /** Route relation id → its line, filled while reading relations (pass 1), read in pass 2. */
    private final Map<Long, Line> lineByRoute = new ConcurrentHashMap<>();

    TransitLayer(boolean includeBus) {
      this.includeBus = includeBus;
    }

    private record Route(
      @Override long id, String mode, String ref, String name, String colour, String network
    ) implements OsmRelationInfo {}

    /** A line (OSM {@code type=route_master}): groups a line's per-direction route relations. */
    private record Line(long id, String ref, String name, String colour, String network) {}

    @Override
    public String name() {
      return LAYER;
    }

    @Override
    public List<OsmRelationInfo> preprocessOsmRelation(OsmElement.Relation relation) {
      if (relation.hasTag("type", "route_master")) {
        var line = new Line(relation.id(), relation.getString("ref", ""),
          relation.getString("name", ""), normalizeColour(relation.getString("colour", "")),
          relation.getString("network", ""));
        for (var member : relation.members()) {
          if (member.type() == OsmElement.Type.RELATION) {
            lineByRoute.put(member.ref(), line);
          }
        }
        return null;
      }
      if (!relation.hasTag("type", "route")) {
        return null;
      }
      String mode = relation.getString("route", "");
      if (!RAIL_MODES.contains(mode) && !(includeBus && BUS_MODES.contains(mode))) {
        return null;
      }
      String ref = relation.getString("ref", "");
      String name = relation.getString("name", "");
      if (ref.isEmpty() && name.isEmpty()) {
        return null;
      }
      return List.of(new Route(relation.id(), mode, ref, name,
        normalizeColour(relation.getString("colour", "")), relation.getString("network", "")));
    }

    @Override
    public void processFeature(SourceFeature feature, FeatureCollector features) {
      if (!OpenMapTilesProfile.OSM_SOURCE.equals(feature.getSource()) || !feature.canBeLine()) {
        return;
      }
      var memberships = feature.relationInfo(Route.class);
      if (memberships.isEmpty()) {
        return;
      }
      Map<String, Route> lines = new LinkedHashMap<>();
      for (var membership : memberships) {
        Route route = asLine(membership.relation());
        String key = route.mode + "|" + route.network + "|"
          + (route.ref.isEmpty() ? route.name : route.ref);
        lines.putIfAbsent(key, route);
      }
      List<Route> sorted = new ArrayList<>(lines.values());
      sorted.sort(Comparator.comparingInt((Route r) -> modeRank(r.mode))
        .thenComparing(r -> r.ref.length())
        .thenComparing(r -> r.ref));

      int minZoom = sorted.stream().mapToInt(r -> minZoom(r.mode)).min().orElse(12);
      var line = features.line(LAYER)
        .setZoomRange(minZoom, 14)
        .setMinPixelSize(0)
        .setAttr("mode", sorted.getFirst().mode)
        .setAttr("route_count", sorted.size());
      for (int i = 0; i < Math.min(sorted.size(), MAX_ROUTES); i++) {
        Route route = sorted.get(i);
        String prefix = "route_" + (i + 1) + "_";
        line.setAttr(prefix + "ref", route.ref)
          .setAttr(prefix + "colour", route.colour.isEmpty() ? null : route.colour)
          .setAttr(prefix + "name", route.name)
          .setAttr(prefix + "network", route.network.isEmpty() ? null : route.network)
          .setAttr(prefix + "mode", route.mode)
          .setAttr(prefix + "id", route.id() == 0 ? null : route.id());
      }
    }

    @Override
    public List<VectorTile.Feature> postProcess(int zoom, List<VectorTile.Feature> items) {
      // Stretches with the same set of lines join into long lines.
      return FeatureMerge.mergeLineStrings(items, 0.5, 0.1, 4);
    }

    /** `route` described by its line: route_master values win, the route's own fill the gaps. */
    private Route asLine(Route route) {
      Line line = lineByRoute.get(route.id());
      if (line == null) {
        // No route_master: strip the direction ("Ligne 1 : A → B" → "Ligne 1"), and keep this
        // route's own id so the app can still fetch and draw the line.
        int colon = route.name.indexOf(" : ");
        String name = colon >= 0 ? route.name.substring(0, colon) : route.name;
        return new Route(route.id(), route.mode, route.ref, name, route.colour, route.network);
      }
      return new Route(line.id(), route.mode,
        line.ref().isEmpty() ? route.ref : line.ref(),
        line.name().isEmpty() ? route.name : line.name(),
        line.colour().isEmpty() ? route.colour : line.colour(),
        line.network().isEmpty() ? route.network : line.network());
    }

    private static String normalizeColour(String colour) {
      String c = colour.trim().toLowerCase();
      if (c.matches("#[0-9a-f]{6}")) {
        return c;
      }
      if (c.matches("#[0-9a-f]{3}")) {
        return "#" + c.charAt(1) + c.charAt(1) + c.charAt(2) + c.charAt(2) + c.charAt(3) + c.charAt(3);
      }
      if (c.matches("[0-9a-f]{6}")) {
        return "#" + c;
      }
      return c;
    }

    /** Lower takes the first slots: rail before bus. */
    private static int modeRank(String mode) {
      return switch (mode) {
        case "train" -> 0;
        case "subway" -> 1;
        case "light_rail" -> 2;
        case "tram" -> 3;
        case "monorail", "funicular" -> 4;
        default -> 5;
      };
    }

    private static int minZoom(String mode) {
      return switch (mode) {
        case "train" -> 5;
        case "subway", "light_rail", "tram", "monorail", "funicular" -> 9;
        default -> 12;
      };
    }
  }

  /** Extra layer: the detail tags of named points of interest. */
  static class PoiDetailsLayer implements ForwardingProfile.FeatureProcessor,
    ForwardingProfile.TilePostProcessor {

    static final String LAYER = "poi_details";

    /** Tags that make a named element a point of interest (mirrors the OpenMapTiles poi layer). */
    private static final List<String> POI_KEYS = List.of("amenity", "shop", "tourism", "leisure",
      "historic", "office", "craft", "sport", "healthcare", "railway", "public_transport",
      "aeroway", "man_made", "landuse", "waterway", "barrier", "building");

    /**
     * Tags that only say what the place is (or are about its geometry): copied, but not enough on
     * their own for a details point — the base map's poi feature already says as much, and the
     * app then asks the OSM API.
     */
    private static final Set<String> KIND_KEYS = Set.of("amenity", "shop", "tourism", "leisure",
      "historic", "office", "craft", "sport", "healthcare", "railway", "public_transport",
      "aeroway", "man_made", "landuse", "waterway", "barrier", "building", "highway", "bus",
      "tram", "area", "type", "layer", "level", "indoor");

    /** Longest value copied: a few paragraphs of `description` are plenty in a drawer. */
    private static final int MAX_VALUE_LENGTH = 600;

    /**
     * Keys never worth a byte in the tile: edit bookkeeping, mapper notes, and the translated or
     * alternative names (the drawer's title is `name`). Everything else is copied, so the drawer
     * shows whatever mappers recorded without a network request.
     */
    static boolean isNoise(String key) {
      String base = key.contains(":") ? key.substring(0, key.indexOf(':')) : key;
      return (base.equals("name") && !key.equals("name"))
        || (base.endsWith("_name") && !base.equals("artist_name"))
        || base.equals("source") || base.equals("note") || base.equals("fixme")
        || base.equals("FIXME") || base.equals("created_by") || base.equals("comment")
        || (base.equals("wikipedia") && !key.equals("wikipedia"))
        || key.endsWith(":wikidata") || key.endsWith(":wikipedia")
        || base.equals("tiger") || base.equals("gnis") || base.equals("mapillary")
        || key.equals("ref:FR:FANTOIR") || key.startsWith("not:");
    }

    @Override
    public void processFeature(SourceFeature feature, FeatureCollector features) {
      if (!OpenMapTilesProfile.OSM_SOURCE.equals(feature.getSource())
        || (POI_KEYS.stream().noneMatch(feature::hasTag)
          && !feature.hasTag("highway", "bus_stop"))) {
        return;
      }
      Map<String, String> details = new LinkedHashMap<>();
      for (Map.Entry<String, Object> tag : feature.tags().entrySet()) {
        String key = tag.getKey();
        if (key.equals("name") || isNoise(key) || !(tag.getValue() instanceof String value)
          || value.isBlank()) {
          continue;
        }
        details.put(key, value.length() > MAX_VALUE_LENGTH
          ? value.substring(0, MAX_VALUE_LENGTH) + "…" : value);
      }
      // Unnamed elements included (a post box's collection times, a bus stop's shelter…), but
      // only with a detail of their own: a bare bench or waste basket is not worth a point.
      if (details.keySet().stream().allMatch(KIND_KEYS::contains)) {
        return;
      }
      String osmType = feature instanceof OsmSourceFeature<?> osm
        ? switch (osm.originalElement()) {
            case OsmElement.Node node -> "node";
            case OsmElement.Way way -> "way";
            case OsmElement.Relation relation -> "relation";
            default -> null;
          }
        : null;
      if (osmType == null) {
        return;
      }
      FeatureCollector.Feature point;
      if (feature.isPoint()) {
        point = features.point(LAYER);
      } else if (feature.canBePolygon()) {
        point = features.pointOnSurface(LAYER);
      } else {
        return;
      }
      point.setZoomRange(14, 14)
        .setBufferPixels(0)
        .setAttr("osm_type", osmType)
        .setAttr("osm_id", feature.id())
        .setAttr("name", feature.getString("name"));
      details.forEach(point::setAttr);
    }

    /** Unnamed POIs nobody looks for: a city tile had hundreds of garden pools and gates. */
    private static final Set<String> UNNAMED_DROPPED = Set.of("swimming_pool", "gate",
      "lift_gate", "waste_basket", "bollard");

    /**
     * Drops {@link #UNNAMED_DROPPED} icons from OpenMapTiles' poi layer (unnamed parking stays:
     * people do look for those), then keeps only the details of elements with an icon left in
     * the tile: the app reads them when that icon is tapped, and nothing else. Most elements
     * matching POI_KEYS get none (plain houses, benches…), and were most of the layer. Both
     * layers carry the same Planetiler feature id for an element.
     */
    @Override
    public Map<String, List<VectorTile.Feature>> postProcessTile(TileCoord tile,
      Map<String, List<VectorTile.Feature>> layers) {
      Map<String, List<VectorTile.Feature>> result = new HashMap<>(layers);
      // Bike stops (see BikeStopsLayer) join the poi layer: the style and the app draw and open
      // them like any other place.
      List<VectorTile.Feature> stops = layers.getOrDefault(BikeStopsLayer.LAYER, List.of());
      result.remove(BikeStopsLayer.LAYER);
      List<VectorTile.Feature> icons = java.util.stream.Stream.concat(
          layers.getOrDefault("poi", List.of()).stream()
            .filter(icon -> !(icon.tags().get("subclass") instanceof String kind
                && UNNAMED_DROPPED.contains(kind))
              || icon.tags().get("name") instanceof String name && !name.isBlank()),
          stops.stream().map(stop -> new VectorTile.Feature("poi", stop.id(), stop.geometry(),
            stop.tags(), stop.group())))
        .toList();
      if (!icons.isEmpty() || layers.containsKey("poi")) {
        result.put("poi", icons);
      }
      Set<Long> iconIds = new HashSet<>();
      icons.forEach(icon -> iconIds.add(icon.id()));
      List<VectorTile.Feature> details = layers.getOrDefault(LAYER, List.of()).stream()
        .filter(detail -> iconIds.contains(detail.id()))
        .toList();
      if (details.isEmpty()) {
        result.remove(LAYER);
      } else {
        result.put(LAYER, details);
      }
      return result;
    }
  }

  /**
   * Extra layer: every way a bike can take, with what tells a rider how it rides. OpenMapTiles'
   * {@code transportation} keeps only {@code class}, {@code subclass}, a paved/unpaved
   * {@code surface} and {@code access=no}: a forest track closed to cars, a gravel path and a
   * cycle lane painted on a busy road all look alike there. Attributes:
   *
   * <ul>
   *   <li>{@code kind}: {@code cycleway}, {@code path}, {@code footway} (bikes allowed),
   *       {@code bridleway}, {@code track} or {@code road} (a road with cycle infrastructure, or
   *       one open to bikes against its one-way traffic);
   *   <li>{@code highway}: the OSM value, for roads ({@code residential}, {@code primary}…);
   *   <li>{@code cycleway} (roads): the best of both sides — {@code track} (kerbed off),
   *       {@code lane} (painted), {@code busway} (shared with buses), {@code shared_lane}
   *       (sharrows);
   *   <li>{@code contraflow}: open to bikes both ways on a one-way street (France's "double sens
   *       cyclable");
   *   <li>{@code bicycle}: {@code designated}, {@code yes}, {@code permissive} or
   *       {@code dismount} (ways tagged {@code bicycle=no} are left out);
   *   <li>{@code motor}: {@code no}, {@code private}, {@code agricultural} or {@code forestry}
   *       when cars and motorbikes may not use it — tracks and roads only (cycleways and paths
   *       never take them anyway);
   *   <li>{@code surface}: {@code paved}, {@code cobbles}, {@code compacted}, {@code gravel},
   *       {@code ground} or {@code unpaved} (OSM's dozens of values grouped by how they ride);
   *   <li>{@code smoothness}: OSM's ({@code excellent} … {@code impassable});
   *   <li>{@code tracktype}: {@code grade1} (paved) … {@code grade5} (soft, barely a track);
   *   <li>{@code mtb_scale}: 0 (any bike) … 6 (unrideable), from {@code mtb:scale};
   *   <li>{@code lit}: true when lit.
   * </ul>
   *
   * <p>Cycleways from z11, roads with cycle infrastructure from z12, the rest (tracks and paths:
   * millions of them in rural France) from z13.
   */
  static class BikeWaysLayer implements ForwardingProfile.FeatureProcessor,
    ForwardingProfile.LayerPostProcessor {

    static final String LAYER = "bike_ways";

    private static final Set<String> ROADS = Set.of("trunk", "primary", "secondary", "tertiary",
      "unclassified", "residential", "living_street", "service", "trunk_link", "primary_link",
      "secondary_link", "tertiary_link");
    private static final Set<String> ALLOWED = Set.of("designated", "yes", "permissive",
      "dismount");
    private static final Set<String> CLOSED_TO_MOTORS = Set.of("no", "private", "agricultural",
      "forestry");
    private static final Set<String> SMOOTHNESS = Set.of("excellent", "good", "intermediate",
      "bad", "very_bad", "horrible", "very_horrible", "impassable");
    /** Road cycle infrastructure, best first. */
    private static final List<String> CYCLEWAYS = List.of("track", "lane", "busway",
      "shared_lane");

    @Override
    public String name() {
      return LAYER;
    }

    @Override
    public void processFeature(SourceFeature feature, FeatureCollector features) {
      if (!OpenMapTilesProfile.OSM_SOURCE.equals(feature.getSource()) || !feature.canBeLine()
        || !(feature.getTag("highway") instanceof String highway)
        || feature.hasTag("area", "yes")) {
        return;
      }
      String bicycle = feature.getString("bicycle", "");
      // Closed to everyone, or to every vehicle (a bike is one), unless bikes are let in.
      boolean closed = feature.hasTag("access", "no", "private")
        || feature.hasTag("vehicle", "no", "private");
      if (bicycle.equals("no") || bicycle.equals("use_sidepath")
        || (closed && !ALLOWED.contains(bicycle))) {
        return;
      }
      String kind;
      String cycleway = null;
      boolean contraflow = false;
      int minZoom = 13;
      switch (highway) {
        case "cycleway" -> {
          kind = "cycleway";
          minZoom = 11;
        }
        // A path is open to bikes unless it says otherwise.
        case "path" -> kind = bicycle.equals("designated") ? "cycleway" : "path";
        case "footway", "pedestrian" -> {
          if (!ALLOWED.contains(bicycle)) {
            return;
          }
          kind = bicycle.equals("designated") ? "cycleway" : "footway";
        }
        case "bridleway" -> kind = "bridleway";
        case "track" -> kind = "track";
        default -> {
          if (!ROADS.contains(highway)) {
            return;
          }
          cycleway = roadCycleway(feature);
          contraflow = isContraflow(feature);
          if (cycleway == null && !contraflow && !bicycle.equals("designated")) {
            return;
          }
          kind = "road";
          minZoom = 12;
        }
      }
      if (kind.equals("cycleway")) {
        minZoom = 11;
      }

      var line = features.line(LAYER)
        .setZoomRange(minZoom, 14)
        .setMinPixelSize(0)
        .setAttr("kind", kind)
        .setAttr("highway", kind.equals("road") ? highway : null)
        .setAttr("cycleway", cycleway)
        .setAttr("contraflow", contraflow ? true : null)
        .setAttr("bicycle", ALLOWED.contains(bicycle) ? bicycle : null)
        .setAttr("surface", surface(feature.getString("surface", "")))
        .setAttr("smoothness", SMOOTHNESS.contains(feature.getString("smoothness", ""))
          ? feature.getString("smoothness") : null)
        .setAttr("lit", feature.hasTag("lit", "yes", "24/7", "automatic") ? true : null);
      if (kind.equals("track") || kind.equals("road")) {
        line.setAttr("motor", motor(feature));
      }
      if (kind.equals("track") && feature.getString("tracktype", "").matches("grade[1-5]")) {
        line.setAttr("tracktype", feature.getString("tracktype"));
      }
      String scale = feature.getString("mtb:scale", "");
      if (!scale.isEmpty() && Character.isDigit(scale.charAt(0))) {
        line.setAttr("mtb_scale", Character.digit(scale.charAt(0), 10));
      }
    }

    @Override
    public List<VectorTile.Feature> postProcess(int zoom, List<VectorTile.Feature> items) {
      // Neighbouring stretches riding the same join into long lines.
      return FeatureMerge.mergeLineStrings(items, 0.5, 0.1, 4);
    }

    /** The best cycle infrastructure on either side of a road, or null. */
    private static String roadCycleway(SourceFeature feature) {
      String best = null;
      for (String key : List.of("cycleway", "cycleway:both", "cycleway:left", "cycleway:right")) {
        String value = feature.getString(key, "");
        // "opposite_lane" is a lane (the contraflow is recorded on its own).
        String kind = value.startsWith("opposite_") ? value.substring("opposite_".length())
          : value.equals("share_busway") ? "busway" : value;
        if (CYCLEWAYS.contains(kind)
          && (best == null || CYCLEWAYS.indexOf(kind) < CYCLEWAYS.indexOf(best))) {
          best = kind;
        }
      }
      return best;
    }

    /** Open to bikes against a one-way street's traffic. */
    private static boolean isContraflow(SourceFeature feature) {
      boolean oneway = feature.hasTag("oneway", "yes", "1", "-1")
        || feature.hasTag("junction", "roundabout");
      return oneway && (feature.hasTag("oneway:bicycle", "no")
        || feature.getString("cycleway", "").startsWith("opposite"));
    }

    /** Why cars and motorbikes can't use it, or null when they can. */
    private static String motor(SourceFeature feature) {
      for (String key : List.of("motor_vehicle", "vehicle", "access")) {
        String value = feature.getString(key, "");
        if (!value.isEmpty()) {
          // The most specific key that says anything decides.
          return CLOSED_TO_MOTORS.contains(value) ? value : null;
        }
      }
      return null;
    }

    /** OSM's surfaces grouped by how they ride. */
    private static String surface(String surface) {
      return switch (surface) {
        case "" -> null;
        case "asphalt", "paved", "concrete", "concrete:plates", "concrete:lanes",
          "paving_stones", "chipseal", "metal", "wood", "rubber", "tartan" -> "paved";
        case "sett", "cobblestone", "unhewn_cobblestone", "cobblestone:flattened" -> "cobbles";
        case "compacted", "fine_gravel" -> "compacted";
        case "gravel", "pebblestone", "rock", "stone" -> "gravel";
        case "dirt", "earth", "ground", "grass", "mud", "sand", "woodchips", "grass_paver",
          "soil" -> "ground";
        default -> "unpaved";
      };
    }
  }

  /**
   * Extra layer: signed cycle routes (OSM {@code route=bicycle} and {@code route=mtb} relations),
   * a way's routes collapsed into one feature like {@code transit_lines}: {@code route_count},
   * and for n = 1..{@value MAX_ROUTES} (longest-distance network first) {@code route_<n>_network}
   * ({@code icn} EuroVelo, {@code ncn} national, {@code rcn} regional, {@code lcn} local, or
   * {@code mtb}), {@code route_<n>_ref} ("EV6", "V50"), {@code route_<n>_name} and
   * {@code route_<n>_id}. EuroVelo from z5, national from z6, regional from z8, local and
   * mountain bike from z10.
   */
  static class BikeRoutesLayer implements ForwardingProfile.OsmRelationPreprocessor,
    ForwardingProfile.FeatureProcessor, ForwardingProfile.LayerPostProcessor {

    static final String LAYER = "bike_routes";
    static final int MAX_ROUTES = 6;
    private static final List<String> NETWORKS = List.of("icn", "ncn", "rcn", "lcn", "mtb");

    private record Route(@Override long id, String network, String ref, String name)
      implements OsmRelationInfo {}

    @Override
    public String name() {
      return LAYER;
    }

    @Override
    public List<OsmRelationInfo> preprocessOsmRelation(OsmElement.Relation relation) {
      if (!relation.hasTag("type", "route") || !relation.hasTag("route", "bicycle", "mtb")
        || relation.hasTag("state", "proposed")) {
        return null;
      }
      String network = relation.hasTag("route", "mtb") ? "mtb"
        : NETWORKS.contains(relation.getString("network", "")) ? relation.getString("network")
        : "lcn";
      String ref = relation.getString("ref", "");
      String name = relation.getString("name", "");
      if (ref.isEmpty() && name.isEmpty()) {
        return null;
      }
      return List.of(new Route(relation.id(), network, ref, name));
    }

    @Override
    public void processFeature(SourceFeature feature, FeatureCollector features) {
      if (!OpenMapTilesProfile.OSM_SOURCE.equals(feature.getSource()) || !feature.canBeLine()) {
        return;
      }
      var memberships = feature.relationInfo(Route.class);
      if (memberships.isEmpty()) {
        return;
      }
      // One entry per route: a relation can hold a way twice (once per direction), and a long
      // route's stages are relations of their own, meeting on shared ways.
      Map<String, Route> routes = new LinkedHashMap<>();
      for (var membership : memberships) {
        Route route = membership.relation();
        routes.putIfAbsent(route.network + "|" + (route.ref.isEmpty() ? route.name : route.ref),
          route);
      }
      List<Route> sorted = new ArrayList<>(routes.values());
      sorted.sort(Comparator.comparingInt((Route r) -> NETWORKS.indexOf(r.network))
        .thenComparing(Route::ref));
      var line = features.line(LAYER)
        .setZoomRange(minZoom(sorted.getFirst().network), 14)
        .setMinPixelSize(0)
        .setAttr("route_count", sorted.size());
      for (int i = 0; i < Math.min(sorted.size(), MAX_ROUTES); i++) {
        Route route = sorted.get(i);
        String prefix = "route_" + (i + 1) + "_";
        line.setAttr(prefix + "network", route.network)
          .setAttr(prefix + "ref", route.ref.isEmpty() ? null : route.ref)
          .setAttr(prefix + "name", route.name.isEmpty() ? null : route.name)
          .setAttr(prefix + "id", route.id());
      }
    }

    @Override
    public List<VectorTile.Feature> postProcess(int zoom, List<VectorTile.Feature> items) {
      return FeatureMerge.mergeLineStrings(items, 0.5, 0.1, 4);
    }

    private static int minZoom(String network) {
      return switch (network) {
        case "icn" -> 5;
        case "ncn" -> 6;
        case "rcn" -> 8;
        default -> 10;
      };
    }
  }

  /**
   * Repair stations, bike pumps and shops that mend bikes without being bike shops, which
   * OpenMapTiles' poi layer leaves out (it has bike shops, parking, rental and drinking water). Emitted here as {@code bike_stops} and moved into
   * {@code poi} by {@link PoiDetailsLayer#postProcessTile} as class {@code bicycle} (the bike
   * icon), subclass {@code bicycle_repair_station}, {@code bicycle_repair_shop} or
   * {@code bicycle_pump}, at the lowest rank
   * (drawn where there's room, named or not). z14 only.
   */
  static class BikeStopsLayer implements ForwardingProfile.FeatureProcessor {

    static final String LAYER = "bike_stops";
    /** Below every OpenMapTiles poi rank: shown after them, where there's room. */
    private static final int RANK = 30;

    @Override
    public void processFeature(SourceFeature feature, FeatureCollector features) {
      if (!OpenMapTilesProfile.OSM_SOURCE.equals(feature.getSource())) {
        return;
      }
      boolean business = feature.hasTag("shop") || feature.hasTag("craft");
      String subclass;
      if (feature.hasTag("amenity", "bicycle_repair_station")) {
        subclass = "bicycle_repair_station";
      } else if (feature.hasTag("shop", "bicycle")) {
        // Already on the map (OpenMapTiles' bike shops); its services are in its details.
        return;
      } else if (business && (feature.hasTag("service:bicycle:repair", "yes")
        || feature.hasTag("service:bicycle:pump", "yes") && feature.hasTag("shop", "repair"))) {
        // A repair shop (or a cobbler, a garage…) that mends bikes: OpenMapTiles has no icon
        // for it.
        subclass = "bicycle_repair_shop";
      } else if (!business && feature.hasTag("service:bicycle:pump", "yes")) {
        subclass = "bicycle_pump";
      } else {
        return;
      }
      FeatureCollector.Feature point;
      if (feature.isPoint()) {
        point = features.point(LAYER);
      } else if (feature.canBePolygon()) {
        point = features.pointOnSurface(LAYER);
      } else {
        return;
      }
      point.setZoomRange(14, 14)
        .setBufferPixels(0)
        .setAttr("class", "bicycle")
        .setAttr("subclass", subclass)
        .setAttr("name", feature.getString("name"))
        .setAttr("rank", RANK);
    }
  }

  /**
   * Extra layer: roads closed to cars and motorbikes. OpenMapTiles' {@code transportation} only
   * keeps {@code access=no}: a private drive ({@code access=private}, ten times as common), a
   * road for farm or forestry vehicles, or one closed to motor vehicles alone looks like any
   * street. {@code motor}: {@code no}, {@code private}, {@code agricultural} or
   * {@code forestry}, from the most specific of {@code motorcar}, {@code motor_vehicle},
   * {@code vehicle} and {@code access} that says anything. Roads only (tracks are in
   * {@code bike_ways}); z13 and z14.
   */
  static class RoadAccessLayer implements ForwardingProfile.FeatureProcessor,
    ForwardingProfile.LayerPostProcessor {

    static final String LAYER = "road_access";
    private static final Set<String> ROADS = Set.of("trunk", "primary", "secondary", "tertiary",
      "unclassified", "residential", "living_street", "service", "road");
    private static final Set<String> CLOSED = Set.of("no", "private", "agricultural",
      "forestry");

    @Override
    public String name() {
      return LAYER;
    }

    @Override
    public void processFeature(SourceFeature feature, FeatureCollector features) {
      if (!OpenMapTilesProfile.OSM_SOURCE.equals(feature.getSource()) || !feature.canBeLine()
        || !(feature.getTag("highway") instanceof String highway) || !ROADS.contains(highway)
        || feature.hasTag("area", "yes")) {
        return;
      }
      for (String key : List.of("motorcar", "motor_vehicle", "vehicle", "access")) {
        String value = feature.getString(key, "");
        if (value.isEmpty()) {
          continue;
        }
        if (CLOSED.contains(value)) {
          features.line(LAYER)
            .setZoomRange(13, 14)
            .setMinPixelSize(0)
            .setAttr("motor", value);
        }
        return;
      }
    }

    @Override
    public List<VectorTile.Feature> postProcess(int zoom, List<VectorTile.Feature> items) {
      return FeatureMerge.mergeLineStrings(items, 0.5, 0.1, 4);
    }
  }

  public static void main(String[] args) throws Exception {
    Arguments arguments = Arguments.fromArgsOrConfigFile(args);
    Path sourcesDir = arguments.file("download_dir", "download directory", Path.of("data", "sources"));
    String area = arguments.getString("area", "Geofabrik extract when osm_path isn't set", "monaco");
    boolean bus = arguments.getBoolean("bus", "include bus lines in transit_lines", true);
    Path output = arguments.file("output", "output archive (.pmtiles or .mbtiles)",
      Path.of("data", "rusty_map.pmtiles"));

    // Same sources as Planetiler's OpenMapTilesMain, plus the transit layer.
    Planetiler.create(arguments)
      .setDefaultLanguages(OpenMapTilesSchema.LANGUAGES)
      .fetchWikidataNameTranslations(sourcesDir.resolve("wikidata_names.json"))
      .setProfile(planetiler -> {
        var profile = new OpenMapTilesProfile(planetiler);
        profile.registerHandler(new TransitLayer(bus));
        profile.registerHandler(new PoiDetailsLayer());
        profile.registerHandler(new BikeWaysLayer());
        profile.registerHandler(new BikeRoutesLayer());
        profile.registerHandler(new BikeStopsLayer());
        profile.registerHandler(new RoadAccessLayer());
        return profile;
      })
      .addShapefileSource("EPSG:3857", OpenMapTilesProfile.LAKE_CENTERLINE_SOURCE,
        sourcesDir.resolve("lake_centerline.shp.zip"),
        "https://dev.maptiler.download/geodata/omt/lake_centerline.shp.zip")
      .addShapefileSource(OpenMapTilesProfile.WATER_POLYGON_SOURCE,
        sourcesDir.resolve("water-polygons-split-3857.zip"),
        "https://osmdata.openstreetmap.de/download/water-polygons-split-3857.zip")
      .addNaturalEarthSource(OpenMapTilesProfile.NATURAL_EARTH_SOURCE,
        sourcesDir.resolve("natural_earth_vector.sqlite.zip"),
        "https://dev.maptiler.download/geodata/omt/natural_earth_vector.sqlite.zip")
      .addOsmSource(OpenMapTilesProfile.OSM_SOURCE,
        sourcesDir.resolve(area.replaceAll("[^a-zA-Z]+", "_") + ".osm.pbf"),
        "geofabrik:" + area)
      .overwriteOutput(output)
      .run();
  }
}
