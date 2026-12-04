import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { decodeRoadsBinary, type DecodedRoadBuffers } from "./binary";
import type {
  BBox,
  CachedCitySummary,
  ElevationSample,
  IngestProgress,
  LoadedCityPayload,
} from "./types";

export async function listCities(): Promise<CachedCitySummary[]> {
  return invoke<CachedCitySummary[]>("list_cities");
}

export async function loadCity(cityId: string): Promise<LoadedCityPayload> {
  return invoke<LoadedCityPayload>("load_city", { cityId });
}

export async function deleteCity(cityId: string): Promise<void> {
  return invoke<void>("delete_city", { cityId });
}

export async function cancelIngest(): Promise<void> {
  return invoke<void>("cancel_ingest");
}

export async function fetchCityBbox(params: {
  name: string;
  bbox: BBox;
  fetchDem: boolean;
  includeBuildings: boolean;
}): Promise<LoadedCityPayload> {
  return invoke<LoadedCityPayload>("fetch_city_bbox", {
    req: {
      name: params.name,
      min_lon: params.bbox.min_lon,
      min_lat: params.bbox.min_lat,
      max_lon: params.bbox.max_lon,
      max_lat: params.bbox.max_lat,
      fetch_dem: params.fetchDem,
      include_buildings: params.includeBuildings,
    },
  });
}

export async function importCityPbf(params: {
  name: string;
  pbfPath: string;
  bbox: BBox;
  fetchDem: boolean;
}): Promise<LoadedCityPayload> {
  return invoke<LoadedCityPayload>("import_city_pbf", {
    req: {
      name: params.name,
      pbf_path: params.pbfPath,
      min_lon: params.bbox.min_lon,
      min_lat: params.bbox.min_lat,
      max_lon: params.bbox.max_lon,
      max_lat: params.bbox.max_lat,
      fetch_dem: params.fetchDem,
    },
  });
}

export async function getRoadsBinary(): Promise<DecodedRoadBuffers> {
  const raw = await invoke<ArrayBuffer>("get_roads_bin");
  return decodeRoadsBinary(raw);
}

export async function sampleElevation(
  lon: number,
  lat: number,
): Promise<ElevationSample | null> {
  return invoke<ElevationSample | null>("sample_elevation", { lon, lat });
}

export async function pickPbfFile(): Promise<string | null> {
  const res = await open({
    multiple: false,
    title: "Select OpenStreetMap .osm.pbf extract",
    filters: [{ name: "OSM PBF", extensions: ["pbf"] }],
  });
  return typeof res === "string" ? res : null;
}

export async function onIngestProgress(
  handler: (progress: IngestProgress) => void,
): Promise<UnlistenFn> {
  return listen<IngestProgress>("ingest:progress", (ev) => handler(ev.payload));
}
