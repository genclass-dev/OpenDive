// The od object that mini apps are written against, and the code that runs the shell page.
//
// A mini app is one module: export default async function (od) { ... }. The shell page loads
// this file, this file loads the app, and the person presses Start once.
//
// Invariants:
// - Nothing here talks to another origin. MediaPipe and its models load from /od/vendor/ only.
// - A model is loaded when a mini app first asks for it, never before.
// - The geometry (looking away, looking down, fingers up) is pure: functions of landmarks and
//   blendshapes with no browser state, exported so they can be tested without a browser.
// - Every sound, state change and error is posted to the host (/od/api/log, /od/api/state),
//   so a host can see what a mini app did without hearing it.
// - After Stop, nothing from the stopped run acts again.
// - Importing this file outside the shell page has no side effects.

// ------------------------------------------------------------------------------------------
// Limits. Each number says where it comes from. "Measured" means measured with MediaPipe
// tasks-vision 1.4.0 on MediaPipe's own public sample photos, in headless Chromium 159.
// "Chosen" means picked by reasoning and not checked against a moving person.

/** Detections a second when a mini app does not ask for more. It is a guard, not a video effect. */
export const DEFAULT_FPS = 4;
/** The most detections a second a mini app can ask for. */
export const MAX_FPS = 30;

/**
 * When a face counts as away or down. Angles are degrees from the resting pose (the pose in
 * the first second after Start, when the person is looking at the page they just clicked).
 *
 * Measured: a still face moves by at most 0.5 degrees between detections, so no smoothing is
 * needed. A face looking at the camera reads yaw 1.8, pitch 0.6. A head turned a quarter of
 * the way to the side (a three-quarter portrait) reads yaw 14.8. A lowered chin reads pitch
 * -17.2. A flat photo of a face tilted by up to 40 degrees still reads under 3 degrees, so a
 * photo cannot stand in for a turned head and the limits below could not be swept.
 * Chosen: 25 degrees of yaw is past the edge of a wide screen at arm's length. 15 degrees of
 * pitch is about half the drop from a screen to a phone on the desk (people move the eyes
 * for the rest). 30 degrees up is looking over the screen.
 * The eye numbers are MediaPipe blendshape scores, 0 to 1. Measured: eyes on the camera read
 * 0.01 to 0.2 to the side and 0.05 to 0.3 down. Eyes turned aside in the samples read 0.39
 * to 0.68. Chosen: 0.55 to the side, and 0.4 above the resting score for down.
 */
export const FACE_LIMITS = Object.freeze({
  yaw: 25,
  down: 15,
  up: 30,
  eyesSide: 0.55,
  eyesDown: 0.4,
});

/** The resting pose is clamped to this, so a start while looking far away cannot hide it. */
export const REST_LIMITS = Object.freeze({ yaw: 35, pitch: 25, eyesDown: 0.5 });
/** How many detections with a face make the resting pose. */
export const REST_SAMPLES = 5;

/**
 * A finger is up when it is straight in the picture: the angle at its middle joint, between
 * the knuckle and the fingertip, is above this many degrees. Measured on ten sample hand
 * photos (19 hands): raised fingers read 113 to 180, curled fingers 4 to 67, and the bent
 * index finger of an "okay" sign 94 to 100. The angle is taken in the picture, not in
 * MediaPipe's 3D world points: the world points read a plainly straight finger as 102.
 */
export const FINGER_STRAIGHT = 110;
/**
 * The thumb is up when it is straight (the angle at its knuckle, between its base and its
 * tip) and its tip is away from the palm (farther from the base of the little finger than
 * THUMB_AWAY palm widths). Measured: a raised thumb reads 156 to 179 degrees and 1.82 to
 * 2.72 palm widths. A thumb folded over a fist or across the palm reads 87 to 107 degrees
 * and 0.47 to 0.82 palm widths.
 */
export const THUMB_STRAIGHT = 130;
export const THUMB_AWAY = 1.3;
/**
 * A pinch is thumb tip and index tip closer than this many palm lengths in the picture, with
 * the index finger not curled into the palm. Measured: an "okay" sign reads 0.18 (index
 * angle 94 to 100), open hands 0.47 to 1.12. A fist also reads 0.19, but its index angle is 5.
 */
export const PINCH_NEAR = 0.3;
export const PINCH_INDEX_OPEN = 50;

/** Blendshape scores (0 to 1) above which the SDK says closed, open, smiling. */
export const EXPRESSION_LIMITS = Object.freeze({ eyesClosed: 0.5, mouthOpen: 0.3, smiling: 0.5 });

/** Model files, by helper. Each name is a key of "models" in vendor.json. */
export const MODELS = Object.freeze({
  face: "face_landmarker.task",
  hands: "hand_landmarker.task",
  gesture: "gesture_recognizer.task",
  objects: "efficientdet_lite0.tflite",
  pose: "pose_landmarker_lite.task",
});

/** What a mini app may list in its needs. */
export const NEEDS = Object.freeze(["camera", "microphone", "sound", "notify", "computer"]);

/** Short names a mini app may use for object labels. The model's labels are the COCO names. */
export const LABEL_ALIASES = Object.freeze({ phone: "cell phone", mobile: "cell phone", television: "tv", sofa: "couch" });

/** The 33 body points of the pose model, in order. */
export const POSE_PARTS = Object.freeze([
  "nose", "left_eye_inner", "left_eye", "left_eye_outer", "right_eye_inner", "right_eye",
  "right_eye_outer", "left_ear", "right_ear", "mouth_left", "mouth_right", "left_shoulder",
  "right_shoulder", "left_elbow", "right_elbow", "left_wrist", "right_wrist", "left_pinky",
  "right_pinky", "left_index", "right_index", "left_thumb", "right_thumb", "left_hip",
  "right_hip", "left_knee", "right_knee", "left_ankle", "right_ankle", "left_heel",
  "right_heel", "left_foot_index", "right_foot_index",
]);

// ------------------------------------------------------------------------------------------
// Geometry. Pure functions.

const DEG = 180 / Math.PI;
const round1 = (n) => Math.round(n * 10) / 10;
const clamp = (n, lo, hi) => Math.min(hi, Math.max(lo, n));

/**
 * Head angles from MediaPipe's facial transformation matrix (16 numbers, column by column).
 * The third column is the direction the face points, in a space where x is the right of the
 * picture, y is up and z comes toward the camera.
 * yaw: positive when the head turns to the right of the picture (the person's own left).
 * pitch: positive when the head tilts up, negative when it tilts down.
 * roll: positive when the top of the head leans to the right of the picture.
 */
export function headAngles(m) {
  if (!m || m.length < 12) return { yaw: 0, pitch: 0, roll: 0 };
  const fx = m[8], fy = m[9], fz = m[10];
  const ux = m[4], uy = m[5];
  const flat = Math.hypot(fx, fz) || 1e-9;
  return {
    yaw: Math.atan2(fx, fz) * DEG,
    pitch: Math.atan2(fy, flat) * DEG,
    roll: Math.atan2(ux, uy) * DEG,
  };
}

/** Turns MediaPipe's list of blendshape categories into { name: score }. */
export function blendshapeMap(categories) {
  const out = {};
  for (const c of categories || []) if (c.categoryName) out[c.categoryName] = c.score;
  return out;
}

/**
 * Where the eyes point, from blendshapes. side: -1 to 1, positive toward the right of the
 * picture (the person's own left). down: 0 to 1. Left and right in the names are the person's.
 */
export function eyeGaze(shapes) {
  const s = (k) => shapes[k] || 0;
  const toLeft = (s("eyeLookOutLeft") + s("eyeLookInRight")) / 2;
  const toRight = (s("eyeLookInLeft") + s("eyeLookOutRight")) / 2;
  return {
    side: toLeft - toRight,
    down: (s("eyeLookDownLeft") + s("eyeLookDownRight")) / 2,
    closed: (s("eyeBlinkLeft") + s("eyeBlinkRight")) / 2,
  };
}

/** The resting pose that means "no correction". */
export const NO_REST = Object.freeze({ yaw: 0, pitch: 0, eyesDown: 0 });

function median(list) {
  const s = [...list].sort((a, b) => a - b);
  const mid = s.length >> 1;
  return s.length % 2 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
}

/**
 * The resting pose from the first samples ({ yaw, pitch, eyesDown } each, uncorrected).
 * The median, so one odd frame does not shift it, clamped to REST_LIMITS.
 */
export function restFrom(samples) {
  if (!samples || samples.length === 0) return NO_REST;
  const mid = (k) => median(samples.map((s) => s[k]));
  return {
    yaw: clamp(mid("yaw"), -REST_LIMITS.yaw, REST_LIMITS.yaw),
    pitch: clamp(mid("pitch"), -REST_LIMITS.pitch, REST_LIMITS.pitch),
    eyesDown: clamp(mid("eyesDown"), 0, REST_LIMITS.eyesDown),
  };
}

/** The state when no face is in view. No face counts as away. */
export function noFace() {
  return {
    present: false, away: true, down: false, yaw: 0, pitch: 0, roll: 0,
    eyesClosed: false, mouthOpen: false, smiling: false, blendshapes: {}, landmarks: [],
  };
}

/**
 * The face state a mini app sees, from one FaceLandmarker result.
 * rest is the resting pose to measure from. limits can override FACE_LIMITS.
 */
export function faceState(result, rest = NO_REST, limits = FACE_LIMITS) {
  const landmarks = result && result.faceLandmarks && result.faceLandmarks[0];
  if (!landmarks || landmarks.length === 0) return noFace();
  const shapes = blendshapeMap(result.faceBlendshapes && result.faceBlendshapes[0] && result.faceBlendshapes[0].categories);
  const matrix = result.facialTransformationMatrixes && result.facialTransformationMatrixes[0];
  const head = headAngles(matrix && matrix.data);
  const gaze = eyeGaze(shapes);
  const yaw = head.yaw - rest.yaw;
  const pitch = head.pitch - rest.pitch;
  const eyesClosed = gaze.closed > EXPRESSION_LIMITS.eyesClosed;
  // Lowered lids read as eyes looking down, so closed eyes say nothing about where they point.
  const eyesDown = !eyesClosed && gaze.down - rest.eyesDown > limits.eyesDown;
  const eyesAside = !eyesClosed && Math.abs(gaze.side) > limits.eyesSide;
  return {
    present: true,
    away: Math.abs(yaw) > limits.yaw || pitch > limits.up || eyesAside,
    down: pitch < -limits.down || eyesDown,
    yaw: round1(yaw),
    pitch: round1(pitch),
    roll: round1(head.roll),
    eyesClosed,
    mouthOpen: (shapes.jawOpen || 0) > EXPRESSION_LIMITS.mouthOpen,
    smiling: ((shapes.mouthSmileLeft || 0) + (shapes.mouthSmileRight || 0)) / 2 > EXPRESSION_LIMITS.smiling,
    blendshapes: shapes,
    landmarks,
  };
}

/** The uncorrected numbers the resting pose is built from. */
export function restSample(result) {
  const s = faceState(result, NO_REST);
  if (!s.present) return null;
  return { yaw: s.yaw, pitch: s.pitch, eyesDown: eyeGaze(s.blendshapes).down };
}

function dist(a, b) {
  return Math.hypot(a.x - b.x, a.y - b.y, (a.z || 0) - (b.z || 0));
}

/**
 * Picture landmarks run 0 to 1 across the width and 0 to 1 down the height, so a wide
 * picture squeezes them sideways. This puts them back in square units and drops the depth.
 */
function flat(points, aspect) {
  return points.map((p) => ({ x: p.x * aspect, y: p.y, z: 0 }));
}

/** The angle at b, in degrees, between the lines to a and to c. 180 is a straight line. */
export function jointAngle(a, b, c) {
  const v1 = { x: a.x - b.x, y: a.y - b.y, z: (a.z || 0) - (b.z || 0) };
  const v2 = { x: c.x - b.x, y: c.y - b.y, z: (c.z || 0) - (b.z || 0) };
  const n = Math.hypot(v1.x, v1.y, v1.z) * Math.hypot(v2.x, v2.y, v2.z);
  if (!n) return 180;
  return Math.acos(clamp((v1.x * v2.x + v1.y * v2.y + v1.z * v2.z) / n, -1, 1)) * DEG;
}

// MediaPipe hand points: 0 wrist, then four per finger from the base to the tip.
const FINGER_POINTS = { index: [5, 6, 8], middle: [9, 10, 12], ring: [13, 14, 16], pinky: [17, 18, 20] };

/**
 * Which fingers are up, from the 21 picture landmarks of one hand. aspect is the width of
 * the picture divided by its height. Works whichever way the hand points, because it looks
 * at how straight each finger is, not at where the tip is. It needs the hand to face the
 * camera, palm or back: a finger pointing straight at the camera has no shape to read.
 */
export function fingersUp(landmarks, aspect = 1) {
  const up = { thumb: false, index: false, middle: false, ring: false, pinky: false };
  if (!landmarks || landmarks.length < 21) return up;
  const p = flat(landmarks, aspect);
  for (const [name, [knuckle, middle, tip]] of Object.entries(FINGER_POINTS)) {
    up[name] = jointAngle(p[knuckle], p[middle], p[tip]) > FINGER_STRAIGHT;
  }
  const palm = dist(p[5], p[17]) || 1e-9;
  const straight = jointAngle(p[1], p[2], p[4]) > THUMB_STRAIGHT;
  up.thumb = straight && dist(p[4], p[17]) / palm > THUMB_AWAY;
  return up;
}

/** How many of the five fingers are up. */
export function countFingers(up) {
  return ["thumb", "index", "middle", "ring", "pinky"].reduce((n, k) => n + (up[k] ? 1 : 0), 0);
}

/** True when thumb tip and index tip touch or nearly touch, as in a pinch or an "okay" sign. */
export function isPinch(landmarks, aspect = 1) {
  if (!landmarks || landmarks.length < 21) return false;
  const p = flat(landmarks, aspect);
  const palm = dist(p[0], p[9]) || 1e-9;
  const near = dist(p[4], p[8]) / palm < PINCH_NEAR;
  return near && jointAngle(p[5], p[6], p[8]) > PINCH_INDEX_OPEN;
}

/**
 * The person's own "left" or "right" hand. In a camera picture (not mirrored) MediaPipe's
 * label is already the person's own hand. Measured: left_hands.jpg reads "Left" twice,
 * right_hands.jpg reads "Right" twice.
 */
export function handSide(category) {
  const name = (category && category.categoryName) || "";
  if (name === "Left") return "left";
  if (name === "Right") return "right";
  return "";
}

/**
 * The hands state a mini app sees, from one HandLandmarker or GestureRecognizer result.
 * aspect is the width of the picture divided by its height.
 */
export function handsState(result, aspect = 1) {
  const all = (result && result.landmarks) || [];
  const sides = (result && (result.handedness || result.handednesses)) || [];
  const hands = all.map((landmarks, i) => {
    const up = fingersUp(landmarks, aspect);
    return {
      side: handSide(sides[i] && sides[i][0]),
      fingers: countFingers(up),
      up,
      pinch: isPinch(landmarks, aspect),
      landmarks,
    };
  });
  return { count: hands.length, fingers: hands.reduce((n, h) => n + h.fingers, 0), hands };
}

const plainName = (s) => String(s || "").toLowerCase().replace(/[^a-z0-9]/g, "");

/** The gesture state a mini app sees, from one GestureRecognizer result. */
export function gestureState(result, aspect = 1) {
  const base = handsState(result, aspect);
  const gestures = (result && result.gestures) || [];
  const hands = base.hands.map((h, i) => {
    const top = gestures[i] && gestures[i][0];
    const name = top && top.categoryName !== "None" ? top.categoryName : "";
    return { side: h.side, name, score: name ? round2(top.score) : 0, fingers: h.fingers, landmarks: h.landmarks };
  });
  const best = hands.filter((h) => h.name).sort((a, b) => b.score - a.score)[0];
  return {
    name: best ? best.name : "",
    score: best ? best.score : 0,
    hands,
    /** True when any hand shows this gesture. "thumb up" and "Thumb_Up" both work. */
    is: (name) => hands.some((h) => h.name && plainName(h.name) === plainName(name)),
  };
}

const round2 = (n) => Math.round(n * 100) / 100;

/** The label the object model uses for a name a mini app gave. */
export function labelFor(name) {
  const key = String(name || "").toLowerCase().trim();
  return LABEL_ALIASES[key] || key;
}

/**
 * The objects state a mini app sees, from one ObjectDetector result.
 * Boxes are fractions of the picture: x and y are the top left corner.
 */
export function objectsState(result, width, height) {
  const w = width || 1, h = height || 1;
  const items = ((result && result.detections) || [])
    .map((d) => {
      const top = d.categories && d.categories[0];
      const b = d.boundingBox || { originX: 0, originY: 0, width: 0, height: 0 };
      return {
        label: (top && top.categoryName) || "",
        score: round2((top && top.score) || 0),
        box: { x: b.originX / w, y: b.originY / h, width: b.width / w, height: b.height / h },
      };
    })
    .filter((it) => it.label);
  return {
    items,
    /** True when something with this label is in view with at least this score. */
    has: (label, minScore = 0) => {
      const want = labelFor(label);
      return items.some((it) => it.label === want && it.score >= minScore);
    },
  };
}

/** The pose state a mini app sees, from one PoseLandmarker result. */
export function poseState(result) {
  const landmarks = (result && result.landmarks && result.landmarks[0]) || [];
  const world = (result && result.worldLandmarks && result.worldLandmarks[0]) || [];
  const parts = {};
  landmarks.forEach((p, i) => {
    if (POSE_PARTS[i]) parts[POSE_PARTS[i]] = p;
  });
  return { present: landmarks.length > 0, parts, landmarks, world };
}

/** How loud a block of audio samples (-1 to 1) is: the root mean square, 0 to 1. */
export function soundLevel(samples) {
  if (!samples || samples.length === 0) return 0;
  let sum = 0;
  for (let i = 0; i < samples.length; i++) sum += samples[i] * samples[i];
  return Math.sqrt(sum / samples.length);
}

// ------------------------------------------------------------------------------------------
// Small pure helpers.

/**
 * The rule behind od.when. check(now) is called on every tick with the time in milliseconds.
 * onStart runs when test() has held for opts.for. While it keeps holding, onStart runs again
 * every opts.repeat (when given). opts.gap is the least time between two onStart calls, also
 * across separate episodes. onEnd runs when test() stops holding after an onStart.
 */
export function makeWhen(test, opts, onStart, onEnd) {
  const hold = Math.max(0, Number(opts && opts.for) || 0);
  const repeat = Math.max(0, Number(opts && opts.repeat) || 0);
  const gap = Math.max(0, Number(opts && opts.gap) || 0);
  let since = null;
  let active = false;
  let lastFire = -Infinity;
  return {
    get active() {
      return active;
    },
    check(now) {
      if (!test()) {
        since = null;
        if (active) {
          active = false;
          if (onEnd) onEnd();
        }
        return;
      }
      if (since === null) since = now;
      if (!active) {
        if (now - since >= hold && now - lastFire >= gap) {
          active = true;
          lastFire = now;
          if (onStart) onStart();
        }
      } else if (repeat > 0 && now - lastFire >= Math.max(repeat, gap)) {
        lastFire = now;
        if (onStart) onStart();
      }
    },
  };
}

/** A token bucket: at most `rate` a second, with a burst of `burst`. take(now) says yes or no. */
export function makeBucket(rate, burst) {
  let tokens = burst;
  let last = null;
  return {
    take(now) {
      if (last !== null) tokens = Math.min(burst, tokens + ((now - last) / 1000) * rate);
      last = now;
      if (tokens < 1) return false;
      tokens -= 1;
      return true;
    },
  };
}

/** Reads the three header comment lines of a mini app. */
export function readHeader(source) {
  const out = { name: "", about: "", needs: [] };
  for (const line of String(source || "").split("\n").slice(0, 12)) {
    const m = /^\/\/\s*(name|about|needs):\s*(.*)$/.exec(line.trim());
    if (!m) continue;
    if (m[1] === "needs") out.needs = m[2].split(/[\s,]+/).filter(Boolean);
    else out[m[1]] = m[2].trim();
  }
  return out;
}

/** One line a person or a model can act on, with the line of app.js when the stack has it. */
export function describeError(err) {
  if (err === null || err === undefined) return "unknown error";
  if (typeof err === "string") return err;
  const name = err.name && err.name !== "Error" ? err.name + ": " : "";
  const text = name + (err.message || String(err));
  const at = /\/app\.js:(\d+):(\d+)/.exec(String(err.stack || ""));
  return at ? text + " (app.js line " + at[1] + ", column " + at[2] + ")" : text;
}

/** Text for the log from whatever a mini app passed to od.log. */
export function logText(args) {
  return args
    .map((a) => {
      if (typeof a === "string") return a;
      if (a instanceof Error) return describeError(a);
      try {
        return JSON.stringify(a);
      } catch {
        return String(a);
      }
    })
    .join(" ")
    .slice(0, 500);
}

// ------------------------------------------------------------------------------------------
// The browser side. Nothing below runs at import time.

const VISION_BASE = "/od/vendor/tasks-vision";
const now = () => performance.now();

/** Where a model file is served from. */
export function modelUrl(name) {
  return "/od/vendor/models/" + name;
}

/** Posts to the host, one at a time so the host sees things in the order they happened. */
function makeHost(name, key) {
  let queue = Promise.resolve();
  const headers = { "Content-Type": "application/json", "X-OpenDive-Key": key };
  const bucket = makeBucket(10, 30);
  let dropped = 0;
  const send = (path, body) => {
    const job = queue.then(() =>
      fetch("/od/api/" + path, { method: "POST", headers, body: JSON.stringify({ app: name, ...body }) }).catch(() => null),
    );
    queue = job;
    return job;
  };
  return {
    state: (state, detail = "") => send("state", { state, detail: String(detail).slice(0, 2000) }),
    log(level, text) {
      // A mini app that logs on every frame must not flood the host.
      if (!bucket.take(now())) {
        dropped += 1;
        return;
      }
      if (dropped) {
        send("log", { level: "warn", text: dropped + " log lines dropped (too many a second)" });
        dropped = 0;
      }
      send("log", { level, text: String(text).slice(0, 500) });
    },
    async run(task) {
      const res = await send("run", { task: String(task) });
      if (!res) return { ok: false, why: "OpenDive did not answer" };
      try {
        return await res.json();
      } catch {
        return { ok: false, why: "OpenDive answered " + res.status };
      }
    },
    async app() {
      try {
        const res = await fetch("/od/api/app?name=" + encodeURIComponent(name), { headers });
        return res.ok ? await res.json() : null;
      } catch {
        return null;
      }
    },
    flush: () => queue,
  };
}

/** Timers from the worker in tick.js, with the page's own timers as a fallback. */
function makeTicker() {
  const jobs = new Map();
  let next = 1;
  let worker = null;
  const fallBack = () => {
    // Without the worker the loops still run, but slow down in a background tab.
    worker = null;
    for (const job of jobs.values()) arm(job);
  };
  try {
    worker = new Worker("/od/tick.js");
    worker.onmessage = (e) => fire(e.data);
    worker.onerror = fallBack;
  } catch {
    worker = null;
  }
  function fire(id) {
    const job = jobs.get(id);
    if (!job) return;
    if (!job.repeat) jobs.delete(id);
    job.fn();
  }
  function arm(job) {
    if (worker) worker.postMessage({ op: job.repeat ? "every" : "after", id: job.id, ms: job.ms });
    else if (job.repeat) job.handle = setInterval(() => fire(job.id), job.ms);
    else job.handle = setTimeout(() => fire(job.id), job.ms);
  }
  function add(ms, fn, repeat) {
    const job = { id: next++, ms: Math.max(repeat ? 4 : 0, Number(ms) || 0), fn, repeat, handle: 0 };
    jobs.set(job.id, job);
    arm(job);
    return job.id;
  }
  function clear(id) {
    const job = jobs.get(id);
    if (!job) return;
    jobs.delete(id);
    if (worker) worker.postMessage({ op: "clear", id });
    else if (job.repeat) clearInterval(job.handle);
    else clearTimeout(job.handle);
  }
  return {
    every: (ms, fn) => add(ms, fn, true),
    after: (ms, fn) => add(ms, fn, false),
    clear,
    usesWorker: () => worker !== null,
    close() {
      for (const id of [...jobs.keys()]) clear(id);
      if (worker) worker.terminate();
      worker = null;
    },
  };
}

// The built-in sounds, as notes: [frequency in Hz, start in seconds, length in seconds].
const SOUNDS = {
  beep: { wave: "sine", notes: [[880, 0, 0.18]] },
  chime: { wave: "sine", notes: [[660, 0, 0.35], [990, 0.16, 0.5]] },
  alarm: { wave: "square", notes: [[880, 0, 0.2], [660, 0.22, 0.2], [880, 0.44, 0.2], [660, 0.66, 0.2], [880, 0.88, 0.2], [660, 1.1, 0.2]] },
};

/**
 * Speech and sounds. Everything it starts can be silenced with stopAll().
 * Its waits use the worker timers, so a looping sound keeps its beat behind another window.
 */
function makeSound(report, timers) {
  let audio = null;
  const playing = new Set();
  const speaking = new Set();
  const context = () => {
    if (!audio) audio = new (window.AudioContext || window.webkitAudioContext)();
    if (audio.state === "suspended") audio.resume().catch(() => {});
    return audio;
  };

  function say(text, opts = {}) {
    const words = String(text);
    report("info", "say: " + words);
    const synth = window.speechSynthesis;
    if (!synth || typeof SpeechSynthesisUtterance === "undefined") {
      report("warn", "this browser has no system voice");
      return Promise.resolve();
    }
    // The same words already being said or waiting are not queued a second time.
    if (speaking.has(words)) return Promise.resolve();
    const u = new SpeechSynthesisUtterance(words);
    if (opts.rate) u.rate = clamp(opts.rate, 0.5, 2);
    if (opts.pitch !== undefined) u.pitch = clamp(opts.pitch, 0, 2);
    if (opts.volume !== undefined) u.volume = clamp(opts.volume, 0, 1);
    if (opts.lang) u.lang = opts.lang;
    if (opts.voice) {
      const want = String(opts.voice).toLowerCase();
      const voice = synth.getVoices().find((v) => v.name.toLowerCase().includes(want));
      if (voice) u.voice = voice;
    }
    speaking.add(words);
    return new Promise((resolve) => {
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        speaking.delete(words);
        resolve();
      };
      u.onend = finish;
      u.onerror = finish;
      // Some browsers never fire the end event. Do not let a mini app wait for ever.
      timers.after(3000 + words.length * 120, finish);
      synth.speak(u);
    });
  }

  function playNotes(sound, opts) {
    const ctx = context();
    const gain = ctx.createGain();
    const volume = clamp(opts.volume === undefined ? 1 : opts.volume, 0, 1) * 0.3;
    gain.connect(ctx.destination);
    const length = Math.max(...sound.notes.map((n) => n[1] + n[2]));
    let stopped = false;
    let timer = 0;
    const live = new Set();
    const once = () => {
      const t0 = ctx.currentTime + 0.02;
      for (const [freq, at, len] of sound.notes) {
        const osc = ctx.createOscillator();
        const env = ctx.createGain();
        osc.type = sound.wave;
        osc.frequency.value = freq;
        // A short fade at both ends, so a note does not click.
        env.gain.setValueAtTime(0, t0 + at);
        env.gain.linearRampToValueAtTime(volume, t0 + at + 0.01);
        env.gain.linearRampToValueAtTime(0, t0 + at + len);
        osc.connect(env).connect(gain);
        osc.start(t0 + at);
        osc.stop(t0 + at + len + 0.02);
        live.add(osc);
        osc.onended = () => live.delete(osc);
      }
    };
    let finish;
    const done = new Promise((r) => (finish = r));
    const handle = {
      done,
      stop() {
        if (stopped) return;
        stopped = true;
        timers.clear(timer);
        for (const osc of live) {
          try {
            osc.stop();
          } catch {
            // already stopped
          }
        }
        gain.disconnect();
        playing.delete(handle);
        finish();
      },
    };
    const loop = () => {
      if (stopped) return;
      once();
      timer = timers.after((length + 0.05) * 1000, opts.loop ? loop : handle.stop);
    };
    loop();
    return handle;
  }

  function playFile(src, opts) {
    const el = new Audio(new URL(src, location.href).href);
    el.loop = !!opts.loop;
    if (opts.volume !== undefined) el.volume = clamp(opts.volume, 0, 1);
    let finish;
    const done = new Promise((r) => (finish = r));
    const handle = {
      done,
      stop() {
        el.pause();
        el.removeAttribute("src");
        playing.delete(handle);
        finish();
      },
    };
    el.onended = handle.stop;
    el.onerror = () => {
      report("warn", "could not play " + src);
      handle.stop();
    };
    el.play().catch((err) => {
      report("warn", "could not play " + src + ": " + err.message);
      handle.stop();
    });
    return handle;
  }

  function play(src, opts = {}) {
    const name = String(src);
    report("info", "play: " + name);
    let handle;
    try {
      if (SOUNDS[name]) handle = playNotes(SOUNDS[name], opts);
      else if (/^files\/[A-Za-z0-9._\/-]+$/.test(name) && !name.includes("..")) handle = playFile(name, opts);
      else report("warn", 'unknown sound "' + name + '". Use beep, chime, alarm or files/<name>.');
    } catch (err) {
      report("warn", "could not play " + name + ": " + err.message);
    }
    if (!handle) return { stop() {}, done: Promise.resolve() };
    playing.add(handle);
    return handle;
  }

  function stopAll() {
    if (window.speechSynthesis) window.speechSynthesis.cancel();
    speaking.clear();
    for (const h of [...playing]) h.stop();
  }

  return { say, play, stopAll, unlock: context, close: () => audio && audio.close().catch(() => {}) };
}

/** Loads MediaPipe once for the page. */
let visionReady = null;
function loadVision() {
  if (!visionReady) {
    visionReady = (async () => {
      const vision = await import(VISION_BASE + "/vision_bundle.mjs");
      const fileset = await vision.FilesetResolver.forVisionTasks(VISION_BASE + "/wasm");
      return { vision, fileset };
    })();
    visionReady.catch(() => (visionReady = null));
  }
  return visionReady;
}

// How each helper makes its MediaPipe task and turns a result into the state a mini app sees.
const KINDS = {
  face: {
    task: "FaceLandmarker",
    options: () => ({ numFaces: 1, outputFaceBlendshapes: true, outputFacialTransformationMatrixes: true }),
    detect: (task, frame, t) => task.detectForVideo(frame, t),
  },
  hands: {
    task: "HandLandmarker",
    options: (o) => ({ numHands: clamp(Number(o.max) || 2, 1, 4) }),
    detect: (task, frame, t) => task.detectForVideo(frame, t),
    state: (result, size) => handsState(result, size.width / (size.height || 1)),
  },
  gesture: {
    task: "GestureRecognizer",
    options: (o) => ({ numHands: clamp(Number(o.max) || 2, 1, 4) }),
    detect: (task, frame, t) => task.recognizeForVideo(frame, t),
    state: (result, size) => gestureState(result, size.width / (size.height || 1)),
  },
  objects: {
    task: "ObjectDetector",
    options: (o) => {
      const out = { scoreThreshold: clamp(o.minScore === undefined ? 0.35 : Number(o.minScore), 0, 1), maxResults: clamp(Number(o.max) || 10, 1, 50) };
      if (Array.isArray(o.labels) && o.labels.length) out.categoryAllowlist = o.labels.map(labelFor);
      return out;
    },
    detect: (task, frame, t) => task.detectForVideo(frame, t),
    state: (result, size) => objectsState(result, size.width, size.height),
  },
  pose: {
    task: "PoseLandmarker",
    options: () => ({ numPoses: 1 }),
    detect: (task, frame, t) => task.detectForVideo(frame, t),
    state: (result) => poseState(result),
  },
};

/**
 * One run of a mini app: from Start to Stop. It owns the camera, the detectors, the timers and
 * the sounds, and gives them all back when it ends.
 */
function createRun(env) {
  const { name, needs, host, ui, params } = env;
  const ticker = makeTicker();
  const stopHandlers = [];
  const watchers = new Map();
  const whens = new Set();
  const stats = {};
  const latest = {};
  let stopped = false;
  let failed = false;
  let source = null;
  let sourceReady = null;
  let mic = null;
  let whenTimer = 0;
  let lastShow = null;
  let lastStatus = null;

  const report = (level, text) => {
    ui.log(level, text);
    host.log(level, text);
  };
  const sound = makeSound(report, ticker);
  const never = new Promise(() => {});

  function need(what) {
    if (!needs.includes(what)) {
      throw new Error('this mini app uses "' + what + '" but its needs line does not list it. Add ' + what + " to the // needs: line.");
    }
  }

  function fail(err) {
    if (failed || stopped) return;
    failed = true;
    const text = describeError(err);
    release();
    env.onFail(text);
  }

  /** Runs a mini app's callback. An error in it stops the app and is reported. */
  function guard(fn, ...args) {
    if (stopped || typeof fn !== "function") return undefined;
    try {
      const out = fn(...args);
      if (out && typeof out.then === "function") out.then(null, fail);
      return out;
    } catch (err) {
      fail(err);
      return undefined;
    }
  }

  // ---- the camera, or the test source in its place

  async function openSource() {
    if (params.source) {
      const url = new URL(params.source, location.href);
      if (url.origin !== location.origin) throw new Error("the source must be on this page's own address");
      const head = await fetch(url.href, { method: "GET" });
      const type = head.headers.get("content-type") || "";
      if (type.startsWith("video/")) {
        const video = document.createElement("video");
        video.muted = true;
        video.loop = true;
        video.playsInline = true;
        video.src = url.href;
        await video.play();
        return { el: video, stream: null, size: () => ({ width: video.videoWidth, height: video.videoHeight }), ready: () => video.readyState >= 2 };
      }
      const img = new Image();
      img.src = url.href;
      await img.decode();
      return { el: img, stream: null, size: () => ({ width: img.naturalWidth, height: img.naturalHeight }), ready: () => true };
    }
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) throw new Error("this browser gives no camera to this page");
    let stream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ video: { width: { ideal: 640 }, height: { ideal: 480 }, facingMode: "user" }, audio: false });
    } catch (err) {
      throw new Error("the camera could not be opened (" + (err.name || err.message) + "). Allow the camera for this page and press Start again.");
    }
    const video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    video.srcObject = stream;
    await video.play();
    return { el: video, stream, size: () => ({ width: video.videoWidth, height: video.videoHeight }), ready: () => video.readyState >= 2 && video.videoWidth > 0 };
  }

  function camera() {
    need("camera");
    if (!sourceReady) {
      sourceReady = openSource().then((s) => {
        if (stopped) {
          closeSource(s);
          return never;
        }
        source = s;
        ui.preview(s.el);
        return s;
      });
    }
    return sourceReady;
  }

  function closeSource(s) {
    if (!s) return;
    if (s.stream) for (const track of s.stream.getTracks()) track.stop();
    if (s.el.pause) s.el.pause();
    ui.preview(null);
  }

  // ---- detectors

  async function makeTask(kind, opts) {
    const def = KINDS[kind];
    const { vision, fileset } = await loadVision();
    // The GPU first, the CPU when the GPU cannot be used. Measured: with software graphics
    // the GPU delegate takes 32 ms a detection and 2.6 s for the first, the CPU 26 ms.
    const forced = String(opts.delegate || params.delegate || "").toUpperCase();
    const order = forced === "CPU" ? ["CPU"] : forced === "GPU" ? ["GPU"] : env.software ? ["CPU"] : ["GPU", "CPU"];
    let lastError = null;
    for (const delegate of order) {
      try {
        const task = await vision[def.task].createFromOptions(fileset, {
          baseOptions: { modelAssetPath: modelUrl(MODELS[kind]), delegate },
          runningMode: "VIDEO",
          ...def.options(opts),
        });
        return { task, delegate };
      } catch (err) {
        lastError = err;
      }
    }
    throw new Error("could not load the " + kind + " model: " + describeError(lastError));
  }

  function watch(kind, fn, opts = {}) {
    need("camera");
    if (typeof fn === "object" && fn !== null) {
      opts = fn;
      fn = null;
    }
    const sub = { fn, stopped: false };
    const handle = {
      state: null,
      stop() {
        sub.stopped = true;
        // With nobody listening the detector rests, so it costs nothing.
        const mine = watchers.get(kind);
        if (mine && mine.timer && mine.subs.every((x) => x.stopped)) {
          ticker.clear(mine.timer);
          mine.timer = 0;
        }
      },
    };
    sub.handle = handle;
    let w = watchers.get(kind);
    const fps = clamp(Number(opts.fps) || DEFAULT_FPS, 0.2, MAX_FPS);
    if (w) {
      w.subs.push(sub);
      if (fps > w.fps) retime(w, fps);
      if (!w.timer && w.task) w.timer = ticker.every(1000 / w.fps, () => step(w));
      return handle;
    }
    w = { kind, subs: [sub], fps, task: null, busy: false, timer: 0, lastT: 0, opts, rest: NO_REST, restSamples: [] };
    watchers.set(kind, w);
    stats[kind] = { delegate: "", loadMs: 0, readyMs: 0, firstMs: 0, count: 0, lastMs: 0, avgMs: 0, maxMs: 0, perSecond: fps };
    w.askedAt = now();
    startWatcher(w).catch(fail);
    return handle;
  }

  function retime(w, fps) {
    w.fps = fps;
    stats[w.kind].perSecond = fps;
    if (w.timer) {
      ticker.clear(w.timer);
      w.timer = ticker.every(1000 / fps, () => step(w));
    }
  }

  async function startWatcher(w) {
    const t0 = now();
    ui.status("Loading the " + w.kind + " model");
    const timed = makeTask(w.kind, w.opts).then((made) => ({ made, ms: Math.round(now() - t0) }));
    const [{ made, ms }] = await Promise.all([timed, camera()]);
    if (stopped) {
      made.task.close();
      return;
    }
    w.task = made.task;
    const s = stats[w.kind];
    s.delegate = made.delegate;
    s.loadMs = ms;
    report("info", w.kind + " ready: " + made.delegate + ", " + s.loadMs + " ms");
    if (lastStatus === null) ui.status("Running");
    else ui.status(lastStatus);
    w.timer = ticker.every(1000 / w.fps, () => step(w));
  }

  function step(w) {
    if (stopped || w.busy || !w.task || !source || !source.ready()) return;
    w.busy = true;
    try {
      const t0 = now();
      // MediaPipe wants a time that only goes up.
      w.lastT = Math.max(w.lastT + 1, Math.round(t0));
      const result = KINDS[w.kind].detect(w.task, source.el, w.lastT);
      const ms = now() - t0;
      const s = stats[w.kind];
      s.count += 1;
      s.lastMs = round1(ms);
      if (s.count === 1) {
        // The first detection also compiles shaders or warms the model, so it is kept apart.
        s.firstMs = round1(ms);
        s.readyMs = Math.round(now() - w.askedAt);
      } else {
        s.maxMs = Math.max(s.maxMs, round1(ms));
        s.avgMs = round1(s.avgMs + (ms - s.avgMs) / (s.count - 1));
      }
      const state = w.kind === "face" ? faceFrom(w, result) : KINDS[w.kind].state(result, source.size());
      latest[w.kind] = state;
      for (const sub of w.subs) {
        if (sub.stopped) continue;
        sub.handle.state = state;
        guard(sub.fn, state);
      }
      ui.stats(stats);
    } catch (err) {
      fail(err);
    } finally {
      w.busy = false;
    }
  }

  /** The face state, measured from the resting pose once the first samples are in. */
  function faceFrom(w, result) {
    if (w.opts.rest !== false && w.restSamples.length < REST_SAMPLES) {
      const sample = restSample(result);
      if (sample) {
        w.restSamples.push(sample);
        if (w.restSamples.length === REST_SAMPLES) w.rest = restFrom(w.restSamples);
      }
    }
    const limits = { ...FACE_LIMITS };
    for (const k of Object.keys(FACE_LIMITS)) if (typeof w.opts[k] === "number") limits[k] = w.opts[k];
    return faceState(result, w.rest, limits);
  }

  // ---- the microphone

  function watchSound(fn, opts = {}) {
    need("microphone");
    if (typeof fn === "object" && fn !== null) {
      opts = fn;
      fn = null;
    }
    const sub = { fn, stopped: false };
    const handle = {
      state: null,
      stop() {
        sub.stopped = true;
      },
    };
    const fps = clamp(Number(opts.fps) || 10, 0.2, MAX_FPS);
    const loudAt = typeof opts.loud === "number" ? opts.loud : 0.1;
    (async () => {
      let stream;
      try {
        stream = await navigator.mediaDevices.getUserMedia({ audio: true, video: false });
      } catch (err) {
        throw new Error("the microphone could not be opened (" + (err.name || err.message) + ")");
      }
      if (stopped) {
        for (const t of stream.getTracks()) t.stop();
        return;
      }
      const ctx = sound.unlock();
      const node = ctx.createMediaStreamSource(stream);
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 2048;
      node.connect(analyser);
      const buf = new Float32Array(analyser.fftSize);
      mic = { stream, node };
      report("info", "microphone ready");
      ticker.every(1000 / fps, () => {
        if (stopped || sub.stopped) return;
        analyser.getFloatTimeDomainData(buf);
        const level = round2(soundLevel(buf));
        const state = { level, loud: level >= loudAt };
        handle.state = state;
        guard(sub.fn, state);
      });
    })().catch(fail);
    return handle;
  }

  // ---- the od object

  function when(test, opts, onStart, onEnd) {
    if (typeof opts === "function") {
      onEnd = onStart;
      onStart = opts;
      opts = {};
    }
    const rule = makeWhen(test, opts || {}, () => guard(onStart), () => guard(onEnd));
    const entry = { rule, stopped: false };
    whens.add(entry);
    if (!whenTimer) {
      whenTimer = ticker.every(100, () => {
        const t = now();
        for (const e of whens) {
          if (stopped || e.stopped) continue;
          try {
            e.rule.check(t);
          } catch (err) {
            fail(err);
          }
        }
      });
    }
    return {
      get active() {
        return rule.active;
      },
      stop() {
        entry.stopped = true;
        whens.delete(entry);
      },
    };
  }

  const timerHandle = (id) => ({ stop: () => ticker.clear(id) });

  const od = {
    camera: async () => {
      const s = await camera();
      return {
        video: s.el,
        stop() {
          // Watchers idle until something asks for the camera again.
          closeSource(s);
          if (source === s) source = null;
          sourceReady = null;
        },
      };
    },
    watch: {
      face: (fn, opts) => watch("face", fn, opts),
      hands: (fn, opts) => watch("hands", fn, opts),
      objects: (fn, opts) => watch("objects", fn, opts),
      gesture: (fn, opts) => watch("gesture", fn, opts),
      pose: (fn, opts) => watch("pose", fn, opts),
      sound: (fn, opts) => watchSound(fn, opts),
    },
    when,
    every: (ms, fn) => timerHandle(ticker.every(ms, () => guard(fn))),
    after: (ms, fn) => timerHandle(ticker.after(ms, () => guard(fn))),
    sleep: (ms) => (stopped ? never : new Promise((resolve) => ticker.after(ms, resolve))),
    say(text, opts) {
      if (stopped) return never;
      need("sound");
      return sound.say(text, opts);
    },
    play(src, opts) {
      if (stopped) return { stop() {}, done: never };
      need("sound");
      return sound.play(src, opts);
    },
    stop() {
      if (stopped) return;
      report("info", "silence");
      sound.stopAll();
    },
    show(text) {
      if (stopped) return;
      const t = String(text);
      ui.show(t);
      if (t !== lastShow) host.log("info", "show: " + t);
      lastShow = t;
    },
    status(text) {
      if (stopped) return;
      const t = String(text);
      ui.status(t);
      if (t !== lastStatus) host.log("info", "status: " + t);
      lastStatus = t;
    },
    notify(title, body = "") {
      if (stopped) return;
      need("notify");
      report("info", "notify: " + title + (body ? " | " + body : ""));
      try {
        if (typeof Notification !== "undefined" && Notification.permission === "granted") {
          new Notification(String(title), { body: String(body) });
          return;
        }
      } catch {
        // fall through to the page
      }
      // Without permission the page itself shows it.
      ui.show(String(title) + (body ? "\n" + body : ""));
    },
    log(...args) {
      if (stopped) return;
      report("info", logText(args));
    },
    store: {
      get(key) {
        try {
          const raw = localStorage.getItem("od:" + name + ":" + key);
          return raw === null ? undefined : JSON.parse(raw);
        } catch {
          return undefined;
        }
      },
      set(key, value) {
        try {
          if (value === undefined) localStorage.removeItem("od:" + name + ":" + key);
          else localStorage.setItem("od:" + name + ":" + key, JSON.stringify(value));
        } catch (err) {
          report("warn", "could not save " + key + ": " + err.message);
        }
      },
    },
    async run(task) {
      if (stopped) return never;
      need("computer");
      report("info", "run: " + task);
      const out = await host.run(task);
      if (stopped) return never;
      if (out && out.ok) report("info", "run done: " + (out.summary || ""));
      else report("warn", "run refused: " + ((out && out.why) || "no reason given"));
      return out;
    },
    mediapipe: {
      vision: () => {
        need("camera");
        return loadVision();
      },
    },
    model: modelUrl,
    onStop(fn) {
      if (typeof fn === "function") stopHandlers.push(fn);
    },
  };
  Object.freeze(od.watch);
  Object.freeze(od.store);
  Object.freeze(od.mediapipe);
  Object.freeze(od);

  /** Gives everything back. Safe to call twice. */
  function release() {
    if (stopped) return;
    for (const fn of stopHandlers) {
      try {
        fn();
      } catch (err) {
        report("warn", "onStop failed: " + describeError(err));
      }
    }
    stopped = true;
    sound.stopAll();
    sound.close();
    ticker.close();
    for (const w of watchers.values()) {
      try {
        if (w.task) w.task.close();
      } catch {
        // a task that failed to start has nothing to close
      }
    }
    if (mic) for (const t of mic.stream.getTracks()) t.stop();
    if (sourceReady) sourceReady.then((s) => closeSource(s), () => {});
    closeSource(source);
  }

  /** The last state of each watcher without the long lists, for a host or a test to read. */
  function brief() {
    const drop = new Set(["landmarks", "blendshapes", "world", "parts"]);
    return JSON.parse(JSON.stringify(latest, (k, v) => (drop.has(k) ? undefined : v)));
  }

  return { od, stats, brief, release, fail, unlock: () => sound.unlock(), usesWorker: () => ticker.usesWorker(), isStopped: () => stopped };
}

// ------------------------------------------------------------------------------------------
// The shell page.

function $(id) {
  return document.getElementById(id);
}

function makeUi() {
  const lines = [];
  const stamp = () => new Date().toLocaleTimeString([], { hour12: false });
  let previewEl = null;
  const ui = {
    title(name, about, needs) {
      $("od-name").textContent = name;
      document.title = name + " - OpenDive mini app";
      $("od-about").textContent = about || "";
      const box = $("od-needs");
      box.textContent = "";
      for (const n of needs) {
        const tag = document.createElement("li");
        tag.textContent = n;
        box.appendChild(tag);
      }
      $("od-needs-row").hidden = needs.length === 0;
    },
    button(label, enabled) {
      $("od-button").textContent = label;
      $("od-button").disabled = !enabled;
    },
    status(text) {
      $("od-status").textContent = text;
    },
    show(text) {
      $("od-show").textContent = text;
      $("od-show").hidden = !text;
    },
    error(text) {
      $("od-error").textContent = text || "";
      $("od-error-box").hidden = !text;
    },
    log(level, text) {
      lines.push({ level, text, at: stamp() });
      if (lines.length > 60) lines.shift();
      const box = $("od-log");
      box.textContent = "";
      for (const l of lines) {
        const row = document.createElement("li");
        row.className = l.level;
        row.textContent = l.at + "  " + l.text;
        box.appendChild(row);
      }
      box.scrollTop = box.scrollHeight;
    },
    stats(stats) {
      const parts = Object.entries(stats)
        .filter(([, s]) => s.count > 0)
        .map(([kind, s]) => kind + ": " + s.delegate + ", " + (s.avgMs || s.firstMs) + " ms a check, " + s.perSecond + " a second");
      $("od-stats").textContent = parts.join("  |  ");
    },
    preview(el) {
      const box = $("od-preview");
      if (previewEl && previewEl.parentNode === box) box.removeChild(previewEl);
      previewEl = el;
      if (el) box.appendChild(el);
      $("od-preview-row").hidden = !el;
    },
  };
  $("od-preview-toggle").addEventListener("change", (e) => {
    $("od-preview").hidden = !e.target.checked;
  });
  return ui;
}

/**
 * Stops the page from being sent to another address, which could carry data out with it.
 * The Content-Security-Policy has no rule for this, so the page does it itself with the
 * Navigation API. Everything it calls is taken here, before any mini app code runs, so a
 * mini app cannot swap the pieces out. Moves inside the page and reloads are let through.
 * Returns false in a browser without the Navigation API, where this is not blocked.
 */
function blockLeaving(report) {
  try {
    const nav = window.navigation;
    const apply = Reflect.apply;
    const getter = (proto, name) => Object.getOwnPropertyDescriptor(proto, name).get;
    const destinationOf = getter(NavigateEvent.prototype, "destination");
    const typeOf = getter(NavigateEvent.prototype, "navigationType");
    const sameDocumentOf = getter(NavigationDestination.prototype, "sameDocument");
    const urlOf = getter(NavigationDestination.prototype, "url");
    const prevent = Event.prototype.preventDefault;
    const onNavigate = (event) => {
      const to = apply(destinationOf, event, []);
      if (apply(sameDocumentOf, to, []) || apply(typeOf, event, []) === "reload") return;
      apply(prevent, event, []);
      report("warn", "blocked a move to another page: " + apply(urlOf, to, []));
    };
    // Capture, and first in line: a later listener cannot stop this one from running.
    apply(EventTarget.prototype.addEventListener, nav, ["navigate", onNavigate, { capture: true }]);
    return true;
  } catch {
    return false;
  }
}

/**
 * Takes WebRTC away from the page. It is the one way out that no Content-Security-Policy
 * rule covers in Chromium 159, and a mini app has no use for it. This is a fence, not a
 * wall: code that goes looking can still find WebRTC in an empty frame it makes itself.
 */
function removePeerConnections() {
  for (const name of ["RTCPeerConnection", "webkitRTCPeerConnection", "RTCDataChannel"]) {
    try {
      Object.defineProperty(window, name, { value: undefined, writable: false, configurable: false });
    } catch {
      // not there, or already locked
    }
  }
}

/** True when the browser draws WebGL in software, where the GPU delegate is slower than the CPU. */
function softwareGraphics() {
  try {
    const gl = document.createElement("canvas").getContext("webgl2");
    const ext = gl && gl.getExtension("WEBGL_debug_renderer_info");
    if (!gl) return true;
    const name = ext ? String(gl.getParameter(ext.UNMASKED_RENDERER_WEBGL)) : "";
    return /swiftshader|llvmpipe|software/i.test(name);
  } catch {
    return true;
  }
}

/** Finds the line of a module that failed to load, by loading it once more as a script tag. */
function locateLoadError(url) {
  return new Promise((resolve) => {
    const tag = document.createElement("script");
    tag.type = "module";
    tag.src = url;
    let timer = 0;
    const done = (text) => {
      clearTimeout(timer);
      window.removeEventListener("error", onError);
      tag.remove();
      resolve(text);
    };
    const onError = (event) => {
      if (!event.filename || !event.filename.endsWith("/app.js")) return;
      done((event.message || "").replace(/^Uncaught /, "") + " (app.js line " + event.lineno + ", column " + event.colno + ")");
    };
    window.addEventListener("error", onError);
    tag.addEventListener("load", () => (timer = setTimeout(() => done(""), 50)));
    tag.addEventListener("error", () => done(""));
    timer = setTimeout(() => done(""), 1500);
    document.head.appendChild(tag);
  });
}

async function boot() {
  const ui = makeUi();
  const name = (/^\/a\/([^/]+)\//.exec(location.pathname) || [])[1] || "";
  const query = new URLSearchParams(location.search);
  const params = { source: query.get("source") || "", autostart: query.get("autostart") === "1", delegate: query.get("delegate") || "" };

  // The key comes in the address once. Keep it for a reload of this tab, then take it out of
  // the address bar so it is not left in the history or copied with the link.
  const keySlot = "od:key:" + name;
  let key = query.get("k") || "";
  try {
    if (key) sessionStorage.setItem(keySlot, key);
    else key = sessionStorage.getItem(keySlot) || "";
  } catch {
    // no session storage: the key lives for this load only
  }
  if (query.has("k")) {
    query.delete("k");
    const rest = query.toString();
    history.replaceState(null, "", location.pathname + (rest ? "?" + rest : ""));
  }

  const host = makeHost(name, key);
  const pageLog = (level, text) => {
    ui.log(level, text);
    host.log(level, text);
  };
  const guarded = blockLeaving(pageLog);
  removePeerConnections();

  const software = softwareGraphics();
  let run = null;
  let app = null;
  let state = "loading";
  const setState = (next, detail = "") => {
    state = next;
    shell.state = next;
    shell.detail = detail;
    host.state(next, detail);
  };
  // What a host or a test can read from the page without scraping it.
  const shell = {
    name,
    state,
    detail: "",
    stats: () => (run ? JSON.parse(JSON.stringify(run.stats)) : {}),
    latest: () => (run ? run.brief() : {}),
    usesWorker: () => (run ? run.usesWorker() : null),
    blocksLeaving: guarded,
  };
  window.odShell = shell;

  ui.title(name, "", []);
  ui.button("Start", false);
  ui.status("Loading");

  function showError(text) {
    ui.error(text);
    ui.status("Stopped by an error");
    ui.button("Start", app !== null);
    pageLog("error", text);
    setState("error", text);
  }

  let info = await host.app();
  // A sign of life for the host, and how the page learns that its mini app was rewritten
  // (the person asked for a change, or OpenDive repaired one that failed). A page that is
  // not running moves to the new version by itself. A running one is only told.
  const loadedVersion = info && typeof info.version === "number" ? info.version : null;
  let toldOfNewer = false;
  const lookForNewer = async () => {
    const fresh = await host.app();
    if (fresh && loadedVersion !== null && typeof fresh.version === "number" && fresh.version !== loadedVersion) {
      if (state !== "running") {
        location.reload();
        return;
      }
      if (!toldOfNewer) {
        toldOfNewer = true;
        ui.log("info", "A newer version of this mini app is ready. Press Reload to use it.");
      }
    }
    setTimeout(lookForNewer, state === "error" ? 3000 : 60000);
  };
  setTimeout(lookForNewer, 3000);
  let source = "";
  try {
    const res = await fetch("/a/" + name + "/app.js");
    if (res.ok) source = await res.text();
  } catch {
    // the import below reports it
  }
  const head = readHeader(source);
  if (!info) info = { name, about: head.about, needs: head.needs };
  const needs = (info.needs || []).filter((n) => NEEDS.includes(n));
  ui.title(info.name || name, info.about || head.about, needs);
  if (!key) ui.log("warn", "This page was opened without its key, so OpenDive cannot see what the mini app does. Open it from OpenDive again.");

  // Errors that no mini app code caught end the run and are reported.
  window.addEventListener("error", (event) => {
    if (run && !run.isStopped()) run.fail(event.error || event.message);
  });
  window.addEventListener("unhandledrejection", (event) => {
    if (run && !run.isStopped()) run.fail(event.reason);
  });

  const appUrl = "/a/" + name + "/app.js";
  try {
    const mod = await import(appUrl);
    if (typeof mod.default !== "function") throw new Error("app.js must have: export default async function (od) { ... }");
    app = mod.default;
  } catch (err) {
    const where = await locateLoadError(appUrl);
    showError("The mini app could not be loaded. " + (where || describeError(err)));
    return;
  }

  function stop() {
    if (!run) return;
    const old = run;
    run = null;
    old.release();
    ui.button("Start", true);
    ui.status("Stopped");
    setState("stopped");
  }

  async function start() {
    if (run) return;
    ui.error("");
    ui.show("");
    const mine = createRun({
      name, needs, host, ui, params, software,
      onFail(text) {
        if (run === mine) run = null;
        showError(text);
      },
    });
    run = mine;
    ui.button("Stop", true);
    ui.status("Running");
    // This runs inside the click, which is what lets the page make sound later.
    if (needs.includes("sound") || needs.includes("microphone")) {
      try {
        mine.unlock();
      } catch {
        // no audio in this browser: od.say and od.play will say so when used
      }
    }
    if (needs.includes("notify") && typeof Notification !== "undefined" && Notification.permission === "default") {
      Notification.requestPermission().catch(() => {});
    }
    setState("running");
    try {
      await app(mine.od);
    } catch (err) {
      mine.fail(err);
    }
  }

  $("od-button").addEventListener("click", () => (run ? stop() : start()));
  $("od-reload").addEventListener("click", () => location.reload());
  shell.start = start;
  shell.stop = stop;

  ui.button("Start", true);
  ui.status("Ready. Press Start.");
  setState("loaded");
  if (params.autostart) start();
}

if (typeof document !== "undefined" && document.getElementById("od-shell")) {
  boot().catch((err) => {
    const box = document.getElementById("od-error");
    if (box) {
      box.textContent = "The page could not start. " + describeError(err);
      document.getElementById("od-error-box").hidden = false;
    }
  });
}
