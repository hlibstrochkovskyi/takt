import { useEffect, useRef } from "react";
import { useAppStore } from "../store/appStore";
import { timeOfDay } from "../store/view";

/** How often the clock and the slider follow the map. */
const STORE_INTERVAL_MS = 100;
/** The roads change their colour this often. */
const BIN_S = 900;

/**
 * Lets the time of day run and calls `draw` for every frame. The store only gets the time a few
 * times per second, because that renders the panels again.
 */
export function usePlayback(draw: (timeSec: number, isPlaying: boolean) => void) {
  const latestDraw = useRef(draw);
  latestDraw.current = draw;
  const time = useRef(useAppStore.getState().simTimeSec);
  const isPlaying = useAppStore((s) => s.isPlaying);
  const playbackSpeed = useAppStore((s) => s.playbackSpeed);
  const hasTrips = useAppStore((s) => s.trajectories !== null);

  // The user moved the slider.
  useEffect(
    () =>
      useAppStore.subscribe((s, previous) => {
        if (s.simTimeSec === previous.simTimeSec) return;
        time.current = s.simTimeSec;
        if (!s.isPlaying) latestDraw.current(s.simTimeSec, false);
      }),
    [],
  );

  // Something else on the map changed.
  useEffect(() => draw(time.current, useAppStore.getState().isPlaying), [draw]);

  useEffect(() => {
    if (!isPlaying || !hasTrips) return;
    const { setSimTimeSec } = useAppStore.getState();
    let frame = 0;
    let lastFrame = performance.now();
    let lastStored = lastFrame;
    time.current = useAppStore.getState().simTimeSec;

    const tick = (now: number) => {
      const previous = time.current;
      const elapsedS = Math.min(0.1, (now - lastFrame) / 1000);
      lastFrame = now;
      time.current = timeOfDay(previous + elapsedS * playbackSpeed);
      latestDraw.current(time.current, true);
      const newBin = Math.floor(time.current / BIN_S) !== Math.floor(previous / BIN_S);
      if (newBin || now - lastStored >= STORE_INTERVAL_MS) {
        lastStored = now;
        setSimTimeSec(time.current);
      }
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => {
      cancelAnimationFrame(frame);
      setSimTimeSec(time.current);
    };
  }, [isPlaying, playbackSpeed, hasTrips]);
}
