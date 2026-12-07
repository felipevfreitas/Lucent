//! Lucent Start pins: the « Pinned » grid of the Lucent Start menu, a list of its own (`kv.start_pins`), apart
//! from the dock pins (`kv.pinned_apps`). Right-click an app in the Start menu or its search results to pin or
//! unpin it there only.
//!
//! The list also follows Windows' own Start pins, so « Pin to Start » from Explorer, the desktop or any shell
//! menu shows up here too. Windows lets no program but Explorer pin to Start (the verb answers E_ACCESSDENIED),
//! but it does let any program read the layout (`Export-StartLayout`, Windows 11). Each sync diffs that layout
//! with the one seen last time (`kv.start_pins_native`): an app Windows pinned since is added at the end, one
//! Windows unpinned since is removed. Pins made or removed in Lucent are never undone by a sync.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::app_search::{self, APPS_FOLDER_PREFIX};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StartPin {
    /// Launch target (.lnk / .exe / `shell:AppsFolder\<AUMID>`), also the icon key.
    pub path: String,
    pub name: String,
}

pub const KV_PINS: &str = "start_pins";
pub const KV_NATIVE: &str = "start_pins_native";

/// The native layout is read at most this often (each read starts a hidden PowerShell).
const NATIVE_TTL: Duration = Duration::from_secs(4);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static LAST_READ: Lazy<Mutex<Option<(Instant, Option<Vec<String>>)>>> = Lazy::new(|| Mutex::new(None));

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Launch targets of Windows' own Start pins, in Start order. None when the layout cannot be read
/// (Windows 10, PowerShell missing or blocked): the Lucent list then stays as it is.
pub fn native_pins() -> Option<Vec<String>> {
    if let Some((at, pins)) = LAST_READ.lock().as_ref() {
        if at.elapsed() < NATIVE_TTL {
            return pins.clone();
        }
    }
    let pins = read_native();
    *LAST_READ.lock() = Some((Instant::now(), pins.clone()));
    pins
}

fn read_native() -> Option<Vec<String>> {
    let file = std::env::temp_dir().join(format!("lucent-start-layout-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let script = format!("Export-StartLayout -Path '{}'", file.to_string_lossy().replace('\'', "''"));
    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(30)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let json = std::fs::read_to_string(&file).ok();
    let _ = std::fs::remove_file(&file);
    let pins = parse_layout(&json?, |k| std::env::var(k).ok())?;
    Some(pins.into_iter().map(launchable).collect())
}

/// The index keeps one entry per name, so a Store app that also has a Start shortcut of the same name is listed
/// as that shortcut only; the launcher accepts only indexed Store ids, so such a pin uses the shortcut.
fn launchable(path: String) -> String {
    let Some(aumid) = path.strip_prefix(APPS_FOLDER_PREFIX) else { return path };
    if app_search::is_indexed(&path) {
        return path;
    }
    super::apps_enum::start_name(aumid).and_then(|n| app_search::path_named(&n)).unwrap_or(path)
}

/// `{"pinnedList":[{"desktopAppLink":"%APPDATA%\\…\\App.lnk"},{"packagedAppId":"Pkg!App"},…]}` -> launch targets.
fn parse_layout(json: &str, env: impl Fn(&str) -> Option<String>) -> Option<Vec<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Layout {
        pinned_list: Vec<Item>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Item {
        desktop_app_link: Option<String>,
        packaged_app_id: Option<String>,
    }
    let layout: Layout = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()?;
    Some(
        layout
            .pinned_list
            .into_iter()
            .filter_map(|i| match (i.desktop_app_link, i.packaged_app_id) {
                (Some(link), _) => Some(app_search::expand_path(&link, &env)),
                (None, Some(id)) => Some(format!("{APPS_FOLDER_PREFIX}{id}")),
                _ => None,
            })
            .collect(),
    )
}

/// Display name of a launch target: the launcher index's name, else the Start name of a packaged app,
/// else the file name.
pub fn name_of(path: &str) -> String {
    if let Some(name) = app_search::name_of(path) {
        return name;
    }
    if let Some(aumid) = path.strip_prefix(APPS_FOLDER_PREFIX) {
        if let Some(name) = super::apps_enum::start_name(aumid) {
            return name;
        }
        return aumid.split('!').next().unwrap_or(aumid).split('_').next().unwrap_or(aumid).to_string();
    }
    std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string())
}

/// Applies the changes Windows made to its own Start pins since `last_native` (None: first sync, every native
/// pin is taken) to the Lucent list. Returns the new list.
pub fn merge(mut pins: Vec<StartPin>, last_native: Option<&[String]>, native: &[String], name: impl Fn(&str) -> String) -> Vec<StartPin> {
    let was = |p: &str| last_native.is_some_and(|l| l.iter().any(|x| same(x, p)));
    let is = |p: &str| native.iter().any(|x| same(x, p));
    if let Some(last) = last_native {
        let removed: Vec<&String> = last.iter().filter(|p| !is(p)).collect();
        pins.retain(|p| !removed.iter().any(|r| same(r, &p.path)));
    }
    for path in native.iter().filter(|p| !was(p)) {
        if !pins.iter().any(|p| same(&p.path, path)) {
            pins.push(StartPin { path: path.clone(), name: name(path) });
        }
    }
    pins
}

pub fn pin(mut pins: Vec<StartPin>, path: String, name: String) -> Vec<StartPin> {
    if !pins.iter().any(|p| same(&p.path, &path)) {
        pins.push(StartPin { path, name });
    }
    pins
}

pub fn unpin(mut pins: Vec<StartPin>, path: &str) -> Vec<StartPin> {
    pins.retain(|p| !same(&p.path, path));
    pins
}

/// Puts the pins in the order of `paths` (a drag in the Start grid). Pins `paths` leaves out keep their
/// order after the others; paths that are not pinned are ignored.
pub fn reorder(pins: Vec<StartPin>, paths: &[String]) -> Vec<StartPin> {
    let (mut listed, rest): (Vec<StartPin>, Vec<StartPin>) = pins.into_iter().partition(|p| paths.iter().any(|x| same(x, &p.path)));
    listed.sort_by_key(|p| paths.iter().position(|x| same(x, &p.path)));
    listed.extend(rest);
    listed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(path: &str) -> StartPin {
        StartPin { path: path.into(), name: path.into() }
    }
    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn layout_links_expand_and_packaged_ids_become_apps_folder_targets() {
        let json = r#"{"pinnedList":[{"desktopAppLink":"%APPDATA%\\Start Menu\\Steam.lnk"},{"packagedAppId":"Microsoft.Paint_8wekyb3d8bbwe!App"},{"secondaryTile":{}}]}"#;
        let got = parse_layout(json, |k| (k == "APPDATA").then(|| "C:\\Users\\u\\AppData\\Roaming".to_string())).unwrap();
        assert_eq!(got, s(&["C:\\Users\\u\\AppData\\Roaming\\Start Menu\\Steam.lnk", "shell:AppsFolder\\Microsoft.Paint_8wekyb3d8bbwe!App"]));
        assert!(parse_layout("not json", |_| None).is_none());
    }

    #[test]
    fn first_sync_takes_every_native_pin() {
        let got = merge(vec![], None, &s(&["a", "b"]), |x| x.into());
        assert_eq!(got, vec![p("a"), p("b")]);
    }

    #[test]
    fn sync_adds_new_native_pins_and_drops_native_unpins_only() {
        // Lucent: x (pinned in Lucent), a. Windows had a, b (b unpinned in Lucent); now a removed, c added.
        let got = merge(vec![p("x"), p("a")], Some(&s(&["a", "b"])), &s(&["B", "c"]), |x| x.into());
        assert_eq!(got, vec![p("x"), p("c")]);
    }

    #[test]
    fn reorder_follows_the_given_paths_and_keeps_the_rest() {
        let got = reorder(vec![p("a"), p("b"), p("c"), p("d")], &s(&["C", "a", "zz", "b"]));
        assert_eq!(got, vec![p("c"), p("a"), p("b"), p("d")]);
    }

    #[test]
    fn pin_and_unpin_ignore_case_and_duplicates() {
        let pins = pin(vec![p("C:\\A.lnk")], "c:\\a.lnk".into(), "A".into());
        assert_eq!(pins.len(), 1);
        assert!(unpin(pins, "C:\\a.LNK").is_empty());
    }
}
