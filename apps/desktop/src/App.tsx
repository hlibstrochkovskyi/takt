import { useEffect } from "react";
import { HudOverlay } from "./components/HudOverlay";
import { onIngestProgress, onOptProgress, onSimProgress } from "./ipc/client";
import { MapCanvas } from "./map/MapCanvas";
import { useAppStore } from "./store/appStore";
import { onShortcut } from "./shortcuts";

/** Passes the progress of long computations in the backend on to the store. */
function listenToProgress(): () => void {
  const { setIngestProgress, setSimProgress, setOptProgress } = useAppStore.getState();
  const listeners = [
    onIngestProgress(setIngestProgress),
    onSimProgress(setSimProgress),
    onOptProgress(setOptProgress),
  ];
  return () => {
    for (const listener of listeners) void listener.then((stop) => stop());
  };
}

export function App() {
  useEffect(() => {
    void useAppStore.getState().refreshCities();
    return listenToProgress();
  }, []);

  useEffect(() => {
    window.addEventListener("keydown", onShortcut);
    return () => window.removeEventListener("keydown", onShortcut);
  }, []);

  return (
    <main className="relative h-screen w-screen overflow-hidden bg-zinc-950">
      <MapCanvas />
      <HudOverlay />
    </main>
  );
}
