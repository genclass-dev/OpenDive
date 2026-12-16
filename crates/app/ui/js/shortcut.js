// Recording a shortcut from the keyboard and writing it the way the settings file keeps it
// ("Alt+Space", "Control+Shift+KeyK").

const MODIFIER_CODES = new Set([
  "AltLeft", "AltRight", "ControlLeft", "ControlRight", "ShiftLeft", "ShiftRight", "MetaLeft", "MetaRight", "OSLeft", "OSRight", "CapsLock", "Fn",
]);

/** The settings-file form of a key press, or "" while only modifiers are down. */
export function fromEvent(e) {
  if (MODIFIER_CODES.has(e.code) || !e.code) return "";
  const parts = [];
  if (e.ctrlKey) parts.push("Control");
  if (e.altKey) parts.push("Alt");
  if (e.shiftKey) parts.push("Shift");
  if (e.metaKey) parts.push("Super");
  parts.push(e.code);
  return parts.join("+");
}

/** True when the shortcut has a modifier, or is a function key that needs none. */
export function usable(shortcut) {
  const parts = shortcut.split("+");
  return parts.length > 1 || /^F\d{1,2}$/.test(parts[0]);
}

/**
 * Turn `button` into a shortcut recorder. `label()` gives the text at rest; `onChange(shortcut)`
 * is called with the new shortcut and may throw a sentence to show; `pause`/`resume` stop and
 * restart the global shortcut so pressing the current one is recorded rather than acted on.
 */
export function recorder(button, { label, onChange, pause, resume, hint }) {
  let recording = false;
  const restText = hint ? hint.textContent : "";

  function rest(message) {
    recording = false;
    button.classList.remove("recording");
    button.textContent = label();
    if (hint) {
      hint.textContent = message || restText;
      hint.classList.toggle("bad", Boolean(message));
    }
  }

  async function finish(message) {
    await resume();
    rest(message);
  }

  button.addEventListener("click", async () => {
    if (recording) return;
    recording = true;
    button.classList.add("recording");
    button.textContent = "Press keys…";
    if (hint) {
      hint.textContent = "Press the new shortcut. Escape cancels.";
      hint.classList.remove("bad");
    }
    await pause();
  });

  button.addEventListener("keydown", async (e) => {
    if (!recording) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.key === "Escape" && !e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey) {
      await finish("");
      return;
    }
    const shortcut = fromEvent(e);
    if (!shortcut) return;
    if (!usable(shortcut)) {
      if (hint) {
        hint.textContent = "Add a modifier key such as Control, Option or Command.";
        hint.classList.add("bad");
      }
      return;
    }
    try {
      await onChange(shortcut);
      rest("");
    } catch (error) {
      await finish(typeof error === "string" ? error : (error && error.message) || "That shortcut cannot be used.");
    }
  });

  button.addEventListener("blur", () => {
    if (recording) finish("");
  });

  rest("");
  return { refresh: () => !recording && rest("") };
}
