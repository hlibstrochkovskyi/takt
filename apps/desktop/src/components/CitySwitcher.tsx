import { BoxSelect, ChevronDown, Crosshair, Download, FileUp, Trash2 } from "lucide-react";
import { useRef } from "react";
import type { CachedCitySummary } from "../ipc/types";
import { useStoreFields } from "../store/appStore";
import { areaKm2 } from "../utils/bbox";
import {
  CloseButton,
  ConfirmButton,
  ProgressBox,
  SectionHeader,
  ToggleSwitch,
  useDismiss,
} from "./ui";

const QUICK_CITIES = [
  { name: "Prague", lon: 14.42076, lat: 50.08804 },
  { name: "Zurich", lon: 8.54169, lat: 47.37688 },
  { name: "Warsaw", lon: 21.01223, lat: 52.22968 },
  { name: "San Francisco", lon: -122.4194, lat: 37.7749 },
  { name: "Tokyo", lon: 139.7528, lat: 35.6852 },
];

/** Public Overpass servers often refuse larger areas. */
const OVERPASS_LIMIT_KM2 = 40;

/** Saved cities and the import of new ones. */
export function CityCatalog({ onClose }: { onClose?: () => void }) {
  const { cachedCities } = useStoreFields("cachedCities");
  const hasCities = cachedCities.length > 0;
  return (
    <div className="space-y-3">
      {hasCities ? (
        <SavedCities cities={cachedCities} onClose={onClose} />
      ) : (
        <div className="space-y-1.5">
          <DemoButton className="takt-btn-primary py-2 text-[12px] font-semibold" onClose={onClose} />
          <p className="text-[11px] text-[var(--takt-text-3)]">
            Or select an area on the map below to import real OpenStreetMap roads and buildings.
          </p>
        </div>
      )}
      <ImportForm onClose={onClose} />
      {hasCities && (
        <div className="border-t border-white/[0.07] pt-2">
          <DemoButton
            className="takt-btn-secondary py-1.5 text-[11px] font-medium"
            onClose={onClose}
          />
        </div>
      )}
    </div>
  );
}

function DemoButton({ className, onClose }: { className: string; onClose?: () => void }) {
  const s = useStoreFields("isIngesting", "isSimulating", "isBrowserPreview", "loadInstantDemoCity");
  return (
    <button
      type="button"
      disabled={s.isIngesting || s.isSimulating || s.isBrowserPreview}
      onClick={() => {
        void s.loadInstantDemoCity();
        onClose?.();
      }}
      className={`flex w-full items-center justify-center rounded-[6px] disabled:opacity-35 ${className}`}
    >
      Open Offline Demo City (9 km²)
    </button>
  );
}

function SavedCities({ cities, onClose }: { cities: CachedCitySummary[]; onClose?: () => void }) {
  return (
    <div className="space-y-1.5">
      <SectionHeader
        title="Workspace"
        right={
          <span className="font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
            {cities.length} saved
          </span>
        }
      />
      <div className="max-h-40 divide-y divide-white/[0.06] overflow-y-auto rounded-[6px] border border-white/[0.08] bg-[var(--takt-well)]">
        {cities.map((city) => (
          <SavedCity key={city.id} city={city} onClose={onClose} />
        ))}
      </div>
    </div>
  );
}

function SavedCity({ city, onClose }: { city: CachedCitySummary; onClose?: () => void }) {
  const { activeCity, loadCachedCity, deleteCachedCity } = useStoreFields(
    "activeCity",
    "loadCachedCity",
    "deleteCachedCity",
  );
  const isActive = activeCity?.meta.id === city.id;
  const buildings =
    city.num_buildings >= 1000
      ? `${(city.num_buildings / 1000).toFixed(1)}k`
      : String(city.num_buildings);
  return (
    <div
      className={`group flex items-center justify-between px-2.5 py-1.5 transition-colors ${
        isActive ? "bg-white/[0.08]" : "hover:bg-white/[0.045]"
      }`}
    >
      <button
        type="button"
        onClick={() => {
          void loadCachedCity(city.id);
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
            {city.name}
          </span>
        </div>
        <div className="pl-3 font-mono text-[10px] text-[var(--takt-text-3)] tabular-nums">
          {city.area_km2.toFixed(1)} km² · {(city.num_edges / 1000).toFixed(0)}k edges ·{" "}
          {buildings} bldgs
        </div>
      </button>
      <ConfirmButton
        onConfirm={() => void deleteCachedCity(city.id)}
        confirmLabel="Delete?"
        title="Delete saved city"
        className="ml-1 rounded p-1 text-[var(--takt-text-3)] opacity-45 transition-opacity hover:bg-white/[0.08] hover:text-rose-300 hover:opacity-100 group-hover:opacity-100 group-focus-within:opacity-100"
      >
        <Trash2 className="h-3 w-3" strokeWidth={1.6} />
      </ConfirmButton>
    </div>
  );
}

function ImportForm({ onClose }: { onClose?: () => void }) {
  const s = useStoreFields(
    "draftBbox",
    "selectedBbox",
    "cityNameInput",
    "fetchDem",
    "includeBuildings",
    "isIngesting",
    "ingestProgress",
    "setCityNameInput",
    "setFetchDem",
    "setIncludeBuildings",
    "cancelCurrentIngest",
  );
  const box = s.draftBbox ?? s.selectedBbox;
  const area = box ? areaKm2(box) : 0;
  return (
    <div className="space-y-2 border-t border-white/[0.07] pt-2.5">
      <SectionHeader
        title="Import Region"
        right={
          box && (
            <span className="font-mono text-[10px] text-[var(--takt-text)] tabular-nums">
              {area.toFixed(1)} km²
            </span>
          )
        }
      />
      <AreaButtons onClose={onClose} />
      <input
        type="text"
        value={s.cityNameInput}
        onChange={(e) => s.setCityNameInput(e.target.value)}
        placeholder="Region name"
        aria-label="Region name"
        className="w-full rounded-[6px] border border-white/[0.09] bg-[var(--takt-well)] px-2.5 py-1.5 text-[11px] text-[var(--takt-text)] placeholder-[var(--takt-text-3)] focus:border-white/25 focus:outline-none"
      />
      <div className="flex items-center justify-between gap-2 pt-0.5">
        <ToggleSwitch checked={s.fetchDem} onChange={s.setFetchDem} label="Elevation (DEM)" />
        <ToggleSwitch
          checked={s.includeBuildings}
          onChange={s.setIncludeBuildings}
          label="Buildings"
        />
      </div>
      {area > OVERPASS_LIMIT_KM2 && (
        <div className="rounded-[5px] border border-amber-400/25 bg-amber-500/[0.08] px-2 py-1 text-[11px] text-amber-200 tabular-nums">
          {area.toFixed(0)} km² — prefer local .osm.pbf above {OVERPASS_LIMIT_KM2} km².
        </div>
      )}
      <ImportButtons />
      {s.isIngesting && s.ingestProgress && (
        <ProgressBox
          title={s.ingestProgress.stage}
          progress={s.ingestProgress}
          onCancel={() => void s.cancelCurrentIngest()}
        />
      )}
    </div>
  );
}

function AreaButtons({ onClose }: { onClose?: () => void }) {
  const s = useStoreFields(
    "selectionMode",
    "setSelectionMode",
    "setCityNameInput",
    "selectCurrentViewportBox",
    "jumpTo",
  );
  return (
    <>
      <div className="flex flex-wrap items-center gap-1">
        {QUICK_CITIES.map((city) => (
          <button
            key={city.name}
            type="button"
            onClick={() => {
              s.setCityNameInput(city.name);
              s.jumpTo(city.lon, city.lat);
            }}
            className="rounded-[5px] border border-white/[0.08] bg-white/[0.035] px-2 py-0.5 text-[11px] text-[var(--takt-text-2)] transition-colors hover:border-white/[0.18] hover:text-[var(--takt-text)]"
          >
            {city.name}
          </button>
        ))}
      </div>
      <div className="grid grid-cols-2 gap-1.5">
        <button
          type="button"
          aria-pressed={s.selectionMode}
          onClick={() => {
            s.setSelectionMode(!s.selectionMode);
            if (!s.selectionMode) onClose?.();
          }}
          className={`flex items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[11px] font-medium transition-colors ${
            s.selectionMode
              ? "border border-white/30 bg-[var(--takt-active)] text-[var(--takt-text)]"
              : "takt-btn-secondary"
          }`}
        >
          <BoxSelect className="h-3.5 w-3.5" strokeWidth={1.5} />
          {s.selectionMode ? "Selecting…" : "Select Area"}
        </button>
        <button
          type="button"
          onClick={() => s.selectCurrentViewportBox()}
          className="takt-btn-secondary flex items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[11px] font-medium"
          title="Select a 2×2 km area in the middle of the map"
        >
          <Crosshair className="h-3.5 w-3.5" strokeWidth={1.5} />
          Current View
        </button>
      </div>
    </>
  );
}

function ImportButtons() {
  const s = useStoreFields(
    "selectedBbox",
    "isIngesting",
    "isSimulating",
    "isBrowserPreview",
    "runOverpassIngest",
    "runPbfIngest",
  );
  const disabled = !s.selectedBbox || s.isIngesting || s.isSimulating || s.isBrowserPreview;
  const look =
    "flex items-center justify-center gap-1.5 rounded-[6px] px-3 py-1.5 text-[11px] disabled:opacity-35";
  return (
    <div className="flex gap-1.5">
      <button
        type="button"
        disabled={disabled}
        onClick={() => void s.runOverpassIngest()}
        className={`takt-btn-primary flex-1 font-semibold ${look}`}
      >
        <Download className="h-3.5 w-3.5" strokeWidth={1.7} />
        Fetch OSM
      </button>
      <button
        type="button"
        disabled={disabled}
        onClick={() => void s.runPbfIngest()}
        className={`takt-btn-secondary font-medium ${look}`}
      >
        <FileUp className="h-3.5 w-3.5" strokeWidth={1.5} />
        .PBF
      </button>
    </div>
  );
}

/** Name of the open city, with a menu to change it. */
export function CitySwitcher({
  open,
  setOpen,
  leftPanelOpen,
  onOpenLauncher,
}: {
  open: boolean;
  setOpen: (open: boolean) => void;
  leftPanelOpen: boolean;
  onOpenLauncher: () => void;
}) {
  const { activeCity, isIngesting } = useStoreFields("activeCity", "isIngesting");
  const wrap = useRef<HTMLDivElement | null>(null);
  const trigger = useRef<HTMLButtonElement | null>(null);
  useDismiss(open, () => setOpen(false), wrap, trigger);

  const busy = isIngesting && (
    <span className="h-1.5 w-1.5 rounded-full bg-amber-400 animate-pulse" />
  );
  // Without a city the left panel already shows the catalog.
  if (!activeCity && leftPanelOpen) {
    return (
      <span className="flex h-7 items-center gap-1.5 px-2 text-[12px] text-[var(--takt-text-3)] select-none">
        No city open
        {busy}
      </span>
    );
  }
  if (!activeCity) {
    return (
      <button
        type="button"
        onClick={onOpenLauncher}
        className="flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[12px] font-medium text-[var(--takt-text)] transition-colors hover:bg-white/[0.06]"
        title="Show the Open City panel"
      >
        Open City
        {busy}
      </button>
    );
  }

  return (
    <div ref={wrap} className="relative">
      <button
        ref={trigger}
        type="button"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen(!open)}
        className={`flex h-7 items-center gap-1.5 rounded-[6px] px-2 text-[12px] font-medium text-[var(--takt-text)] transition-colors ${
          open ? "bg-white/[0.1]" : "hover:bg-white/[0.06]"
        }`}
        title="Switch city or import a new OSM region"
      >
        <span className="max-w-36 truncate">{activeCity.meta.name}</span>
        {busy}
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
            <CloseButton
              label="Close city switcher"
              onClick={() => {
                setOpen(false);
                trigger.current?.focus();
              }}
            />
          </div>
          <CityCatalog onClose={() => setOpen(false)} />
        </div>
      )}
    </div>
  );
}
