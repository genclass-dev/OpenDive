# Writing an OpenDive mini app

A mini app is one JavaScript module. It runs in a page on the person's own computer, keeps
running, and reacts to what the camera or the microphone picks up. It uses MediaPipe on the
device. No language model is called while it runs.

## The file

```js
// name: focus-guard
// about: Says "Do your work" when you look away from the screen
// needs: camera sound

export default async function (od) {
  // your code
}
```

- Line 1, `// name:` lowercase letters, digits and dashes, 2 to 40 characters.
- Line 2, `// about:` one line that says what it does.
- Line 3, `// needs:` what it uses, separated by spaces, from this list only:
  - `camera`: `od.camera`, `od.watch.face`, `.hands`, `.objects`, `.gesture`, `.pose`, `od.mediapipe.vision`
  - `microphone`: `od.watch.sound`
  - `sound`: `od.say`, `od.play`
  - `notify`: `od.notify`
  - `computer`: `od.run`
- Then the module, with one `export default async function (od)`.

Using something that the needs line does not list stops the mini app with an error.

The function is called once, when the person presses Start. It can set up watchers and timers
and return. The mini app keeps running until the person presses Stop.

## Reply format

Reply with the file and nothing else: the three comment lines, then the module. No Markdown
fence, no explanation before or after.

## What a mini app cannot do

- No network. `fetch`, `XMLHttpRequest`, `WebSocket`, WebRTC and loading anything from another
  address are blocked. A mini app cannot send what it sees or hears anywhere.
- No `import` and no `import()`. Everything comes through `od`.
- No `eval` and no `new Function`.
- Do not touch `document`, `window`, `navigator`, `location` or `localStorage`. Use `od.show`,
  `od.status` and `od.store`. There is no other way to draw on the page.
- Do not use `setTimeout`, `setInterval` or `requestAnimationFrame`. Browsers slow them down
  when the page is behind another window. Use `od.every`, `od.after` and `od.sleep`.
- If your code throws, the mini app stops and the error is shown. Catch what you expect.

## Watchers

Each watcher is `od.watch.<kind>(fn, opts)`. `fn(state)` is called after every detection.
It returns `{ state, stop() }`: `state` is the latest state, or `null` before the first
detection. `fn` may be left out when you only read `.state`: `od.watch.face()` and
`od.watch.face(opts)` both work.

Every watcher takes `opts.fps`: detections a second, default 4, at most 30. Keep it low.
The options of the first call for a kind are the ones used.

A watcher callback runs several times a second. Do not speak or play a sound straight from
it. Use `od.when` to react once something has lasted a moment.

### od.watch.face(fn, opts)

| field | meaning |
|---|---|
| `present` | a face is in view |
| `away` | not looking at the screen: head turned more than 25 degrees to a side, or tilted up more than 30, or eyes turned aside, or no face |
| `down` | head lowered more than 15 degrees, or eyes lowered, as when reading a phone. `false` when there is no face |
| `yaw` `pitch` `roll` | degrees. yaw is positive toward the person's left, pitch is positive up, roll is positive toward the person's left shoulder |
| `eyesClosed` `mouthOpen` `smiling` | booleans |
| `blendshapes` | MediaPipe's 52 scores from 0 to 1 by name, such as `jawOpen`, `eyeBlinkLeft`, `browInnerUp` |
| `landmarks` | 478 points `{ x, y, z }`, x and y from 0 to 1 across the picture. Empty when there is no face |

"Looked away or down" is `state.away || state.down`.

yaw and pitch are measured from the resting pose: how the person held their head in the
first five detections after Start. `opts.rest: false` measures from the camera instead.
`opts.yaw`, `opts.down`, `opts.up` (degrees) and `opts.eyesSide`, `opts.eyesDown` (0 to 1)
change the limits.

### od.watch.hands(fn, opts)

`state`: `count` (hands in view), `fingers` (raised fingers on all hands together), and
`hands`, a list of `{ side, fingers, up, pinch, landmarks }`:

- `side`: `"left"` or `"right"`, the person's own hand
- `fingers`: 0 to 5
- `up`: `{ thumb, index, middle, ring, pinky }`, booleans
- `pinch`: thumb tip and index tip together
- `landmarks`: 21 points `{ x, y, z }`

`opts.max`: how many hands to look for, default 2, at most 4.

### od.watch.gesture(fn, opts)

`state`: `name`, `score` (0 to 1), `hands` (a list of `{ side, name, score, fingers, landmarks }`)
and `is(name)`.

`name` is `""` or one of `Closed_Fist`, `Open_Palm`, `Pointing_Up`, `Thumb_Down`, `Thumb_Up`,
`Victory`, `ILoveYou`. `state.is("thumb up")` is true when any hand shows it. Case, spaces
and underscores do not matter. `opts.max` as for hands.

### od.watch.objects(fn, opts)

`state`: `items`, a list of `{ label, score, box }` with `box` as `{ x, y, width, height }`
in fractions of the picture, and `has(label, minScore)`, true when something with that label
is in view. `minScore` defaults to 0.

`opts.labels`: look only for these. `opts.minScore`: default 0.35. `opts.max`: default 10.

Labels: person, bicycle, car, motorcycle, airplane, bus, train, truck, boat, traffic light,
fire hydrant, stop sign, parking meter, bench, bird, cat, dog, horse, sheep, cow, elephant,
bear, zebra, giraffe, backpack, umbrella, handbag, tie, suitcase, frisbee, skis, snowboard,
sports ball, kite, baseball bat, baseball glove, skateboard, surfboard, tennis racket,
bottle, wine glass, cup, fork, knife, spoon, bowl, banana, apple, sandwich, orange,
broccoli, carrot, hot dog, pizza, donut, cake, chair, couch, potted plant, bed, dining
table, toilet, tv, laptop, mouse, remote, keyboard, cell phone, microwave, oven, toaster,
sink, refrigerator, book, clock, vase, scissors, teddy bear, hair drier, toothbrush.
`"phone"` works for `"cell phone"`.

### od.watch.pose(fn, opts)

`state`: `present`, `parts`, `landmarks` (33 points in the picture) and `world` (33 points
in metres). `parts` holds each point by name as `{ x, y, z, visibility }`: nose,
left_eye_inner, left_eye, left_eye_outer, right_eye_inner, right_eye, right_eye_outer,
left_ear, right_ear, mouth_left, mouth_right, left_shoulder, right_shoulder, left_elbow,
right_elbow, left_wrist, right_wrist, left_pinky, right_pinky, left_index, right_index,
left_thumb, right_thumb, left_hip, right_hip, left_knee, right_knee, left_ankle,
right_ankle, left_heel, right_heel, left_foot_index, right_foot_index. Left and right are
the person's own. y grows downward.

### od.watch.sound(fn, opts)

The microphone. `state`: `level` (loudness from 0 to 1) and `loud` (`level >= opts.loud`).
`opts.loud`: default 0.1. `opts.fps`: default 10.

## Reacting

### od.when(test, opts, onStart, onEnd)

Calls `test()` about ten times a second.

- `onStart()` runs once `test()` has been true for `opts.for` milliseconds without a break.
- With `opts.repeat`, `onStart()` runs again every that many milliseconds while `test()`
  stays true.
- `opts.gap` is the least time between two `onStart()` calls, also when `test()` went false
  in between. Use it so a nag never comes more often than you want.
- `onEnd()` runs when `test()` turns false after an `onStart()`.

`opts` may be `{}`. `onEnd` may be left out. Returns `{ active, stop() }`.

### Timers

- `od.every(ms, fn)` calls `fn` every `ms`. Returns `{ stop() }`.
- `od.after(ms, fn)` calls `fn` once. Returns `{ stop() }`.
- `await od.sleep(ms)` waits.

## Sound

- `od.say(text, opts)` speaks with the system voice. Returns a promise that resolves when it
  has been said. `opts`: `rate` (0.5 to 2), `pitch` (0 to 2), `volume` (0 to 1), `voice`
  (part of a voice name), `lang` (such as `"en-US"`). Words that are already being said are
  not queued a second time.
- `od.play(src, opts)` plays `"beep"`, `"chime"`, `"alarm"`, or a clip `"files/<name>"`. Use
  a clip only when you were told the file exists. `opts`: `volume` (0 to 1), `loop`.
  Returns `{ stop(), done }`, where `done` is a promise.
- `od.stop()` silences all speech and sounds. It does not stop the mini app.

## The page

- `od.show(text)` shows large text. `od.show("")` clears it.
- `od.status(text)` sets the small status line.
- `od.notify(title, body)` shows a system notification, or shows it on the page when
  notifications are not allowed.
- `od.log(...values)` adds a line to the log.

## Keeping values

`od.store.get(key)` returns what was saved, or `undefined`. `od.store.set(key, value)` saves
a value that JSON can hold. Values stay on this computer between runs.

## Using the computer

`await od.run(task)` asks OpenDive to carry out a task on the computer, described in words.
It resolves to `{ ok: true, summary }`, or `{ ok: false, why }` when the person has not
allowed this mini app to do that. It does not throw.

## Cleaning up

`od.onStop(fn)` runs `fn` when the person presses Stop. Watchers, timers and sounds made
through `od` stop by themselves.

## Raw MediaPipe

For what the watchers do not cover:

- `await od.camera()` gives `{ video, stop() }`. `video` is the camera picture as a video
  element that MediaPipe tasks accept. `stop()` turns the camera off, for watchers too.
- `await od.mediapipe.vision()` gives `{ vision, fileset }`: the `@mediapipe/tasks-vision`
  1.4.0 module and the fileset its tasks are created with.
- `od.model(name)` gives the address of a model. These exist: `face_landmarker.task`,
  `hand_landmarker.task`, `gesture_recognizer.task`, `efficientdet_lite0.tflite`,
  `pose_landmarker_lite.task`.

```js
const { vision, fileset } = await od.mediapipe.vision();
const cam = await od.camera();
const task = await vision.HandLandmarker.createFromOptions(fileset, {
  baseOptions: { modelAssetPath: od.model("hand_landmarker.task") },
  runningMode: "VIDEO",
  numHands: 4,
});
od.every(250, () => {
  const result = task.detectForVideo(cam.video, performance.now());
  od.status(result.landmarks.length + " hands");
});
od.onStop(() => task.close());
```

## Examples

```js
// name: focus
// about: Says "Do your work" when you look away from the screen or down at your phone
// needs: camera sound

export default async function (od) {
  const face = od.watch.face();
  od.when(
    () => face.state !== null && (face.state.away || face.state.down),
    { for: 1500, repeat: 6000, gap: 6000 },
    () => {
      od.status("Looking away");
      od.say("Do your work");
    },
    () => {
      od.stop();
      od.status("Watching");
    },
  );
}
```

```js
// name: fingers
// about: Shows how many fingers you hold up
// needs: camera

export default async function (od) {
  let shown = -1;
  od.watch.hands(
    (hands) => {
      if (hands.fingers === shown) return;
      shown = hands.fingers;
      od.show(String(shown));
    },
    { fps: 8 },
  );
}
```

```js
// name: phone
// about: Chimes and tells you to put the phone down when a phone is in view
// needs: camera sound

export default async function (od) {
  const objects = od.watch.objects({ labels: ["phone"], minScore: 0.4 });
  od.when(
    () => objects.state !== null && objects.state.has("phone"),
    { for: 1000, repeat: 10000, gap: 10000 },
    () => {
      od.show("Put the phone down");
      od.play("chime");
      od.say("Put the phone down");
    },
    () => od.show(""),
  );
}
```
