import { Loader2, MapPin, Search, X } from "lucide-react";
import { type KeyboardEvent, useEffect, useMemo, useRef, useState } from "react";
import { useStoreFields } from "../store/appStore";
import { type Place, searchPlaces, searchSavedCities } from "../utils/placeSearch";
import { useDismiss } from "./ui";

/** Pause in typing before the geocoder is asked. */
const TYPING_PAUSE_MS = 200;
const ARROWS: Record<string, number | undefined> = { ArrowDown: 1, ArrowUp: -1 };

export function PlaceSearch({ open, setOpen }: { open: boolean; setOpen: (open: boolean) => void }) {
  const wrap = useRef<HTMLDivElement | null>(null);
  useDismiss(open, () => setOpen(false), wrap);

  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setOpen(!open);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, setOpen]);

  return (
    <div ref={wrap} className="relative">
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
      {open && <SearchPopover onClose={() => setOpen(false)} />}
    </div>
  );
}

/** Places that the geocoder found for a text. */
interface Answer {
  query: string;
  places: Place[];
  failed: boolean;
}

/** Returns null while the geocoder has not answered this query yet. */
function useGeocoder(query: string): Answer | null {
  const [answer, setAnswer] = useState<Answer | null>(null);

  useEffect(() => {
    if (query.length < 2) return;
    const controller = new AbortController();
    const show = (places: Place[], failed: boolean) => {
      if (!controller.signal.aborted) setAnswer({ query, places, failed });
    };
    const timer = window.setTimeout(() => {
      searchPlaces(query, controller.signal).then(
        (places) => show(places, false),
        () => show([], true),
      );
    }, TYPING_PAUSE_MS);
    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [query]);

  return answer?.query === query ? answer : null;
}

function SearchPopover({ onClose }: { onClose: () => void }) {
  const { cachedCities, flyToPlace } = useStoreFields("cachedCities", "flyToPlace");
  const [text, setText] = useState("");
  const [active, setActive] = useState(0);
  const input = useRef<HTMLInputElement | null>(null);

  const query = text.trim();
  const isSearching = query.length >= 2;
  const answer = useGeocoder(query);
  const places = useMemo(
    () => [...searchSavedCities(cachedCities, query), ...(answer?.places ?? [])],
    [cachedCities, query, answer],
  );

  useEffect(() => input.current?.focus(), []);

  const type = (value: string) => {
    setText(value);
    setActive(0);
  };
  const choose = (place: Place) => {
    flyToPlace(place.lon, place.lat, place.zoom, place.name);
    onClose();
  };
  const onKeyDown = (e: KeyboardEvent) => {
    const step = ARROWS[e.key];
    if (step) {
      e.preventDefault();
      setActive((i) => (i + step + places.length) % Math.max(1, places.length));
    } else if (e.key === "Enter" && places[active]) {
      e.preventDefault();
      choose(places[active]);
    }
  };

  return (
    <div
      role="dialog"
      aria-label="Search city or place"
      className="takt-popover absolute left-0 top-[calc(100%+8px)] z-50 w-[300px] overflow-hidden rounded-[8px]"
    >
      <div className="flex items-center gap-2 border-b border-white/[0.07] px-3 py-2">
        {isSearching && !answer ? (
          <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-[var(--takt-text-3)]" />
        ) : (
          <Search className="h-3.5 w-3.5 shrink-0 text-[var(--takt-text-3)]" strokeWidth={1.7} />
        )}
        <input
          ref={input}
          type="text"
          value={text}
          onChange={(e) => type(e.target.value)}
          onKeyDown={onKeyDown}
          placeholder="Search city or place…"
          className="w-full appearance-none border-0 bg-transparent text-[12px] text-[var(--takt-text)] placeholder:text-[var(--takt-text-3)] outline-none"
        />
        {text ? (
          <button
            type="button"
            aria-label="Clear search"
            onClick={() => {
              type("");
              input.current?.focus();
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

      {places.length > 0 ? (
        <ul
          className="max-h-60 divide-y divide-white/[0.045] overflow-y-auto py-1"
          role="listbox"
        >
          {places.map((place, i) => (
            <PlaceRow
              key={place.id}
              place={place}
              isActive={i === active}
              onHover={() => setActive(i)}
              onChoose={() => choose(place)}
            />
          ))}
        </ul>
      ) : (
        isSearching &&
        answer && (
          <div
            className={`px-3 py-3 text-[11px] ${
              answer.failed ? "text-amber-300/80" : "text-[var(--takt-text-3)]"
            }`}
          >
            {answer.failed ? "Offline or search unavailable" : "No matching places"}
          </div>
        )
      )}
    </div>
  );
}

function PlaceRow({
  place,
  isActive,
  onHover,
  onChoose,
}: {
  place: Place;
  isActive: boolean;
  onHover: () => void;
  onChoose: () => void;
}) {
  return (
    <li role="option" aria-selected={isActive}>
      <button
        type="button"
        onMouseEnter={onHover}
        onClick={onChoose}
        className={`flex w-full items-center gap-2.5 px-3 py-2 text-left transition-colors ${
          isActive ? "bg-white/[0.07]" : "hover:bg-white/[0.04]"
        }`}
      >
        <MapPin
          className={`h-3.5 w-3.5 shrink-0 ${
            place.isSaved ? "text-emerald-400/90" : "text-[var(--takt-text-3)]"
          }`}
          strokeWidth={1.6}
        />
        <div className="min-w-0 flex-1">
          <div className="flex items-baseline justify-between gap-2">
            <span className="truncate text-[12px] font-medium text-[var(--takt-text)]">
              {place.name}
            </span>
            {place.isSaved && (
              <span className="shrink-0 font-mono text-[9.5px] text-emerald-400/80">saved</span>
            )}
          </div>
          {place.subtitle && (
            <div className="truncate text-[10.5px] text-[var(--takt-text-3)]">
              {place.subtitle}
            </div>
          )}
        </div>
      </button>
    </li>
  );
}
