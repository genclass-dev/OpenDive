// The prompt bar: one field, a microphone, a send button, and a line of status.
// Rules: Enter starts a task, or redirects the one that is running; Escape hides the bar and
// keeps the draft; arrow-up walks the last ten tasks; the status line always says one true
// thing (what is happening, what went wrong, or which model is in use).

import { invoke, listen, message } from "./api.js";
import { createRecorder } from "./voice.js";

const panel = document.getElementById("bar");
const field = document.getElementById("task");
const statusRow = document.getElementById("status");
const statusText = document.getElementById("status-text");
const statusAction = document.getElementById("status-action");
const stopButton = document.getElementById("stop");
const micButton = document.getElementById("mic");
const sendButton = document.getElementById("send");

/** How long a result stays up when nobody is using the bar, in milliseconds. */
const RESULT_MS = 2000;
/** The same for a line that did not come from a session (an update check, say). */
const NOTICE_MS = 4000;
/** A press on the microphone shorter than this is a click (toggle), longer is push-to-talk. */
const HOLD_MS = 350;

const state = {
  info: null,
  running: false,
  // True from Enter until the session has started or failed to.
  starting: false,
  reviewing: false,
  phase: "Idle",
  /** The latest thing the session did or said. */
  line: "",
  /** {text, tone, action:{label, run}} shown until the next change, or null. */
  flash: null,
  voice: "idle",
  /** Push-to-talk: the words heard so far while the shortcut is held, or null. */
  talk: null,
  history: [],
  /** Position in history while walking it with the arrows; -1 is the draft. */
  cursor: -1,
  draft: "",
  hideTimer: 0,
};

const phaseWords = {
  Idle: "Ready",
  Listening: "Listening",
  Thinking: "Thinking",
  Acting: "Working",
  Paused: "Paused, you have control",
  Review: "Needs your OK",
  Asking: "Asking you",
  Done: "Done",
  Stopped: "Stopped",
  Failed: "Failed",
};

function trace(line) {
  if (state.info && state.info.fake) invoke("trace", { line }).catch(() => {});
}

function setFlash(text, tone = "", action = null) {
  state.flash = text ? { text, tone, action } : null;
  render();
}

function render() {
  panel.dataset.phase = state.running ? state.phase : state.flash && state.flash.phase ? state.flash.phase : "Idle";
  panel.classList.toggle("recording", state.voice === "listening");
  field.placeholder = state.running ? "Tell it something…" : "What should I do?";
  stopButton.hidden = !state.running;
  sendButton.disabled = field.value.trim() === "" && !state.reviewing;
  sendButton.title = state.running ? (state.reviewing && field.value.trim() === "" ? "Approve" : "Send") : "Start";
  sendButton.setAttribute("aria-label", sendButton.title);
  micButton.setAttribute("aria-pressed", String(state.voice === "listening"));

  let text = "";
  let tone = "";
  let action = null;
  if (state.talk !== null) {
    text = state.talk ? `Listening · ${state.talk}` : "Listening…";
    tone = "live";
  } else if (state.voice === "listening") {
    text = "Listening…";
    tone = "live";
  } else if (state.voice === "transcribing") {
    text = "Transcribing…";
    tone = "live";
  } else if (state.flash) {
    ({ text, tone, action } = state.flash);
  } else if (state.running) {
    const word = phaseWords[state.phase] || state.phase;
    text = state.line ? `${word} · ${state.line}` : word;
    tone = "live";
    if (state.reviewing) action = { label: "Approve", run: () => invoke("review", { approve: true }) };
  } else if (state.info) {
    const update = updateLine(state.info.update);
    if (state.info.hotkey_error) {
      text = state.info.hotkey_error;
      tone = "bad";
    } else if (update) {
      ({ text, action } = update);
    } else {
      text = state.info.model_label;
    }
  }
  statusText.textContent = text;
  statusText.title = text;
  statusRow.dataset.tone = tone;
  statusAction.hidden = !action;
  statusAction.textContent = action ? action.label : "";
  statusAction.onclick = action ? () => action.run() : null;
}

/** What the idle status line says about updating, or null when there is nothing to do. */
function updateLine(update) {
  if (!update) return null;
  if (update.state === "available") {
    return { text: `Version ${update.version} is available.`, action: { label: "Install", run: () => invoke("install_update").catch(() => {}) } };
  }
  if (update.state === "installed") {
    return {
      text: `Version ${update.version} is installed and used the next time OpenDive starts.`,
      action: { label: "Restart now", run: () => invoke("restart").catch(() => {}) },
    };
  }
  if (update.state === "ready") return { text: `Version ${update.version} is ready and installs once OpenDive is idle.`, action: null };
  return null;
}

async function refresh() {
  try {
    const reply = await invoke("get_config");
    state.info = reply.info;
    state.running = reply.info.running;
    state.history = await invoke("history");
    // The microphone button says up front when it cannot work, and why.
    const voice = await invoke("voice_state");
    micButton.hidden = !voice.enabled;
    micButton.classList.toggle("unavailable", !voice.ready);
    const anywhere = state.info && state.info.talk_hotkey_label ? ` Fastest: hold ${state.info.talk_hotkey_label} anywhere, speak, and let go.` : "";
    micButton.title = voice.ready ? `Hold to talk, or click to start and stop.${anywhere}` : voice.reason;
  } catch (e) {
    setFlash(message(e), "bad");
  }
  render();
}

/** True when the bar, not the overlay, is what shows a running session. */
function showsSessions() {
  return Boolean(state.info) && !state.info.overlay;
}

function clearHideTimer() {
  clearTimeout(state.hideTimer);
  state.hideTimer = 0;
}

/** The bar came up by itself to say something: take it away again unless someone is using it. */
function leaveAfter(ms) {
  clearHideTimer();
  state.hideTimer = setTimeout(() => {
    state.hideTimer = 0;
    if (document.hasFocus() || state.voice !== "idle" || (state.running && showsSessions())) return;
    hide();
  }, ms);
}

function hide() {
  clearHideTimer();
  recorder.cancel();
  invoke("hide_bar").catch(() => {});
}

function openSettings(section) {
  invoke("show_settings", { section }).catch(() => {});
}

function resultLine(outcome) {
  const summary = (outcome.summary || "").trim();
  switch (outcome.status) {
    case "Done":
      return { text: summary ? `Done · ${summary}` : "Done", tone: "good", phase: "Done" };
    case "Stopped":
      return { text: "Stopped", tone: "", phase: "Stopped" };
    case "OutOfTurns":
      return { text: "Stopped after too many steps", tone: "bad", phase: "Failed" };
    default:
      return { text: summary ? `Failed · ${summary}` : "Failed", tone: "bad", phase: "Failed" };
  }
}

async function submit() {
  const text = field.value.trim();
  clearHideTimer();
  if (state.running) {
    if (text === "") {
      if (state.reviewing) await invoke("review", { approve: true }).catch(() => {});
      return;
    }
    try {
      // Typing during a review means "not that, this instead".
      if (state.reviewing) await invoke("review", { approve: false });
      await invoke("say", { text });
      field.value = "";
      state.cursor = -1;
      state.line = `You: ${text}`;
      trace(`say ${JSON.stringify(text)}`);
      // With the overlay showing the session the bar's work is done. Without it the bar is
      // the only sign of the session, so it stays.
      if (showsSessions()) render();
      else hide();
    } catch (e) {
      setFlash(message(e), "bad");
    }
    return;
  }
  if (text === "" || state.starting) return;
  state.starting = true;
  setFlash("Starting…", "live");
  try {
    await invoke("start_task", { task: text });
    field.value = "";
    state.cursor = -1;
    state.draft = "";
    state.flash = null;
    state.running = true;
    state.phase = "Thinking";
    state.line = "";
    state.history = [text, ...state.history.filter((t) => t !== text)].slice(0, 10);
    trace(`started ${JSON.stringify(text)}`);
  } catch (e) {
    trace(`start failed ${JSON.stringify(e)}`);
    const section = e && e.section;
    setFlash(message(e), "bad", section ? { label: e.action || "Open Settings", run: () => openSettings(section) } : null);
  }
  state.starting = false;
  render();
}

/** Walk the history: +1 is older, -1 is newer. */
function walk(step) {
  if (state.history.length === 0) return;
  if (state.cursor === -1) state.draft = field.value;
  const next = Math.max(-1, Math.min(state.history.length - 1, state.cursor + step));
  if (next === state.cursor) return;
  state.cursor = next;
  field.value = next === -1 ? state.draft : state.history[next];
  field.setSelectionRange(field.value.length, field.value.length);
  render();
}

// ---- voice ----

const recorder = createRecorder((voice) => {
  state.voice = voice;
  render();
});

/** The press in progress on the microphone button: when it began and whether listening started. */
let press = null;

async function startListening() {
  if (state.voice !== "idle") return false;
  clearHideTimer();
  state.flash = null;
  // "starting" keeps the bar up while the system asks about the microphone.
  state.voice = "starting";
  try {
    const voice = await invoke("voice_state");
    if (!voice.ready) {
      state.voice = "idle";
      micButton.classList.add("unavailable");
      setFlash(voice.reason, "bad", { label: "Voice settings", run: () => openSettings("voice") });
      return false;
    }
    micButton.classList.remove("unavailable");
    await recorder.start();
    return true;
  } catch (e) {
    state.voice = "idle";
    setFlash(message(e), "bad", { label: "Permissions", run: () => openSettings("permissions") });
    return false;
  }
}

/** End the recording and put the text in the field; with `send`, start the task as well. */
async function finishListening(send) {
  try {
    const text = await recorder.stop();
    if (!text) {
      setFlash("Nothing was heard.", "");
      return;
    }
    field.value = field.value.trim() ? `${field.value.trim()} ${text}` : text;
    field.focus();
    render();
    if (send) await submit();
  } catch (e) {
    setFlash(message(e), "bad");
  }
}

micButton.addEventListener("pointerdown", (e) => {
  if (e.button !== 0) return;
  if (recorder.active) {
    // A click while listening ends it; the text goes into the field for a look before sending.
    press = null;
    finishListening(false);
    return;
  }
  if (state.voice !== "idle") return;
  micButton.setPointerCapture(e.pointerId);
  press = { at: performance.now(), started: startListening() };
});

async function release(cancelled) {
  const current = press;
  press = null;
  if (!current) return;
  const held = performance.now() - current.at;
  const listening = await current.started;
  if (!listening) return;
  if (cancelled) recorder.cancel();
  // Held: push-to-talk, the task starts when the button is let go. A short click keeps
  // listening until the next click.
  else if (held >= HOLD_MS) await finishListening(true);
}

micButton.addEventListener("pointerup", () => release(false));
micButton.addEventListener("pointercancel", () => release(true));

micButton.addEventListener("keydown", async (e) => {
  if (e.key !== " " && e.key !== "Enter") return;
  e.preventDefault();
  e.stopPropagation();
  if (e.repeat) return;
  if (recorder.active) await finishListening(false);
  else await startListening();
});

micButton.addEventListener("click", (e) => e.preventDefault());

// ---- the field ----

panel.addEventListener("submit", (e) => {
  e.preventDefault();
  submit();
});

field.addEventListener("input", () => {
  state.cursor = -1;
  if (state.flash && state.flash.tone !== "live") state.flash = null;
  clearHideTimer();
  render();
});

function onKey(e) {
  if (e.key === "Escape") {
    e.preventDefault();
    if (recorder.active) recorder.cancel();
    else hide();
  } else if (e.key === "Enter" && e.target === field && !e.isComposing) {
    e.preventDefault();
    submit();
  } else if (e.key === "ArrowUp" && e.target === field) {
    if (state.cursor >= 0 || field.selectionStart === 0 || field.value === "") {
      e.preventDefault();
      walk(1);
    }
  } else if (e.key === "ArrowDown" && e.target === field && state.cursor >= 0) {
    e.preventDefault();
    walk(-1);
  }
}

document.addEventListener("keydown", onKey);

stopButton.addEventListener("click", () => {
  invoke("stop").catch(() => {});
  field.focus();
});

// Clicking away puts the bar away, like any summoned bar. The draft stays in the field.
function keepsWithoutFocus() {
  // Listening, a result on show, or a session only the bar can show.
  return state.voice !== "idle" || state.hideTimer !== 0 || state.starting || (state.running && showsSessions());
}

window.addEventListener("blur", () => {
  if (keepsWithoutFocus()) return;
  setTimeout(() => {
    if (!document.hasFocus() && !keepsWithoutFocus()) hide();
  }, 120);
});

// ---- events from the Rust side ----

listen("engine", (event) => {
  if (typeof event === "string") return;
  if ("Phase" in event) {
    state.phase = event.Phase;
    if (event.Phase !== "Review") state.reviewing = false;
  } else if ("Say" in event) {
    if (event.Say.who !== "User") state.line = event.Say.text;
  } else if ("Action" in event) {
    state.line = event.Action.ok ? event.Action.line : `${event.Action.line} (${event.Action.detail || "did not work"})`;
  } else if ("Review" in event) {
    state.reviewing = true;
    state.line = event.Review.prompt;
  }
  trace(`engine ${Object.keys(event)[0]}`);
  render();
});

listen("session", (event) => {
  state.running = event.running;
  if (event.running) {
    state.flash = null;
    state.line = "";
    state.phase = "Thinking";
  } else {
    state.reviewing = false;
  }
  trace(`session running=${event.running}`);
  render();
});

// Push-to-talk runs outside this window; the bar only shows it when it happens to be up.
listen("talk", (event) => {
  if (event.state === "listening") state.talk = "";
  else if (event.state === "heard") state.talk = event.text;
  else state.talk = null;
  trace(`talk ${event.state}`);
  render();
});

listen("bar", (event) => {
  trace(`bar ${event.kind}`);
  if (event.kind === "shown") {
    clearHideTimer();
    state.running = event.running;
    refresh();
    if (event.focus) {
      field.focus();
      field.setSelectionRange(field.value.length, field.value.length);
    }
  } else if (event.kind === "result") {
    const line = resultLine(event.outcome);
    state.flash = { text: line.text, tone: line.tone, action: null, phase: line.phase };
    state.running = false;
    render();
    trace(`result ${JSON.stringify(line.text)}`);
    leaveAfter(RESULT_MS);
  } else if (event.kind === "notice") {
    setFlash(event.text, "");
    leaveAfter(NOTICE_MS);
  } else if (event.kind === "hidden") {
    // Whatever the status line was saying is old news the next time the bar opens.
    state.flash = null;
    render();
  }
});

listen("update", (status) => {
  if (state.info) state.info.update = status;
  render();
});

listen("config", (reply) => {
  state.info = reply.info;
  render();
});

// ---- developer hooks (only with OPENDIVE_FAKE=1) ----

window.__opendiveTest = {
  type(text) {
    if (!state.info || !state.info.fake) return;
    field.value = text;
    field.dispatchEvent(new Event("input", { bubbles: true }));
  },
  key(key) {
    if (!state.info || !state.info.fake) return;
    field.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
  },
};

await refresh();
trace("bar page ready");
