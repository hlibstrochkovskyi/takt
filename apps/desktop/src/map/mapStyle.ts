import type { StyleSpecification } from "maplibre-gl";

/**
 * Custom dark urban-analytics vector map style backed by free OpenFreeMap planet tiles.
 * Includes crisp district, river, and street labels plus translucent X-Ray surface mode.
 */
export function buildDarkUrbanStyle(): StyleSpecification {
  return {
    version: 8,
    name: "UrbanSim Dark",
    glyphs: "https://tiles.openfreemap.org/fonts/{fontstack}/{range}.pbf",
    sources: {
      openmaptiles: {
        type: "vector",
        url: "https://tiles.openfreemap.org/planet",
      },
    },
    layers: [
      {
        id: "background",
        type: "background",
        paint: {
          "background-color": "#090a0f",
        },
      },
      {
        id: "landuse-park",
        type: "fill",
        source: "openmaptiles",
        "source-layer": "park",
        paint: {
          "fill-color": "#0e1a17",
          "fill-opacity": 0.75,
        },
      },
      {
        id: "landuse-urban",
        type: "fill",
        source: "openmaptiles",
        "source-layer": "landuse",
        filter: ["in", "class", "residential", "commercial", "industrial", "retail"],
        paint: {
          "fill-color": "#11131a",
          "fill-opacity": 0.6,
        },
      },
      {
        id: "water-fill",
        type: "fill",
        source: "openmaptiles",
        "source-layer": "water",
        paint: {
          "fill-color": "#0c1d30",
          "fill-opacity": 0.9,
        },
      },
      {
        id: "waterway-line",
        type: "line",
        source: "openmaptiles",
        "source-layer": "waterway",
        paint: {
          "line-color": "#102a45",
          "line-width": ["interpolate", ["linear"], ["zoom"], 10, 0.8, 15, 2.5],
        },
      },
      {
        id: "basemap-roads",
        type: "line",
        source: "openmaptiles",
        "source-layer": "transportation",
        paint: {
          "line-color": "#272a36",
          "line-opacity": 0.65,
          "line-width": ["interpolate", ["linear"], ["zoom"], 10, 0.5, 14, 1.8, 17, 4.0],
        },
      },
      {
        id: "buildings-3d",
        type: "fill-extrusion",
        source: "openmaptiles",
        "source-layer": "building",
        minzoom: 12.5,
        paint: {
          "fill-extrusion-color": "#1c2030",
          "fill-extrusion-height": [
            "coalesce",
            ["get", "render_height"],
            ["get", "height"],
            10,
          ],
          "fill-extrusion-base": [
            "coalesce",
            ["get", "render_min_height"],
            ["get", "min_height"],
            0,
          ],
          "fill-extrusion-opacity": 0.82,
        },
      },
      {
        id: "admin-boundary",
        type: "line",
        source: "openmaptiles",
        "source-layer": "boundary",
        filter: ["<=", "admin_level", 6],
        paint: {
          "line-color": "#3f3f46",
          "line-dasharray": [3, 2],
          "line-width": 1,
          "line-opacity": 0.45,
        },
      },
      {
        id: "label-water",
        type: "symbol",
        source: "openmaptiles",
        "source-layer": "water_name",
        minzoom: 11,
        layout: {
          "text-field": ["coalesce", ["get", "name:en"], ["get", "name"]],
          "text-font": ["Noto Sans Regular"],
          "text-size": 11,
          "symbol-placement": "line",
        },
        paint: {
          "text-color": "#38bdf8",
          "text-opacity": 0.55,
          "text-halo-color": "#090a0f",
          "text-halo-width": 1.4,
        },
      },
      {
        id: "label-streets",
        type: "symbol",
        source: "openmaptiles",
        "source-layer": "transportation_name",
        minzoom: 13.2,
        layout: {
          "text-field": ["coalesce", ["get", "name:en"], ["get", "name"]],
          "text-font": ["Noto Sans Regular"],
          "text-size": ["interpolate", ["linear"], ["zoom"], 13, 9.5, 16, 11.5],
          "symbol-placement": "line",
          "text-max-angle": 30,
        },
        paint: {
          "text-color": "#94a3b8",
          "text-opacity": 0.72,
          "text-halo-color": "#090a0f",
          "text-halo-width": 1.6,
        },
      },
      {
        id: "label-places",
        type: "symbol",
        source: "openmaptiles",
        "source-layer": "place",
        filter: ["in", "class", "city", "town", "suburb", "neighbourhood", "quarter"],
        minzoom: 10,
        layout: {
          "text-field": ["coalesce", ["get", "name:en"], ["get", "name"]],
          "text-font": ["Noto Sans Regular"],
          "text-size": [
            "match",
            ["get", "class"],
            "city",
            14,
            "town",
            12.5,
            "suburb",
            11,
            10,
          ],
          "text-transform": "uppercase",
          "text-letter-spacing": 0.08,
        },
        paint: {
          "text-color": "#cbd5e1",
          "text-opacity": 0.78,
          "text-halo-color": "#090a0f",
          "text-halo-width": 2.0,
        },
      },
    ],
  };
}
