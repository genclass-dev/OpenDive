// The settings window. Every change is saved at once; there is no Save button.

import { invoke, listen, message, ready } from "./api.js";
import { modelForm } from "./model-form.js";
import { permissionRows } from "./perms.js";
import { recorder } from "./shortcut.js";

const $ = (id) => document.getElementById(id);
const saved = $("saved");

const HINTS = {
  speed: {
    default: "Waits a little longer for the screen after each step. The safe choice.",
    fastest: "Shortest waits, and buttons are pressed directly where an app allows it.",
  },
  pointer: {
    careful: "The pointer glides slowly and each click waits for it.",
    normal: "The pointer glides and each click waits for it.",
    quick: "The click lands at once and the pointer catches up.",
  },
  vision: {
    off: "Text only. Works with every model and is the fastest.",
    auto: "Sends a screenshot when the screen cannot be read as text.",
    always: "Sends a screenshot with every look. Slower, and uses more of your model allowance.",
  },
};

let { config, info } = await invoke("get_config");
let launchAtLogin = info.launch_at_login;
let savedTimer = 0;
let saveTimer = 0;
let pending = Promise.resolve();

function say(text, bad = false) {
  clearTimeout(savedTimer);
  saved.textContent = text;
  saved.classList.toggle("bad", bad);
  if (!bad && text) savedTimer = setTimeout(() => (saved.textContent = ""), 1600);
}

/** Write the settings now. Saves are chained so they land in the order they were made. */
function save() {
  clearTimeout(saveTimer);
  pending = pending.then(async () => {
    try {
      const reply = await invoke("save_config", { config, launchAtLogin });
      info = reply.info;
      launchAtLogin = info.launch_at_login;
      say("Saved");
      showVoice();
    } catch (e) {
      say(message(e), true);
      throw e;
    }
  });
  const result = pending;
  pending = pending.catch(() => {});
  return result;
}

/** Save shortly after the last keystroke. */
function saveSoon() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => save().catch(() => {}), 450);
}

// ---- sections ----

const tabs = [...document.querySelectorAll('[role="tab"]')];
const perms = permissionRows($("perms"));

function select(name, focus = false) {
  const tab = tabs.find((t) => t.getAttribute("aria-controls") === name) || tabs[0];
  for (const t of tabs) {
    const on = t === tab;
    t.setAttribute("aria-selected", String(on));
    t.tabIndex = on ? 0 : -1;
    $(t.getAttribute("aria-controls")).hidden = !on;
  }
  if (focus) tab.focus();
  if (tab.getAttribute("aria-controls") === "permissions") perms.start();
  else perms.stop();
  if (tab.getAttribute("aria-controls") === "voice") showVoice();
}

for (const tab of tabs) {
  tab.addEventListener("click", () => select(tab.getAttribute("aria-controls")));
  tab.addEventListener("keydown", (e) => {
    const i = tabs.indexOf(tab);
    const next = { ArrowDown: i + 1, ArrowUp: i - 1, Home: 0, End: tabs.length - 1 }[e.key];
    if (next === undefined) return;
    e.preventDefault();
    select(tabs[(next + tabs.length) % tabs.length].getAttribute("aria-controls"), true);
  });
}

// ---- general ----

const hotkey = recorder($("hotkey"), {
  hint: $("hotkey-hint"),
  label: () => info.hotkey_label || "Set shortcut",
  pause: () => invoke("pause_shortcut").catch(() => {}),
  resume: () => invoke("resume_shortcut").catch(() => {}),
  onChange: async (shortcut) => {
    const before = config.hotkey;
    config.hotkey = shortcut;
    try {
      await save();
    } catch (e) {
      config.hotkey = before;
      say("");
      throw e;
    }
  },
});

function bindSwitch(id, read, write) {
  const input = $(id);
  input.checked = read();
  input.addEventListener("change", () => {
    write(input.checked);
    save().catch(() => (input.checked = read()));
  });
  return input;
}

bindSwitch("login", () => launchAtLogin, (v) => (launchAtLogin = v));
bindSwitch("auto-update", () => config.auto_update, (v) => (config.auto_update = v));
$("version").textContent = `OpenDive ${info.version}`;

function showUpdate(status) {
  const lines = {
    checking: "Checking for updates…",
    up_to_date: `OpenDive ${status.current} is the newest version.`,
    available: `Version ${status.version} is available.`,
    downloading: `Downloading version ${status.version}…`,
    ready: `Version ${status.version} is ready and installs once OpenDive is idle.`,
    installed: `Version ${status.version} is installed. It is used the next time OpenDive starts.`,
    failed: `Could not update: ${status.message}`,
  };
  const line = lines[status.state];
  $("update-line").textContent = line || "New versions install while OpenDive is idle.";
  $("update-line").classList.toggle("bad", status.state === "failed");
  const button = $("check-update");
  button.disabled = status.state === "checking" || status.state === "downloading";
  button.textContent = status.state === "available" ? "Install" : "Check now";
  button.dataset.action = status.state === "available" ? "install_update" : "check_update";
}

$("check-update").addEventListener("click", async () => {
  const action = $("check-update").dataset.action || "check_update";
  showUpdate({ state: "checking" });
  try {
    showUpdate(await invoke(action));
  } catch (e) {
    showUpdate({ state: "failed", message: message(e) });
  }
});
listen("update", showUpdate);
showUpdate(info.update);

// ---- model ----

const form = await modelForm($("model-form"), { config, save, onChange: showVoice });

// ---- speed ----

for (const group of document.querySelectorAll(".seg[data-setting]")) {
  const name = group.dataset.setting;
  const hint = $(`${name}-hint`);
  const show = () => (hint.textContent = HINTS[name][config[name]] || "");
  for (const input of group.querySelectorAll("input")) {
    input.checked = input.value === config[name];
    input.addEventListener("change", () => {
      config[name] = input.value;
      show();
      save().catch(() => {});
    });
  }
  show();
}

// ---- safety ----

const seconds = $("review-seconds");
function showReview() {
  seconds.disabled = !config.review;
}
bindSwitch("review", () => config.review, (v) => {
  config.review = v;
  showReview();
});
seconds.value = config.review_seconds;
seconds.addEventListener("change", () => {
  const n = Math.max(0, Math.min(30, Math.round(Number(seconds.value) || 0)));
  seconds.value = n;
  config.review_seconds = n;
  save().catch(() => {});
});
showReview();

// ---- voice ----

const voiceService = $("voice-service");
const voiceModel = $("voice-model");

async function buildVoiceServices() {
  const services = await invoke("list_services");
  voiceService.replaceChildren(new Option("Automatic", ""));
  for (const s of services) {
    if (s.voice_model) voiceService.add(new Option(s.label, s.name));
    else if (s.name === config.service && (s.local || s.needs_url)) voiceService.add(new Option("Same server as the model", s.name));
  }
  if (config.voice_service && ![...voiceService.options].some((o) => o.value === config.voice_service)) {
    voiceService.add(new Option(config.voice_service, config.voice_service));
  }
  voiceService.value = config.voice_service;
  const chosen = services.find((s) => s.name === config.voice_service);
  voiceModel.placeholder = (chosen && chosen.voice_model) || "Model id";
}

async function showVoice() {
  await buildVoiceServices();
  const line = $("voice-line");
  try {
    const v = await invoke("voice_state");
    line.textContent = !v.enabled ? "Voice input is off." : v.ready ? `Recordings go to ${v.service} (${v.model}).` : v.reason;
    line.classList.toggle("bad", v.enabled && !v.ready);
  } catch (e) {
    line.textContent = message(e);
  }
  voiceService.disabled = voiceModel.disabled = !config.voice_enabled;
}

bindSwitch("voice-enabled", () => config.voice_enabled, (v) => (config.voice_enabled = v));
bindSwitch("voice-speak", () => config.voice_speak, (v) => (config.voice_speak = v));
bindSwitch("voice-early", () => config.voice_early_start, (v) => (config.voice_early_start = v));

const talkHotkey = recorder($("talk-hotkey"), {
  hint: $("talk-hotkey-hint"),
  label: () => info.talk_hotkey_label || "Set shortcut",
  pause: () => invoke("pause_shortcut").catch(() => {}),
  resume: () => invoke("resume_shortcut").catch(() => {}),
  onChange: async (shortcut) => {
    const before = config.voice_talk_hotkey;
    config.voice_talk_hotkey = shortcut;
    try {
      await save();
    } catch (e) {
      config.voice_talk_hotkey = before;
      say("");
      throw e;
    }
  },
});
voiceService.addEventListener("change", () => {
  config.voice_service = voiceService.value;
  save().catch(() => {});
});
voiceModel.value = config.voice_model;
voiceModel.addEventListener("change", () => {
  config.voice_model = voiceModel.value.trim();
  save().catch(() => {});
});

// ---- instructions ----

const instructions = $("instructions-text");
const count = $("instructions-count");
const showCount = () => (count.textContent = `${instructions.value.length} / ${instructions.maxLength}`);
instructions.value = config.instructions;
instructions.addEventListener("input", () => {
  config.instructions = instructions.value;
  showCount();
  saveSoon();
});
instructions.addEventListener("change", () => save().catch(() => {}));
showCount();

// ---- wiring ----

listen("goto", (section) => select(section, true));
listen("config", (reply) => {
  // Another window saved (first-run setup, or the bar). Take its values for what is not being edited.
  info = reply.info;
  hotkey.refresh();
  talkHotkey.refresh();
});
document.addEventListener("visibilitychange", () => {
  if (document.hidden) perms.stop();
  else if (!$("permissions").hidden) perms.start();
});

select(window.__OPENDIVE_SECTION__ || (location.hash || "#general").slice(1));
await showVoice();
form.refresh();
ready();
