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
