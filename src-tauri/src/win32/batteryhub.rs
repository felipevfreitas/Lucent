//! Bridge to BatteryHub (github.com/ferloom/Wireless-Device-Battery-Monitor), the battery monitor for
//! wireless mice, headsets, keyboards and controllers. Lucent never talks to the devices itself.
//!
//! BatteryHub's own device dashboards are separate processes with a window of class
//! `BatteryHub.Dashboard`. The running taskbar program (hidden window `BatteryHub.Taskbar.Main`) sends
//! every such window the status of every device (`WM_COPYDATA`, kind 1) after each reading, and right
//! away when one says hello (kind 3). Lucent keeps one hidden window of that class, so it gets the
//! same live readings without reading any device or file. Clicking a device runs BatteryHub's own
//! `--dashboard <tab> <device>` with the status line BatteryHub sent, exactly as its menu does.

use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW, FindWindowW,
    GetMessageW, GetPropW, GetWindowThreadProcessId, IsIconic, MSG, MSGFLT_ALLOW, PostMessageW, RegisterClassW, SMTO_ABORTIFHUNG, SW_RESTORE,
    SendMessageTimeoutW, SetTimer, ShowWindow, TranslateMessage, WM_APP, WM_COPYDATA, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_POPUP,
};
use windows::core::{PCWSTR, PWSTR, w};

const TASKBAR_CLASS: PCWSTR = w!("BatteryHub.Taskbar.Main");
const DASHBOARD_CLASS: PCWSTR = w!("BatteryHub.Dashboard");
const KEY_PROP: PCWSTR = w!("BatteryHub.DeviceKey");
/// Taskbar -> dashboards: every device, one `encode_status` line each.
const COPY_STATUSES: usize = 1;
/// Dashboard -> taskbar: send me every device now.
const COPY_HELLO: usize = 3;
/// Taskbar -> dashboard: show tab `wparam` and come to the front.
const WM_DASH_TAB: u32 = WM_APP + 31;
/// Field separator of BatteryHub's status lines.
const SEP: char = '\u{1F}';
const TIMER_HELLO: usize = 1;
const HELLO_EVERY_MS: u32 = 15_000;

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HubDevice {
    pub key: String,
    pub name: String,
    /// mouse, headset, keyboard, gamepad, phone, microphone, earbuds, speaker, other
    pub kind: &'static str,
    /// -1 when unknown.
    pub percent: i32,
    /// "2.4 GHz receiver", "Bluetooth", ...
    pub via: String,
    pub detail: String,
    pub charging: bool,
    pub full: bool,
    pub asleep: bool,
    pub connected: bool,
    /// Unix seconds of the reading, when BatteryHub sent it.
    pub measured_at: Option<u64>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HubState {
    /// batteryhub-taskbar.exe is installed in its usual place, or running.
    pub installed: bool,
    pub running: bool,
    pub devices: Vec<HubDevice>,
}

#[derive(Default)]
struct Cache {
    /// (device, the status line as BatteryHub sent it: what `--dashboard` expects back)
    devices: Vec<(HubDevice, String)>,
}

static CACHE: Lazy<Mutex<Cache>> = Lazy::new(|| Mutex::new(Cache::default()));
/// Lucent's hidden `BatteryHub.Dashboard` window (0 until the listener thread made it).
static LISTENER: AtomicIsize = AtomicIsize::new(0);
static STARTED: std::sync::Once = std::sync::Once::new();

/// BatteryHub's devices. The first call starts the listener and waits briefly for the first answer.
pub fn state() -> HubState {
    let first = !STARTED.is_completed();
    STARTED.call_once(|| {
        std::thread::Builder::new().name("lucent-batteryhub".into()).spawn(run).ok();
    });
    let running = taskbar_window().is_some();
    if first && running {
        let until = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < until && CACHE.lock().map(|c| c.devices.is_empty()).unwrap_or(false) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if !running {
        // Closed BatteryHub: no stale levels.
        if let Ok(mut c) = CACHE.lock() {
            c.devices.clear();
        }
    }
    let devices = CACHE.lock().map(|c| c.devices.iter().map(|(d, _)| d.clone()).collect()).unwrap_or_default();
    HubState { installed: running || default_exe().is_file(), running, devices }
}

/// Opens BatteryHub's dashboard of the device (or brings its open dashboard to the front).
pub fn open_dashboard(key: &str) -> Result<(), String> {
    let line = CACHE
        .lock()
        .map_err(|e| e.to_string())?
        .devices
        .iter()
        .find(|(d, _)| d.key == key)
        .map(|(_, line)| line.clone())
        .ok_or("BatteryHub no longer lists this device")?;
    let id = fnv1a(key) as usize | 1;
    let own = LISTENER.load(Ordering::SeqCst);
    unsafe {
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, after, DASHBOARD_CLASS, None) {
            if h.0.is_null() {
                break;
            }
            after = Some(h);
            if h.0 as isize == own || GetPropW(h, KEY_PROP).0 as usize != id {
                continue;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let _ = AllowSetForegroundWindow(pid);
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = PostMessageW(Some(h), WM_DASH_TAB, WPARAM(0), LPARAM(0));
            return Ok(());
        }
    }
    let exe = running_exe().unwrap_or_else(default_exe);
    std::process::Command::new(&exe)
        .arg("--dashboard")
        .arg("0")
        .arg(line)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start {}: {e}", exe.display()))
}

/// Starts BatteryHub when it is installed but not running.
pub fn launch() -> Result<(), String> {
    if taskbar_window().is_some() {
        return Ok(());
    }
    let exe = default_exe();
    if !exe.is_file() {
        return Err("BatteryHub is not installed".into());
    }
    std::process::Command::new(&exe).spawn().map(|_| ()).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// History (BatteryHub's own file, read only)
// ---------------------------------------------------------------------------------------------

/// One stored reading. `start`: first reading after a gap (not joined to the one before).
#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HubPoint {
    pub t: u64,
    pub level: u8,
    pub charging: bool,
    pub start: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HubHistory {
    /// Readings of the last `hours` (plus the one before, so the line starts at the left edge).
    pub points: Vec<HubPoint>,
    /// Measured change while on battery, % per hour (positive), from the last 7 days.
    pub discharge_rate: Option<f64>,
    /// Measured change while charging, % per hour.
    pub charge_rate: Option<f64>,
}

const FLAG_CHARGING: u8 = 1;
const FLAG_START: u8 = 2;
const FLAG_FULL: u8 = 4;

fn history_file() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_default();
    base.join(r"BatteryHub\Taskbar\History.bin")
}

/// `BHH2`, then per device: key length (u8), key (UTF-8), point count (u32 LE), points
/// (time u32 LE unix seconds, level u8, flags u8).
fn parse_history(bytes: &[u8], key: &str) -> Vec<(u64, u8, u8)> {
    if bytes.get(..4) != Some(b"BHH2".as_slice()) {
        return Vec::new();
    }
    let mut i = 4;
    while i < bytes.len() {
        let Some(&len) = bytes.get(i) else { break };
        let Some(k) = bytes.get(i + 1..i + 1 + len as usize) else { break };
        i += 1 + len as usize;
        let Some(n) = bytes.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize) else { break };
        i += 4;
        let Some(pts) = bytes.get(i..i + n * 6) else { break };
        i += n * 6;
        if k == key.as_bytes() {
            return pts.chunks_exact(6).map(|p| (u32::from_le_bytes([p[0], p[1], p[2], p[3]]) as u64, p[4], p[5])).collect();
        }
    }
    Vec::new()
}

/// Average change per hour while on battery and while charging, over neighbouring readings of
/// one measured stretch. After a charge, a device repeats the level it reached for a while: that
/// time only counts once the level moved, or it would look like hours without any drop.
/// Needs 10 minutes and a change of 1 % at least.
fn rates(pts: &[(u64, u8, u8)]) -> (Option<f64>, Option<f64>) {
    let on_power = |f: u8| f & (FLAG_CHARGING | FLAG_FULL) != 0;
    let (mut drop, mut dis_secs, mut rise, mut chg_secs) = (0i64, 0u64, 0i64, 0u64);
    let mut settling = false;
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b.2 & FLAG_START != 0 || b.0 <= a.0 {
            continue;
        }
        let dt = b.0 - a.0;
        match (on_power(a.2), on_power(b.2)) {
            (true, true) => {
                settling = true;
                if b.1 > a.1 {
                    rise += (b.1 - a.1) as i64;
                    chg_secs += dt;
                } else if b.1 == a.1 && a.1 < 100 {
                    chg_secs += dt;
                }
            }
            (false, false) => {
                if settling && a.1 == b.1 {
                    continue;
                }
                settling = false;
                drop += a.1 as i64 - b.1 as i64;
                dis_secs += dt;
            }
            _ => settling = on_power(b.2),
        }
    }
    let rate = |change: i64, secs: u64| (change >= 1 && secs >= 600).then(|| change as f64 / (secs as f64 / 3600.0));
    (rate(drop, dis_secs), rate(rise, chg_secs))
}

/// The device's readings of the last `hours` and its measured rates.
pub fn history(key: &str, hours: u64) -> HubHistory {
    let bytes = std::fs::read(history_file()).unwrap_or_default();
    let all = parse_history(&bytes, key);
    let (discharge_rate, charge_rate) = rates(&all);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let from = now.saturating_sub(hours * 3600);
    let first = all.partition_point(|p| p.0 < from).saturating_sub(1);
    let points = all[first.min(all.len())..]
        .iter()
        .map(|&(t, level, flags)| HubPoint { t, level, charging: on_power_flag(flags), start: flags & FLAG_START != 0 })
        .collect();
    HubHistory { points, discharge_rate, charge_rate }
}

fn on_power_flag(flags: u8) -> bool {
    flags & (FLAG_CHARGING | FLAG_FULL) != 0
}

// ---------------------------------------------------------------------------------------------
// Listener window
// ---------------------------------------------------------------------------------------------

fn run() {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: instance.into(), lpszClassName: DASHBOARD_CLASS, ..Default::default() });
        // A top-level window (never shown): BatteryHub looks dashboards up with FindWindowEx on the
        // desktop, which skips message-only windows.
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            DASHBOARD_CLASS,
            w!("Lucent BatteryHub bridge"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };
        // An elevated Lucent would otherwise drop the readings of a non-elevated BatteryHub.
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
        LISTENER.store(hwnd.0 as isize, Ordering::SeqCst);
        say_hello(hwnd);
        SetTimer(Some(hwnd), TIMER_HELLO, HELLO_EVERY_MS, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn say_hello(own: HWND) {
    let Some(main) = taskbar_window() else { return };
    let cds = COPYDATASTRUCT { dwData: COPY_HELLO, cbData: 0, lpData: std::ptr::null_mut() };
    unsafe {
        let _ = SendMessageTimeoutW(main, WM_COPYDATA, WPARAM(own.0 as usize), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 2000, None);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            // Only BatteryHub's taskbar program may hand us readings.
            let from_taskbar = taskbar_window().is_some_and(|t| t.0 as usize == wp.0);
            let cds = unsafe { (lp.0 as *const COPYDATASTRUCT).as_ref() };
            if let (true, Some(cds)) = (from_taskbar, cds) {
                if cds.dwData == COPY_STATUSES && !cds.lpData.is_null() {
                    let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
                    let devices = parse_statuses(&String::from_utf8_lossy(bytes));
                    if let Ok(mut c) = CACHE.lock() {
                        c.devices = devices;
                    }
                }
            }
            LRESULT(1)
        }
        WM_TIMER if wp.0 == TIMER_HELLO => {
            say_hello(hwnd);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

fn taskbar_window() -> Option<HWND> {
    unsafe { FindWindowW(TASKBAR_CLASS, None).ok().filter(|h| !h.0.is_null()) }
}

fn default_exe() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_default();
    base.join(r"Programs\BatteryHub\Taskbar\batteryhub-taskbar.exe")
}

/// The running taskbar program's own exe (a custom install folder too).
fn running_exe() -> Option<std::path::PathBuf> {
    let main = taskbar_window()?;
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(main, Some(&mut pid));
        let process: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        ok.then(|| std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// BatteryHub's `util::fnv1a`: the id its dashboards keep in their `BatteryHub.DeviceKey` property.
fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for ch in s.encode_utf16() {
        h ^= ch as u32;
        h = h.wrapping_mul(16777619);
    }
    h
}

fn kind(n: &str) -> Option<&'static str> {
    Some(match n.parse::<u8>().unwrap_or(0) {
        1 => "mouse",
        2 => "headset",
        3 => "keyboard",
        4 => "gamepad",
        5 => "phone",
        6 => "microphone",
        7 => "earbuds",
        8 => "speaker",
        0 => "other",
        // CPU / GPU / RAM sensors and anything newer: not battery devices.
        _ => return None,
    })
}

/// One `dashboard::encode_status` line per device: key, name, reported name, via, kind, percent,
/// detail, level text, charging, full, asleep, connected, millivolts, hw, ...
fn parse_statuses(text: &str) -> Vec<(HubDevice, String)> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split(SEP).collect();
            if f.len() < 14 || f[0].is_empty() {
                return None;
            }
            let device = HubDevice {
                key: f[0].to_string(),
                name: f[1].to_string(),
                kind: kind(f[4])?,
                percent: f[5].parse().unwrap_or(-1),
                via: f[3].to_string(),
                detail: f[6].to_string(),
                charging: f[8] == "1",
                full: f[9] == "1",
                asleep: f[10] == "1",
                connected: f[11] == "1",
                measured_at: f.get(18).and_then(|t| t.parse().ok()),
            };
            Some((device, line.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_batteryhub_status_lines() {
        let s = SEP;
        let text = format!(
            "hid:046D:C539{s}Logitech G304{s}{s}Logitech receiver{s}1{s}30{s}{s}30%{s}0{s}0{s}0{s}1{s}3700{s}046D:C539{s}{s}{s}0{s}0{s}1765000000\n\
             cpu{s}CPU{s}{s}{s}9{s}12{s}{s}{s}0{s}0{s}0{s}1{s}0{s}{s}\n\
             bad line"
        );
        let list = parse_statuses(&text);
        assert_eq!(list.len(), 1);
        let (d, line) = &list[0];
        assert_eq!(d.name, "Logitech G304");
        assert_eq!(d.kind, "mouse");
        assert_eq!(d.percent, 30);
        assert_eq!(d.via, "Logitech receiver");
        assert!(d.connected && !d.charging);
        assert!(line.starts_with("hid:046D:C539"));
    }

    #[test]
    #[ignore = "needs a running BatteryHub"]
    fn live_state() {
        let s = state();
        println!("{s:#?}");
        for d in &s.devices {
            let h = history(&d.key, 12);
            println!("{}: {} points, discharge {:?} %/h, charge {:?} %/h", d.name, h.points.len(), h.discharge_rate, h.charge_rate);
        }
    }

    #[test]
    fn reads_history_and_rates() {
        let mut b = b"BHH2".to_vec();
        let mut push = |key: &str, pts: &[(u32, u8, u8)]| {
            b.push(key.len() as u8);
            b.extend_from_slice(key.as_bytes());
            b.extend_from_slice(&(pts.len() as u32).to_le_bytes());
            for (t, l, f) in pts {
                b.extend_from_slice(&t.to_le_bytes());
                b.push(*l);
                b.push(*f);
            }
        };
        push("other", &[(1, 50, 2)]);
        // 2 h on battery: 80 -> 76 (2 %/h), then a gap, then charging 40 -> 60 in 1 h.
        push("mouse", &[(0, 80, FLAG_START), (3600, 78, 0), (7200, 76, 0), (20000, 40, FLAG_START | FLAG_CHARGING), (23600, 60, FLAG_CHARGING)]);
        let pts = parse_history(&b, "mouse");
        assert_eq!(pts.len(), 5);
        let (dis, chg) = rates(&pts);
        assert!((dis.unwrap() - 2.0).abs() < 1e-9);
        assert!((chg.unwrap() - 20.0).abs() < 1e-9);
        assert!(parse_history(&b, "missing").is_empty());
        assert!(parse_history(b"nope", "mouse").is_empty());
    }

    #[test]
    fn fnv1a_matches_batteryhub() {
        // FNV-1a 32-bit over UTF-16 code units; "a" is a single unit, so the usual byte vector applies.
        assert_eq!(fnv1a(""), 2166136261);
        assert_eq!(fnv1a("a"), 0xe40c292c);
    }
}
