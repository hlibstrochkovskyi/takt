import type { CachedCitySummary } from "../ipc/types";
import { centerOf } from "./bbox";

export interface Place {
  id: string;
  name: string;
  subtitle: string;
  lon: number;
  lat: number;
  zoom: number;
  isSaved?: boolean;
}

/** Part of an answer of the Photon geocoder. */
interface PhotonFeature {
  geometry?: { coordinates?: [number, number] };
  properties?: {
    osm_id?: number;
    osm_type?: string;
    osm_value?: string;
    name?: string;
    city?: string;
    state?: string;
    country?: string;
    /** West, north, east, south. */
    extent?: [number, number, number, number];
  };
}

const MAX_PLACES = 6;
const DEFAULT_ZOOM = 12.6;
const ZOOM_OF_KIND: Record<string, number> = {
  country: 6,
  state: 8.5,
  region: 8.5,
  city: 12.2,
  metropolis: 12.2,
  town: 12.9,
  suburb: 13.6,
  borough: 13.6,
  quarter: 13.6,
  village: 13.6,
};

/** Zoom at which an area of this size in degrees fills the map. */
function zoomOfSpan(lonSpan: number, latSpan: number, fallback: number): number {
  const span = Math.max(Math.abs(lonSpan), Math.abs(latSpan));
  if (!Number.isFinite(span) || span <= 1e-4) return fallback;
  return Math.max(10.2, Math.min(14.2, Math.log2(360 / span) - 1.35));
}

function placeOf({ geometry, properties: p }: PhotonFeature): Place | null {
  const [lon, lat] = geometry?.coordinates ?? [];
  if (!p || lon === undefined || lat === undefined) return null;
  const name = (p.name || p.city || p.state || p.country || "").trim();
  if (!name) return null;
  const kindZoom = ZOOM_OF_KIND[p.osm_value ?? ""] ?? DEFAULT_ZOOM;
  const [west, north, east, south] = p.extent ?? [0, 0, 0, 0];
  return {
    id: `${p.osm_type}-${p.osm_id}-${lon.toFixed(3)}`,
    name,
    subtitle: [p.city, p.state, p.country].filter((part) => part && part !== name).join(", "),
    lon,
    lat,
    zoom: zoomOfSpan(east - west, north - south, kindZoom),
  };
}

/** Asks the public Photon geocoder for places with this name. */
export async function searchPlaces(query: string, signal: AbortSignal): Promise<Place[]> {
  const url = `https://photon.komoot.io/api/?q=${encodeURIComponent(query)}&limit=${MAX_PLACES + 1}`;
  const response = await fetch(url, { signal, headers: { Accept: "application/json" } });
  if (!response.ok) throw new Error(`Geocoder returned ${response.status}`);
  const { features = [] } = (await response.json()) as { features?: PhotonFeature[] };
  // The same place is often listed as a node and as an area.
  const places = new Map<string, Place>();
  for (const feature of features) {
    const place = placeOf(feature);
    if (!place) continue;
    const key = `${place.name}|${place.subtitle}`.toLowerCase();
    if (!places.has(key)) places.set(key, place);
  }
  return [...places.values()].slice(0, MAX_PLACES);
}

export function searchSavedCities(cities: CachedCitySummary[], query: string): Place[] {
  const wanted = query.toLowerCase();
  return cities
    .filter((city) => city.name.toLowerCase().includes(wanted))
    .slice(0, wanted ? 3 : 4)
    .map(({ id, name, area_km2, bbox }) => ({
      id: `saved-${id}`,
      name,
      subtitle: `${area_km2.toFixed(1)} km²`,
      ...centerOf(bbox),
      zoom: zoomOfSpan(bbox.max_lon - bbox.min_lon, bbox.max_lat - bbox.min_lat, 13),
      isSaved: true,
    }));
}
