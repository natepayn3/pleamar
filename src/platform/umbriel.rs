//! Umbriel, through its own command line: `umbriel subscribe` keeps a
//! connection open and prints, as one JSON line, what changed.
//!
//! It is here for two things the wayland protocols cannot say: how many windows
//! a workspace holds, and which monitor someone is on. `ext-workspace` (the
//! generic path in `compositor`) names the workspaces and says which one is
//! active on each monitor, but not how full each one is; Umbriel's IPC does, and
//! a bar that draws a mark per window needs it. And Umbriel keeps the output the
//! pointer is on focused (`follows_mouse`), so the focused workspace's output is
//! the monitor the pointer is on, which is what a `hints` walks (`POINTER_MONITOR`).

use super::SysValue;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

/// The IPC socket Umbriel leaves in the runtime dir, named after its wayland
/// display. `UMBRIEL_SOCKET`, which Umbriel hands to what it starts, is the
/// same one, and reaches programs it did not start.
fn socket() -> Option<String> {
    if let Ok(s) = std::env::var("UMBRIEL_SOCKET") {
        if !s.is_empty() {
            return Some(s);
        }
    }
    let base = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let display = std::env::var("WAYLAND_DISPLAY").ok()?;
    Some(format!("{base}/umbriel-{display}.sock"))
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(name).is_file()))
}

/// If the socket is there, this is an Umbriel session (a stale one would not
/// answer, and then the subscription restarts until it does).
pub fn is_present() -> bool {
    socket().is_some_and(|s| std::path::Path::new(&s).exists()) && on_path("umbriel")
}

fn subscribe() -> std::io::Result<Child> {
    Command::new("umbriel").args(["subscribe", "workspaces"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
}

/// One of the lines `umbriel subscribe workspaces` writes: the workspaces as
/// the service hands them to the logic, or nothing if the line is about
/// something else.
fn reported(line: &str) -> Option<SysValue> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v["event"].as_str() != Some("workspaces") {
        return None;
    }
    Some(workspaces(&v["data"]))
}

fn workspaces(data: &serde_json::Value) -> SysValue {
    // The output whose workspace is focused: on a session whose focus follows
    // the pointer, the monitor someone is on. It is what a `hints` walks by
    // when no position of the pointer arrives.
    if let Some(name) = data
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| w["focused"].as_bool() == Some(true))
        .and_then(|w| w["output"].as_str())
        .filter(|o| !o.is_empty())
    {
        *super::POINTER_MONITOR.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(name.to_owned());
    }
    let mut list: Vec<(i64, SysValue)> = data
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let index = w["index"].as_i64()?;
            // Umbriel numbers each output's workspaces from 1: they are the
            // places `workspaces.focus` and a bar's marks speak of.
            (index > 0).then(|| {
                (index, SysValue::Map(vec![
                    ("id".into(), SysValue::Num(index as f64)),
                    ("name".into(), SysValue::Text(w["name"].as_str().unwrap_or("").to_owned())),
                    // The one thing `ext-workspace` cannot say.
                    ("windows".into(), SysValue::Num(w["window_count"].as_f64().unwrap_or(0.0))),
                    ("monitor".into(), SysValue::Text(w["output"].as_str().unwrap_or("").to_owned())),
                    // Whether it is the active one on its output: what a bar per screen needs.
                    ("active".into(), SysValue::Bool(w["active"].as_bool() == Some(true))),
                ]))
            })
        })
        .collect();
    list.sort_by_key(|(id, _)| *id);
    // The focused one of the session (each output has its own active one).
    let active = data
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| w["focused"].as_bool() == Some(true))
        .and_then(|w| w["index"].as_f64())
        .unwrap_or(0.0);
    SysValue::Map(vec![
        ("active".into(), SysValue::Num(active)),
        ("list".into(), SysValue::List(list.into_iter().map(|(_, v)| v).collect())),
    ])
}

pub fn service(name: &str, notify: Box<dyn Fn(SysValue) + Send>) -> bool {
    if name != "workspaces" || !is_present() {
        return false;
    }
    let Some(child) = subscribe().ok() else { return false };
    std::thread::Builder::new()
        .name("umbriel·workspaces".into())
        .spawn(move || follow(child, Some(notify)))
        .is_ok()
}

/// The focused output, for a scene that wants to know where the pointer is and
/// has no bar asking for the workspaces: it is the monitor the pointer is on
/// (`follows_mouse`), so the walk opens on the one someone is looking at.
pub fn watch_focus() {
    let _ = std::thread::Builder::new().name("umbriel·focus".into()).spawn(|| loop {
        // Only once a scene wants it: every scene comes through here, and most do not.
        // And `umbriel` not there for a moment is tried again, as `follow` does.
        if super::CURSOR_WANTED.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(child) = subscribe() {
                return follow(child, None);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    });
}

/// Reads what the subscription prints until the end, for as long as the session
/// lasts. `notify` is who waits for the workspaces (`None`: only the focused
/// output is kept, which is every line anyway).
fn follow(mut child: Child, notify: Option<Box<dyn Fn(SysValue) + Send>>) {
    let mut last = String::new();
    let mut wait = 1u64;
    loop {
        if let Some(out) = child.stdout.take() {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let Some(value) = reported(&line) else { continue };
                // It answered: the next time it goes, the wait starts short again.
                wait = 1;
                let fingerprint = format!("{value:?}");
                if fingerprint != last {
                    last = fingerprint;
                    if let Some(who) = &notify {
                        who(value);
                    }
                }
            }
        }
        let _ = child.wait();
        // Umbriel went (the session restarted, say): wait for it
        // again, less and less often, but never keep the old answer
        // on screen as if it were the current one.
        std::thread::sleep(std::time::Duration::from_secs(wait));
        wait = (wait * 2).min(30);
        // `umbriel` not there for a moment (an update, say): tried again later, not given up on.
        let Ok(next) = subscribe() else { continue };
        child = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which monitor is focused is one for the whole session, and the tests run side by side:
    /// the ones that read it take turns.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn the_focused_output_is_the_monitor_someone_is_on() {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // One workspace active on each monitor, the pointer over the second: Umbriel keeps that
        // one focused, and that is what a `hints` walks by when no position arrives.
        let line = r#"{"data":[{"active":true,"focused":false,"id":"DP-3:1","index":1,"name":"1","output":"DP-3","window_count":0},{"active":true,"focused":true,"id":"HDMI-A-1:1","index":1,"name":"1","output":"HDMI-A-1","window_count":0}],"event":"workspaces"}"#;
        assert!(reported(line).is_some(), "the workspaces line is read");
        assert_eq!(crate::platform::pointer_monitor().as_deref(), Some("HDMI-A-1"));
    }

    #[test]
    fn the_report_counts_the_windows_umbriel_says() {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let line = r#"{"data":[{"active":true,"focused":true,"id":"DP-3:1","index":1,"name":"1","output":"DP-3","window_count":2},{"active":false,"focused":false,"id":"DP-3:2","index":2,"name":"2","output":"DP-3","window_count":0}],"event":"workspaces"}"#;
        let report = format!("{:?}", reported(line).expect("the workspaces line is read"));
        assert!(report.contains(r#"("id", Num(1.0)), ("name", Text("1")), ("windows", Num(2.0)), ("monitor", Text("DP-3")), ("active", Bool(true))"#), "{report}");
        assert!(report.contains(r#"("windows", Num(0.0))"#), "{report}");
        assert!(report.starts_with(r#"Map([("active", Num(1.0)), ("list", List(["#), "{report}");
    }

    #[test]
    fn news_of_other_things_is_not_this_service() {
        assert!(reported(r#"{"data":[],"event":"windows"}"#).is_none());
        assert!(reported("not json").is_none());
    }
}
