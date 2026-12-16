// The bridge to the Rust side: commands and events, through Tauri's global API.
// Outside the app (a page opened in a plain browser) every command fails with one sentence,
// so the pages still draw.

const tauri = window.__TAURI__;

/** True inside the OpenDive app, false in a plain browser. */
export const inApp = Boolean(tauri && tauri.core);

/** Call a command. Rejects with a plain sentence, or with `{code, message, section, action}` for start_task. */
export function invoke(command, args, options) {
  if (!inApp) return Promise.reject("This page only works inside OpenDive.");
  return tauri.core.invoke(command, args, options);
}

/** Listen for an event from the Rust side. The handler gets the payload. */
export function listen(event, handler) {
  if (!inApp) return Promise.resolve(() => {});
  return tauri.event.listen(event, (e) => handler(e.payload));
}

/** The words of an error, whatever shape it arrived in. */
export function message(error) {
  if (typeof error === "string") return error;
  if (error && typeof error.message === "string") return error.message;
  return "Something went wrong.";
}

/**
 * Tell the window it can be shown: the page is built. The window is still hidden at this
 * point and a hidden page gets no animation frames, so this must not wait for one. The
 * `loading` class on <html> keeps controls from animating into their first state; it comes
 * off with the first frames the visible window draws.
 */
export function ready() {
  setTimeout(() => invoke("page_ready").catch(() => {}), 0);
  requestAnimationFrame(() => requestAnimationFrame(() => document.documentElement.classList.remove("loading")));
}
