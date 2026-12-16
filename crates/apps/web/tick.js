// A timer that runs in a worker. Browsers slow the timers of a page that is in a background
// tab or behind another window, but not the timers of its workers. The page asks this worker
// for ticks and gets a message for each one, so mini app loops keep their pace while the
// person works in another window.
//
// Invariants:
// - No network and no state beyond the table of running timers.
// - One message in ({ op, id, ms }), one message out per tick (the id).

const timers = new Map();

function clear(id) {
  const t = timers.get(id);
  if (!t) return;
  if (t.repeat) clearInterval(t.handle);
  else clearTimeout(t.handle);
  timers.delete(id);
}

self.onmessage = (event) => {
  const { op, id, ms } = event.data || {};
  if (op === "every") {
    clear(id);
    timers.set(id, { repeat: true, handle: setInterval(() => self.postMessage(id), ms) });
  } else if (op === "after") {
    clear(id);
    const handle = setTimeout(() => {
      timers.delete(id);
      self.postMessage(id);
    }, ms);
    timers.set(id, { repeat: false, handle });
  } else if (op === "clear") {
    clear(id);
  }
};
