import {
  BoxSelect,
  Database,
  Download,
  Eye,
  FileUp,
  Layers,
  MapPin,
  Mountain,
  Route,
  Trash2,
  X,
} from "lucide-react";
import { estimateBboxAreaKm2, useAppStore } from "../store/appStore";

const QUICK_CITIES = [
  { name: "Prague", lon: 14.42076, lat: 50.08804 },
  { name: "Zurich", lon: 8.54169, lat: 47.37688 },
  { name: "Warsaw", lon: 21.01223, lat: 52.22968 },
  { name: "San Francisco", lon: -122.4194, lat: 37.7749 },
  { name: "Tokyo", lon: 139.7528, lat: 35.6852 },
];

export function HudOverlay() {
  const {
    cachedCities,
    activeCity,
    selectionMode,
    selectedBbox,
    cityNameInput,
    fetchDem,
    includeBuildings,
    isIngesting,
    ingestProgress,
    error,
    colorMode,
    layers,
    hoverInfo,
    setSelectionMode,
    setCityNameInput,
    setFetchDem,
    setIncludeBuildings,
    runOverpassIngest,
    runPbfIngest,
    cancelCurrentIngest,
    loadCachedCity,
    deleteCachedCity,
    setColorMode,
    toggleLayer,
    clearError,
    jumpTo,
  } = useAppStore();

  const selectedAreaKm2 = selectedBbox ? estimateBboxAreaKm2(selectedBbox) : 0;

  return (
    <div className="pointer-events-none fixed inset-0 z-10 flex flex-col justify-between p-3">
      {/* Top Bar */}
      <div className="flex items-center justify-between gap-3">
        <div className="pointer-events-auto flex items-center gap-2 rounded-xl border border-zinc-800/90 bg-zinc-950/85 px-3 py-2 backdrop-blur-md shadow-xl">
          <Route className="h-4 w-4 text-sky-400" />
          <span className="text-xs font-semibold tracking-wide text-zinc-100 uppercase">
            Urban Mobility Engine
          </span>
          <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] font-mono text-zinc-400">
            Stage 1
          </span>
          {activeCity && (
            <span className="ml-2 border-l border-zinc-800 pl-2 text-xs text-sky-300 font-medium">
              {activeCity.meta.name} ({activeCity.meta.area_km2.toFixed(1)} km²)
            </span>
          )}
        </div>

        <div className="pointer-events-auto flex items-center gap-1.5 rounded-xl border border-zinc-800/90 bg-zinc-950/85 px-2 py-1.5 backdrop-blur-md shadow-xl">
          {QUICK_CITIES.map((c) => (
            <button
              key={c.name}
              onClick={() => {
                setCityNameInput(c.name);
                jumpTo(c.lon, c.lat, 12.8);
              }}
              className="rounded-lg px-2 py-1 text-[11px] text-zinc-300 hover:bg-zinc-800 hover:text-white transition-colors"
            >
              {c.name}
            </button>
          ))}
          <div className="mx-1 h-4 w-px bg-zinc-800" />
          <button
            onClick={() => setSelectionMode(!selectionMode)}
            className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-medium transition-colors ${
              selectionMode
                ? "bg-sky-500 text-zinc-950"
                : "bg-zinc-800/90 text-zinc-200 hover:bg-zinc-700"
            }`}
          >
            <BoxSelect className="h-3.5 w-3.5" />
            {selectionMode ? "Drag on Map..." : "Select Zone"}
          </button>
          <button
            onClick={() => toggleLayer("xray")}
            className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-medium transition-colors ${
              layers.xray
                ? "bg-violet-500 text-white"
                : "bg-zinc-800/90 text-zinc-200 hover:bg-zinc-700"
            }`}
            title="Toggle translucent surface X-Ray mode"
          >
            <Eye className="h-3.5 w-3.5" />
            X-Ray
          </button>
        </div>
      </div>

      {/* Middle Row: Left Ingest/Catalog Panel & Right Layers/Telemetry Panel */}
      <div className="my-3 flex flex-1 items-start justify-between gap-3 overflow-hidden">
        {/* Left Panel */}
        <div className="pointer-events-auto flex max-h-full w-80 flex-col gap-2.5 overflow-y-auto rounded-xl border border-zinc-800/90 bg-zinc-950/85 p-3 backdrop-blur-md shadow-xl">
          <div className="flex items-center justify-between">
            <h2 className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-zinc-300">
              <Download className="h-3.5 w-3.5 text-sky-400" />
              City Ingestion
            </h2>
            {selectedBbox && (
              <span className="font-mono text-[11px] text-sky-300">
                {selectedAreaKm2.toFixed(2)} km²
              </span>
            )}
          </div>

          <input
            type="text"
            value={cityNameInput}
            onChange={(e) => setCityNameInput(e.target.value)}
            placeholder="Zone name..."
            className="w-full rounded-lg border border-zinc-800 bg-zinc-900/90 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-sky-500 focus:outline-none"
          />

          <div className="flex items-center gap-4 text-[11px] text-zinc-300">
            <label className="flex items-center gap-1.5 cursor-pointer">
              <input
                type="checkbox"
                checked={fetchDem}
                onChange={(e) => setFetchDem(e.target.checked)}
                className="accent-sky-500"
              />
              DEM Elevation
            </label>
            <label className="flex items-center gap-1.5 cursor-pointer">
              <input
                type="checkbox"
                checked={includeBuildings}
                onChange={(e) => setIncludeBuildings(e.target.checked)}
                className="accent-sky-500"
              />
              Buildings (OSM)
            </label>
          </div>

          {selectedAreaKm2 > 40 && (
            <div className="rounded-lg border border-amber-500/40 bg-amber-950/40 px-2.5 py-1.5 text-[11px] text-amber-200">
              Zone is {selectedAreaKm2.toFixed(0)} km². Public Overpass may rate-limit zones &gt;40 km² — prefer local{" "}
              <span className="font-mono">.osm.pbf</span> import.
            </div>
          )}

          <div className="flex gap-2">
            <button
              disabled={!selectedBbox || isIngesting}
              onClick={() => void runOverpassIngest()}
              className="flex flex-1 items-center justify-center gap-1.5 rounded-lg bg-sky-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-sky-400 disabled:opacity-40 transition-colors"
            >
              <Download className="h-3.5 w-3.5" />
              Fetch Overpass
            </button>
            <button
              disabled={!selectedBbox || isIngesting}
              onClick={() => void runPbfIngest()}
              className="flex items-center justify-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-800 disabled:opacity-40 transition-colors"
              title="Stream local Geofabrik .osm.pbf clipped to selected bbox"
            >
              <FileUp className="h-3.5 w-3.5" />
              .PBF
            </button>
          </div>

          {isIngesting && ingestProgress && (
            <div className="space-y-1.5 rounded-lg border border-zinc-800 bg-zinc-900/80 p-2">
              <div className="flex items-center justify-between text-[11px]">
                <span className="text-sky-300 font-medium">{ingestProgress.stage}</span>
                <button
                  onClick={() => void cancelCurrentIngest()}
                  className="text-rose-400 hover:text-rose-300 text-[10px] uppercase font-semibold"
                >
                  Cancel
                </button>
              </div>
              <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-800">
                <div
                  className="h-full bg-sky-400 transition-all duration-200"
                  style={{ width: `${Math.round(ingestProgress.fraction * 100)}%` }}
                />
              </div>
              <p className="text-[10px] text-zinc-400 truncate">{ingestProgress.message}</p>
            </div>
          )}

          {error && (
            <div className="flex items-start justify-between gap-2 rounded-lg border border-rose-500/40 bg-rose-950/40 p-2 text-[11px] text-rose-200">
              <span className="break-words">{error}</span>
              <button onClick={clearError} className="text-rose-300 hover:text-white shrink-0">
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          )}

          {/* Cached Cities Catalog */}
          <div className="mt-1 border-t border-zinc-800/80 pt-2">
            <h3 className="mb-1.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
              <Database className="h-3 w-3" />
              Cached Cities ({cachedCities.length})
            </h3>
            {cachedCities.length === 0 ? (
              <p className="text-[11px] text-zinc-500">
                Click &ldquo;Select Zone&rdquo;, drag a box over any city, and fetch OSM + DEM.
              </p>
            ) : (
              <div className="space-y-1 max-h-56 overflow-y-auto pr-0.5">
                {cachedCities.map((c) => {
                  const isActive = activeCity?.meta.id === c.id;
                  return (
                    <div
                      key={c.id}
                      className={`group flex items-center justify-between rounded-lg border px-2 py-1.5 text-xs transition-colors ${
                        isActive
                          ? "border-sky-500/60 bg-sky-950/40 text-sky-100"
                          : "border-zinc-800/80 bg-zinc-900/50 text-zinc-300 hover:border-zinc-700"
                      }`}
                    >
                      <button
                        onClick={() => void loadCachedCity(c.id)}
                        className="flex-1 text-left truncate"
                      >
                        <div className="font-medium truncate">{c.name}</div>
                        <div className="font-mono text-[10px] text-zinc-400">
                          {c.area_km2.toFixed(1)} km² · {(c.num_edges / 1000).toFixed(1)}k edges ·{" "}
                          {(c.file_size_bytes / (1024 * 1024)).toFixed(1)} MB
                        </div>
                      </button>
                      <button
                        onClick={() => void deleteCachedCity(c.id)}
                        className="ml-1 rounded p-1 text-zinc-500 opacity-60 hover:bg-zinc-800 hover:text-rose-400 group-hover:opacity-100"
                        title="Delete cached city"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </button>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </div>

        {/* Right Panel: Layers & Engineering Telemetry */}
        <div className="pointer-events-auto flex max-h-full w-72 flex-col gap-2.5 overflow-y-auto rounded-xl border border-zinc-800/90 bg-zinc-950/85 p-3 backdrop-blur-md shadow-xl">
          <h2 className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-zinc-300">
            <Layers className="h-3.5 w-3.5 text-sky-400" />
            Layers &amp; Inspection
          </h2>

          <div className="grid grid-cols-2 gap-1 rounded-lg bg-zinc-900 p-1 text-[11px]">
            <button
              onClick={() => setColorMode("roadClass")}
              className={`rounded-md py-1 font-medium transition-colors ${
                colorMode === "roadClass"
                  ? "bg-zinc-700 text-white"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              Road Class
            </button>
            <button
              onClick={() => setColorMode("grade")}
              className={`rounded-md py-1 font-medium transition-colors ${
                colorMode === "grade"
                  ? "bg-zinc-700 text-white"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              Terrain Grade %
            </button>
          </div>

          {colorMode === "grade" && (
            <div className="grid grid-cols-2 gap-1 rounded-lg border border-zinc-800/80 bg-zinc-900/50 p-2 text-[10px]">
              <div className="flex items-center gap-1.5">
                <span className="h-2 w-2 rounded-full bg-emerald-400" /> &lt;4% Metro OK
              </div>
              <div className="flex items-center gap-1.5">
                <span className="h-2 w-2 rounded-full bg-yellow-400" /> 4–6% Tram OK
              </div>
              <div className="flex items-center gap-1.5">
                <span className="h-2 w-2 rounded-full bg-orange-400" /> 6–8% Tram Max
              </div>
              <div className="flex items-center gap-1.5">
                <span className="h-2 w-2 rounded-full bg-rose-500" /> &gt;8% Too Steep
              </div>
            </div>
          )}

          <div className="grid grid-cols-2 gap-1.5 text-[11px] text-zinc-300">
            {(
              [
                ["roads", "Road Graph"],
                ["buildings3d", "3D Buildings"],
                ["gateways", "Gateways"],
                ["water", "Water Bodies"],
              ] as const
            ).map(([key, label]) => (
              <label
                key={key}
                className="flex items-center gap-1.5 rounded-lg border border-zinc-800/70 bg-zinc-900/40 px-2 py-1 cursor-pointer hover:border-zinc-700"
              >
                <input
                  type="checkbox"
                  checked={layers[key]}
                  onChange={() => toggleLayer(key)}
                  className="accent-sky-500"
                />
                {label}
              </label>
            ))}
          </div>

          {activeCity && (
            <>
              <div className="border-t border-zinc-800/80 pt-2">
                <h3 className="mb-1.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                  <Mountain className="h-3 w-3" />
                  Graph &amp; Terrain Stats
                </h3>
                <div className="grid grid-cols-2 gap-x-2 gap-y-1 font-mono text-[11px]">
                  <span className="text-zinc-500">Nodes</span>
                  <span className="text-right text-zinc-200">
                    {activeCity.stats.num_nodes.toLocaleString()}
                  </span>
                  <span className="text-zinc-500">Dir. Edges</span>
                  <span className="text-right text-zinc-200">
                    {activeCity.stats.num_edges.toLocaleString()}
                  </span>
                  <span className="text-zinc-500">Buildings</span>
                  <span className="text-right text-zinc-200">
                    {activeCity.stats.num_buildings.toLocaleString()}
                  </span>
                  <span className="text-zinc-500">Gateways</span>
                  <span className="text-right text-amber-300">
                    {activeCity.stats.num_gateways}
                  </span>
                  <span className="text-zinc-500">Elevation</span>
                  <span className="text-right text-zinc-200">
                    {activeCity.stats.min_elev_m.toFixed(0)}–{activeCity.stats.max_elev_m.toFixed(0)} m
                  </span>
                  <span className="text-zinc-500">Steep &gt;6% / &gt;8%</span>
                  <span className="text-right text-rose-300">
                    {activeCity.stats.steep_edges_gt6} / {activeCity.stats.steep_edges_gt8}
                  </span>
                </div>
              </div>

              {activeCity.timings.length > 0 && (
                <div className="border-t border-zinc-800/80 pt-2">
                  <h3 className="mb-1 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                    Pipeline Telemetry
                  </h3>
                  <div className="space-y-0.5 font-mono text-[10px]">
                    {activeCity.timings.map((t) => (
                      <div key={t.stage} className="flex justify-between text-zinc-400">
                        <span>{t.stage}</span>
                        <span className="text-emerald-300">{t.duration_ms.toFixed(1)} ms</span>
                      </div>
                    ))}
                  </div>
                </div>
              )}
            </>
          )}
        </div>
      </div>

      {/* Bottom Status Bar */}
      <div className="flex items-center justify-between">
        <div className="pointer-events-auto flex items-center gap-3 rounded-lg border border-zinc-800/90 bg-zinc-950/85 px-3 py-1 font-mono text-[11px] text-zinc-400 backdrop-blur-md">
          <MapPin className="h-3.5 w-3.5 text-sky-400" />
          {hoverInfo ? (
            <>
              <span>
                {hoverInfo.lat.toFixed(5)}, {hoverInfo.lon.toFixed(5)}
              </span>
              <span className="text-zinc-600">|</span>
              <span>
                ENU ({hoverInfo.local_x.toFixed(0)}m, {hoverInfo.local_y.toFixed(0)}m)
              </span>
              <span className="text-zinc-600">|</span>
              <span className="text-emerald-300">Elev {hoverInfo.elev_m.toFixed(1)} m</span>
              <span className="text-zinc-600">|</span>
              <span className={hoverInfo.slope_pct > 6 ? "text-rose-400" : "text-zinc-200"}>
                Slope {hoverInfo.slope_pct.toFixed(1)}%
              </span>
            </>
          ) : (
            <span>Load or ingest a city zone to inspect terrain elevation and road grades</span>
          )}
        </div>
      </div>
    </div>
  );
}
