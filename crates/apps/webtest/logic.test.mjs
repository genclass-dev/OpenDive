// Logic tests for the mini app SDK. No browser and no dependencies:
//   node --test crates/apps/webtest/*.test.mjs
//
// They cover the pure parts of ../web/sdk.js: the face, hand and object geometry, the rule
// behind od.when (with a fake clock), and the small helpers. They also check that the SDK and
// vendor.json agree, and that importing the SDK outside the page does nothing.

import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import * as sdk from "../web/sdk.js";

const WEB = path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "web");
const rad = (deg) => (deg * Math.PI) / 180;

// ---- builders for fake MediaPipe results

/** A facial transformation matrix (column by column) for a head turned by these angles. */
function headMatrix({ yaw = 0, pitch = 0, roll = 0 }) {
  const f = [Math.sin(rad(yaw)) * Math.cos(rad(pitch)), Math.sin(rad(pitch)), Math.cos(rad(yaw)) * Math.cos(rad(pitch))];
  const u = [Math.sin(rad(roll)), Math.cos(rad(roll)), 0];
  return [1, 0, 0, 0, u[0], u[1], u[2], 0, f[0], f[1], f[2], 0, 0, 0, -40, 1];
}

function faceResult(angles = {}, shapes = {}) {
  return {
    faceLandmarks: [Array.from({ length: 478 }, () => ({ x: 0.5, y: 0.5, z: 0 }))],
    faceBlendshapes: [{ categories: Object.entries(shapes).map(([categoryName, score]) => ({ categoryName, score })) }],
    facialTransformationMatrixes: [{ rows: 4, columns: 4, data: headMatrix(angles) }],
  };
}

const NO_FACE = { faceLandmarks: [], faceBlendshapes: [], facialTransformationMatrixes: [] };

/**
 * The 21 picture landmarks of an upright hand. fingers says which are raised. A raised finger
 * is a straight line up from its knuckle; a curled one folds back down toward the palm.
 */
function hand(fingers) {
  const p = Array.from({ length: 21 }, () => ({ x: 0.5, y: 0.9, z: 0 }));
  const bases = { index: [5, 0.44], middle: [9, 0.48], ring: [13, 0.52], pinky: [17, 0.56] };
  for (const [name, [i, x]] of Object.entries(bases)) {
    p[i] = { x, y: 0.6, z: 0 };
    if (fingers[name]) {
      p[i + 1] = { x, y: 0.5, z: 0 };
      p[i + 2] = { x, y: 0.43, z: 0 };
      p[i + 3] = { x, y: 0.37, z: 0 };
    } else {
      p[i + 1] = { x, y: 0.53, z: 0 };
      p[i + 2] = { x: x + 0.01, y: 0.56, z: 0 };
      p[i + 3] = { x: x + 0.01, y: 0.61, z: 0 };
    }
  }
  p[1] = { x: 0.43, y: 0.8, z: 0 };
  p[2] = { x: 0.38, y: 0.72, z: 0 };
  if (fingers.thumb) {
    p[3] = { x: 0.33, y: 0.65, z: 0 };
    p[4] = { x: 0.28, y: 0.58, z: 0 };
  } else {
    p[3] = { x: 0.42, y: 0.68, z: 0 };
    p[4] = { x: 0.47, y: 0.66, z: 0 };
  }
  return p;
}

const ALL_UP = { thumb: true, index: true, middle: true, ring: true, pinky: true };

// ---- face

test("headAngles reads yaw, pitch and roll back from a matrix", () => {
  for (const want of [{ yaw: 30, pitch: 0, roll: 0 }, { yaw: -20, pitch: -15, roll: 0 }, { yaw: 0, pitch: 25, roll: 10 }]) {
    const got = sdk.headAngles(headMatrix(want));
    assert.ok(Math.abs(got.yaw - want.yaw) < 0.01, "yaw");
    assert.ok(Math.abs(got.pitch - want.pitch) < 0.01, "pitch");
    assert.ok(Math.abs(got.roll - want.roll) < 0.01, "roll");
  }
  assert.deepEqual(sdk.headAngles(null), { yaw: 0, pitch: 0, roll: 0 });
});

test("a face looking at the camera is present, not away, not down", () => {
  const s = sdk.faceState(faceResult({ yaw: 2, pitch: 1 }));
  assert.equal(s.present, true);
  assert.equal(s.away, false);
  assert.equal(s.down, false);
  assert.equal(s.landmarks.length, 478);
});

test("no face is away, and not down", () => {
  for (const r of [NO_FACE, null, undefined, {}]) {
    const s = sdk.faceState(r);
    assert.equal(s.present, false);
    assert.equal(s.away, true);
    assert.equal(s.down, false);
  }
});

test("a head turned past the yaw limit is away, on both sides", () => {
  const lim = sdk.FACE_LIMITS.yaw;
  assert.equal(sdk.faceState(faceResult({ yaw: lim + 3 })).away, true);
  assert.equal(sdk.faceState(faceResult({ yaw: -lim - 3 })).away, true);
  assert.equal(sdk.faceState(faceResult({ yaw: lim - 3 })).away, false);
  assert.equal(sdk.faceState(faceResult({ yaw: -lim + 3 })).away, false);
});

test("a lowered head is down, a raised head is away", () => {
  const down = sdk.faceState(faceResult({ pitch: -sdk.FACE_LIMITS.down - 3 }));
  assert.equal(down.down, true);
  assert.equal(down.away, false);
  assert.equal(sdk.faceState(faceResult({ pitch: -sdk.FACE_LIMITS.down + 3 })).down, false);
  const up = sdk.faceState(faceResult({ pitch: sdk.FACE_LIMITS.up + 3 }));
  assert.equal(up.away, true);
  assert.equal(up.down, false);
});

test("eyes lowered or turned aside count without the head moving", () => {
  const eyesDown = sdk.faceState(faceResult({}, { eyeLookDownLeft: 0.7, eyeLookDownRight: 0.7 }));
  assert.equal(eyesDown.down, true);
  const aside = sdk.faceState(faceResult({}, { eyeLookOutLeft: 0.8, eyeLookInRight: 0.8 }));
  assert.equal(aside.away, true);
  const other = sdk.faceState(faceResult({}, { eyeLookInLeft: 0.8, eyeLookOutRight: 0.8 }));
  assert.equal(other.away, true);
  const mild = sdk.faceState(faceResult({}, { eyeLookDownLeft: 0.2, eyeLookDownRight: 0.2, eyeLookOutLeft: 0.2 }));
  assert.equal(mild.down, false);
  assert.equal(mild.away, false);
});

test("closed eyes do not read as looking down", () => {
  const blink = sdk.faceState(faceResult({}, { eyeBlinkLeft: 0.9, eyeBlinkRight: 0.9, eyeLookDownLeft: 0.8, eyeLookDownRight: 0.8 }));
  assert.equal(blink.eyesClosed, true);
  assert.equal(blink.down, false);
});

test("expressions come from blendshapes", () => {
  const s = sdk.faceState(faceResult({}, { jawOpen: 0.6, mouthSmileLeft: 0.9, mouthSmileRight: 0.8 }));
  assert.equal(s.mouthOpen, true);
  assert.equal(s.smiling, true);
  assert.equal(s.eyesClosed, false);
  assert.equal(s.blendshapes.jawOpen, 0.6);
  const flat = sdk.faceState(faceResult({}, { jawOpen: 0.05 }));
  assert.equal(flat.mouthOpen, false);
  assert.equal(flat.smiling, false);
});

test("angles are measured from the resting pose", () => {
  // A screen off to the side: the person rests at yaw 30. Looking at it is not away.
  const rest = { yaw: 30, pitch: -10, eyesDown: 0.3 };
  const atScreen = sdk.faceState(faceResult({ yaw: 31, pitch: -11 }, { eyeLookDownLeft: 0.35, eyeLookDownRight: 0.35 }), rest);
  assert.equal(atScreen.away, false);
  assert.equal(atScreen.down, false);
  assert.equal(atScreen.yaw, 1);
  // Looking straight at the camera is now a turn of 30 degrees away from the screen.
  assert.equal(sdk.faceState(faceResult({ yaw: 0, pitch: -10 }), rest).away, true);
  assert.equal(sdk.faceState(faceResult({ yaw: 30, pitch: -30 }), rest).down, true);
});

test("the resting pose is the median of the first samples, clamped", () => {
  const rest = sdk.restFrom([
    { yaw: 4, pitch: -3, eyesDown: 0.1 },
    { yaw: 5, pitch: -2, eyesDown: 0.2 },
    { yaw: 60, pitch: -4, eyesDown: 0.15 },
  ]);
  assert.deepEqual(rest, { yaw: 5, pitch: -3, eyesDown: 0.15 });
  const far = sdk.restFrom([{ yaw: 80, pitch: -70, eyesDown: 0.9 }]);
  assert.deepEqual(far, { yaw: sdk.REST_LIMITS.yaw, pitch: -sdk.REST_LIMITS.pitch, eyesDown: sdk.REST_LIMITS.eyesDown });
  assert.equal(sdk.restFrom([]), sdk.NO_REST);
  assert.equal(sdk.restSample(NO_FACE), null);
  assert.deepEqual(sdk.restSample(faceResult({ yaw: 10 }, { eyeLookDownLeft: 0.2, eyeLookDownRight: 0.4 })), { yaw: 10, pitch: 0, eyesDown: 0.30000000000000004 });
});

test("limits can be overridden per call", () => {
  const strict = { ...sdk.FACE_LIMITS, yaw: 10 };
  assert.equal(sdk.faceState(faceResult({ yaw: 15 }), sdk.NO_REST, strict).away, true);
  assert.equal(sdk.faceState(faceResult({ yaw: 15 })).away, false);
});

// ---- hands

test("jointAngle is 180 for a straight line and 90 for a right angle", () => {
  assert.equal(Math.round(sdk.jointAngle({ x: 0, y: 0 }, { x: 1, y: 0 }, { x: 2, y: 0 })), 180);
  assert.equal(Math.round(sdk.jointAngle({ x: 0, y: 0 }, { x: 1, y: 0 }, { x: 1, y: 1 })), 90);
});

test("fingersUp counts raised fingers", () => {
  const cases = [
    [ALL_UP, 5],
    [{}, 0],
    [{ index: true }, 1],
    [{ index: true, middle: true }, 2],
    [{ thumb: true }, 1],
    [{ index: true, middle: true, ring: true, pinky: true }, 4],
  ];
  for (const [fingers, count] of cases) {
    const up = sdk.fingersUp(hand(fingers));
    assert.equal(sdk.countFingers(up), count, JSON.stringify(fingers));
    for (const k of Object.keys(ALL_UP)) assert.equal(up[k], !!fingers[k], k + " in " + JSON.stringify(fingers));
  }
  assert.equal(sdk.countFingers(sdk.fingersUp([])), 0);
});

test("fingersUp does not depend on which way the hand points", () => {
  const turn = (p, deg) => p.map(({ x, y }) => ({
    x: 0.5 + (x - 0.5) * Math.cos(rad(deg)) - (y - 0.5) * Math.sin(rad(deg)),
    y: 0.5 + (x - 0.5) * Math.sin(rad(deg)) + (y - 0.5) * Math.cos(rad(deg)),
    z: 0,
  }));
  for (const deg of [0, 45, 90, 180, 270]) {
    assert.equal(sdk.countFingers(sdk.fingersUp(turn(hand({ index: true, middle: true }), deg))), 2, deg + " degrees");
  }
});

test("fingersUp allows for the shape of the picture", () => {
  // The same hand in a picture twice as wide as it is high: x is squeezed to half.
  const squeezed = hand({ index: true, middle: true, thumb: true }).map((p) => ({ x: p.x / 2, y: p.y, z: 0 }));
  assert.equal(sdk.countFingers(sdk.fingersUp(squeezed, 2)), 3);
});

test("a pinch is thumb and index tips together with the index finger open", () => {
  const p = hand(ALL_UP);
  assert.equal(sdk.isPinch(p), false);
  const okay = hand(ALL_UP);
  // Bend the index finger over to meet the thumb tip.
  okay[6] = { x: 0.41, y: 0.5, z: 0 };
  okay[7] = { x: 0.34, y: 0.5, z: 0 };
  okay[8] = { x: 0.29, y: 0.57, z: 0 };
  assert.equal(sdk.isPinch(okay), true);
  // A fist puts the thumb tip near the index tip too, but the index finger is curled.
  const fist = hand({});
  fist[4] = { x: fist[8].x - 0.01, y: fist[8].y + 0.01, z: 0 };
  assert.equal(sdk.isPinch(fist), false);
});

test("handsState adds up the fingers and names the hands", () => {
  const result = {
    landmarks: [hand(ALL_UP), hand({ index: true, middle: true })],
    worldLandmarks: [[], []],
    handedness: [[{ categoryName: "Left", score: 0.9 }], [{ categoryName: "Right", score: 0.9 }]],
  };
  const s = sdk.handsState(result);
  assert.equal(s.count, 2);
  assert.equal(s.fingers, 7);
  assert.deepEqual(s.hands.map((h) => h.side), ["left", "right"]);
  assert.deepEqual(s.hands.map((h) => h.fingers), [5, 2]);
  assert.equal(s.hands[0].landmarks.length, 21);
  assert.deepEqual(sdk.handsState({ landmarks: [] }), { count: 0, fingers: 0, hands: [] });
  assert.deepEqual(sdk.handsState(null), { count: 0, fingers: 0, hands: [] });
});

test("gestureState names the gesture and ignores None", () => {
  const result = {
    landmarks: [hand({ thumb: true }), hand(ALL_UP)],
    handedness: [[{ categoryName: "Right" }], [{ categoryName: "Left" }]],
    gestures: [[{ categoryName: "Thumb_Up", score: 0.81 }], [{ categoryName: "None", score: 0.6 }]],
  };
  const s = sdk.gestureState(result);
  assert.equal(s.name, "Thumb_Up");
  assert.equal(s.score, 0.81);
  assert.equal(s.is("thumb up"), true);
  assert.equal(s.is("Thumb_Up"), true);
  assert.equal(s.is("victory"), false);
  assert.equal(s.hands[1].name, "");
  const none = sdk.gestureState({ landmarks: [], gestures: [] });
  assert.equal(none.name, "");
  assert.equal(none.is("thumb up"), false);
});

// ---- objects, pose, sound

test("objectsState gives labels, scores and boxes as fractions of the picture", () => {
  const result = {
    detections: [
      { categories: [{ categoryName: "cell phone", score: 0.612 }], boundingBox: { originX: 320, originY: 120, width: 64, height: 240 } },
      { categories: [{ categoryName: "person", score: 0.9 }], boundingBox: { originX: 0, originY: 0, width: 640, height: 480 } },
    ],
  };
  const s = sdk.objectsState(result, 640, 480);
  assert.equal(s.items.length, 2);
  assert.deepEqual(s.items[0], { label: "cell phone", score: 0.61, box: { x: 0.5, y: 0.25, width: 0.1, height: 0.5 } });
  assert.equal(s.has("phone"), true);
  assert.equal(s.has("cell phone"), true);
  assert.equal(s.has("Phone", 0.5), true);
  assert.equal(s.has("phone", 0.7), false);
  assert.equal(s.has("laptop"), false);
  assert.equal(sdk.objectsState({ detections: [] }, 640, 480).has("phone"), false);
  assert.equal(sdk.objectsState(null).items.length, 0);
});

test("poseState names the body points", () => {
  const landmarks = Array.from({ length: 33 }, (_, i) => ({ x: i / 33, y: 0.5, z: 0, visibility: 1 }));
  const s = sdk.poseState({ landmarks: [landmarks], worldLandmarks: [landmarks] });
  assert.equal(s.present, true);
  assert.equal(Object.keys(s.parts).length, 33);
  assert.equal(s.parts.nose, landmarks[0]);
  assert.equal(s.parts.left_shoulder, landmarks[11]);
  assert.equal(s.parts.right_foot_index, landmarks[32]);
  assert.equal(sdk.poseState({ landmarks: [] }).present, false);
});

test("soundLevel is the root mean square", () => {
  assert.equal(sdk.soundLevel(new Float32Array(100)), 0);
  assert.equal(sdk.soundLevel(new Float32Array(100).fill(0.5)), 0.5);
  assert.equal(sdk.soundLevel([]), 0);
});

// ---- od.when, with a fake clock

/** Runs a rule over a script of [time, value] pairs and returns what fired, with the times. */
function runWhen(opts, script, stepMs = 100) {
  const fired = [];
  let value = false;
  let t = 0;
  const rule = sdk.makeWhen(() => value, opts, () => fired.push("start@" + t), () => fired.push("end@" + t));
  const end = script[script.length - 1][0];
  let next = 0;
  for (t = 0; t <= end; t += stepMs) {
    while (next < script.length && script[next][0] <= t) value = script[next++][1];
    rule.check(t);
  }
  return fired;
}

test("when: starts only after the test has held for the whole time", () => {
  assert.deepEqual(runWhen({ for: 1500 }, [[0, false], [1000, true], [5000, true]]), ["start@2500"]);
  // A look away shorter than the hold time fires nothing.
  assert.deepEqual(runWhen({ for: 1500 }, [[0, false], [1000, true], [2000, false], [5000, false]]), []);
});

test("when: a break resets the hold", () => {
  const fired = runWhen({ for: 1000 }, [[0, true], [800, false], [900, true], [3000, true]]);
  assert.deepEqual(fired, ["start@1900"]);
});

test("when: ends when the test stops holding, and can start again", () => {
  const fired = runWhen({ for: 500 }, [[0, true], [2000, false], [3000, true], [4000, false], [5000, false]]);
  assert.deepEqual(fired, ["start@500", "end@2000", "start@3500", "end@4000"]);
});

test("when: with no hold time it starts at once, and only once", () => {
  assert.deepEqual(runWhen({}, [[0, false], [300, true], [2000, true]]), ["start@300"]);
});

test("when: repeat calls onStart again while the test keeps holding", () => {
  const fired = runWhen({ for: 1000, repeat: 3000 }, [[0, true], [8000, true]]);
  assert.deepEqual(fired, ["start@1000", "start@4000", "start@7000"]);
});

test("when: gap keeps two starts apart, also across episodes", () => {
  // Away, back, away again quickly: the second start waits for the gap.
  const fired = runWhen({ for: 500, gap: 6000 }, [[0, true], [1000, false], [1200, true], [9000, true]]);
  assert.deepEqual(fired, ["start@500", "end@1000", "start@6500"]);
  // If the person is back before the gap is over, nothing more fires.
  const quiet = runWhen({ for: 500, gap: 6000 }, [[0, true], [1000, false], [1200, true], [3000, false], [9000, false]]);
  assert.deepEqual(quiet, ["start@500", "end@1000"]);
});

test("when: the focus example's numbers never nag faster than every 6 seconds", () => {
  const fired = runWhen({ for: 1500, repeat: 6000, gap: 6000 }, [[0, true], [20000, false], [20500, true], [30000, true]]);
  const starts = fired.filter((f) => f.startsWith("start")).map((f) => Number(f.split("@")[1]));
  assert.deepEqual(starts, [1500, 7500, 13500, 19500, 25500]);
  for (let i = 1; i < starts.length; i++) assert.ok(starts[i] - starts[i - 1] >= 6000);
});

test("when: active says whether it is between start and end", () => {
  let value = false;
  const rule = sdk.makeWhen(() => value, { for: 100 }, null, null);
  rule.check(0);
  assert.equal(rule.active, false);
  value = true;
  rule.check(100);
  rule.check(200);
  assert.equal(rule.active, true);
  value = false;
  rule.check(300);
  assert.equal(rule.active, false);
});

// ---- helpers

test("the log bucket lets a burst through and then holds the rate", () => {
  const bucket = sdk.makeBucket(10, 30);
  let ok = 0;
  for (let i = 0; i < 100; i++) if (bucket.take(0)) ok++;
  assert.equal(ok, 30);
  // One second later ten more are allowed.
  ok = 0;
  for (let i = 0; i < 100; i++) if (bucket.take(1000)) ok++;
  assert.equal(ok, 10);
});

test("readHeader reads the three comment lines", () => {
  const head = sdk.readHeader('// name: focus-guard\n// about: Says "Do your work" when you look away\n// needs: camera sound\n\nexport default async function (od) {}\n');
  assert.deepEqual(head, { name: "focus-guard", about: 'Says "Do your work" when you look away', needs: ["camera", "sound"] });
  assert.deepEqual(sdk.readHeader("export default 1"), { name: "", about: "", needs: [] });
});

test("describeError gives the message and the line in app.js", () => {
  const err = new TypeError("x is not a function");
  err.stack = "TypeError: x is not a function\n    at default (http://127.0.0.1:47800/a/demo/app.js:12:7)";
  assert.equal(sdk.describeError(err), "TypeError: x is not a function (app.js line 12, column 7)");
  assert.equal(sdk.describeError("plain words"), "plain words");
  assert.equal(sdk.describeError(null), "unknown error");
});

test("logText joins what od.log was given", () => {
  assert.equal(sdk.logText(["count", 3, { a: 1 }]), 'count 3 {"a":1}');
  assert.equal(sdk.logText(["x".repeat(900)]).length, 500);
});

test("labelFor maps short names to the model's labels", () => {
  assert.equal(sdk.labelFor("phone"), "cell phone");
  assert.equal(sdk.labelFor(" Laptop "), "laptop");
});

// ---- the files agree with each other

test("every model the SDK uses is pinned in vendor.json", () => {
  const vendor = JSON.parse(fs.readFileSync(path.join(WEB, "vendor.json"), "utf8"));
  for (const file of Object.values(sdk.MODELS)) {
    assert.ok(vendor.models[file], file + " is missing from vendor.json");
    assert.match(vendor.models[file], /^https:\/\/storage\.googleapis\.com\/mediapipe-models\//);
  }
  assert.equal(sdk.modelUrl("face_landmarker.task"), "/od/vendor/models/face_landmarker.task");
  assert.match(vendor.packages["tasks-vision"].version, /^\d+\.\d+\.\d+$/);
  assert.equal(vendor.packages["tasks-vision"].npm, "@mediapipe/tasks-vision");
});

test("each example opens with the three header lines and one default export", () => {
  const dir = path.join(WEB, "examples");
  const files = fs.readdirSync(dir).filter((f) => f.endsWith(".js"));
  assert.deepEqual(files.sort(), ["fingers.js", "focus.js", "phone.js"]);
  for (const file of files) {
    const source = fs.readFileSync(path.join(dir, file), "utf8");
    const lines = source.split("\n");
    assert.match(lines[0], /^\/\/ name: [a-z0-9][a-z0-9-]{1,39}$/, file);
    assert.match(lines[1], /^\/\/ about: .+/, file);
    assert.match(lines[2], /^\/\/ needs: [a-z ]+$/, file);
    const head = sdk.readHeader(source);
    assert.equal(head.name, file.replace(".js", ""));
    for (const need of head.needs) assert.ok(sdk.NEEDS.includes(need), need);
    assert.equal((source.match(/export default async function \(od\)/g) || []).length, 1, file);
  }
});

test("the shell has no inline script, which the policy would block", () => {
  const html = fs.readFileSync(path.join(WEB, "shell.html"), "utf8");
  const scripts = html.match(/<script[^>]*>/g) || [];
  assert.deepEqual(scripts, ['<script type="module" src="/od/sdk.js">']);
  assert.doesNotMatch(html, /https?:\/\//);
  assert.doesNotMatch(html, /\son[a-z]+=/);
});

test("importing the SDK outside the page has no side effects", () => {
  assert.equal(typeof globalThis.odShell, "undefined");
  assert.equal(typeof sdk.makeWhen, "function");
});

// ---- the reference a model writes mini apps against

const reference = () => fs.readFileSync(path.join(WEB, "SDK.md"), "utf8");

test("SDK.md is short enough to send with every build", () => {
  const words = reference().split(/\s+/).filter(Boolean).length;
  assert.ok(words > 800 && words < 2500, words + " words");
});

test("SDK.md names every od call the SDK has, and the things it leans on", () => {
  const text = reference();
  const calls = [
    "od.camera", "od.watch.face", "od.watch.hands", "od.watch.objects", "od.watch.gesture", "od.watch.pose",
    "od.watch.sound", "od.when", "od.every", "od.after", "od.sleep", "od.say", "od.play", "od.stop", "od.show",
    "od.status", "od.notify", "od.log", "od.store.get", "od.store.set", "od.run", "od.mediapipe.vision", "od.model", "od.onStop",
  ];
  for (const call of calls) assert.ok(text.includes(call), call + " is missing from SDK.md");
  for (const need of sdk.NEEDS) assert.ok(text.includes("`" + need + "`"), need);
  for (const file of Object.values(sdk.MODELS)) assert.ok(text.includes(file), file);
  for (const part of sdk.POSE_PARTS) assert.ok(text.includes(part), part);
  for (const sound of ["beep", "chime", "alarm"]) assert.ok(text.includes('"' + sound + '"'), sound);
  // The numbers the reference quotes are the numbers the SDK uses.
  assert.ok(text.includes("more than " + sdk.FACE_LIMITS.yaw + " degrees to a side"));
  assert.ok(text.includes("up more than " + sdk.FACE_LIMITS.up));
  assert.ok(text.includes("lowered more than " + sdk.FACE_LIMITS.down + " degrees"));
  assert.ok(text.includes("default " + sdk.DEFAULT_FPS + ", at most " + sdk.MAX_FPS));
  assert.ok(text.includes("first " + ["zero", "one", "two", "three", "four", "five"][sdk.REST_SAMPLES] + " detections"));
});

test("the whole examples in SDK.md have the header lines and one default export", () => {
  const blocks = [...reference().matchAll(/```js\n([\s\S]*?)```/g)].map((m) => m[1]).filter((b) => b.startsWith("// name:"));
  const names = [];
  for (const source of blocks) {
    const head = sdk.readHeader(source);
    names.push(head.name);
    assert.match(head.name, /^[a-z0-9][a-z0-9-]{1,39}$/);
    assert.ok(head.about.length > 0);
    for (const need of head.needs) assert.ok(sdk.NEEDS.includes(need), need);
    assert.equal((source.match(/export default async function \(od\)/g) || []).length, 1, head.name);
    assert.doesNotMatch(source, /\bimport\b|\bfetch\(|setTimeout|setInterval|document\.|window\./, head.name);
  }
  assert.deepEqual(names, ["focus-guard", "focus", "fingers", "phone"]);
});

test("every file is plain text: no long dashes, no emoji, no gradients", () => {
  const root = path.join(WEB, "..");
  const files = [
    "web/sdk.js", "web/tick.js", "web/shell.html", "web/SDK.md", "web/vendor.json",
    "web/examples/focus.js", "web/examples/fingers.js", "web/examples/phone.js",
    "webtest/devserver.mjs", "webtest/e2e.mjs", "webtest/logic.test.mjs", "webtest/package.json",
  ];
  for (const file of files) {
    const text = fs.readFileSync(path.join(root, file), "utf8");
    const odd = [...text].filter((ch) => ch.codePointAt(0) > 0x7e);
    assert.deepEqual(odd, [], file + " has characters outside plain ASCII");
    if (!file.endsWith(".mjs")) assert.doesNotMatch(text, /gradient/i, file);
  }
});
