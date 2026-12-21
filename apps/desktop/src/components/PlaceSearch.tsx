import { Loader2, MapPin, Search, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useAppStore } from "../store/appStore";

interface SearchResult {
  id: string;
  name: string;
  subtitle: string;
  lon: number;
  lat: number;
  zoom: number;
  isCached?: boolean;
}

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
    extent?: [number, number, number, number];
  };
}

function zoomFromSpan(lonSpan: number, latSpan: number, fallback: number): number {
  const span = Math.max(Math.abs(lonSpan), Math.abs(latSpan));
  if (!Number.isFinite(span) || span <= 1e-4) return fallback;
  const z = Math.log2(360 / span) - 1.35;
  return Math.max(10.2, Math.min(14.2, z));
}

function zoomFromPlaceType(kind?: string): number {
  switch (kind) {
    case "country":
      return 6.0;
    case "state":
    case "region":
      return 8.5;
    case "city":
    case "metropolis":
      return 12.2;
    case "town":
      return 12.9;
    case "suburb":
    case "borough":
    case "quarter":
    case "village":
      return 13.6;
    default:
      return 12.6;
  }
}

async function fetchGeocoderResults(
  query: string,
  signal: AbortSignal,
): Promise<SearchResult[]> {
  const url = `https://photon.komoot.io/api/?q=${encodeURIComponent(query)}&limit=7`;
  const res = await fetch(url, { signal, headers: { Accept: "application/json" } });
  if (!res.ok) {
    throw new Error(`Geocoder returned ${res.status}`);
  }
  const data = (await res.json()) as { features?: PhotonFeature[] };
  const out: SearchResult[] = [];
  const seen = new Set<string>();
  for (const f of data.features ?? []) {
    const coords = f.geometry?.coordinates;
    const p = f.properties;
    if (!coords || coords.length < 2 || !p) continue;
    const [lon, lat] = coords;
    if (!Number.isFinite(lon) || !Number.isFinite(lat)) continue;
    const name = (p.name || p.city || p.state || p.country || "").trim();
    if (!name) continue;
    const parts = [p.city && p.city !== name ? p.city : null, p.state, p.country].filter(
      (x): x is string => Boolean(x && x !== name),
    );
    const subtitle = parts.join(", ");
    const dedupKey = `${name.toLowerCase()}|${subtitle.toLowerCase()}`;
    if (seen.has(dedupKey)) continue;
    seen.add(dedupKey);

    let zoom = zoomFromPlaceType(p.osm_value);
    if (p.extent && p.extent.length === 4) {
      const [minLon, maxLat, maxLon, minLat] = p.extent;
      zoom = zoomFromSpan(maxLon - minLon, maxLat - minLat, zoom);
    }
    out.push({
      id: `photon-${p.osm_type ?? "x"}-${p.osm_id ?? out.length}-${lon.toFixed(3)}`,
      name,
      subtitle,
      lon,
      lat,
      zoom,
    });
    if (out.length >= 6) break;
  }
  return out;
}

export function PlaceSearch({
  open,
  setOpen,
}: {
  open: boolean;
  setOpen: (v: boolean) => void;
}) {
  const cachedCities = useAppStore((s) => s.cachedCities);
  const flyToPlace = useAppStore((s) => s.flyToPlace);

  const [query, setQuery] = useState("");
  const [remoteState, setRemoteState] = useState<{
    query: string;
    results: SearchResult[];
  }>({ query: "", results: [] });
  const [loading, setLoading] = useState(false);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [activeIdx, setActiveIdx] = useState(0);

  const wrapRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);

  // Global shortcut: Cmd/Ctrl+K toggles place search
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setOpen(!open);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, setOpen]);

  useEffect(() => {
    if (!open) return;
    requestAnimationFrame(() => inputRef.current?.focus());
    const onDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setOpen(false);
      }
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [open, setOpen]);

  useEffect(() => {
    if (!open) return;
    const trimmed = query.trim();
    if (trimmed.length < 2) {
      setRemoteState({ query: "", results: [] });
      setLoading(false);
      setFetchError(null);
      return;
    }

    const controller = new AbortController();
    setLoading(true);
    setFetchError(null);
    const timer = window.setTimeout(async () => {
      try {
        const results = await fetchGeocoderResults(trimmed, controller.signal);
        if (!controller.signal.aborted) {
          setRemoteState({ query: trimmed, results });
          setActiveIdx(0);
        }
      } catch (err) {
        if (!controller.signal.aborted && (err as Error)?.name !== "AbortError") {
          setRemoteState({ query: trimmed, results: [] });
          setFetchError("Offline or search unavailable");
        }
      } finally {
        if (!controller.signal.aborted) {
          setLoading(false);
        }
      }
    }, 200);

    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [open, query]);

  const combinedResults = useMemo<SearchResult[]>(() => {
    const q = query.trim().toLowerCase();
    const localMatches: SearchResult[] = cachedCities
      .filter((c) => !q || c.name.toLowerCase().includes(q))
      .slice(0, q ? 3 : 4)
      .map((c) => ({
        id: `cached-${c.id}`,
        name: c.name,
        subtitle: `${c.area_km2.toFixed(1)} km²`,
        lon: (c.bbox.min_lon + c.bbox.max_lon) * 0.5,
        lat: (c.bbox.min_lat + c.bbox.max_lat) * 0.5,
        zoom: zoomFromSpan(
          c.bbox.max_lon - c.bbox.min_lon,
          c.bbox.max_lat - c.bbox.min_lat,
          13.0,
        ),
        isCached: true,
      }));
    const matchingRemote =
      remoteState.query === query.trim() ? remoteState.results : [];
    return [...localMatches, ...matchingRemote];
  }, [cachedCities, query, remoteState]);

  const handleSelect = (item: SearchResult) => {
    flyToPlace(item.lon, item.lat, item.zoom, item.name);
    setOpen(false);
    setQuery("");
    setRemoteState({ query: "", results: [] });
  };

  return (
    <div ref={wrapRef} className="relative">
      <button
        type="button"
        aria-label="Search city or location"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen(!open)}
        className={`flex h-7 w-7 items-center justify-center rounded-[6px] transition-colors ${
          open
            ? "bg-white/[0.08] text-[var(--takt-text)]"
            : "text-[var(--takt-text-3)] hover:bg-white/[0.05] hover:text-[var(--takt-text)]"
        }`}
        title="Search city (Ctrl+K)"
      >
        <Search className="h-3.5 w-3.5" strokeWidth={1.7} />
      </button>

      {open && (
        <div
          role="dialog"
          aria-label="Search city or place"
          className="takt-popover absolute left-0 top-[calc(100%+8px)] z-50 w-[300px] overflow-hidden rounded-[8px]"
        >
          {/* Single frameless search header — zero nested boxes or focus rings */}
          <div className="flex items-center gap-2 border-b border-white/[0.07] px-3 py-2">
            {loading ? (
              <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-[var(--takt-text-3)]" />
            ) : (
              <Search className="h-3.5 w-3.5 shrink-0 text-[var(--takt-text-3)]" strokeWidth={1.7} />
            )}
            <input
              ref={inputRef}
              type="text"
              value={query}
              onChange={(e) => {
                setQuery(e.target.value);
                setActiveIdx(0);
              }}
              onKeyDown={(e) => {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setActiveIdx((i) =>
                    combinedResults.length > 0 ? (i + 1) % combinedResults.length : 0,
                  );
                } else if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setActiveIdx((i) =>
                    combinedResults.length > 0
                      ? (i - 1 + combinedResults.length) % combinedResults.length
                      : 0,
                  );
                } else if (e.key === "Enter" && combinedResults[activeIdx]) {
                  e.preventDefault();
                  handleSelect(combinedResults[activeIdx]);
                }
              }}
              placeholder="Search city or place…"
              className="w-full appearance-none border-0 bg-transparent text-[12px] text-[var(--takt-text)] placeholder:text-[var(--takt-text-3)] outline-none"
            />
            {query ? (
              <button
                type="button"
                aria-label="Clear search"
                onClick={() => {
                  setQuery("");
                  setRemoteState({ query: "", results: [] });
                  inputRef.current?.focus();
                }}
                className="text-[var(--takt-text-3)] transition-colors hover:text-[var(--takt-text)]"
              >
                <X className="h-3 w-3" strokeWidth={1.8} />
              </button>
            ) : (
              <span className="shrink-0 font-mono text-[10px] text-[var(--takt-text-3)] select-none">
                Esc
              </span>
            )}
          </div>

          {/* Clean edge-to-edge list rows separated by subtle hover state */}
          {combinedResults.length > 0 ? (
            <ul className="max-h-60 divide-y divide-white/[0.045] overflow-y-auto py-1" role="listbox">
              {combinedResults.map((item, idx) => {
                const isActive = idx === activeIdx;
                return (
                  <li key={item.id} role="option" aria-selected={isActive}>
                    <button
                      type="button"
                      onMouseEnter={() => setActiveIdx(idx)}
                      onClick={() => handleSelect(item)}
                      className={`flex w-full items-center gap-2.5 px-3 py-2 text-left transition-colors ${
                        isActive ? "bg-white/[0.07]" : "hover:bg-white/[0.04]"
                      }`}
                    >
                      <MapPin
                        className={`h-3.5 w-3.5 shrink-0 ${
                          item.isCached ? "text-emerald-400/90" : "text-[var(--takt-text-3)]"
                        }`}
                        strokeWidth={1.6}
                      />
                      <div className="min-w-0 flex-1">
                        <div className="flex items-baseline justify-between gap-2">
                          <span className="truncate text-[12px] font-medium text-[var(--takt-text)]">
                            {item.name}
                          </span>
                          {item.isCached && (
                            <span className="shrink-0 font-mono text-[9.5px] text-emerald-400/80">
                              saved
                            </span>
                          )}
                        </div>
                        {item.subtitle && (
                          <div className="truncate text-[10.5px] text-[var(--takt-text-3)]">
                            {item.subtitle}
                          </div>
                        )}
                      </div>
                    </button>
                  </li>
                );
              })}
            </ul>
          ) : fetchError ? (
            <div className="px-3 py-3 text-[11px] text-amber-300/80">{fetchError}</div>
          ) : query.trim().length >= 2 && !loading ? (
            <div className="px-3 py-3 text-[11px] text-[var(--takt-text-3)]">
              No matching places
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
}
