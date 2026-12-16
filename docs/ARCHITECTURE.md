# Architecture

OpenDive is one Cargo workspace. The part that decides what happens (the core) has no operating
system code in it; each operating system is a backend behind one trait.

```
                 ┌──────────────────────────── opendive-core ───────────────────────────┐
  screen ──────▶ │ encode   listing + deltas as text                                    │
  (backend)      │ engine   observe → stream → run each line → settle → observe         │ ──▶ model
                 │ parse    reply text → actions, line by line, while it streams        │ ◀── (any)
  input  ◀────── │ resolve  ID, name, position → a point on the screen                  │
  (backend)      │ safety   block, review or allow, before a click, key or text         │
                 └──────────────────────────────────────────────────────────────────────┘
        opendive-mac          opendive-win          opendive-model         opendive-overlay
        AX tree,              UI Automation,        OpenAI-compatible,     pointer, captions,
        ScreenCaptureKit,     Desktop Duplication,  Anthropic, mock        edge glow, stop,
        CGEvent               SendInput                                    review card
```

| crate | what it is |
|---|---|
| `crates/core` | types, the text protocol, the session engine, the safety gate, a fake desktop for tests |
| `crates/mac` | macOS backend: accessibility tree, ScreenCaptureKit change stream and screenshots, CGEvent input, an event tap that tells real input from OpenDive's own |
| `crates/win` | Windows backend: UI Automation with cached reads, DXGI Desktop Duplication for change events, SendInput, low-level hooks |
| `crates/model` | model providers and the table of services |
| `crates/overlay` | the native on-screen overlay, drawn from Rust on both systems (never a web view) |
| `crates/runtime` | settings, speed tiers, key storage, health check, the command's self-update, which transcription service is used; shared by the command and the app |
| `crates/voice` | speech to action: microphone capture, pause detection, the streaming and upload recognisers, and the rule for asking the model before the words are confirmed |
| `crates/cli` | the `opendive` command, including `opendive listen` |
| `crates/app` | the desktop app: prompt bar, tray, settings, onboarding, push-to-talk, self-update |
| `crates/bench` | practice desktops with an end-state check, for timing and scoring any model |
| `tools/parity` | the watcher that follows Skydive's public release notes |
| `tools/release` | the version and update-manifest programs the release workflow runs |

## One turn, step by step

1. **Observe.** The backend reads the frontmost window's accessibility tree with batched
   attribute reads. Elements get small stable IDs. The encoder turns the snapshot into text:
   the whole listing the first time, only the changes afterwards.
2. **Ask.** The system prompt and the conversation go to the model. The prompt never changes
   within a session, so providers that cache prompts serve most of the input from cache.
3. **Run while it streams.** Each piece of the reply goes into a line parser. The moment a
   line is complete it is an action, and it runs: OpenDive does not wait for the reply to end.
4. **Resolve.** An ID is looked up in the current listing. A name is looked up on the screen as
   it is at that moment, and OpenDive waits for it if the screen is still changing. This is how
   one reply can drive through menus and dialogs that did not exist when it was written.
5. **Check.** The safety gate sees the action and the element it lands on (for a position,
   every listed element under that point), and allows it, pauses for the user, or refuses. A
   pause counts down (3 seconds by default) and then goes ahead unless the user stops it; a
   payment, a grant on a system permission prompt and `confirm` wait for an answer instead.
6. **Act.** Input is posted through the operating system and tagged, so OpenDive's own events
   are never mistaken for the user's.
7. **Settle.** The capture stream reports every screen change. OpenDive waits until changes
   start and then stop, instead of sleeping for a fixed time. An action with no visible effect
   costs only the short wait for a reaction. Without the capture stream (no Screen Recording
   permission on macOS, for example) it falls back to a fixed wait of 150 ms.
8. **Report.** When the reply ends, or an action fails, the model gets one `ok` or `fail` line
   per action and the next observation.

## Where the time goes

`opendive run --timing` prints, for every turn, the time to read the screen, to encode it, to
the model's first text and first action, and the time spent running the actions. The model row
is the range over the practice runs saved in `docs/bench`; the settle row follows from the
settings in `crates/core/src/engine.rs`.

| stage | typical | bounded by |
|---|---|---|
| read the screen | 10 to 40 ms for a native window | the app's accessibility implementation; the read stops after 80 ms or 350 elements and marks the listing `more=yes` |
| encode | under 1 ms | |
| first text from the model | 0.4 to 3.1 s hosted | the model and the service tier |
| parse and resolve an action | under 1 ms | a name that is not on screen yet is waited for, up to 2.5 s |
| post input | under 10 ms for a click or a key press | |
| settle | 40 to 150 ms | how fast the app redraws: 40 ms after the last change, 140 ms when nothing changes, 1.5 s at most per wait (25 ms, 90 ms and 1 s with `--speed fastest`); `open` and `url` allow longer |

The model's first text is the only large number. Everything in the design serves to pay it as
rarely as possible: several actions per reply, names resolved locally, waits handled locally,
and a prompt that stays cached.

## A spoken request

A spoken request goes through `crates/voice` and ends in the same engine as a typed one. The
steps overlap, so that the time from the last sound to the first action is close to the
slower of two things (the recogniser confirming the words, the model's first text) and not
their sum.

1. **Listening starts.** The microphone opens (16-bit mono at 24 kHz after resampling). The
   engine is asked to *prepare*: it reads the screen and opens its connection to the model
   service. No model request is sent. The recogniser's connection is already open: the app
   and `opendive listen` open it ahead of time and reuse it.
2. **While the person speaks,** audio streams to the recogniser (OpenAI's realtime
   transcription over a WebSocket) and partial text comes back. A local pause detector
   watches the level of the audio.
3. **The speaker stops.** The pause is noticed about 130 ms after the last sound and the
   audio so far is committed to the recogniser. With push-to-talk the released key ends the
   request; hands-free, 600 ms of silence does.
4. **Early start.** When the partial text has not changed for 250 ms, or at once when it ends
   a sentence, the prepared session is given those words and the model is asked. The session
   is *held*: its reply is parsed and its first action resolved, but nothing is shown, said or
   done. If the words change after that, the held work is parked and started again on the new
   words.
5. **Confirming the words.** The streaming recogniser's final text, and (with the double
   check on) the text of the same audio uploaded to the service's ordinary transcription
   endpoint, are compared with the words the model was started on, ignoring case and
   punctuation. The first one that agrees releases the held session, and its first action
   runs. A final text that differs throws the held work away and starts the model on the
   final words.

The invariant: the engine acts only on words a recogniser has given as final.

**Why wait 250 ms in step 4.** Measured against OpenAI on 15 December 2026: a model request
sent 100 to 250 ms after another request on the same key (cancelled or not) came back about
a second late roughly one time in six; a request on its own did not. Asking at the pause and
asking again when the last word arrived therefore gave a better median and a stall in a
noticeable share of requests. Waiting until the words look finished sends one request. The
constants are `SETTLE_MS` and `MID_REQUEST_STARTS` in `crates/voice/src/spec.rs`.

Without a streaming recogniser (any service other than OpenAI today) steps 2 and 4 fall
away: the finished recording is uploaded and the model is asked when its text arrives. The
screen has still been read and the connections opened while the person spoke.

`cargo run --release -p opendive-voice --example speech_bench` times all of this against
recordings; the README table comes from it.

## Threads

- The engine runs on a tokio runtime. Backend calls that block (snapshot, input, screenshot) run
  on the blocking pool.
- The backend owns its own threads: the capture stream's queue and the event tap's run loop on
  macOS; the UI Automation thread, one capture thread per display and the hook thread on
  Windows.
- The overlay draws on the main thread on macOS and on its own UI thread on Windows. Sending it
  a command never blocks.

## Safety model

Safety does not depend on the model behaving. Three things are enforced in code, outside the
model's reach:

1. The gate (`crates/core/src/safety.rs`) runs before every action that touches the computer:
   click, typed text, key press, scroll, hover, drag, app launch and address.
2. User input is detected by the operating system hook, not inferred.
3. Stop is a cancellation token checked between every action and inside every wait.

The rules for sending, deleting, paying and granting read the name of the control a click
lands on, however the target is written. A target found by ID or by name is that control. A
click at a position (`@x,y`, `img@x,y`) is judged by every element of the listing whose
rectangle contains the point, and the strictest result counts. The click that `type T "text"`
makes to focus T is judged as a click on T as well as by the typing rules.

The gate has limits. Its rules are lists of English words and of application names, so a
control whose name does not say what it does is not caught, and neither is a picture or a
piece of text that acts as a button (the name rules read buttons, links, menu items, check
boxes, rows, cells and elements of no known kind). A position is judged only by what the
listing shows there: a control outside the listed window, one with no accessibility
information, or one left out because the listing was cut short is not seen. A key press is
judged by the key, not by the button it presses: Enter is reviewed in a terminal and next to a
send-like button, not on a focused or default button named Pay. No rule reads what a drag
picks up or where it drops it. A review that is not for a payment, a system permission prompt
or `confirm` goes ahead by itself when its countdown ends (3 seconds by default;
`review_seconds = 0` waits for an answer).

See [PROTOCOL.md](PROTOCOL.md) for what the model sees and sends.
