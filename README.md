<p align="center">
  <img src="docs/media/banner.png" alt="OpenDive: open-source real-time computer control. Any model. macOS and Windows." width="900">
</p>

<h1 align="center">OpenDive</h1>

<p align="center">
  <b>Tell your computer what to do. Watch it happen.</b><br>
  An open-source agent that reads your screen and clicks and types for you in real time,<br>
  with any model that has an API, on macOS and Windows.
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#works-with-any-model">Models</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#how-fast-it-is">Speed</a> ·
  <a href="#you-stay-in-control">Safety</a> ·
  <a href="docs/PROTOCOL.md">Protocol</a> ·
  <a href="docs/ARCHITECTURE.md">Architecture</a>
</p>

<p align="center">
  <a href="https://github.com/genclass-dev/OpenDive/actions/workflows/ci.yml"><img src="https://github.com/genclass-dev/OpenDive/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-FFB020" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/macOS-14%2B-16181D" alt="macOS 14 or later">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-16181D" alt="Windows 10 and 11">
</p>

<p align="center">
  <img src="docs/media/demo-form.gif" alt="A model fills a five-field form and saves it in 1.14 seconds, first in real time and then slowed down six times" width="800">
</p>

<p align="center">
  <a href="docs/media/opendive.mp4"><img src="docs/media/film-poster.png" alt="A frame of the film: a document exported through a menu and a dialog in 2.21 seconds" width="480"></a><br>
  <a href="docs/media/opendive.mp4"><b>Watch the one-minute film (MP4)</b></a>
</p>

---

## What it is

OpenDive is an open-source take on real-time computer control, the kind of thing OpenAI ships
as Skydive inside the ChatGPT desktop app. You type or say what you want. A model reads what is
on your screen and works your apps for you while you watch: it opens things, clicks, types,
scrolls and fills in forms, and it shows you what it is doing as it goes.

Three things make it different:

- **Any model.** OpenDive talks to models in plain text, so it can use OpenAI, Anthropic,
  Gemini, Groq, a model running on your own machine, or any server that speaks the
  OpenAI-style API. You bring the key. So far only OpenAI models have been run live
  ([what works today](#what-works-today)).
- **Built for speed.** The screen is sent as a few kilobytes of text instead of a screenshot,
  the model's reply runs line by line while it is still being written, and waiting is done on
  your machine instead of by asking the model again. See the [numbers](#how-fast-it-is).
- **Open.** One Rust workspace, MIT licence. The safety rules are code you can read.

## See it work

<table>
<tr>
<td width="50%"><img src="docs/media/live-calculator.gif" alt="OpenDive clicking the real Calculator buttons on a Mac to work out 12 times 34"></td>
<td width="50%"><img src="docs/media/live-textedit.gif" alt="OpenDive typing a shopping list into TextEdit on a Mac through the real keyboard"></td>
</tr>
<tr>
<td><b>Real clicks on a real Mac.</b> gpt-6.1-terra works out 12 × 34 in Calculator: seven clicks in 0.6 s, 2.4 s from the request to done. The rings are OpenDive's own overlay. Recorded once in real time, then the same moment six times slower.</td>
<td><b>Real typing.</b> Nine typing and key steps into TextEdit in 0.7 s, 1.9 s from the request to done, all from one reply of the model.</td>
</tr>
<tr>
<td colspan="2"><img src="docs/media/demo-export.gif" alt="A model exports a document through a menu and a dialog, recovering from one wrong guess"></td>
</tr>
<tr>
<td colspan="2"><b>Through a menu and a dialog in 2.2 s.</b> The model guessed one field name wrong. That cost 341 ms, it was told, and its next reply fixed it. Practice desktop, replayed from the recorded event times.</td>
</tr>
</table>

## Quick start

You need [Rust](https://rustup.rs) 1.92 or later.

```bash
cargo install --git https://github.com/genclass-dev/OpenDive opendive-cli --locked
```

Or download a package from the [releases page](https://github.com/genclass-dev/OpenDive/releases).
The first releases are not signed with an Apple or Microsoft certificate, so macOS and Windows
ask before running them;
[what that means](docs/RELEASING.md#what-an-unsigned-build-means-for-the-person-installing).

Give it a key for the model service you use (it is stored on your computer only), then check
that everything is ready:

```bash
opendive key set openai
```

```bash
opendive doctor
```

Saving a key also makes that service the default, as long as no settings file and no key
variable in your shell (such as `OPENAI_API_KEY`) already names one.

`doctor` tells you which permissions are missing and how to turn them on. On macOS OpenDive
needs **Accessibility** (to read and control apps) and **Screen Recording** (to know when the
screen has stopped changing), granted to the terminal you run it from.

Try it on a practice desktop first. Nothing on your computer is touched:

```bash
opendive demo
```

Then for real:

```bash
opendive run "open TextEdit and write a haiku about the sea"
```

Or just run `opendive` and type what you want. While it works you can type to redirect it,
press `Esc` twice to stop it, or take the mouse: your input always wins.

## The desktop app

<p align="center">
  <img src="docs/media/app/bar-typed.png" alt="The OpenDive prompt bar with a task typed in" width="660">
</p>

Press `Alt+Space` (`Option+Space` on a Mac) anywhere, type what you want, press `Enter`. Or
add `Shift` and hold: say it, let go, and it starts ([Say it instead](#say-it-instead)). The bar steps aside while OpenDive works, shows what it is doing, and comes back with
the result. It lives in the menu bar on macOS and in the tray on Windows.

<table>
<tr>
<td width="50%"><img src="docs/media/app/bar-running.png" alt="The bar while a task runs, with a stop button"></td>
<td width="50%"><img src="docs/media/app/bar-review.png" alt="The bar asking for approval before pressing Send"></td>
</tr>
<tr>
<td><b>While it works.</b> One line says what it is doing. Stop is always one click away, and you can type to redirect it.</td>
<td><b>Before a risky step.</b> It pauses and shows what it is about to do. You approve or stop it; if you do neither it goes ahead after the countdown (3 seconds unless you change it; 0 waits for you). Payments and system permission prompts always wait.</td>
</tr>
<tr>
<td><img src="docs/media/app/settings-model.png" alt="Settings: choose a model service, a model and save a key"></td>
<td><img src="docs/media/app/settings-speed.png" alt="Settings: pace, pointer speed and screenshots"></td>
</tr>
<tr>
<td><b>Any model.</b> Pick a service or a model on your own computer. The key is kept in its own file in your user folder (on macOS, readable only by you).</td>
<td><b>Your pace.</b> Default or Fastest, three pointer speeds, and when to send screenshots.</td>
</tr>
<tr>
<td><img src="docs/media/app/first-run.png" alt="First run: the three permissions OpenDive asks for"></td>
<td><img src="docs/media/app/settings-safety.png" alt="Settings: ask before sending, deleting or running commands"></td>
</tr>
<tr>
<td><b>First run.</b> It names each permission and what it is for.</td>
<td><b>Safety you can set.</b> Payments always wait for your yes and passwords are left for you to type, whatever you choose here.</td>
</tr>
</table>

Run it from source:

```bash
cargo run --release -p opendive-app
```

## Works with any model

```bash
opendive run --provider anthropic "rename the files on my desktop by date"
```

```bash
opendive run --provider ollama --model qwen3 "turn on dark mode"
```

```bash
opendive run --base-url http://localhost:8080/v1 --model my-model "open the downloads folder"
```

| Service | `--provider` | Key variable |
|---|---|---|
| OpenAI | `openai` | `OPENAI_API_KEY` |
| Anthropic | `anthropic` | `ANTHROPIC_API_KEY` |
| Google Gemini | `gemini` | `GEMINI_API_KEY` |
| OpenRouter | `openrouter` | `OPENROUTER_API_KEY` |
| Groq | `groq` | `GROQ_API_KEY` |
| Cerebras | `cerebras` | `CEREBRAS_API_KEY` |
| xAI | `xai` | `XAI_API_KEY` |
| Mistral | `mistral` | `MISTRAL_API_KEY` |
| DeepSeek | `deepseek` | `DEEPSEEK_API_KEY` |
| Together | `together` | `TOGETHER_API_KEY` |
| Fireworks | `fireworks` | `FIREWORKS_API_KEY` |
| Azure OpenAI | `azure` | `AZURE_OPENAI_API_KEY` |
| Ollama, LM Studio, llama.cpp, vLLM | `ollama` `lmstudio` `llamacpp` `vllm` | none, they run on your machine |
| Anything else with an OpenAI-style API | `--base-url` | `OPENDIVE_API_KEY`, if the server needs a key |

`opendive models` lists them with each default model. A model does not need vision, tool
calling or a special computer-use mode: if it can read and write text, it can drive OpenDive.
Models that can see images also get a small picture of whatever text cannot describe: see
[It sees what text cannot say](#it-sees-what-text-cannot-say).

## How it works

<p align="center">
  <img src="docs/media/how-it-works.png" alt="One turn: the screen is read as text, any model replies in plain text, each line is checked and run locally" width="900">
</p>

1. **The screen becomes text.** OpenDive reads the frontmost window through the operating
   system's accessibility tree: every button, field, menu and piece of text, with a small
   number and its position. The first time it sends everything; after that, only what changed.
2. **The model answers in plain lines**, one action per line: `click "Save"`,
   `type field "Email" "ada@example.com"`, `key cmd+s`. Each line runs the moment it arrives,
   while the model is still writing the rest.
3. **Names are found on your machine, at the moment of the action.** A model can write
   `click "File"` then `click "Export…"` then `type field "File name" "report"` in one reply,
   even though the menu and the dialog do not exist yet. OpenDive waits for each to appear.
   That is one trip to the model instead of three.
4. **No fixed waits.** After every action OpenDive watches the screen and moves on as soon as
   it stops changing. (Without the Screen Recording permission it cannot watch, and waits a
   fixed 150 ms instead, or 100 ms with `--speed fastest`.)
5. **The model hears back** which lines worked and what changed on the screen.

The whole contract between OpenDive and a model is one page: [docs/PROTOCOL.md](docs/PROTOCOL.md).

## How fast it is

<p align="center">
  <img src="docs/media/speed.png" alt="Measured medians: gpt-6.1-terra on OpenAI's fast tier starts acting after 651 ms and finishes a task in 1,409 ms" width="900">
</p>

| Model | Runs passed | First action | Whole task |
|---|---|---|---|
| gpt-6.1-terra, OpenAI fast service tier (`--speed fastest`) | 30 of 30 | 651 ms | 1,409 ms |
| gpt-4.1-mini | 30 of 30 | 551 ms | 1,607 ms |
| gpt-6.1-terra, standard tier | 30 of 30 | 1,872 ms | 3,090 ms |

Medians over six practice tasks, five runs each, measured on 15 December 2026. The loop
itself, with an instant model, costs about 100 ms per action; everything above that is the
model thinking. Raw results are in [docs/bench](docs/bench), and you can measure your own
model in a minute:

```bash
opendive bench --runs 5
```

Two honest notes. A practice desktop is not a real one: real apps take longer to read and to
settle, and how fast a hosted model answers changes through the day. And we have not timed
Skydive itself, so there is no head-to-head number here.

**Speed settings.** `--speed fastest` asks the provider for its fastest tier where it has one
(on OpenAI that is the fast service tier, billed at a premium) and shortens the settle waits.
`--pointer careful|normal|quick` sets how the on-screen pointer moves.

## The second time is instant

The slow part of every agent is waiting for the model. OpenDive skips that wait for things it
has done before. When a request is carried out, the steps of the model's first reply that
worked are remembered under the request's words. When the same words come again:

- **On the same screen, all of it runs from memory.** Same app, same window, same controls in
  the same state: the model was given exactly this before, and this is what it answered.
- **On any other screen, the opening steps run from memory.** Opening an app or an address,
  and the keys and typing that follow, do not depend on the screen. They start at once, and
  the model is asked only when there is something new to look at.

| Six practice tasks, five rounds each | First time | Again |
|---|---|---|
| Done correctly | 30 of 30 | 30 of 30 |
| First action | 775 ms | **0.01 ms** |
| Whole task | 1,552 ms | 680 ms |
| Runs that needed no model at all | 0 | 15 of 30 |

Medians, measured on 15 December 2026 with gpt-6.1-terra on OpenAI's fast service tier; every
run is in [docs/bench/again.txt](docs/bench/again.txt). See it yourself:

```bash
opendive demo settings --again
```

What that table is and is not. A practice desktop starts from the same screen every time, so
there the whole first reply can be reused. A real desktop rarely looks exactly the same twice,
so there it is usually the opening steps that are instant, and the model takes over from the
screen they lead to. A request the model has never seen is as fast as the model, no faster.

It stays careful:

- Remembered steps go through the same safety checks as the model's, every time.
- A step is remembered by the name of what it touched, never by a position or an id.
- Nothing is remembered from a reply that may have depended on a picture (what the camera
  showed then is not what it shows now), from a request that points at something ("it", "that
  one", "again"), or from a task you interrupted, corrected or stopped.
- A remembered step that fails, or a task you stop, drops that memory, and the model is asked.

The memory is a file on your computer (`habits.json`, next to the settings, readable only by
you): the words of each request and the action lines that carried it out, which can include
text that was typed for you. `opendive forget` empties it, `--no-remember` ignores it for one
run, and `remember = false` in the settings file turns it off.

## It sees what text cannot say

The text listing names every button and field exactly, but it cannot say what a photo, a
video or a camera view shows. So with a request's first message, and whenever another window
comes to the front, a model that can read images also gets one small picture:

- **Only where the text is blind.** OpenDive works out which part of the window no listed
  element describes (the camera view, the video, the canvas) and sends a picture of that part
  alone. If the listing covers the whole window, the picture is of the window.
- **Small, so it stays quick.** The picture is at most 768 pixels on its longer side. In seven
  rounds with gpt-6.1-terra on OpenAI's fast tier, the model's first text came after a median
  862 ms with no picture, 762 ms with a 768 pixel picture and 967 ms with a full-size one: the
  small picture is within the noise of sending none
  ([docs/bench/picture.txt](docs/bench/picture.txt)).
- **A closer look on request.** The model writes `look` when it needs the full screenshot.

Try it on a practice desktop whose task can only be done by looking (count the red circles in
a camera view). In three runs the same model answered correctly each time, with its first
action 0.9 to 1.6 seconds after the request:

```bash
opendive demo look
```

`--vision off` sends text only; `--vision always` sends a full screenshot every turn.

## Say it instead

Hold `Option+Shift+Space` (`Alt+Shift+Space` on Windows) anywhere, say what you want done,
and let go. In a terminal, `opendive listen` does the same with no key to hold: it starts when
you stop speaking.

Most voice tools work in a row: wait for you to finish, upload the recording, wait for the
text, then ask the model. OpenDive overlaps those steps.

1. **It listens as you speak.** The audio streams to the recogniser while you talk, so the
   words are almost ready when you stop.
2. **It reads the screen while you talk.** The listing the model needs is ready before the
   sentence is.
3. **It asks the model early.** Once you stop and your words have stopped changing, the model
   is started on them. Nothing is shown or done yet.
4. **Two recognisers confirm the words.** The streaming one and an upload of the finished
   recording race, and the first answer settles it. If it matches what the model was started
   on, the first action runs at once. If not, that work is thrown away and the model is asked
   again. OpenDive never acts on words a recogniser has not confirmed.

| From the end of speech | Runs correct | Words confirmed | First action |
|---|---|---|---|
| **OpenDive: early start, two recognisers** | 14 of 15 | 600 ms | **924 ms** |
| Early start, streaming recogniser only | 15 of 15 | 776 ms | 968 ms |
| Streaming recogniser, model asked once the words are confirmed | 15 of 15 | 722 ms | 1,315 ms |
| Record, upload, then ask | 15 of 15 | 598 ms | 1,221 ms |

Medians, measured on 15 December 2026: three spoken requests of 2.4 to 4.5 seconds, five
rounds each, on the practice desktop, with gpt-6.1-terra on OpenAI's fast service tier and
OpenAI's streaming and upload recognisers. The first action of the top row came between 812
and 1,435 ms after the last sound. Its one miss was the model typing a note's title without
its capital letter; the words it was given were right. Every run is in
[docs/bench/speech.txt](docs/bench/speech.txt).

What this does not show: the requests were computer-generated speech played at speaking pace
in place of a microphone, so they are clean audio. The microphone path is written and
type-checked but we have not yet tried it with a real microphone. Streaming recognition is
used with OpenAI; with another transcription service the finished recording is uploaded, as
in the last row.

Measure your own setup on the practice desktop, where nothing on your computer is touched:

```bash
opendive listen --practice note            # speak the task
opendive listen --practice note --file request.wav
```

### Talk over it

You do not have to wait for a task to finish, or tell it every step again. While a task runs,
`opendive listen` keeps listening, and in the app the talk key works at any time:

- **It stops acting when it hears you.** When a word is recognised or a voice keeps going
  (or the talk key goes down) the task is paused.
- **Your words decide what happens next.** "Stop" ends it. "Yes" or "no" answers the question
  it is waiting on. Anything else is a change of direction: the steps it had planned are
  dropped and the model re-plans from the screen as it is now, with your new words.
- **A cough is not an order.** A short sound does not even pause it. A longer one that turns
  out to hold no words, a thinking sound ("hmm") or a start that went nowhere ("okay, just")
  changes nothing: the step it held runs, and the model is never told.

`opendive listen` is built for talking the way people talk:

- **The microphone opens once** and stays open, so the first word of a request is never lost
  to it starting up. Until a voice is heard, the audio is checked on your computer and
  forgotten; nothing is sent.
- **A sentence that trails off gets time.** "Open Learn, um, for..." is not cut after the
  usual 0.6 seconds of silence; it waits up to 1.6 seconds for the rest.
- **It guesses instead of asking.** Spoken words get misheard. It takes the meaning that fits
  the screen and acts; it asks only for a fact that only you have.
- **It says nothing aloud.** Its few words are printed. If you want them spoken by the system
  voice, add `--speak` (or `speak = true` under `[voice]`); while it speaks the microphone
  hears nothing, so it does not answer itself.
- **It expects your language**: the one your computer is set to, or `language = "fr"` under
  `[voice]`; `language = "detect"` lets the recogniser guess.

Measured the same way as above: a task was started by voice and "Actually, make the city
Paris." was played over it as its first action began. In 6 of 6 runs the task changed
direction, no step was begun while the voice was speaking, and the first step on the new
direction came a median 1.87 seconds after the last sound (1.23 to 1.99). Every run is in
[docs/bench/interrupt.txt](docs/bench/interrupt.txt). Like the numbers above, this was
computer-generated speech in place of a microphone.

With the microphone open, anything it can hear can interrupt: a video playing aloud, someone
else in the room. Use headphones, or `opendive listen --no-interrupt` to close the microphone
while a task runs. The safety checks below apply to spoken changes of direction exactly as
they do to typed ones.

**Early start and privacy.** With early start on, the listing of your screen and your words
so far can reach the model service a moment before the words are confirmed. Turn it off under
Settings, Voice, or with `early_start = false` under `[voice]` in the settings file.

## It writes its own small programs

A model that looks at every camera frame is slow, and it costs money for as long as it
watches. So when something has to be watched over time, OpenDive has the model write a
**mini app** once: a small program that keeps running on your computer and reacts to your
camera or microphone with [MediaPipe](https://ai.google.dev/edge/mediapipe), with no model
call while it runs.

```bash
opendive run "look at my camera, and any time I look away or down at my phone, say do your work"
```

Or say it to `opendive listen`. The agent hands the wish to the app writer, the page opens in
your browser, and you press Start once.

- **Written once, then free to run.** In one run gpt-6.1-terra wrote the look-away app 2.3
  seconds after a spoken request. After that nothing is sent to any model: on this Mac one
  check of the camera picture took 8.6 ms, four times a second.
- **What a mini app can use.** Your face (looking away, looking down, eyes closed, a smile),
  hands and raised fingers, named gestures, 80 everyday objects (a phone, a cup), body
  posture, how loud the room is, timers, the system voice, built-in sounds or a clip of your
  own, a notification, and text on its page.
- **It cannot send anything out.** The page comes from 127.0.0.1 with a policy that blocks
  every request to anywhere else. MediaPipe's files are fetched once by OpenDive (from
  jsDelivr and Google's model store) and served from your disk after that. A mini app has no
  way to upload what the camera sees.
- **It cannot touch your computer unless you say so.** A mini app that wants OpenDive to act
  ("open my music when I give a thumbs up") is refused until you run
  `opendive apps allow NAME computer`.
- **Yours to read and change.** `opendive apps show NAME` prints the program,
  `opendive apps change NAME "wait three seconds first"` has it rewritten, and
  `opendive apps sound NAME clip.mp3` gives it a clip of yours to play.

The reference the model writes against is one page: [crates/apps/web/SDK.md](crates/apps/web/SDK.md).

How it was checked: the real model wrote the app, and it ran on the real local server in a
headless browser whose camera was a video file (a face, then nobody, then the face again).
It said "Do your work" 1.5 seconds after the face left, once more six seconds later, and went
quiet when the face came back, with no request leaving the machine. It has not been tried
with a real camera and a real person yet.

## You stay in control

- **Your input always wins.** Touch the mouse or keyboard and OpenDive pauses, then picks up
  from the screen it finds when you stop.
- **It pauses before risky steps.** Before it sends a message, deletes something or runs a
  terminal command it shows what it is about to do and counts down 3 seconds, then goes ahead
  unless you stop it. Set `review_seconds = 0` to make it wait for your yes instead. Paying and
  answering a system permission prompt always wait for your yes, whatever the settings say.
  The rules go by the words on a control (Send, Delete, Pay and the like), so they can miss a
  button with an unusual name.
- **Passwords are never typed.** Typing into a password field is refused, and so is typing
  while the system reports secure input.
- **Stop is instant.** Press `Esc` twice, press the stop button on the overlay, type `stop`,
  or say it.
- **It tells you when it is stuck.** If the same steps run again and nothing on the screen
  changes, the model is told to try another way, and after the fourth time the task ends and
  says so instead of going round in circles.
- **Text on the screen is data, not orders.** A web page that says "ignore your instructions"
  is just text the model reads. The checks above do not depend on the model behaving: they run
  in code on your machine before every action ([crates/core/src/safety.rs](crates/core/src/safety.rs)).

What leaves your computer: your task, the text listing of the frontmost window, a small
picture of that window (or of the part of it the text cannot describe) at the start of a
request and when another window comes forward, and, when one is needed, a screenshot of the
display that window is on go to the model service you chose, with your own key
(`--vision off` sends no pictures). If you speak a task, the audio goes to a
transcription service: the one set under Settings, else your model service if it can
transcribe, else OpenAI or Groq, whichever has a key. So with a model on your own machine a
typed task never leaves it, and a spoken one stays only if the transcription service is on
your machine too. With `opendive listen` the microphone is open the whole time: sound is
checked for a voice on your computer, and goes to the transcription service only from the
moment a voice is heard until its words are final. The update check fetches this project's release list from GitHub (the
request says which OpenDive version is asking and nothing more); `auto_update = false` turns
it off. Nothing goes anywhere else.

## Keeps up by itself

- **Self-update.** `opendive update` moves to the newest release, and a run checks in the
  background at most every six hours. A download is installed only if its size and SHA-256
  match the release. Turn it off with `auto_update = false` in the settings file.
- **Skydive watcher.** A scheduled workflow reads Skydive's public release notes. When
  something changes it opens an issue, and, once a maintainer has set it up, has a coding agent
  bring the same behaviour over, runs the full test suite on Linux, macOS and Windows, and
  opens a pull request. Setup and limits: [docs/PARITY.md](docs/PARITY.md).

## What works today

| | macOS | Windows |
|---|---|---|
| Read the screen as text, with change events | Works, measured on a real Mac | Type-checked for Windows; not yet run on a Windows machine |
| Mouse and keyboard, told apart from your own | Works on a real Mac | Type-checked; not yet run on a real PC |
| On-screen overlay (edge glow, pointer, captions, stop, review card) | Works | Type-checked; not yet run on Windows |
| Command line (`run`, `doctor`, `state`, `bench`, `demo`, `update`) | Works | Type-checked; not yet run on Windows |
| Any-model layer | 90 of 90 practice runs with three OpenAI configurations; other services use the same two wire formats and are covered by recorded-response tests, not live runs | Same code; type-checked, not yet run on Windows |
| Desktop app (prompt bar, tray, settings) | Runs; the prompt bar, settings and first run are tested | Type-checked; not yet run on Windows |
| Speech (push-to-talk in the app, `opendive listen`) | Works with recordings fed in place of the microphone: 60 timed runs, 6 runs of talking over a task, and the app's push-to-talk end to end on its practice desktop. Not yet tried with a real microphone |
| Mini apps (camera and microphone programs the agent writes) | Works with a real model and a camera fed from a file, in a headless browser. Not yet tried with a real camera | Same code; type-checked, not yet run on Windows |
| Pictures of what text cannot describe | Works on the practice desktop with a real model (3 of 3 runs). On a real Mac the capture and the choice of region are tested in code, not yet timed with a camera or a video on screen | Same code; type-checked, not yet run on Windows | Type-checked; not yet run on Windows |

If you try it on Windows, an issue with what you saw is the most useful thing you can send.

## Commands

| | |
|---|---|
| `opendive` | Interactive: type tasks one after another |
| `opendive run "…"` | Do one task |
| `opendive doctor` | Check permissions, screen reading speed and the model connection |
| `opendive state` | Print what the model would read about the screen right now |
| `opendive listen` | Say tasks instead of typing them, and talk over them while they run (`--once`, `--no-interrupt`, `--speak`, `--file clip.wav`, `--practice note`) |
| `opendive demo [scenario]` | Watch your model do one practice task (`note`, `settings`, `export`, `search`, `form`, `tabs` or `look`) on a practice desktop; `--again` repeats it from memory |
| `opendive forget` | Forget how earlier requests were carried out |
| `opendive apps` | The mini apps: `new "…"` has one written, `open NAME`, `show NAME`, `change NAME "…"`, `sound NAME clip.mp3`, `allow NAME computer`, `remove NAME`, `stop` ends the background page server |
| `opendive bench` | Time your model on the practice tasks |
| `opendive key set\|rm\|list` | Manage saved keys |
| `opendive config [--init]` | Show the settings, or write the settings file |
| `opendive models` | List the services OpenDive knows |
| `opendive update` | Move to the newest release |

Useful flags: `--provider`, `--model`, `--base-url`, `--speed default|fastest`,
`--vision off|auto|always`, `--no-review`, `--no-overlay`, `--no-remember`, `--timing`,
`--json`.

A task always starts with `opendive run "…"` or from the prompt of bare `opendive`. A first
word that is not one of the commands above is an error, not a task.

The settings file holds the same choices, in lower case: `speed = "fastest"`,
`vision = "auto"`, `review_seconds = 3`, `remember = true`, `auto_update = true`.
`opendive config` prints the settings and where the file is; `opendive config --init` writes
it.

## Build from source

```bash
git clone https://github.com/genclass-dev/OpenDive && cd OpenDive
```

```bash
cargo build --release -p opendive-cli
```

```bash
cargo test --workspace --exclude opendive-app
```

| Folder | What |
|---|---|
| `crates/core` | the text protocol, the session engine, the safety gate, a fake desktop for tests |
| `crates/mac`, `crates/win` | the two operating system backends |
| `crates/model` | model providers |
| `crates/overlay` | the native on-screen overlay |
| `crates/runtime` | settings, speed tiers, keys, health check, self-update |
| `crates/cli` | the `opendive` command |
| `crates/app` | the desktop app (Tauri) |
| `crates/bench` | practice desktops and scoring |
| `crates/voice` | speech input |
| `tools/parity` | the Skydive watcher |

More in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). Releases: [docs/RELEASING.md](docs/RELEASING.md).

## Contributing

Issues and pull requests are welcome. The most valuable reports right now: an app OpenDive
reads badly (attach the output of `opendive state`, with anything private removed), a model
that trips over the protocol, and anything at all from a real Windows machine.

How to build, the checks a change has to pass and the practice desktop are in
[CONTRIBUTING.md](CONTRIBUTING.md). If you find a way to make OpenDive act past its safety
checks or to leak a key, report it in private: [SECURITY.md](SECURITY.md).

## Licence

MIT. See [LICENSE](LICENSE).

OpenDive is an independent project. It is not affiliated with or endorsed by OpenAI; Skydive
and ChatGPT are OpenAI's names.
