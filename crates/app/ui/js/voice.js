// Voice input: record in the page, hand the bytes to the `transcribe` command.
// The recording never leaves the page except through that command; the microphone is released
// as soon as a recording ends.

import { invoke, message } from "./api.js";

/** The longest recording, in milliseconds. */
const MAX_MS = 60_000;

function pickType() {
  if (typeof MediaRecorder === "undefined") return null;
  for (const type of ["audio/webm;codecs=opus", "audio/webm", "audio/mp4", "audio/ogg;codecs=opus"]) {
    if (MediaRecorder.isTypeSupported(type)) return type;
  }
  return "";
}

/**
 * A recorder. `onState` is told "idle", "listening" or "transcribing"; `start` resolves when
 * listening began; `stop` resolves with the text heard (empty when nothing was said).
 */
export function createRecorder(onState) {
  let recorder = null;
  let stream = null;
  let chunks = [];
  let timer = 0;
  let finished = null;

  function release() {
    if (stream) for (const track of stream.getTracks()) track.stop();
    stream = null;
    recorder = null;
    clearTimeout(timer);
  }

  async function start() {
    if (recorder) return;
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia || typeof MediaRecorder === "undefined") {
      throw new Error("This computer's web view cannot record audio.");
    }
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch (e) {
      throw new Error(
        e && e.name === "NotFoundError" ? "No microphone was found." : "OpenDive may not use the microphone. Allow it in Settings.",
      );
    }
    const type = pickType();
    recorder = new MediaRecorder(stream, type ? { mimeType: type } : undefined);
    chunks = [];
    finished = new Promise((resolve) => {
      recorder.addEventListener("dataavailable", (e) => {
        if (e.data && e.data.size > 0) chunks.push(e.data);
      });
      recorder.addEventListener("stop", () => resolve(new Blob(chunks, { type: recorder ? recorder.mimeType : type || "audio/webm" })), {
        once: true,
      });
    });
    recorder.start();
    timer = setTimeout(() => recorder && recorder.state === "recording" && recorder.stop(), MAX_MS);
    onState("listening");
  }

  async function stop() {
    if (!recorder) return "";
    const done = finished;
    if (recorder.state !== "inactive") recorder.stop();
    const blob = await done;
    release();
    if (!blob || blob.size < 800) {
      onState("idle");
      return "";
    }
    onState("transcribing");
    try {
      const bytes = new Uint8Array(await blob.arrayBuffer());
      const text = await invoke("transcribe", bytes, { headers: { "x-audio-type": blob.type || "audio/webm" } });
      return (text || "").trim();
    } catch (e) {
      throw new Error(message(e));
    } finally {
      onState("idle");
    }
  }

  function cancel() {
    if (recorder && recorder.state !== "inactive") recorder.stop();
    release();
    onState("idle");
  }

  return { start, stop, cancel, get active() { return Boolean(recorder); } };
}
