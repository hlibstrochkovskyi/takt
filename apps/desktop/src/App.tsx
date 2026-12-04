import { useEffect } from "react";
import { HudOverlay } from "./components/HudOverlay";
import { onIngestProgress, onSimProgress } from "./ipc/client";
import { MapCanvas } from "./map/MapCanvas";
import { useAppStore } from "./store/appStore";

export function App() {
  const refreshCities = useAppStore((s) => s.refreshCities);
  const setIngestProgress = useAppStore((s) => s.setIngestProgress);
  const setSimProgress = useAppStore((s) => s.setSimProgress);

  useEffect(() => {
    void refreshCities();
    let unlistenIngest: (() => void) | undefined;
    let unlistenSim: (() => void) | undefined;
    void onIngestProgress((p) => setIngestProgress(p)).then((fn) => {
      unlistenIngest = fn;
    });
    void onSimProgress((p) => setSimProgress(p)).then((fn) => {
      unlistenSim = fn;
    });
    return () => {
      if (unlistenIngest) unlistenIngest();
      if (unlistenSim) unlistenSim();
    };
  }, [refreshCities, setIngestProgress, setSimProgress]);

  return (
    <main className="relative h-screen w-screen overflow-hidden bg-zinc-950">
      <MapCanvas />
      <HudOverlay />
    </main>
  );
}
