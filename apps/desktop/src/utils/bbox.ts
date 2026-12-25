import type { BBox } from "../ipc/types";

const KM_PER_DEG_LAT = 111.13;
const KM_PER_DEG_LON_AT_EQUATOR = 111.32;

function kmPerDegLon(lat: number): number {
  return KM_PER_DEG_LON_AT_EQUATOR * Math.max(0.2, Math.cos((lat * Math.PI) / 180));
}

export function areaKm2(b: BBox): number {
  const height = (b.max_lat - b.min_lat) * KM_PER_DEG_LAT;
  const width = (b.max_lon - b.min_lon) * kmPerDegLon((b.min_lat + b.max_lat) / 2);
  return Math.max(0, width * height);
}

export function centerOf(b: BBox): { lon: number; lat: number } {
  return { lon: (b.min_lon + b.max_lon) / 2, lat: (b.min_lat + b.max_lat) / 2 };
}

export function squareAround(center: { lon: number; lat: number }, halfKm: number): BBox {
  const lat = halfKm / KM_PER_DEG_LAT;
  const lon = halfKm / kmPerDegLon(center.lat);
  return {
    min_lon: center.lon - lon,
    min_lat: center.lat - lat,
    max_lon: center.lon + lon,
    max_lat: center.lat + lat,
  };
}
