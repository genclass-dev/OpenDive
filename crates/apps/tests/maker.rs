// The maker through its public surface: reading a model's reply, and asking a scripted model.

use std::sync::Arc;

use opendive_apps::{make, maker_prompt, parse_reply, Fix};
use opendive_core::fake::ScriptModel;
use opendive_core::model::ChatRole;

const GOOD: &str = "// name: focus-guard
// about: Says \"Do your work\" when you look away from the screen
// needs: camera sound
export default async function (od) {
  let last = 0;
  od.watch.face((face) => {
    if ((face.away || face.down) && Date.now() - last > 8000) {
      last = Date.now();
      od.say(\"Do your work\");
    }
  });
}
";

#[test]
fn a_plain_reply_is_read() {
    let made = parse_reply(GOOD).unwrap();
    assert_eq!(made.name, "focus-guard");
    assert_eq!(
        made.about,
        "Says \"Do your work\" when you look away from the screen"
    );
    assert_eq!(made.needs, ["camera", "sound"]);
    assert_eq!(
        made.code, GOOD,
        "the module is kept as written, comment lines included"
    );
}

#[test]
fn a_fence_and_words_around_it_are_tolerated() {
    let fenced = format!("```javascript\n{GOOD}```\n");
    assert_eq!(parse_reply(&fenced).unwrap().code, GOOD);

    let chatty = format!(
        "Sure! Here is the mini app you asked for:\n\n```js\n{GOOD}```\n\nIt speaks once every eight seconds. Let me know if you want it stricter."
    );
    let made = parse_reply(&chatty).unwrap();
    assert_eq!(made.code, GOOD);
    assert_eq!(made.name, "focus-guard");

    let before = format!("Here it is.\n\n{GOOD}");
    assert_eq!(parse_reply(&before).unwrap().code, GOOD);

    // The comment lines above the fence instead of inside it.
    let (header, body) = GOOD.split_at(GOOD.find("export").unwrap());
    let split = format!("{header}```js\n{body}```\nThat is all.");
    assert_eq!(parse_reply(&split).unwrap().code, GOOD);

    // Windows line ends, and blank lines at the end.
    let windows = GOOD.replace('\n', "\r\n") + "\r\n\r\n";
    assert_eq!(parse_reply(&windows).unwrap().code, GOOD);
}

#[test]
fn the_comment_lines_may_vary_a_little() {
    let reply = "//name:tiny-app\n//  About :  Does one thing  \n// needs: sound, camera, sound\nexport default function (od) {}\n";
    let made = parse_reply(reply).unwrap();
    assert_eq!(made.name, "tiny-app");
    assert_eq!(made.about, "Does one thing");
    assert_eq!(made.needs, ["camera", "sound"]);

    for none in ["// needs:", "// needs: none", "// needs:   "] {
        let reply = format!("// name: quiet-app\n// about: Shows the time\n{none}\nexport default async function (od) {{}}\n");
        assert!(parse_reply(&reply).unwrap().needs.is_empty(), "{none}");
    }
}

#[test]
fn a_reply_without_its_comment_lines_is_refused() {
    let no_header = "export default async function (od) { od.say('hi'); }\n";
    assert!(parse_reply(no_header).unwrap_err().contains("// name:"));
    assert!(parse_reply("").is_err());
    assert!(parse_reply("I cannot help with that.").is_err());

    let no_about = GOOD.replace(
        "// about: Says \"Do your work\" when you look away from the screen\n",
        "",
    );
    assert!(parse_reply(&no_about).unwrap_err().contains("// about:"));
    let no_needs = GOOD.replace("// needs: camera sound\n", "");
    assert!(parse_reply(&no_needs).unwrap_err().contains("// needs:"));
    let empty_about = GOOD.replace(
        "Says \"Do your work\" when you look away from the screen",
        "",
    );
    assert!(parse_reply(&empty_about).is_err());
    // The lines must be at the top, not somewhere in the code.
    let buried = "// name: late-app\nexport default async function (od) {\n  // about: hidden\n  // needs: sound\n}\n";
    assert!(parse_reply(buried).is_err());
}

#[test]
fn a_name_outside_the_contract_is_refused_with_the_rule() {
    for name in [
        "Focus Guard",
        "focus_guard",
        "f",
        "-focus",
        "focus/guard",
        "nul",
        &"a".repeat(41),
    ] {
        let reply = GOOD.replace("focus-guard", name);
        let why = parse_reply(&reply).unwrap_err();
        assert!(why.contains("2 to 40 characters"), "{name}: {why}");
    }
}

#[test]
fn an_unknown_need_is_refused_with_the_choices() {
    for needs in ["camera gps", "network", "camera, speaker", "screen"] {
        let reply = GOOD.replace("camera sound", needs);
        let why = parse_reply(&reply).unwrap_err();
        assert!(
            why.contains("camera, microphone, sound, notify and computer"),
            "{needs}: {why}"
        );
    }
    let all = GOOD.replace("camera sound", "computer notify sound microphone camera");
    assert_eq!(
        parse_reply(&all).unwrap().needs,
        ["camera", "microphone", "sound", "notify", "computer"]
    );
}

#[test]
fn a_module_that_imports_anything_is_refused() {
    let imports = [
        "import { FaceLandmarker } from 'https://cdn.example/vision.js';\n",
        "import './setup.js';\n",
        "const vision = await import('/od/vendor/tasks-vision/vision_bundle.mjs');\n",
        "const url = import.meta.url;\n",
        "const text = `${ await import('./x.js') }`;\n",
    ];
    for line in imports {
        let reply = GOOD.replace("export default", &format!("{line}export default"));
        let why = parse_reply(&reply).unwrap_err();
        assert!(why.contains("import"), "{line}: {why}");
    }
    // The word in a string or a comment is not an import.
    let talk =
        GOOD.replace("Do your work", "Time to import your photos") + "// do not import anything\n";
    assert!(parse_reply(&talk).is_ok());
}

#[test]
fn a_module_without_a_default_export_or_too_large_is_refused() {
    let no_export = GOOD.replace("export default async function", "async function main");
    assert!(parse_reply(&no_export)
        .unwrap_err()
        .contains("export default"));
    let only_in_comment = no_export + "// export default\n";
    assert!(parse_reply(&only_in_comment).is_err());

    let huge = format!("{GOOD}// {}\n", "x".repeat(64 * 1024));
    assert!(parse_reply(&huge).unwrap_err().contains("64 KiB"));
}

#[test]
fn the_prompt_is_the_rules_then_the_reference() {
    let prompt = maker_prompt();
    assert!(prompt.contains("three comment lines"));
    assert!(prompt.contains("camera, microphone, sound, notify and computer"));
    assert!(prompt.contains("cheapest helper"));
    assert_eq!(
        prompt,
        maker_prompt(),
        "the same every time, so a provider can cache it"
    );
}

#[tokio::test]
async fn the_first_reply_is_used_when_it_is_good() {
    let model = Arc::new(ScriptModel::new([GOOD]));
    let made = make(
        model.clone(),
        "  look at my camera and say do your work when I look away ",
        None,
    )
    .await
    .unwrap();
    assert_eq!(made.name, "focus-guard");
    assert_eq!(made.code, GOOD);

    let requests = model.requests();
    assert_eq!(requests.len(), 1, "one request to the model");
    assert_eq!(requests[0].system, maker_prompt());
    assert_eq!(requests[0].messages.len(), 1);
    assert_eq!(requests[0].messages[0].role, ChatRole::User);
    assert_eq!(
        requests[0].messages[0].text(),
        "look at my camera and say do your work when I look away"
    );
}

#[tokio::test]
async fn a_bad_reply_is_sent_back_once_with_the_reason() {
    let bad = GOOD.replace("focus-guard", "Focus Guard");
    let model = Arc::new(ScriptModel::new([bad.clone(), GOOD.to_string()]));
    let made = make(model.clone(), "keep me focused", None).await.unwrap();
    assert_eq!(made.name, "focus-guard");

    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let second = &requests[1].messages;
    assert_eq!(second.len(), 3);
    assert_eq!(second[0].text(), "keep me focused");
    assert_eq!(second[1].role, ChatRole::Assistant);
    assert_eq!(second[1].text(), bad);
    assert_eq!(second[2].role, ChatRole::User);
    assert!(
        second[2].text().contains("2 to 40 characters"),
        "{}",
        second[2].text()
    );
    assert_eq!(requests[1].system, requests[0].system);
}

#[tokio::test]
async fn an_empty_reply_is_asked_for_again_without_an_empty_turn() {
    let model = Arc::new(ScriptModel::new(["", GOOD]));
    let made = make(model.clone(), "keep me focused", None).await.unwrap();
    assert_eq!(made.name, "focus-guard");
    let second = &model.requests()[1].messages;
    assert_eq!(second.len(), 1);
    assert!(second[0].text().starts_with("keep me focused"));
    assert!(second[0].text().contains("cannot be used"));
}

#[tokio::test]
async fn two_bad_replies_are_an_error_in_plain_words() {
    let model = Arc::new(ScriptModel::new([
        "I would rather not.",
        "// name: a-b\n// about: x\n// needs:\nimport x from 'y';\nexport default function () {}",
        GOOD,
    ]));
    let why = make(model.clone(), "keep me focused", None)
        .await
        .unwrap_err();
    assert!(
        why.starts_with("The model did not write a mini app that can be used"),
        "{why}"
    );
    assert_eq!(
        model.requests().len(),
        2,
        "asked once more, then no further"
    );
}

#[tokio::test]
async fn nothing_to_make_is_an_error_before_the_model_is_asked() {
    let model = Arc::new(ScriptModel::new([GOOD]));
    assert!(make(model.clone(), "   ", None).await.is_err());
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn a_fix_sends_the_module_and_the_problem_and_keeps_the_name() {
    // The model renames the app in its answer; the fix must still replace the same app.
    let renamed = GOOD.replace("focus-guard", "stay-on-task");
    let model = Arc::new(ScriptModel::new([renamed]));
    let fix = Fix {
        code: GOOD,
        problem: "It repeats \"Do your work\" every second.",
    };
    let made = make(model.clone(), "keep me focused", Some(fix))
        .await
        .unwrap();
    assert_eq!(made.name, "focus-guard");
    assert!(made.code.starts_with("// name: focus-guard\n"));
    assert!(!made.code.contains("stay-on-task"));
    assert_eq!(parse_reply(&made.code).unwrap().name, "focus-guard");

    let requests = model.requests();
    assert_eq!(requests.len(), 1);
    let asked = requests[0].messages[0].text();
    assert!(asked.contains("keep me focused"));
    assert!(asked.contains(GOOD.trim()));
    assert!(asked.contains("It repeats \"Do your work\" every second."));
    assert!(asked.contains("Keep its name"));
}

#[tokio::test]
async fn a_fix_works_without_the_first_request() {
    let model = Arc::new(ScriptModel::new([GOOD]));
    let fix = Fix {
        code: GOOD,
        problem: "od.watch.face is called with the wrong arguments",
    };
    let made = make(model.clone(), "", Some(fix)).await.unwrap();
    assert_eq!(made.name, "focus-guard");
    assert!(model.requests()[0].messages[0]
        .text()
        .starts_with("This is the mini app as it is now:"));
}

#[test]
fn the_hand_written_examples_pass_the_same_rules() {
    // The examples are what a model is shown, so they must be mini apps the maker would take.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/examples");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("js") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let made = parse_reply(&text).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
        assert!(opendive_apps::valid_name(&made.name), "{}", path.display());
        assert!(!made.about.is_empty(), "{}", path.display());
    }
}
