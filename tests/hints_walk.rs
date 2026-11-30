//! pleamar#175, `hints`: what the walking offers and presses, filmed (`--film`, on a virtual
//! clock) with the keys typed by the film's script and the scene's facts read frame by frame
//! (`--record`). Without a card to paint with, it says so and passes, like `list_view_presses`:
//! `cargo test --release --test hints_walk -- --ignored` (on a machine without one, with
//! software Vulkan).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn has_card() -> bool {
    let instance = wgpu::Instance::default();
    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).is_ok()
}

/// A pleamar filming `scene` (a path) with a home of its own: nothing of the person's
/// (skills, sockets, settings) is read or written.
fn pleamar(dir: &Path, scene: &Path, seconds: &str, fps: &str, record: &str, script: &str) -> Command {
    let home = dir.join("home");
    for d in [".config", ".cache", ".local/share", ".local/state", "run"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let out = dir.join("frames");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_pleamar"));
    c.env_clear();
    for keep in ["PATH", "LD_LIBRARY_PATH", "VK_ICD_FILENAMES", "VK_DRIVER_FILES", "LIBGL_ALWAYS_SOFTWARE", "WGPU_BACKEND", "WGPU_ADAPTER_NAME"] {
        if let Some(v) = std::env::var_os(keep) {
            c.env(keep, v);
        }
    }
    c.env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("PLEAMAR_SOCKETS", home.join("run"))
        .env("PLEAMAR_NO_SKILL_REFRESH", "1");
    c.arg("--scene").arg(scene).arg("--film").arg(&out).args(["--no-hud", "--seconds", seconds, "--fps", fps, "--record", record, "--mouse", script]);
    c
}

fn dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("hints-walk-{name}-{}", std::process::id()))
}

/// The film of a scene of `tests/`: each recorded frame's values (all numbers), and what it said.
fn film(scene: &str, record: &str, script: &str) -> (Vec<Vec<f32>>, String) {
    let d = dir(scene.trim_end_matches(".plm"));
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(scene);
    let done = pleamar(&d, &path, "3", "20", record, script).output().expect("pleamar runs");
    let said = String::from_utf8_lossy(&done.stderr).into_owned();
    assert!(done.status.success(), "the film failed: {said}");
    let _ = std::fs::remove_dir_all(&d);
    let frames = String::from_utf8_lossy(&done.stdout)
        .lines()
        .filter_map(|l| {
            let v: Vec<f32> = l.split('\t').skip(1).filter_map(|x| x.parse::<f32>().ok()).collect();
            (!v.is_empty()).then_some(v)
        })
        .collect();
    (frames, said)
}

#[test]
#[ignore = "films with a graphics card (a minute in debug on a software one); run with --ignored"]
fn a_zone_the_clip_hides_is_neither_offered_nor_pressed() {
    if !has_card() {
        eprintln!("no graphics card: not filmed");
        return;
    }
    // Six buttons, three in sight: the three it offers are `a s d`, and `g` (the fifth, out of
    // sight, before the fix) is no chord at all.
    let (frames, said) = film("hints-clipped.plm", "walk.count,got", "emit:walk@300 key:g@800 key:d@1400");
    assert!(said.contains("hints · 3 zones · a s d"), "{said}");
    let counts: Vec<f32> = frames.iter().map(|f| f[0]).collect();
    assert!(counts.contains(&3.0), "three offered: {counts:?}");
    assert_eq!(frames.last().unwrap()[1], 3.0, "`d` pressed the third, and `g` nothing");
}

#[test]
#[ignore = "films with a graphics card (a minute in debug on a software one); run with --ignored"]
fn a_scene_read_again_while_walking_goes_on_without_it() {
    if !has_card() {
        eprintln!("no graphics card: not filmed");
        return;
    }
    // The scene is a copy the test can write over: once the walking is on, it is written again
    // with no `hints` and its zones moved, and the render reads it again under the walking (the
    // element it walked is no longer there: it panicked at `hint.rs`, `&scene.hints[h]`).
    let d = dir("reload");
    std::fs::create_dir_all(&d).unwrap();
    let scene = d.join("reload.plm");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hints-reload.plm"), &scene).unwrap();
    let mut child = pleamar(&d, &scene, "1500", "2", "got", "emit:walk@600").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("pleamar runs");
    // What it prints (`reload · …`) is read beside, or a full pipe would stop it.
    let out = child.stdout.take().unwrap();
    let printed = std::thread::spawn(move || std::io::read_to_string(out).unwrap_or_default());
    let mut said = String::new();
    let mut written = false;
    for line in BufReader::new(child.stderr.take().unwrap()).lines().map_while(Result::ok) {
        if !written && line.contains("hints · 2 zones") {
            std::fs::write(&scene, "scene Reload {\n    surface { size: 420, 200 }\n    fact got = 0\n    zone box ok { from: 40, 40; size: 160, 36 }\n    zone box no { from: 40, 100; size: 160, 36 }\n    on press ok { got = 1 }\n}\n").unwrap();
            written = true;
        }
        said.push_str(&line);
        said.push('\n');
    }
    let done = child.wait().unwrap();
    said.push_str(&printed.join().unwrap());
    let _ = std::fs::remove_dir_all(&d);
    assert!(written, "the walking never started: {said}");
    assert!(said.contains("reload ·"), "the scene was not read again before the film ended: {said}");
    assert!(!said.contains("panicked"), "{said}");
    assert!(done.success(), "{said}");
}

#[test]
#[ignore = "films with a graphics card (a minute in debug on a software one); run with --ignored"]
fn a_chord_presses_what_is_kept_for_a_person() {
    if !has_card() {
        eprintln!("no graphics card: not filmed");
        return;
    }
    // `a` is the zone with `agent: no`: the chord pressed it with an agent's look, and it was
    // refused («is for a person's hand»).
    let (frames, said) = film("hints-person.plm", "got", "emit:walk@300 key:a@800");
    assert!(!said.contains("for a person's hand"), "{said}");
    assert_eq!(frames.last().unwrap()[0], 1.0, "`a` pressed the zone kept for a person: {said}");
}

#[test]
#[ignore = "films with a graphics card (a minute in debug on a software one); run with --ignored"]
fn a_still_panel_is_walked_once() {
    if !has_card() {
        eprintln!("no graphics card: not filmed");
        return;
    }
    // Nothing moves: what it offered was taken for moved on the round after it started, and
    // walked again (a first letter typed in between was forgotten).
    let (_, said) = film("hints-person.plm", "got", "emit:walk@300");
    assert!(said.contains("hints · 2 zones"), "{said}");
    assert!(!said.contains("walked again"), "{said}");
}

#[test]
#[ignore = "films with a graphics card (a minute in debug on a software one); run with --ignored"]
fn a_page_asleep_is_not_walked() {
    if !has_card() {
        eprintln!("no graphics card: not filmed");
        return;
    }
    // The page's button is not there: one zone, the scene's, and `s` (the page's, before) is none.
    let (frames, said) = film("hints-page-asleep.plm", "got", "emit:walk@300 key:s@800");
    assert!(said.contains("hints · 1 zones · a"), "{said}");
    assert_eq!(frames.last().unwrap()[0], 0.0, "{said}");
}
