import { useEffect } from "react";
import { HudOverlay } from "./components/HudOverlay";
import { onIngestProgress } from "./ipc/client";
import { MapCanvas } from "./map/MapCanvas";
import { useAppStore } from "./store/appStore";

export function App() {
  const refreshCities = useAppStore((s) => s.refreshCities);
  const setIngestProgress = useAppStore((s) => s.setIngestProgress);

  useEffect(() => {
    void refreshCities();
    let unlisten: (() => void) | undefined;
    void onIngestProgress((p) => setIngestProgress(p)).then((fn) => {
      unlisten = fn;
    });
    return () => {
      if (unlisten) unlisten();
    };
  }, [refreshCities, setIngestProgress]);

  return (
    <main className="relative h-screen w-screen overflow-hidden bg-zinc-950">
      <MapCanvas />
      <HudOverlay />
    </main>
  );
}
