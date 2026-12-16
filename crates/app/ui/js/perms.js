// The permission rows, shared by the settings window and first-run setup. The status is read
// from the system every second and a half while the rows are on screen.

import { invoke } from "./api.js";

const ROWS = [
  { kind: "accessibility", name: "Accessibility", why: "Lets OpenDive read and work the controls of your apps. Required." },
  { kind: "screen_capture", name: "Screen Recording", why: "Lets OpenDive notice when the screen changes and take screenshots." },
  { kind: "microphone", name: "Microphone", why: "Only for voice input, while you hold or click the microphone button." },
];

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attrs)) {
    if (name === "class") node.className = value;
    else if (name === "text") node.textContent = value;
    else if (value === true) node.setAttribute(name, "");
    else if (value !== false && value != null) node.setAttribute(name, value);
  }
  node.append(...children);
  return node;
}

/**
 * Build the rows inside `root` and keep them current. Returns `{ start, stop, state }`:
 * `start`/`stop` switch the polling on and off, `state()` is the last status read.
 */
export function permissionRows(root, { onChange = () => {} } = {}) {
  let timer = 0;
  let last = null;
  const rows = new Map();

  function build(state) {
    if (!state.needed) {
      const mic = el("button", { class: "btn", type: "button", text: "Microphone settings" });
      mic.addEventListener("click", () => invoke("open_permission_settings", { kind: "microphone" }).catch(() => {}));
      root.replaceChildren(
        el(
          "div",
          { class: "group" },
          el("div", { class: "row stack" }, el("div", {}, el("div", { class: "label", text: "Nothing to allow" }), el("div", { class: "hint", text: "On Windows OpenDive needs no permissions." }))),
          el(
            "div",
            { class: "row" },
            el("div", {}, el("div", { class: "label", text: "Microphone" }), el("div", { class: "hint", text: "If voice input hears nothing, check that Windows lets desktop apps use the microphone." })),
            el("div", { class: "control" }, mic),
          ),
        ),
      );
      return;
    }
    const group = el("div", { class: "group" });
    for (const r of ROWS) {
      const chip = el("span", { class: "chip", text: "Off" });
      const button = el("button", { class: "btn", type: "button", text: "Allow" });
      let asked = false;
      button.addEventListener("click", async () => {
        // The first press shows the system's own prompt. After that the switch lives in
        // System Settings, so the button takes you there.
        await invoke(asked ? "open_permission_settings" : "request_permission", { kind: r.kind }).catch(() => {});
        asked = true;
        button.textContent = "Open System Settings";
        poll();
      });
      rows.set(r.kind, { chip, button });
      group.append(
        el(
          "div",
          { class: "row perm" },
          el("div", {}, el("div", { class: "label", text: r.name }), el("div", { class: "hint", text: r.why })),
          el("div", { class: "control" }, button, chip),
        ),
      );
    }
    const restart = el("button", { class: "btn quiet", type: "button", text: "Restart OpenDive" });
    restart.addEventListener("click", () => invoke("restart").catch(() => {}));
    const note = el("p", { class: "note" }, el("span", { text: "Screen Recording takes effect after a restart. " }), restart);
    root.replaceChildren(group, note);
    if (state.error) root.append(el("p", { class: "note bad", text: state.error }));
  }

  function show(state) {
    if (!last || last.needed !== state.needed) build(state);
    for (const [kind, { chip, button }] of rows) {
      const on = Boolean(state[kind]);
      chip.textContent = on ? "On" : "Off";
      chip.classList.toggle("on", on);
      button.hidden = on;
    }
    const changed = !last || ROWS.some((r) => last[r.kind] !== state[r.kind]);
    last = state;
    if (changed) onChange(state);
  }

  async function poll() {
    try {
      show(await invoke("permissions"));
    } catch {
      /* the next poll tries again */
    }
  }

  return {
    start() {
      poll();
      clearInterval(timer);
      timer = setInterval(poll, 1500);
    },
    stop() {
      clearInterval(timer);
      timer = 0;
    },
    state: () => last,
  };
}
