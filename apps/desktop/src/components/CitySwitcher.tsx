import { BoxSelect, ChevronDown, Crosshair, Download, FileUp, Trash2, X } from "lucide-react";
import { useEffect, useRef } from "react";
import { useShallow } from "zustand/react/shallow";
import { useAppStore } from "../store/appStore";
import { areaKm2 } from "../utils/bbox";
import { ConfirmButton, SectionHeader, ToggleSwitch } from "./ui";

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
  const selectedAreaKm2 = activeBox ? areaKm2(activeBox) : 0;

  return (
    <div className="space-y-3">
      {/* Cached Cities */}
      {cachedCities.length > 0 ? (
        <div className="space-y-1.5">
          <SectionHeader
            title="Workspace"
            right={
              <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
                {cachedCities.length} saved
              </span>
            }
          />
          <div className="max-h-40 divide-y divide-white/[0.06] overflow-y-auto rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)]">
            {cachedCities.map((c) => {
              const isActive = activeCity?.meta.id === c.id;
              return (
                <div
                  key={c.id}
                  className={`group flex items-center justify-between px-2.5 py-1.5 transition-colors ${
                    isActive
                      ? "bg-white/[0.08] text-[var(--takt-text)]"
                      : "text-[var(--takt-text-2)] hover:bg-white/[0.045]"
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
                          isActive ? "bg-[var(--takt-chalk)]" : "bg-transparent"
                        }`}
                      />
                      <span className="truncate text-[12px] font-medium text-[var(--takt-text)]">
                        {c.name}
                      </span>
                    </div>
                    <div className="pl-3 font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
                      {c.area_km2.toFixed(1)} km² · {(c.num_edges / 1000).toFixed(0)}k edges ·{" "}
                      {c.num_buildings >= 1000
                        ? `${(c.num_buildings / 1000).toFixed(1)}k`
                        : c.num_buildings}{" "}
                      bldgs
                    </div>
                  </button>
                  <ConfirmButton
                    onConfirm={() => void deleteCachedCity(c.id)}
                    confirmLabel="Delete?"
                    title="Delete cached city"
                    className="ml-1 rounded p-1 text-[var(--takt-text-3)] opacity-45 transition-opacity hover:bg-white/[0.08] hover:text-rose-300 hover:opacity-100 group-hover:opacity-100 group-focus-within:opacity-100"
                  >
                    <Trash2 className="h-3 w-3" strokeWidth={1.6} />
                  </ConfirmButton>
                </div>
              );
            })}
          </div>
        </div>
      ) : (
        /* Clear primary first action when workspace has no saved cities yet */
        <div className="space-y-1.5">
          <button
            type="button"
            disabled={isIngesting || isSimulating || isBrowserPreview}
            onClick={() => {
              void loadInstantDemoCity();
              onClose?.();
            }}
            className="takt-btn-primary flex w-full items-center justify-center rounded-[6px] py-2 text-[12px] font-semibold disabled:opacity-35"
          >
            Open Offline Demo City (9 km²)
          </button>
          <p className="text-[11px] text-[var(--takt-text-3)]">
            Or select an area on the map below to import real OpenStreetMap roads and buildings.
          </p>
        </div>
      )}

      {/* New Region Ingest */}
      <div className="space-y-2 border-t border-white/[0.07] pt-2.5">
        <SectionHeader
          title="Import Region"
          right={
            activeBox ? (
              <span className="font-mono text-[10px] text-[var(--takt-text)] tabular-nums">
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
              className="rounded-[5px] border border-white/[0.08] bg-white/[0.035] px-2 py-0.5 text-[11px] text-[var(--takt-text-2)] transition-colors hover:border-white/[0.18] hover:text-[var(--takt-text)]"
            >
              {c.name}
            </button>
          ))}
        </div>

        <div className="grid grid-cols-2 gap-1.5">
          <button
            type="button"
            aria-pressed={selectionMode}
            onClick={() => {
              const next = !selectionMode;
              setSelectionMode(next);
              if (next) onClose?.();
            }}
            className={`flex items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[11px] font-medium transition-colors ${
              selectionMode
                ? "border border-white/30 bg-[var(--takt-active)] text-[var(--takt-text)]"
                : "takt-btn-secondary"
            }`}
          >
            <BoxSelect className="h-3.5 w-3.5" strokeWidth={1.5} />
            {selectionMode ? "Selecting…" : "Select Area"}
          </button>
          <button
            type="button"
            onClick={() => selectCurrentViewportBox(1.0)}
            className="takt-btn-secondary flex items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[11px] font-medium"
            title="Select a 2×2 km area centered on the current viewport"
          >
            <Crosshair className="h-3.5 w-3.5" strokeWidth={1.5} />
            Current View
          </button>
        </div>

        <input
          type="text"
          value={cityNameInput}
          onChange={(e) => setCityNameInput(e.target.value)}
          placeholder="Region name"
          aria-label="Region name"
          className="w-full rounded-[6px] border border-white/[0.09] bg-[var(--takt-well)] px-2.5 py-1.5 text-[11px] text-[var(--takt-text)] placeholder-[var(--takt-text-3)] focus:border-white/25 focus:outline-none"
        />

        <div className="flex items-center justify-between gap-2 pt-0.5">
          <ToggleSwitch checked={fetchDem} onChange={setFetchDem} label="Elevation (DEM)" />
          <ToggleSwitch
            checked={includeBuildings}
            onChange={setIncludeBuildings}
            label="Buildings"
          />
        </div>

        {selectedAreaKm2 > 40 && (
          <div className="rounded-[5px] border border-amber-400/25 bg-amber-500/[0.08] px-2 py-1 text-[11px] text-amber-200 tabular-nums">
            {selectedAreaKm2.toFixed(0)} km² — prefer local .osm.pbf above 40 km².
          </div>
        )}

        <div className="flex gap-1.5">
          <button
            type="button"
            disabled={!selectedBbox || isIngesting || isSimulating || isBrowserPreview}
            onClick={() => void runOverpassIngest()}
            className="takt-btn-primary flex flex-1 items-center justify-center gap-1.5 rounded-[6px] px-3 py-1.5 text-[11px] font-semibold disabled:opacity-35"
          >
            <Download className="h-3.5 w-3.5" strokeWidth={1.7} />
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
          <div className="space-y-1.5 rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)] p-2">
            <div className="flex items-center justify-between text-[11px]">
              <span className="font-medium text-[var(--takt-text)]">{ingestProgress.stage}</span>
              <button
                type="button"
                onClick={() => void cancelCurrentIngest()}
                className="text-rose-300 hover:text-rose-200 font-medium"
              >
                Cancel
              </button>
            </div>
            <div className="h-[2px] w-full overflow-hidden rounded-full bg-white/[0.1]">
              <div
                className="h-full bg-[var(--takt-chalk)] transition-all duration-200"
                style={{ width: `${Math.round(ingestProgress.fraction * 100)}%` }}
              />
            </div>
            <p className="truncate text-[10px] text-[var(--takt-text-3)]">
              {ingestProgress.message}
            </p>
          </div>
        )}
      </div>

      {/* Offline Demo City (secondary when user already has saved cities) */}
      {cachedCities.length > 0 && (
        <div className="border-t border-white/[0.07] pt-2">
          <button
            type="button"
            disabled={isIngesting || isSimulating || isBrowserPreview}
            onClick={() => {
              void loadInstantDemoCity();
              onClose?.();
            }}
            className="takt-btn-secondary flex w-full items-center justify-center rounded-[6px] py-1.5 text-[11px] font-medium disabled:opacity-35"
          >
            Open Offline Demo City (9 km²)
          </button>
        </div>
      )}
    </div>
  );
}

export function CitySwitcher({
  open,
  setOpen,
  leftPanelOpen,
  onOpenLauncher,
}: {
  open: boolean;
  setOpen: (v: boolean) => void;
  leftPanelOpen: boolean;
  onOpenLauncher: () => void;
}) {
  const activeCity = useAppStore((s) => s.activeCity);
  const isIngesting = useAppStore((s) => s.isIngesting);
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [open, setOpen]);

  // Before any city is loaded: avoid a dead duplicate "Open City ▾" dropdown when the launcher is already visible
  if (!activeCity) {
    if (leftPanelOpen) {
      return (
        <span className="flex h-7 items-center gap-1.5 px-2 text-[12px] text-[var(--takt-text-3)] select-none">
          No city open
          {isIngesting && (
            <span className="h-1.5 w-1.5 rounded-full bg-amber-400 animate-pulse" />
          )}
        </span>
      );
    }
    return (
      <button
        type="button"
        onClick={onOpenLauncher}
        className="flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[12px] font-medium text-[var(--takt-text)] transition-colors hover:bg-white/[0.06]"
        title="Show the Open City panel"
      >
        Open City
        {isIngesting && (
          <span className="h-1.5 w-1.5 rounded-full bg-amber-400 animate-pulse" />
        )}
      </button>
    );
  }

  return (
    <div ref={wrapRef} className="relative">
      <button
        ref={triggerRef}
        type="button"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen(!open)}
        className={`flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[12px] font-medium transition-colors ${
          open
            ? "bg-white/[0.1] text-[var(--takt-text)]"
            : "text-[var(--takt-text)] hover:bg-white/[0.06]"
        }`}
        title="Switch city or import a new OSM region"
      >
        <span className="max-w-36 truncate">{activeCity.meta.name}</span>
        {isIngesting && (
          <span className="h-1.5 w-1.5 rounded-full bg-amber-400 animate-pulse" />
        )}
        <ChevronDown
          className={`h-3 w-3 text-[var(--takt-text-3)] transition-transform duration-150 ${
            open ? "rotate-180" : ""
          }`}
          strokeWidth={1.6}
        />
      </button>

      {open && (
        <div
          role="dialog"
          aria-label="Cities and regions"
          className="takt-popover absolute left-0 top-[calc(100%+8px)] z-50 w-[308px] rounded-[8px] p-3"
        >
          <div className="mb-2.5 flex items-center justify-between border-b border-white/[0.07] pb-2">
            <span className="text-[12px] font-semibold text-[var(--takt-text)]">
              Cities &amp; Regions
            </span>
            <button
              type="button"
              aria-label="Close city switcher"
              onClick={() => {
                setOpen(false);
                triggerRef.current?.focus();
              }}
              className="takt-btn-ghost rounded p-0.5"
            >
              <X className="h-3.5 w-3.5" strokeWidth={1.6} />
            </button>
          </div>
          <CityCatalogContent onClose={() => setOpen(false)} />
        </div>
      )}
    </div>
  );
}
