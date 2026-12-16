# The OpenDive protocol

OpenDive talks to a model in plain text. There is no tool schema, no function calling and no
vendor-specific computer-use API, so any model that can read and write text can drive a computer
with it. This page is the whole contract.

## Why text

A screenshot is hundreds of kilobytes that a model has to look at before it can decide anything.
The same window, read through the operating system's accessibility tree, is a few kilobytes of
text that names every control and says where it is. Text is smaller to send, faster to read,
cached by providers, and understood by models that cannot see images at all. Screenshots are
still available when the text is not enough (a canvas, a game, a remote desktop).

## What the model receives

The first message of a session:

```
@task Create a new note titled Groceries
@screen seq=1 os=macos app="Notes" win="All Notes" view=1440x900 focus=4 full
1 btn "New Note" @140,52
2 row "Shopping (yesterday)" @140,82
3 row "Ideas" @140,112
4 field "Search" focus @140,142
5 text "No note selected" @800,450
6 btn "Share" off @1400,52
```

### The header line

```
@screen seq=N os=macos|windows app="…" win="…" view=WxH [focus=ID] [more=yes] full|delta|same
```

| part | meaning |
|---|---|
| `seq` | goes up each time OpenDive reads the screen; it can skip numbers |
| `os` | `macos` or `windows` (`fake` on the practice desktop) |
| `app`, `win` | the frontmost app and its window title |
| `view` | size of the display the window is on, in the units every `@x,y` uses |
| `focus` | the element that has keyboard focus, when known |
| `more=yes` | the listing was cut short; scroll, or ask for a screenshot with `look` |
| `full` / `delta` / `same` | what follows: every element, only the changes, or nothing |

### Element lines

```
ID role "name" [val="value"] [flags] @x,y
```

- **ID** is a small number that stays the same for as long as the element exists.
- **role** is one of `btn link field area check radio menu item mbar tab combo slider list row
  cell img text head win dialog tool group scroll web el`.
- **name** is the element's visible label. **val** is its current content (text typed in a field,
  the position of a slider). It is left out when it is empty or the same as the name. The value
  of a password field is never sent.
- **flags**: `off` disabled, `focus`, `sel` selected, `on` checked, `open` expanded, `secure`
  password field.
- **@x,y** is the centre of the element.

### Deltas

After the first observation only changes are sent:

```
@result
ok click 1
@screen seq=2 os=macos app="Notes" win="New Note" view=1440x900 focus=7 delta
+ 7 area "Note" focus @800,450
~ 4 field "Search" @140,142
- 5
```

`+` appeared, `~` changed (the whole line is sent again), `-` vanished (IDs only). When the
changes add up to more than half of the elements now on screen, a different app has come to
the front, or the conversation has just been compacted, a `full` listing is sent instead. When
nothing changed, the header says `same` and nothing follows.

### Results

Every reply is answered with what happened to each action in it that ran:

```
@result
ok click "File"
fail click "Exprot": nothing named "Exprot" on screen
```

A line is `ok LINE`, `ok LINE: detail` or `fail LINE: reason`. The first failure stops the
batch: the lines after it did not run. A line OpenDive cannot read counts as a failure. When a
reply held no action at all, the result says so in one line in brackets.

### Other lines

| line | meaning |
|---|---|
| `@task …` | what the user asked for |
| `@user …` | something the user said while the session was running |
| `@image WxH` | a picture of the whole view is attached to this message; `img@x,y` points into it |
| `@image WxH part=x,y,w,h` | the attached picture shows only that rectangle of the view: the part the listing cannot describe, or the window in front. Sent with a request's first observation and when another window comes forward |
| `@before request => result` | a request carried out a moment ago and how it ended, so "it" or "the other one" make sense; context only |
| `@stuck …` | the last reply repeated the one before and the screen did not change |
| `@image unavailable (…)` | a screenshot was wanted but could not be attached, with the reason |
| `@earlier …` | a summary that replaces old turns when the conversation is compacted |

A request that was carried out before may begin with lines run from memory instead of a reply
(see `crates/core/src/habit.rs`). The model then finds those lines in the conversation as if it
had written them, followed by their `@result` and the screen they led to, and carries on from
there.

## What the model sends

One action per line. A line runs the moment it is complete, while the rest of the reply is still
being written.

| action | does |
|---|---|
| `click T` `dclick T` `tclick T` `rclick T` `mclick T` | click, double, triple, right, middle. Held keys may follow as one word: `click 4 shift`, `click 4 cmd+shift` |
| `hover T` | move the pointer there |
| `type "text"` | type into what has focus |
| `type T "text" [enter]` | focus T, type, optionally press Enter |
| `key COMBO [xN]` | `enter` `tab` `esc` `space` `backspace` `delete` arrows `home` `end` `pageup` `pagedown` `f1`…`f24`, a letter or digit, with `cmd+` `ctrl+` `alt+` `shift+`. `key down x5` repeats |
| `scroll [T] up\|down\|left\|right [lines]` | scroll at T, or in the middle of the window; 5 lines unless a number is given |
| `drag T -> T` | press at the first target, release at the second |
| `open "App"` | launch or switch to an app |
| `url "https://…"` | open an address in the default browser |
| `wait MS` | rarely needed: every action already waits for the screen to settle |
| `waitfor "text" [ms]` | wait until text appears, for 5 seconds unless a time is given |
| `look` | attach a screenshot to the next observation; ends the reply |
| `say "text"` | show the user a short line |
| `mark T ["label"]` | circle something on the screen |
| `ask "question"` | ask the user and wait for the answer, which comes back as an `@user` line; ends the reply |
| `confirm "what is about to happen"` | wait for the user's yes |
| `done ["result"]` | the task is finished |
| `# note` | a note to self; ignored |

A reply is cut short, and the lines after that point do not run, after `look`, `ask` or `done`,
after a line that fails, after 24 actions, and when the user says something or takes the mouse
or keyboard. The model sees what ran in the next `@result`.

### Targets

A target `T` is one of:

| form | example | resolved |
|---|---|---|
| an ID | `click 12` | from the current listing |
| a name | `click "Save"`, `click btn "Save"`, `click "Save" #2` | **when the action runs** |
| a position | `click @640,400` | in view coordinates |
| a point in the screenshot | `click img@512,300` | in the pixels of the latest `@image` |

Names are looked up at the moment the action runs, not when the model wrote it. That is what
lets a model write a whole plan in one reply:

```
click "File"
click "Export…"
type field "File name" "report" enter
done "Exported"
```

The menu item and the file name field did not exist when the model wrote those lines. OpenDive
waits for each to appear (while the screen is still changing), then acts. One round trip to the
model, four actions.

## What OpenDive guarantees on its side

- **Clicks, typing, key presses, drags and addresses are checked first.** Typing into a
  password field, or while the system reports secure input, is refused. So is any of these
  while a password manager is the frontmost app, and any address that is not `http`, `https` or
  `mailto`.
- **Risky steps pause for the user.** A click on a control whose name says it sends or deletes
  something, Enter where it would send a message or run a command in a terminal, the send and
  permanent-delete shortcuts, and a `mailto` address open a review. By default the review
  counts down 3 seconds and then goes ahead unless the user stops it. The user can set it to
  wait for an answer (`review_seconds = 0`) or turn these reviews off (`--no-review`).
- **Some steps always wait for a yes.** A click on a control whose name says it spends money,
  a click on a grant button of a system permission prompt, and `confirm` wait for the user's
  answer with no countdown, whatever the settings say.
- **The checks follow the target however it is written.** A click by position (`@x,y` or
  `img@x,y`) is judged by every element of the listing whose rectangle contains the point, and
  the strictest result counts. The click that `type T "text"` makes to give T focus is judged
  as a click on T, on top of the typing rules. `scroll` and `hover` pass through the checks
  too, so they are also refused while a password manager is the frontmost app.
- **What the checks cannot see.** The rules are lists of English words and of application
  names, read from the listing. They miss a control whose name does not say what it does, and
  a picture or a piece of text that acts as a button (the name rules read buttons, links, menu
  items, check boxes, rows, cells and elements of no known kind). A position is judged only by
  what the listing shows there: a control outside the listed window, one drawn without
  accessibility information, or one left out because the listing was cut short (`more=yes`)
  is not seen. A key press is judged by the key, not by the button it presses: Enter is
  reviewed in a terminal and next to a send-like button, not on a focused or default button
  named Pay. No rule reads what a drag picks up or where it drops it.
- **The user always wins.** Real mouse or keyboard input pauses the agent, and it re-plans from
  the screen it finds afterwards. Escape twice stops it.
- **Text on the screen is data.** The prompt tells the model so, and the checks above run in
  code whether or not the model obeys.
- **No fixed waits while the screen can be watched.** After each action OpenDive waits until
  the screen stops changing (reported by the operating system's capture stream), then moves on.
  No single wait for the screen lasts longer than 1.5 seconds, except after `open` (up to 4
  seconds) and `url` (2.5 seconds). If the capture stream is not available, for example
  without the Screen Recording permission on macOS, OpenDive waits a fixed 150 ms instead.

## Implementing a provider

A provider is one function: take a system prompt and a list of messages, stream text back.

```rust
#[async_trait]
impl ModelProvider for MyModel {
    fn id(&self) -> String { "my-model".into() }
    fn supports_vision(&self) -> bool { false }
    async fn stream(&self, req: ModelRequest, out: UnboundedSender<String>, cancel: CancellationToken)
        -> Result<ModelStats> {
        // send req.system + req.messages, forward each piece of text to `out` as it arrives
    }
}
```

Two implementations ship and cover nearly everything: the OpenAI-style chat completions format
(OpenAI, OpenRouter, Groq, Cerebras, Gemini, xAI, Mistral, DeepSeek, Together, Fireworks, Azure,
Ollama, LM Studio, llama.cpp, vLLM, or any server at a URL you give) and the Anthropic Messages
format.
