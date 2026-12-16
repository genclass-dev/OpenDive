// First-run setup: permissions, model, shortcut, then the bar. Shown when there is no
// settings file yet. Each step shows the live state of what it sets up; nothing here blocks
// going on, because every part can be finished later in Settings.

import { invoke, listen, message, ready } from "./api.js";
import { modelForm } from "./model-form.js";
import { permissionRows } from "./perms.js";
import { recorder } from "./shortcut.js";

const $ = (id) => document.getElementById(id);
const STEPS = ["permissions", "model", "shortcut"];
const state = $("state");
const back = $("back");
const next = $("next");
const dots = [...$("steps").children];

let { config, info } = await invoke("get_config");
let step = 0;
let modelOk = false;

function save() {
  return invoke("save_config", { config }).then((reply) => {
    info = reply.info;
  });
}

const perms = permissionRows($("perms"), { onChange: showState });
const form = await modelForm($("model-form"), {
  config,
  save,
  compact: true,
  onChange: showState,
  onTest: (ok) => {
    modelOk = ok;
    showState();
  },
});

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
      throw e;
    }
  },
});

/** The one line in the footer: what is still open on this step. */
async function showState() {
  let text = "";
  const name = STEPS[step];
  if (name === "permissions") {
    const p = perms.state();
    if (p && !p.needed) text = "";
    else if (p && p.error) text = p.error;
    else if (p && !p.accessibility) text = "Accessibility is needed before a task can start.";
    else if (p) text = "Ready.";
  } else if (name === "model") {
    try {
      const services = await invoke("list_services");
      const s = services.find((row) => row.name === config.service);
      const key = s && s.needs_key ? await invoke("key_state", { service: s.name }) : { saved: true };
      text = !key.saved ? "Paste a key, or choose a model on this computer." : modelOk ? "The model answers." : "Press Test to check it answers.";
    } catch (e) {
      text = message(e);
    }
  } else if (info.hotkey_error) {
    text = info.hotkey_error;
  }
  if (name === STEPS[step]) state.textContent = text;
}

function show(index, focus = true) {
  step = Math.max(0, Math.min(STEPS.length - 1, index));
  STEPS.forEach((name, i) => {
    $(`step-${name}`).hidden = i !== step;
    dots[i].className = i < step ? "done" : i === step ? "current" : "";
    if (i === step) dots[i].setAttribute("aria-current", "step");
    else dots[i].removeAttribute("aria-current");
  });
  back.hidden = step === 0;
  next.textContent = step === STEPS.length - 1 ? "Try it" : "Continue";
  if (STEPS[step] === "permissions") perms.start();
  else perms.stop();
  if (STEPS[step] === "shortcut") hotkey.refresh();
  state.textContent = "";
  showState();
  if (focus) $(`h-${STEPS[step]}`).focus({ preventScroll: true });
}

back.addEventListener("click", () => show(step - 1));

next.addEventListener("click", async () => {
  if (step < STEPS.length - 1) {
    show(step + 1);
    return;
  }
  next.disabled = true;
  try {
    // Writing the settings file is what ends first-run setup.
    await save();
    await invoke("show_bar");
  } catch (e) {
    state.textContent = message(e);
    next.disabled = false;
  }
});

listen("config", (reply) => {
  info = reply.info;
});

form.refresh();
show(0, false);
ready();
