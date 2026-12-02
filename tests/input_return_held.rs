//! pleamar#179: Return in a focused `input` sends, and is still a key the logic hears: down once,
//! up when let go, and `held("Return")` true at every submit its repeat makes. Filmed (`--film`,
//! on a virtual clock) with the keys of the film's script and the facts read frame by frame
//! (`--record`). Without a card to paint with, it says so and passes:
//! `cargo test --release --test input_return_held -- --ignored`.

use std::path::Path;
use std::process::Command;

fn has_card() -> bool {
    let instance = wgpu::Instance::default();
    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).is_ok()
}

#[test]
#[ignore = "films with a graphics card (a minute in debug on a software one); run with --ignored"]
fn a_held_return_in_a_field_goes_down_once_and_is_held_while_it_repeats() {
    if !has_card() {
        eprintln!("no graphics card: not filmed");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("input-return-held-{}", std::process::id()));
    let home = dir.join("home");
    for d in [".config", ".cache", ".local/share", ".local/state", "run"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let frames = dir.join("frames");
    std::fs::create_dir_all(&frames).unwrap();
    let scene = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/input-return-held.plm");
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
    // The field is clicked and typed into; Return is held a second (it repeats from 400 ms), then tapped.
    c.arg("--scene").arg(&scene).arg("--film").arg(&frames).args(["--no-hud", "--seconds", "3", "--fps", "20", "--record", "downs,ups,submits,held", "--mouse", "100,26@100 click@200 type:hi@300 keydown:Return@500 keyup:Return@1500 key:Return@2200"]);
    let done = c.output().expect("pleamar runs");
    let said = String::from_utf8_lossy(&done.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(done.status.success(), "the film failed: {said}");
    let last: Vec<f32> = String::from_utf8_lossy(&done.stdout)
        .lines()
        .filter_map(|l| {
            let v: Vec<f32> = l.split('\t').skip(1).filter_map(|x| x.parse::<f32>().ok()).collect();
            (v.len() == 4).then_some(v)
        })
        .last()
        .unwrap_or_else(|| panic!("nothing recorded: {said}"));
    let (downs, ups, submits, held) = (last[0], last[1], last[2], last[3]);
    assert_eq!(downs, 2.0, "one down for the hold and one for the tap: {last:?}");
    assert_eq!(ups, 2.0, "and as many ups: {last:?}");
    assert!(submits > 3.0, "the hold repeated its submit: {last:?}");
    assert_eq!(held, submits, "every submit was made with Return held: {last:?}");
}
