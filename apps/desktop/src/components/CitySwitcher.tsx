import { BoxSelect, ChevronDown, Crosshair, Download, FileUp, Trash2, X } from "lucide-react";
import { useEffect, useRef } from "react";
import { useShallow } from "zustand/react/shallow";
import { estimateBboxAreaKm2, useAppStore } from "../store/appStore";
import { SectionHeader, ToggleSwitch } from "./ui";

const QUICK_CITIES = [
  { name: "Prague", lon: 14.42076, lat: 50.08804 },
  { name: "Zurich", lon: 8.54169, lat: 47.37688 },
  { name: "Warsaw", lon: 21.01223, lat: 52.22968 },
  { name: "San Francisco", lon: -122.4194, lat: 37.7749 },
  { name: "Tokyo", lon: 139.7528, lat: 35.6852 },
];

export function CityCatalogContent({
  onClose,
}: {
  onClose?: () => void;
}) {
  const {
    cachedCities,
    activeCity,
    draftBbox,
    selectedBbox,
    selectionMode,
    cityNameInput,
    fetchDem,
    includeBuildings,
    isIngesting,
    isSimulating,
    isBrowserPreview,
    ingestProgress,
    setSelectionMode,
    setCityNameInput,
    setFetchDem,
    setIncludeBuildings,
    loadInstantDemoCity,
    selectCurrentViewportBox,
    runOverpassIngest,
    runPbfIngest,
    cancelCurrentIngest,
    loadCachedCity,
    deleteCachedCity,
    jumpTo,
  } = useAppStore(
    useShallow((s) => ({
      cachedCities: s.cachedCities,
      activeCity: s.activeCity,
      draftBbox: s.draftBbox,
      selectedBbox: s.selectedBbox,
      selectionMode: s.selectionMode,
      cityNameInput: s.cityNameInput,
      fetchDem: s.fetchDem,
      includeBuildings: s.includeBuildings,
      isIngesting: s.isIngesting,
      isSimulating: s.isSimulating,
      isBrowserPreview: s.isBrowserPreview,
      ingestProgress: s.ingestProgress,
      setSelectionMode: s.setSelectionMode,
      setCityNameInput: s.setCityNameInput,
      setFetchDem: s.setFetchDem,
      setIncludeBuildings: s.setIncludeBuildings,
      loadInstantDemoCity: s.loadInstantDemoCity,
      selectCurrentViewportBox: s.selectCurrentViewportBox,
      runOverpassIngest: s.runOverpassIngest,
      runPbfIngest: s.runPbfIngest,
      cancelCurrentIngest: s.cancelCurrentIngest,
      loadCachedCity: s.loadCachedCity,
      deleteCachedCity: s.deleteCachedCity,
      jumpTo: s.jumpTo,
    })),
  );

  const activeBox = draftBbox ?? selectedBbox;
  const selectedAreaKm2 = activeBox ? estimateBboxAreaKm2(activeBox) : 0;

  return (
    <div className="space-y-3">
      {/* Cached Cities */}
      {cachedCities.length > 0 && (
        <div className="space-y-1.5">
          <SectionHeader
            title="Workspace"
            right={
              <span className="font-mono text-[10px] text-[#5e636e] tabular-nums">
                {cachedCities.length} cached
              </span>
            }
          />
          <div className="max-h-40 divide-y divide-white/[0.05] overflow-y-auto rounded-[6px] border border-white/[0.07] bg-black/25">
            {cachedCities.map((c) => {
              const isActive = activeCity?.meta.id === c.id;
              return (
                <div
                  key={c.id}
                  className={`group flex items-center justify-between px-2.5 py-1.5 transition-colors ${
                    isActive
                      ? "bg-white/[0.075] text-[#eceef2]"
                      : "text-[#c7cbd4] hover:bg-white/[0.04]"
                  }`}
                >
                  <button
                    type="button"
                    onClick={() => {
                      void loadCachedCity(c.id);
                      onClose?.();
                    }}
                    className="flex flex-1 flex-col text-left min-w-0"
                  >
                    <div className="flex items-center gap-1.5">
                      <span
                        className={`h-1.5 w-1.5 rounded-full shrink-0 ${
                          isActive ? "bg-[#eceef2]" : "bg-transparent"
                        }`}
                      />
                      <span className="truncate text-[12px] font-medium">{c.name}</span>
                    </div>
                    <div className="pl-3 font-mono text-[10px] text-[#6d7380] tabular-nums">
                      {c.area_km2.toFixed(1)} km² · {(c.num_edges / 1000).toFixed(0)}k edges ·{" "}
                      {c.num_buildings >= 1000
                        ? `${(c.num_buildings / 1000).toFixed(1)}k`
                        : c.num_buildings}{" "}
                      bldgs
                    </div>
                  </button>
                  <button
                    type="button"
                    onClick={() => void deleteCachedCity(c.id)}
                    className="ml-1 rounded p-1 text-[#5e636e] opacity-0 transition-opacity hover:bg-white/[0.06] hover:text-rose-400 group-hover:opacity-100"
                    title="Delete cached city"
                  >
                    <Trash2 className="h-3 w-3" strokeWidth={1.5} />
                  </button>
                </div>
              );
            })}
          </div>
        </div>
      )}

      {/* New Region Ingest */}
      <div className="space-y-2 border-t border-white/[0.06] pt-2.5">
        <SectionHeader
          title="Acquire Region"
          right={
            activeBox ? (
              <span className="font-mono text-[10px] text-[#eceef2] tabular-nums">
                {selectedAreaKm2.toFixed(1)} km²
              </span>
            ) : null
          }
        />

        <div className="flex flex-wrap items-center gap-1">
          {QUICK_CITIES.map((c) => (
            <button
              key={c.name}
              type="button"
              onClick={() => {
                setCityNameInput(c.name);
                jumpTo(c.lon, c.lat, 13.0);
              }}
              className="rounded-[5px] border border-white/[0.07] bg-white/[0.03] px-2 py-0.5 text-[10px] text-[#9499a6] transition-colors hover:border-white/[0.15] hover:text-[#eceef2]"
            >
              {c.name}
            </button>
          ))}
        </div>

        <div className="grid grid-cols-2 gap-1.5">
          <button
            type="button"
            onClick={() => {
              const next = !selectionMode;
              setSelectionMode(next);
              if (next) onClose?.();
            }}
            className={`flex items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[11px] font-medium transition-colors ${
              selectionMode
                ? "takt-btn-primary"
                : "takt-btn-secondary"
            }`}
          >
            <BoxSelect className="h-3.5 w-3.5" strokeWidth={1.5} />
            {selectionMode ? "Drag Box…" : "Draw BBox"}
          </button>
          <button
            type="button"
            onClick={() => selectCurrentViewportBox(1.0)}
            className="takt-btn-secondary flex items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[11px] font-medium"
            title="Select a 2×2 km zone centered on the current viewport"
          >
            <Crosshair className="h-3.5 w-3.5" strokeWidth={1.5} />
            4 km² View
          </button>
        </div>

        <input
          type="text"
          value={cityNameInput}
          onChange={(e) => setCityNameInput(e.target.value)}
          placeholder="Region name"
          className="w-full rounded-[6px] border border-white/[0.08] bg-black/40 px-2.5 py-1.5 text-[11px] text-[#eceef2] placeholder-[#5e636e] focus:border-white/25 focus:outline-none"
        />

        <div className="flex items-center justify-between gap-2 pt-0.5">
          <ToggleSwitch checked={fetchDem} onChange={setFetchDem} label="DEM" />
          <ToggleSwitch
            checked={includeBuildings}
            onChange={setIncludeBuildings}
            label="Buildings"
          />
        </div>

        {selectedAreaKm2 > 40 && (
          <div className="rounded-[5px] border border-amber-400/25 bg-amber-500/[0.08] px-2 py-1 text-[10px] text-amber-200/90 tabular-nums">
            {selectedAreaKm2.toFixed(0)} km² — prefer local .osm.pbf above 40 km².
          </div>
        )}

        <div className="flex gap-1.5">
          <button
            type="button"
            disabled={!selectedBbox || isIngesting || isSimulating || isBrowserPreview}
            onClick={() => void runOverpassIngest()}
            className="takt-btn-primary flex flex-1 items-center justify-center gap-1.5 rounded-[6px] px-3 py-1.5 text-[11px] font-medium disabled:opacity-35"
          >
            <Download className="h-3.5 w-3.5" strokeWidth={1.6} />
            Fetch OSM
          </button>
          <button
            type="button"
            disabled={!selectedBbox || isIngesting || isSimulating || isBrowserPreview}
            onClick={() => void runPbfIngest()}
            className="takt-btn-secondary flex items-center justify-center gap-1 rounded-[6px] px-2.5 py-1.5 text-[11px] font-medium disabled:opacity-35"
          >
            <FileUp className="h-3.5 w-3.5" strokeWidth={1.5} />
            .PBF
          </button>
        </div>

        {isIngesting && ingestProgress && (
          <div className="space-y-1.5 rounded-[6px] border border-white/[0.07] bg-black/35 p-2">
            <div className="flex items-center justify-between text-[10px]">
              <span className="font-medium text-[#eceef2]">{ingestProgress.stage}</span>
              <button
                type="button"
                onClick={() => void cancelCurrentIngest()}
                className="text-rose-400 hover:text-rose-300 font-medium"
              >
                Cancel
              </button>
            </div>
            <div className="h-[2px] w-full overflow-hidden rounded-full bg-white/[0.08]">
              <div
                className="h-full bg-[#eceef2] transition-all duration-200"
                style={{ width: `${Math.round(ingestProgress.fraction * 100)}%` }}
              />
            </div>
            <p className="truncate text-[10px] text-[#7a808d]">{ingestProgress.message}</p>
          </div>
        )}
      </div>

      {/* Offline Sandbox Fallback */}
      <div className="border-t border-white/[0.06] pt-2">
        <button
          type="button"
          disabled={isIngesting || isSimulating || isBrowserPreview}
          onClick={() => {
            void loadInstantDemoCity();
            onClose?.();
          }}
          className="takt-btn-secondary flex w-full items-center justify-center rounded-[6px] py-1.5 text-[11px] font-medium text-[#c7cbd4] disabled:opacity-35"
        >
          Open Offline Demo City (9 km²)
        </button>
      </div>
    </div>
  );
}

export function CitySwitcher({
  open,
  setOpen,
}: {
  open: boolean;
  setOpen: (v: boolean) => void;
}) {
  const activeCity = useAppStore((s) => s.activeCity);
  const isIngesting = useAppStore((s) => s.isIngesting);
  const wrapRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    window.addEventListener("mousedown", onDown);
    return () => window.removeEventListener("mousedown", onDown);
  }, [open, setOpen]);

  return (
    <div ref={wrapRef} className="relative">
      <button
        type="button"
        onClick={() => setOpen(!open)}
        className={`flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[12px] font-medium transition-colors ${
          open
            ? "bg-white/[0.09] text-[#eceef2]"
            : "text-[#d4d7de] hover:bg-white/[0.06] hover:text-white"
        }`}
        title="Switch city or acquire new OSM region"
      >
        <span className="max-w-36 truncate">
          {activeCity ? activeCity.meta.name : "Select City"}
        </span>
        {isIngesting && (
          <span className="h-1.5 w-1.5 rounded-full bg-amber-400 animate-pulse" />
        )}
        <ChevronDown
          className={`h-3 w-3 text-[#7a808d] transition-transform duration-150 ${
            open ? "rotate-180" : ""
          }`}
          strokeWidth={1.6}
        />
      </button>

      {open && (
        <div className="takt-panel absolute left-0 top-[calc(100%+8px)] z-40 w-[304px] rounded-[8px] p-3">
          <div className="mb-2.5 flex items-center justify-between border-b border-white/[0.06] pb-2">
            <span className="text-[12px] font-medium text-[#eceef2]">Cities &amp; Regions</span>
            <button
              type="button"
              onClick={() => setOpen(false)}
              className="takt-btn-ghost rounded p-0.5"
            >
              <X className="h-3.5 w-3.5" strokeWidth={1.5} />
            </button>
          </div>
          <CityCatalogContent onClose={() => setOpen(false)} />
        </div>
      )}
    </div>
  );
}
