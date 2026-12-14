import { useEffect } from "react";
import { HudOverlay } from "./components/HudOverlay";
import { onIngestProgress, onOptProgress, onSimProgress } from "./ipc/client";
import { MapCanvas } from "./map/MapCanvas";
import { useAppStore } from "./store/appStore";

export function App() {
  const refreshCities = useAppStore((s) => s.refreshCities);
  const setIngestProgress = useAppStore((s) => s.setIngestProgress);
  const setSimProgress = useAppStore((s) => s.setSimProgress);
  const setOptProgress = useAppStore((s) => s.setOptProgress);

  useEffect(() => {
    let disposed = false;
    void refreshCities();
    let unlistenIngest: (() => void) | undefined;
    let unlistenSim: (() => void) | undefined;
    let unlistenOpt: (() => void) | undefined;
    void onIngestProgress((p) => setIngestProgress(p)).then((fn) => {
      if (disposed) fn();
      else unlistenIngest = fn;
    });
    void onSimProgress((p) => setSimProgress(p)).then((fn) => {
      if (disposed) fn();
      else unlistenSim = fn;
    });
    void onOptProgress((p) => setOptProgress(p)).then((fn) => {
      if (disposed) fn();
      else unlistenOpt = fn;
    });
    return () => {
      disposed = true;
      if (unlistenIngest) unlistenIngest();
      if (unlistenSim) unlistenSim();
      if (unlistenOpt) unlistenOpt();
    };
  }, [refreshCities, setIngestProgress, setSimProgress, setOptProgress]);

  // Global keyboard shortcuts for effortless urban design & simulation playback
  useEffect(() => {
    const onKeyDown = (ev: KeyboardEvent) => {
      const target = ev.target as HTMLElement | null;
      const inputType =
        target?.tagName === "INPUT" ? ((target as HTMLInputElement).type || "text").toLowerCase() : null;
      const isTextEntry =
        Boolean(target) &&
        ((target!.tagName === "INPUT" && inputType !== "range" && inputType !== "checkbox" && inputType !== "radio") ||
          target!.tagName === "TEXTAREA" ||
          target!.tagName === "SELECT" ||
          target!.isContentEditable);
      if (isTextEntry) return;

      const isFocusedControl =
        Boolean(target) &&
        (target!.tagName === "BUTTON" ||
          target!.tagName === "A" ||
          target!.getAttribute("role") === "button" ||
          target!.getAttribute("role") === "switch" ||
          target!.getAttribute("role") === "tab");

      const s = useAppStore.getState();

      if (ev.key === "Escape") {
        if (s.selectionMode) {
          s.setSelectionMode(false);
          s.setDraftBbox(null);
        } else if (s.editorTool !== "inspect") {
          s.clearDraftWaypoints();
          s.setEditorTool("inspect");
        } else if (s.error) {
          s.clearError();
        }
        return;
      }

      if (
        ev.key === "Enter" &&
        !isFocusedControl &&
        s.editorTool.startsWith("draw_") &&
        s.draftWaypoints.length >= 2
      ) {
        ev.preventDefault();
        void s.commitDraftLine();
        return;
      }

      if (
        (ev.key === "Backspace" || ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === "z")) &&
        s.editorTool.startsWith("draw_") &&
        s.draftWaypoints.length > 0
      ) {
        ev.preventDefault();
        s.undoDraftWaypoint();
        return;
      }

      if (ev.code === "Space" && !isFocusedControl && s.simResult) {
        ev.preventDefault();
        s.setIsPlaying(!s.isPlaying);
        return;
      }

      if (ev.key.toLowerCase() === "x" && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
        s.toggleLayer("xray");
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  return (
    <main className="relative h-screen w-screen overflow-hidden bg-zinc-950">
      <MapCanvas />
      <HudOverlay />
    </main>
  );
}
