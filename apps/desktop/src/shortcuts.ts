import { useAppStore } from "./store/appStore";

/** Kinds of input fields that do not take text. */
const NO_TEXT = ["range", "checkbox", "radio"];

function takesText(target: EventTarget | null): boolean {
  if (target instanceof HTMLInputElement) return !NO_TEXT.includes(target.type);
  return (
    target instanceof HTMLTextAreaElement ||
    target instanceof HTMLSelectElement ||
    (target instanceof HTMLElement && target.isContentEditable)
  );
}

/** Enter and Space already press the focused button. */
function pressesButton(target: EventTarget | null): boolean {
  return target instanceof Element && target.matches("button, a, [role=button], [role=switch]");
}

function leaveTool() {
  const s = useAppStore.getState();
  if (s.selectionMode) {
    s.setSelectionMode(false);
    s.setDraftBbox(null);
  } else if (s.editorTool !== "inspect") {
    s.clearDraftWaypoints();
    s.setEditorTool("inspect");
  } else {
    s.clearError();
  }
}

/** What a key does, or null if it does nothing at the moment. */
function actionOf(ev: KeyboardEvent): (() => void) | null {
  const s = useAppStore.getState();
  const key = ev.key.toLowerCase();
  const withModifier = ev.ctrlKey || ev.metaKey;
  const stops = s.editorTool.startsWith("draw_") ? s.draftWaypoints.length : 0;

  if (key === "escape") return leaveTool;
  if (stops > 0 && (key === "backspace" || (key === "z" && withModifier))) {
    return s.undoDraftWaypoint;
  }
  if (key === "x" && !withModifier && !ev.altKey) return () => s.toggleLayer("xray");
  if (pressesButton(ev.target)) return null;
  if (key === "enter" && stops >= 2) return () => void s.commitDraftLine();
  if (ev.code === "Space" && s.simResult) return () => s.setIsPlaying(!s.isPlaying);
  return null;
}

export function onShortcut(ev: KeyboardEvent) {
  if (takesText(ev.target)) return;
  const action = actionOf(ev);
  if (!action) return;
  ev.preventDefault();
  action();
}
