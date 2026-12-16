// The maker: asks a model once to write a mini app, and reads the reply.
// Invariants: one request to the model, and at most one more when the reply cannot be used;
// a reply is accepted only when it has the three comment lines, a name and needs the contract
// allows, an `export default`, no import of anything and at most 64 KiB; nothing here touches
// the disk or runs the module. The checks on the module are tidiness, not the safety line:
// what a mini app can reach is decided by the page's Content-Security-Policy (see `http`).

use std::sync::Arc;
use std::time::Duration;

use opendive_core::model::{Message, ModelProvider, ModelRequest};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::names::{name_rule, valid_name, valid_need, MAX_CODE_BYTES, NEEDS};
use crate::store::{clip, one_line, Made};

/// Room for the module in the model's reply: about 16 KB of code, many times a usual mini
/// app, and a ceiling every current model accepts.
const MAX_TOKENS: u32 = 4096;
/// How long the model may take for one reply.
const REPLY_TIME: Duration = Duration::from_secs(180);
/// A reply longer than this is not a mini app.
const MAX_REPLY_BYTES: usize = 256 * 1024;
/// The longest request passed on, in characters.
const MAX_REQUEST_CHARS: usize = 4000;
/// How many lines at the top are searched for the three comment lines.
const HEADER_LINES: usize = 12;

/// The fixed part of the maker's instructions. The reference follows it.
const INSTRUCTIONS: &str = "\
You write mini apps for OpenDive.

A mini app is one small JavaScript module that keeps running in a page on the user's own \
computer. It reacts to what the camera or the microphone picks up, using MediaPipe on the \
device. No language model is called while it runs, so the module must do the whole job by \
itself with the od object described in the reference below.

Your reply is the mini app and nothing else: three comment lines, then the module. No words \
before or after it and no code fence. It looks like this:

// name: a-short-name
// about: One line that says what it does
// needs: camera sound
export default async function (od) {
  // the app
}

Rules
- name: 2 to 40 characters, lower case letters, digits and hyphens, starting with a letter or \
a digit. Keep it short.
- needs: only the words camera, microphone, sound, notify and computer, separated by spaces. \
List what the module uses and no more. Leave the line empty when it needs none of them.
- Use only what the reference gives. Do not import anything, do not load a script and do not \
call the network: the page can reach nothing but OpenDive on this computer.
- Pick the cheapest helper that does the job. A helper that already reports what you need is \
better than working it out from landmarks, and a slower rate is better than a faster one when \
the job allows it.
- Never repeat a sound without a pause. Say or play it once when the condition starts, wait \
some seconds before the next time, and stop when the condition ends.
- Keep the module small and plain. It must behave when the camera shows nobody.
- When you are asked to put a mini app right, send the whole module again and keep its name.

The reference follows.

";

/// A mini app that needs putting right: its module and what is wrong with it.
pub struct Fix<'a> {
    pub code: &'a str,
    pub problem: &'a str,
}

/// The instructions the model gets: what a mini app is and how to reply, then the reference
/// of the od object.
pub fn maker_prompt() -> String {
    format!("{INSTRUCTIONS}{}", include_str!("../web/SDK.md"))
}

/// Ask the model to write a mini app for `request`, or with a `fix` to write an existing one
/// again. A reply that cannot be used is sent back once with the reason. The error is in plain
/// words for the user.
pub async fn make(
    model: Arc<dyn ModelProvider>,
    request: &str,
    fix: Option<Fix<'_>>,
) -> Result<Made, String> {
    let request = clip(request.trim(), MAX_REQUEST_CHARS);
    if request.is_empty() && fix.is_none() {
        return Err("Say what the mini app should do.".to_string());
    }
    let system = maker_prompt();
    let asked = first_message(&request, fix.as_ref());
    let kept_name = fix.as_ref().and_then(|f| header_name(f.code));

    let reply = ask(&model, &system, vec![Message::user(asked.clone())]).await?;
    let made = match parse_reply(&reply) {
        Ok(made) => made,
        Err(why) => {
            let again = ask(&model, &system, second_try(&asked, &reply, &why)).await?;
            parse_reply(&again).map_err(|why| {
                format!("The model did not write a mini app that can be used: {why}.")
            })?
        }
    };
    Ok(match kept_name {
        Some(name) => with_name(made, &name),
        None => made,
    })
}

/// Read the model's reply: the three comment lines, then the module. A code fence around the
/// module and words before or after the fence are tolerated. The error says what is wrong, in
/// words the model can act on.
pub fn parse_reply(text: &str) -> Result<Made, String> {
    let code = module_text(text).ok_or(
        "the reply does not have the three comment lines (// name:, // about:, // needs:) \
         followed by the module",
    )?;
    let header = Header::read(&code);
    let name = header.name.ok_or("the // name: line is missing")?;
    if !valid_name(&name) {
        return Err(name_rule(&name));
    }
    let about = one_line(&header.about.ok_or("the // about: line is missing")?, 200);
    if about.is_empty() {
        return Err("the // about: line says nothing".to_string());
    }
    let needs = read_needs(&header.needs.ok_or("the // needs: line is missing")?)?;
    check_module(&code)?;
    Ok(Made {
        name,
        about,
        needs,
        code,
    })
}

/// What every module must be, whoever wrote it: small, with a default export, importing
/// nothing. `Apps::save` applies the same rules.
pub(crate) fn check_module(code: &str) -> Result<(), String> {
    if code.len() > MAX_CODE_BYTES {
        return Err(format!(
            "the module is larger than {} KiB",
            MAX_CODE_BYTES / 1024
        ));
    }
    let bare = code_only(code);
    if !has_export_default(&bare) {
        return Err(
            "the module has no \"export default\"; it must be \"export default async \
                    function (od) { ... }\""
                .to_string(),
        );
    }
    if let Some(line) = import_line(&bare) {
        return Err(format!(
            "line {line} imports something; a mini app gets everything from od and must \
             not import"
        ));
    }
    Ok(())
}

fn first_message(request: &str, fix: Option<&Fix<'_>>) -> String {
    let Some(fix) = fix else {
        return request.to_string();
    };
    let mut text = String::new();
    if !request.is_empty() {
        text.push_str(&format!(
            "The mini app was asked for with these words:\n{request}\n\n"
        ));
    }
    text.push_str(&format!(
        "This is the mini app as it is now:\n\n{}\n\nWhat is wrong with it:\n{}\n\n\
         Write the whole mini app again with this put right. Keep its name.",
        clip(fix.code.trim(), MAX_CODE_BYTES),
        clip(fix.problem.trim(), MAX_REQUEST_CHARS),
    ));
    text
}

/// The conversation for the one repair: what was asked, what came back, and why it cannot be
/// used. An empty reply is left out, because some providers refuse an empty turn.
fn second_try(asked: &str, reply: &str, why: &str) -> Vec<Message> {
    let note = format!(
        "That reply cannot be used: {why}. Send the whole reply again: the three comment \
         lines, then the module, and nothing else."
    );
    if reply.trim().is_empty() {
        return vec![Message::user(format!("{asked}\n\n{note}"))];
    }
    vec![
        Message::user(asked),
        Message::assistant(clip(reply, MAX_CODE_BYTES)),
        Message::user(note),
    ]
}

/// One request to the model, with its streamed reply collected.
async fn ask(
    model: &Arc<dyn ModelProvider>,
    system: &str,
    messages: Vec<Message>,
) -> Result<String, String> {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let cancel = CancellationToken::new();
    let req = ModelRequest {
        system: system.to_string(),
        messages,
        max_tokens: MAX_TOKENS,
        temperature: 0.2,
    };
    let stream = model.stream(req, tx, cancel.clone());
    tokio::pin!(stream);
    let deadline = tokio::time::sleep(REPLY_TIME);
    tokio::pin!(deadline);

    let mut text = String::new();
    let outcome = loop {
        tokio::select! {
            biased;
            Some(piece) = rx.recv() => {
                text.push_str(&piece);
                if text.len() > MAX_REPLY_BYTES {
                    cancel.cancel();
                    return Err("The model's reply was too long to be a mini app.".to_string());
                }
            }
            outcome = &mut stream => break outcome,
            _ = &mut deadline => {
                cancel.cancel();
                return Err("The model took too long to write the mini app.".to_string());
            }
        }
    };
    // Pieces sent just before the stream ended may still be waiting.
    while let Ok(piece) = rx.try_recv() {
        text.push_str(&piece);
    }
    match outcome {
        Ok(_) => Ok(text),
        Err(e) => Err(format!("The model could not write the mini app: {e}.")),
    }
}

/// The module inside a reply: from the `// name:` line to the end, or to the closing code
/// fence when there is one. Fence lines themselves are dropped.
fn module_text(text: &str) -> Option<String> {
    let text = text.replace("\r\n", "\n");
    let mut lines: Vec<&str> = Vec::new();
    let mut in_fence = false;
    let mut started = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            // A fence that closes after the module began ends the module.
            if started && in_fence {
                break;
            }
            in_fence = !in_fence;
            continue;
        }
        if !started && header_key(line).is_some_and(|(key, _)| key == "name") {
            started = true;
        }
        if started {
            lines.push(line);
        }
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return None;
    }
    let mut code = lines.join("\n");
    code.push('\n');
    Some(code)
}

/// A `// key: value` comment line, with the key in lower case.
fn header_key(line: &str) -> Option<(String, &str)> {
    let rest = line.trim_start().strip_prefix("//")?;
    let (key, value) = rest.split_once(':')?;
    let key = key.trim().to_ascii_lowercase();
    matches!(key.as_str(), "name" | "about" | "needs").then_some((key, value.trim()))
}

/// The three comment lines at the top of a module.
#[derive(Default)]
struct Header {
    name: Option<String>,
    about: Option<String>,
    needs: Option<String>,
}

impl Header {
    fn read(code: &str) -> Header {
        let mut header = Header::default();
        for line in code.lines().take(HEADER_LINES) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !trimmed.starts_with("//") {
                break;
            }
            let Some((key, value)) = header_key(line) else {
                continue;
            };
            let slot = match key.as_str() {
                "name" => &mut header.name,
                "about" => &mut header.about,
                _ => &mut header.needs,
            };
            slot.get_or_insert_with(|| value.to_string());
        }
        header
    }
}

/// The name a module's first comment line gives it, when it is one the contract allows.
fn header_name(code: &str) -> Option<String> {
    let code = module_text(code)?;
    Header::read(&code).name.filter(|n| valid_name(n))
}

/// The needs line: words separated by spaces or commas. Empty or "none" means nothing.
fn read_needs(line: &str) -> Result<Vec<String>, String> {
    let mut found: Vec<String> = Vec::new();
    for word in line.split(|c: char| c.is_whitespace() || c == ',') {
        let word = word.trim().to_ascii_lowercase();
        if word.is_empty() || word == "none" {
            continue;
        }
        if !valid_need(&word) {
            let shown: String = word.chars().take(40).collect();
            return Err(format!(
                "\"{shown}\" on the // needs: line is not something a mini app can need; \
                 the choices are camera, microphone, sound, notify and computer"
            ));
        }
        if !found.contains(&word) {
            found.push(word);
        }
    }
    // One fixed order, so two apps with the same needs read the same.
    Ok(NEEDS
        .iter()
        .filter(|known| found.iter().any(|f| f == *known))
        .map(|known| known.to_string())
        .collect())
}

/// The same mini app under another name: the `// name:` line is rewritten to match.
fn with_name(mut made: Made, name: &str) -> Made {
    if made.name == name {
        return made;
    }
    let mut done = false;
    let lines: Vec<String> = made
        .code
        .lines()
        .map(|line| {
            if !done && header_key(line).is_some_and(|(key, _)| key == "name") {
                done = true;
                format!("// name: {name}")
            } else {
                line.to_string()
            }
        })
        .collect();
    made.code = lines.join("\n");
    made.code.push('\n');
    made.name = name.to_string();
    made
}

/// The module with every comment and the inside of every string blanked out, so words can be
/// looked for in the code alone. Line breaks are kept, so line numbers still match. The code
/// inside `${ }` of a template string stays, because it is code.
/// A regular expression that holds a quote can hide the rest of its line from this; that is
/// accepted, see the note at the top of the file.
fn code_only(code: &str) -> String {
    enum Mode {
        Code,
        LineComment,
        BlockComment,
        Quote(u8),
        Template,
    }
    let blank = |b: u8| if b == b'\n' { b'\n' } else { b' ' };
    let bytes = code.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut mode = Mode::Code;
    // One entry per open `${`: how many `{` are open inside it.
    let mut holes: Vec<u32> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        match mode {
            Mode::Code => match (b, next) {
                (b'/', Some(b'/')) => {
                    mode = Mode::LineComment;
                    out.push(b' ');
                }
                (b'/', Some(b'*')) => {
                    mode = Mode::BlockComment;
                    out.extend_from_slice(b"  ");
                    i += 1;
                }
                (b'"' | b'\'', _) => {
                    mode = Mode::Quote(b);
                    out.push(b' ');
                }
                (b'`', _) => {
                    mode = Mode::Template;
                    out.push(b' ');
                }
                (b'{', _) => {
                    if let Some(depth) = holes.last_mut() {
                        *depth += 1;
                    }
                    out.push(b);
                }
                (b'}', _) => match holes.last_mut() {
                    Some(0) => {
                        holes.pop();
                        mode = Mode::Template;
                        out.push(b' ');
                    }
                    Some(depth) => {
                        *depth -= 1;
                        out.push(b);
                    }
                    None => out.push(b),
                },
                _ => out.push(b),
            },
            Mode::LineComment => {
                if b == b'\n' {
                    mode = Mode::Code;
                }
                out.push(blank(b));
            }
            Mode::BlockComment => {
                if b == b'*' && next == Some(b'/') {
                    mode = Mode::Code;
                    out.extend_from_slice(b"  ");
                    i += 1;
                } else {
                    out.push(blank(b));
                }
            }
            Mode::Quote(quote) => {
                if b == b'\\' && next.is_some() {
                    out.push(b' ');
                    out.push(blank(next.unwrap_or(b' ')));
                    i += 1;
                } else {
                    // A plain string cannot run past the end of its line.
                    if b == quote || b == b'\n' {
                        mode = Mode::Code;
                    }
                    out.push(blank(b));
                }
            }
            Mode::Template => {
                if b == b'\\' && next.is_some() {
                    out.push(b' ');
                    out.push(blank(next.unwrap_or(b' ')));
                    i += 1;
                } else if b == b'$' && next == Some(b'{') {
                    holes.push(0);
                    mode = Mode::Code;
                    out.extend_from_slice(b"  ");
                    i += 1;
                } else {
                    if b == b'`' {
                        mode = Mode::Code;
                    }
                    out.push(blank(b));
                }
            }
        }
        i += 1;
    }
    // Only ASCII bytes were replaced, and only by ASCII, so this is still text.
    String::from_utf8_lossy(&out).into_owned()
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

/// Where `word` stands as a whole word in `bare`, from `from` on.
fn find_word(bare: &str, word: &str, from: usize) -> Option<usize> {
    let bytes = bare.as_bytes();
    let mut at = from;
    while let Some(found) = bare.get(at..)?.find(word) {
        let start = at + found;
        let end = start + word.len();
        let before = start > 0 && is_word_byte(bytes[start - 1]);
        let after = bytes.get(end).is_some_and(|b| is_word_byte(*b));
        if !before && !after {
            return Some(start);
        }
        at = end;
    }
    None
}

fn has_export_default(bare: &str) -> bool {
    let mut at = 0;
    while let Some(start) = find_word(bare, "export", at) {
        at = start + "export".len();
        let rest = bare[at..].trim_start();
        if rest.len() < bare[at..].len() && find_word(rest, "default", 0) == Some(0) {
            return true;
        }
    }
    false
}

/// The line (from 1) of the first import in the code, static or dynamic. A property that is
/// merely called import (`thing.import`) does not count.
fn import_line(bare: &str) -> Option<usize> {
    let mut at = 0;
    while let Some(start) = find_word(bare, "import", at) {
        at = start + "import".len();
        let property = bare[..start].trim_end().ends_with('.');
        if !property {
            return Some(bare[..start].matches('\n').count() + 1);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_strings_are_blanked_but_code_in_a_template_stays() {
        let bare = code_only(
            "a // import x\nb /* import y */ c\n'import' \"import\" `import ${d} import`",
        );
        assert!(!bare.contains("import"), "{bare}");
        assert!(bare.contains('a') && bare.contains('b') && bare.contains('c'));
        assert!(bare.contains('d'), "code inside a template hole is kept");
        assert_eq!(bare.matches('\n').count(), 2, "line breaks are kept");
    }

    #[test]
    fn an_import_is_found_wherever_code_can_be() {
        assert_eq!(import_line("import x from 'y';"), Some(1));
        assert_eq!(
            import_line(&code_only("const a = 1;\nawait import('y');")),
            Some(2)
        );
        assert_eq!(import_line(&code_only("`${ import('y') }`")), Some(1));
        assert_eq!(
            import_line(&code_only("`${ `${ import('y') }` }`")),
            Some(1)
        );
        assert_eq!(
            import_line(&code_only("x = {a: `${ {b: 1}.b }`}; import('y')")),
            Some(1)
        );
        assert_eq!(import_line(&code_only("import.meta.url")), Some(1));
    }

    #[test]
    fn words_that_only_look_like_an_import_pass() {
        for code in [
            "od.say('import your photos')",
            "// do not import\nlet important = 1; let imports = 2; let reimport = 3;",
            "thing.import('x'); thing . import",
            "`import later` + \"it's an import\"",
            "let $import = 1; let import_ = 2;",
        ] {
            assert_eq!(import_line(&code_only(code)), None, "{code}");
        }
    }

    #[test]
    fn export_default_must_be_code() {
        assert!(has_export_default("export default async function (od) {}"));
        assert!(has_export_default("export\n  default function(od){}"));
        assert!(!has_export_default(&code_only(
            "// export default\nfunction f() {}"
        )));
        assert!(!has_export_default(&code_only(
            "const s = 'export default';"
        )));
        assert!(!has_export_default("exportdefault"));
        assert!(!has_export_default("export defaults"));
        assert!(!has_export_default("export const a = 1;"));
    }

    #[test]
    fn the_prompt_holds_the_rules_and_the_reference() {
        let prompt = maker_prompt();
        assert!(prompt.starts_with("You write mini apps for OpenDive."));
        assert!(prompt.contains("// name: a-short-name"));
        assert!(prompt.contains("Never repeat a sound without a pause."));
        assert!(prompt.ends_with(include_str!("../web/SDK.md")));
        // The house style: no long dashes in text the project writes.
        assert!(!INSTRUCTIONS.contains('\u{2014}') && !INSTRUCTIONS.contains('\u{2013}'));
    }

    #[test]
    fn a_fixed_app_keeps_its_name() {
        let made = Made {
            name: "new-name".into(),
            about: "x".into(),
            needs: vec![],
            code:
                "// name: new-name\n// about: x\n// needs:\nexport default async function (od) {}\n"
                    .into(),
        };
        let kept = with_name(made, "focus-guard");
        assert_eq!(kept.name, "focus-guard");
        assert!(kept.code.starts_with("// name: focus-guard\n// about: x\n"));
        assert_eq!(header_name(&kept.code).as_deref(), Some("focus-guard"));
    }
}
