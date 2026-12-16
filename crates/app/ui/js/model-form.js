// The model form, shared by the settings window and first-run setup: provider, model, server
// address, API key and the Test button.
// The key field only ever sends a key to `set_key`; nothing ever reads one back. The page
// shows "Saved" or "Not set" and nothing else.

import { invoke, message } from "./api.js";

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

function row(id, label, hint, control, stack = false) {
  const hintNode = el("div", { class: "hint", id: `${id}-hint`, text: hint });
  const node = el(
    "div",
    { class: stack ? "row stack" : "row" },
    el("div", {}, el("label", { class: "label", for: id, text: label }), hintNode),
    el("div", { class: "control" }, control),
  );
  return { node, hint: hintNode };
}

/**
 * Build the form inside `root`. `config` is the settings object the page saves; `save()`
 * writes it (and resolves when written). `compact` leaves the model field out for services
 * that have a default (first-run setup); `onTest(ok)` hears how each test went.
 * Returns `{ refresh }` for when `config` was reloaded.
 */
export async function modelForm(root, { config, save, onChange = () => {}, onTest = () => {}, compact = false }) {
  const services = await invoke("list_services");
  const byName = new Map(services.map((s) => [s.name, s]));
  const current = () => byName.get(config.service) || services[0];

  const provider = el("select", { class: "field", id: "provider" });
  for (const s of services) provider.append(el("option", { value: s.name, text: s.label }));

  const model = el("input", { class: "field", id: "model-id", type: "text", autocomplete: "off", spellcheck: "false" });
  const address = el("input", { class: "field", id: "base-url", type: "url", autocomplete: "off", spellcheck: "false" });
  const key = el("input", { class: "field", id: "api-key", type: "password", autocomplete: "off", spellcheck: "false", placeholder: "Paste key" });
  const saveKey = el("button", { class: "btn", type: "button", text: "Save", disabled: true });
  const removeKey = el("button", { class: "btn quiet", type: "button", text: "Remove", hidden: true });
  const chip = el("span", { class: "chip", text: "Not set" });
  const test = el("button", { class: "btn", type: "button", text: "Test" });
  const REST = "Asks the model for one word and times the answer.";
  const result = el("div", { class: "result", role: "status", "aria-live": "polite", text: REST });

  const providerRow = row("provider", "Provider", "Any service with an API, or a model on this computer.", provider);
  const modelRow = row("model-id", "Model", "Leave empty for the provider's fast default.", model);
  const addressRow = row("base-url", "Server address", "Where the model answers.", address);
  const keyRow = row("api-key", "API key", "", el("div", { class: "key-line" }, key, saveKey, removeKey), true);
  keyRow.node.firstChild.firstChild.after(el("span", { text: " " }), chip);
  const testRow = el("div", { class: "row" }, el("div", {}, el("div", { class: "label", text: "Check the connection" }), result), el("div", { class: "control" }, test));

  root.replaceChildren(el("div", { class: "group" }, providerRow.node, modelRow.node, addressRow.node), el("div", { class: "group" }, keyRow.node, testRow));

  async function showKeyState() {
    const s = current();
    keyRow.node.hidden = !s.needs_key && !s.needs_url;
    if (s.local) {
      providerRow.hint.textContent = `${s.label.replace(/ \(.*\)$/, "")} runs on this computer and needs no key.`;
    } else {
      providerRow.hint.textContent = "Any service with an API, or a model on this computer.";
    }
    if (keyRow.node.hidden) return;
    try {
      const st = await invoke("key_state", { service: s.name });
      chip.textContent = st.saved ? "Saved" : "Not set";
      chip.classList.toggle("on", st.saved);
      removeKey.hidden = !st.saved || st.from_env;
      keyRow.hint.textContent = st.from_env
        ? `Found in your environment (${s.key_env}).`
        : s.needs_key
          ? "Kept in a file only you can read. It is never shown again and never put in the settings file."
          : "Only if your server asks for one.";
    } catch (e) {
      keyRow.hint.textContent = message(e);
    }
  }

  function refresh() {
    const s = current();
    provider.value = s.name;
    model.value = config.model;
    model.placeholder = s.model || (s.local ? "The model the server has loaded" : "Model id");
    modelRow.hint.textContent = s.model
      ? "Leave empty for the provider's fast default."
      : s.name === "azure"
        ? "The name of your deployment."
        : "Leave empty to use the model the server offers.";
    address.value = config.base_url;
    address.placeholder = s.base_url || "https://example.com/v1";
    addressRow.node.hidden = compact ? !s.needs_url : !(s.local || s.needs_url || config.base_url);
    modelRow.node.hidden = compact && Boolean(s.model);
    key.value = "";
    saveKey.disabled = true;
    result.textContent = REST;
    result.className = "result";
    showKeyState();
  }

  provider.addEventListener("change", async () => {
    config.service = provider.value;
    config.model = "";
    config.base_url = "";
    refresh();
    onTest(false);
    await save().catch(() => {});
    onChange();
  });

  for (const [input, name] of [[model, "model"], [address, "base_url"]]) {
    input.addEventListener("change", async () => {
      config[name] = input.value.trim();
      await save().catch(() => {});
      onChange();
    });
  }

  key.addEventListener("input", () => {
    saveKey.disabled = key.value.trim() === "";
  });

  async function storeKey() {
    if (key.value.trim() === "") return;
    try {
      await invoke("set_key", { service: config.service, key: key.value });
      key.value = "";
      saveKey.disabled = true;
      await showKeyState();
      onChange();
    } catch (e) {
      keyRow.hint.textContent = message(e);
    }
  }

  saveKey.addEventListener("click", storeKey);
  key.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      storeKey();
    }
  });

  removeKey.addEventListener("click", async () => {
    try {
      await invoke("remove_key", { service: config.service });
      await showKeyState();
      onChange();
    } catch (e) {
      keyRow.hint.textContent = message(e);
    }
  });

  test.addEventListener("click", async () => {
    test.disabled = true;
    result.className = "result";
    result.textContent = "Asking the model for one word…";
    try {
      // Anything still being typed is saved first, so the test uses what the page shows.
      config.model = model.value.trim();
      config.base_url = address.value.trim();
      await save();
      const r = await invoke("test_model");
      if (r.ok) {
        result.className = "result good";
        result.textContent = `${r.id} answered. First words after ${r.first_text_ms} ms.`;
        onTest(true);
      } else {
        onTest(false);
        result.className = "result bad";
        result.textContent = r.error || "The model did not answer.";
      }
    } catch (e) {
      result.className = "result bad";
      result.textContent = message(e);
      onTest(false);
    }
    test.disabled = false;
  });

  refresh();
  return { refresh };
}
