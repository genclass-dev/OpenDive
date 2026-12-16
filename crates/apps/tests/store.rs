// The apps folder through its public surface: saving, versions, permissions, files, removal,
// and the names it refuses.

mod common;

use common::scratch;
use opendive_apps::{Apps, Made};

fn made(name: &str) -> Made {
    Made {
        name: name.to_string(),
        about: "Says \"Do your work\" when you look away".to_string(),
        needs: vec!["sound".to_string(), "camera".to_string()],
        code: format!(
            "// name: {name}\n// about: Says \"Do your work\" when you look away\n// needs: camera sound\nexport default async function (od) {{\n  od.status(\"watching\");\n}}\n"
        ),
    }
}

#[test]
fn a_saved_app_is_read_back_whole() {
    let dir = scratch("store-save");
    let apps = Apps::at(dir.clone());
    assert!(apps.list().is_empty(), "a missing folder means no apps");
    assert!(apps.get("focus-guard").is_none());

    let manifest = apps
        .save(&made("focus-guard"), "  look at my camera  ")
        .unwrap();
    assert_eq!(manifest.name, "focus-guard");
    assert_eq!(manifest.request, "look at my camera");
    assert_eq!(
        manifest.needs,
        ["camera", "sound"],
        "needs are kept in one order"
    );
    assert!(manifest.allowed.is_empty());
    assert_eq!(manifest.version, 1);
    assert!(manifest.created_ms > 1_600_000_000_000);

    let app = apps.get("focus-guard").unwrap();
    assert_eq!(app.manifest, manifest);
    assert_eq!(app.code, made("focus-guard").code);
    assert_eq!(apps.dir(), dir.as_path());

    // The files are where the contract says, in the contract's shape.
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("focus-guard/app.json")).unwrap()).unwrap();
    for key in [
        "name",
        "about",
        "request",
        "needs",
        "allowed",
        "created_ms",
        "version",
    ] {
        assert!(json.get(key).is_some(), "app.json has {key}");
    }
    assert!(dir.join("focus-guard/app.js").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &str| std::fs::metadata(dir.join(p)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode("focus-guard/app.json"), 0o600);
        assert_eq!(mode("focus-guard/app.js"), 0o600);
        assert_eq!(mode("focus-guard"), 0o700);
    }
    // Nothing is left under a temporary name.
    let left: Vec<String> = std::fs::read_dir(dir.join("focus-guard"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(left.iter().all(|n| !n.starts_with('.')), "{left:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saving_again_is_a_new_version_that_keeps_what_was_allowed() {
    let dir = scratch("store-version");
    let apps = Apps::at(dir.clone());
    apps.save(&made("focus-guard"), "first").unwrap();
    let allowed = apps.allow("focus-guard", "computer", true).unwrap();
    assert_eq!(allowed.allowed, ["computer"]);
    assert_eq!(allowed.version, 1, "allowing is not a new version");

    let mut next = made("focus-guard");
    next.code.push_str("// stricter\n");
    let second = apps.save(&next, "second").unwrap();
    assert_eq!(second.version, 2);
    assert_eq!(second.allowed, ["computer"]);
    assert_eq!(second.request, "second");
    assert!(apps
        .get("focus-guard")
        .unwrap()
        .code
        .ends_with("// stricter\n"));
    assert_eq!(apps.save(&next, "third").unwrap().version, 3);

    // Allowing twice does not repeat it, and it can be taken back.
    assert_eq!(
        apps.allow("focus-guard", "computer", true).unwrap().allowed,
        ["computer"]
    );
    assert!(apps
        .allow("focus-guard", "computer", false)
        .unwrap()
        .allowed
        .is_empty());
    assert!(apps.get("focus-guard").unwrap().manifest.allowed.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_computer_can_be_allowed_and_only_for_an_app_that_exists() {
    let dir = scratch("store-allow");
    let apps = Apps::at(dir.clone());
    apps.save(&made("focus-guard"), "x").unwrap();
    for what in ["camera", "network", "", "Computer", "../computer"] {
        assert!(apps.allow("focus-guard", what, true).is_err(), "{what:?}");
    }
    assert!(apps.allow("no-such-app", "computer", true).is_err());
    assert!(apps.allow("../focus-guard", "computer", true).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_list_is_newest_first_and_skips_what_is_not_an_app() {
    let dir = scratch("store-list");
    let apps = Apps::at(dir.clone());
    for name in ["first-app", "second-app", "third-app"] {
        apps.save(&made(name), name).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Things that are not apps: a stray file, a hidden folder, a folder without a manifest, a
    // folder whose manifest names another app, and one that is not JSON.
    std::fs::write(dir.join("notes.txt"), "x").unwrap();
    std::fs::create_dir_all(dir.join(".cache")).unwrap();
    std::fs::create_dir_all(dir.join("empty-app")).unwrap();
    std::fs::create_dir_all(dir.join("liar-app")).unwrap();
    std::fs::copy(
        dir.join("first-app/app.json"),
        dir.join("liar-app/app.json"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("broken-app")).unwrap();
    std::fs::write(dir.join("broken-app/app.json"), "not json").unwrap();

    let names: Vec<String> = apps.list().into_iter().map(|m| m.name).collect();
    assert_eq!(names, ["third-app", "second-app", "first-app"]);
    assert!(apps.get("liar-app").is_none());
    assert!(apps.get("broken-app").is_none());

    // Saving one again moves it to the front.
    std::thread::sleep(std::time::Duration::from_millis(5));
    apps.save(&made("first-app"), "again").unwrap();
    assert_eq!(apps.list()[0].name, "first-app");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn names_outside_the_contract_are_refused() {
    let dir = scratch("store-names");
    let apps = Apps::at(dir.clone());
    for name in [
        "",
        "a",
        "Focus-Guard",
        "focus guard",
        "focus_guard",
        "-focus",
        "../escape",
        "a/b",
        "a\\b",
        ".hidden",
        "nul",
        "con",
        "com1",
        &"a".repeat(41),
    ] {
        assert!(apps.save(&made(name), "x").is_err(), "{name:?}");
        assert!(apps.get(name).is_none(), "{name:?}");
        assert!(apps.remove(name).is_err(), "{name:?}");
    }
    assert!(!dir.exists() || std::fs::read_dir(&dir).unwrap().count() == 0);
    let _ = std::fs::remove_dir_all(dir.parent().unwrap().join("escape"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_module_that_breaks_the_rules_is_not_saved() {
    let dir = scratch("store-rules");
    let apps = Apps::at(dir.clone());
    let with = |change: &dyn Fn(&mut Made)| {
        let mut m = made("focus-guard");
        change(&mut m);
        m
    };
    let bad = [
        with(&|m| m.needs = vec!["gps".to_string()]),
        with(&|m| m.about = "  \n ".to_string()),
        with(&|m| m.code = "// name: focus-guard\nfunction main() {}\n".to_string()),
        with(&|m| m.code = format!("import x from 'https://example.com/x.js';\n{}", m.code)),
        with(&|m| m.code = format!("{}await import('./other.js');\n", m.code)),
        with(&|m| m.code = format!("{}// {}\n", m.code, "x".repeat(64 * 1024))),
        with(&|m| m.code = String::new()),
    ];
    for m in &bad {
        assert!(
            apps.save(m, "x").is_err(),
            "{:?}",
            m.code.chars().take(60).collect::<String>()
        );
    }
    assert!(apps.list().is_empty());
    // A long about line and a long request are shortened, not refused.
    let long = with(&|m| m.about = "word ".repeat(100));
    let saved = apps.save(&long, &"r".repeat(5000)).unwrap();
    assert_eq!(saved.about.chars().count(), 200);
    assert_eq!(saved.request.chars().count(), 2000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sound_files_go_into_the_apps_files_folder() {
    let dir = scratch("store-files");
    let apps = Apps::at(dir.clone());
    apps.save(&made("focus-guard"), "x").unwrap();
    assert!(apps.files("focus-guard").is_empty());

    let path = apps
        .add_file("focus-guard", "do-your-work.mp3", b"ID3 not really")
        .unwrap();
    assert_eq!(path, dir.join("focus-guard/files/do-your-work.mp3"));
    assert_eq!(std::fs::read(&path).unwrap(), b"ID3 not really");
    apps.add_file("focus-guard", "Alarm_2.WAV", b"RIFF")
        .unwrap();
    // The same name again replaces the file.
    apps.add_file("focus-guard", "do-your-work.mp3", b"newer")
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"newer");
    assert_eq!(
        apps.files("focus-guard"),
        ["Alarm_2.WAV", "do-your-work.mp3"]
    );

    for name in [
        "page.html",
        "app.js",
        "script.mjs",
        "clip",
        "clip.mp3.exe",
        "../clip.mp3",
        "sub/clip.mp3",
        "sub\\clip.mp3",
        ".hidden.mp3",
        "a b.mp3",
        "nul.mp3",
        "",
    ] {
        assert!(
            apps.add_file("focus-guard", name, b"x").is_err(),
            "{name:?}"
        );
    }
    assert!(apps.add_file("focus-guard", "empty.mp3", b"").is_err());
    let too_big = vec![0u8; opendive_apps::names::MAX_FILE_BYTES + 1];
    assert!(apps.add_file("focus-guard", "big.mp3", &too_big).is_err());
    assert!(apps.add_file("no-such-app", "clip.mp3", b"x").is_err());
    assert!(apps.add_file("../focus-guard", "clip.mp3", b"x").is_err());
    assert_eq!(apps.files("focus-guard").len(), 2);
    assert!(!dir.join("clip.mp3").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn removing_an_app_takes_its_folder_and_nothing_else() {
    let dir = scratch("store-remove");
    let apps = Apps::at(dir.clone());
    apps.save(&made("focus-guard"), "x").unwrap();
    apps.save(&made("other-app"), "x").unwrap();
    apps.add_file("focus-guard", "clip.mp3", b"x").unwrap();

    assert_eq!(apps.remove("focus-guard"), Ok(true));
    assert!(!dir.join("focus-guard").exists());
    assert_eq!(apps.remove("focus-guard"), Ok(false));
    assert!(apps.get("other-app").is_some());
    assert_eq!(apps.list().len(), 1);

    // Saved again after a removal, it starts over.
    let again = apps.save(&made("focus-guard"), "x").unwrap();
    assert_eq!(again.version, 1);
    assert!(again.allowed.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn links_that_lead_out_of_the_folder_are_not_followed() {
    use std::os::unix::fs::symlink;
    let dir = scratch("store-links");
    let outside = scratch("store-links-outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), "keep").unwrap();
    let apps = Apps::at(dir.clone());
    apps.save(&made("focus-guard"), "x").unwrap();
    apps.save(&made("real-app"), "x").unwrap();

    // An app folder that is a link to somewhere else is not an app, and is not written to.
    std::fs::create_dir_all(outside.join("elsewhere")).unwrap();
    std::fs::copy(
        dir.join("real-app/app.json"),
        outside.join("elsewhere/app.json"),
    )
    .unwrap();
    symlink(outside.join("elsewhere"), dir.join("linked-app")).unwrap();
    assert!(apps.get("linked-app").is_none());
    assert!(apps.save(&made("linked-app"), "x").is_err());
    assert!(!outside.join("elsewhere/app.js").exists());

    // A module that is a link to another app's module is not read either.
    std::fs::remove_file(dir.join("focus-guard/app.js")).unwrap();
    symlink(dir.join("real-app/app.js"), dir.join("focus-guard/app.js")).unwrap();
    assert!(apps.get("focus-guard").is_none());

    // A files folder that is a link is not written through.
    symlink(&outside, dir.join("real-app/files")).unwrap();
    assert!(apps.add_file("real-app", "clip.mp3", b"x").is_err());
    assert!(!outside.join("clip.mp3").exists());
    assert!(apps.files("real-app").is_empty());

    // Removing a linked app removes the link, never what it points at.
    assert_eq!(apps.remove("linked-app"), Ok(true));
    assert!(outside.join("elsewhere/app.json").exists());
    assert_eq!(apps.remove("real-app"), Ok(true));
    assert!(outside.join("keep.txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn clones_share_one_folder() {
    let dir = scratch("store-clone");
    let apps = Apps::at(dir.clone());
    let other = apps.clone();
    apps.save(&made("focus-guard"), "x").unwrap();
    assert!(other.get("focus-guard").is_some());
    assert_eq!(other.dir(), apps.dir());
    let _ = std::fs::remove_dir_all(&dir);
}
