//! KickCapture background notifier: checks the app's saved channels
//! (`channels.json` next to the configuration) every minute and shows a
//! desktop notification when one goes live. Runs on its own, with or
//! without the app.
//!
//! `kickcapture-notify`            run (one instance per user session)
//! `kickcapture-notify install`    start now and at every sign-in, revived if it stops
//! `kickcapture-notify uninstall`  stop and remove the scheduled task
//! `kickcapture-notify test`       show a test notification
//! `kickcapture-notify open`       bring the app to the front, or start it
//!                                 (what clicking a notification runs)

// No console window when started at sign-in.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use kickcapture_core::{Error, config::Settings, http::HttpClient, kick::KickResolver, resolver::StreamResolver};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

/// Same pace as the app's channel list.
const POLL_EVERY: Duration = Duration::from_secs(60);
/// The name notifications are shown under (registered in `register`).
const APP_ID: &str = "com.kickcapture.notify";
/// The scheduled task that starts and revives the notifier (see `task_xml`).
/// The installer script uses the same name.
const TASK: &str = "KickCapture Notifier";
/// Where versions before the task started from (removed on install).
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "KickCapture Notifier";
/// URL scheme a notification click launches (registered in `register`).
const PROTOCOL: &str = "kickcapture-notify";
const USAGE: &str = "usage: kickcapture-notify [install | uninstall | test | open]";

fn main() -> ExitCode {
    attach_console();
    let result = match std::env::args().nth(1).as_deref() {
        None => run(),
        Some("install") => install(),
        Some("uninstall") => uninstall(),
        Some("test") => test(),
        Some("open") => {
            if let Ok(config) = config_path() {
                init_logging(&config);
            }
            open_app();
            Ok(())
        }
        Some(_) => {
            println!("{USAGE}");
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kickcapture-notify: {e:#}");
            tracing::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

/// The app's configuration file (same override as the app: `KICKCAPTURE_CONFIG`).
fn config_path() -> Result<PathBuf> {
    std::env::var_os("KICKCAPTURE_CONFIG").map(PathBuf::from).or_else(Settings::default_path).context("no configuration directory on this system")
}

/// One entry of the app's `channels.json` (written by the app's channel list).
#[derive(Deserialize)]
struct SavedChannel {
    name: String,
}

fn load_channels(config: &Path) -> Vec<String> {
    let path = config.parent().map_or_else(|| PathBuf::from("channels.json"), |d| d.join("channels.json"));
    let saved: Vec<SavedChannel> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    saved.into_iter().map(|c| c.name).collect()
}

fn run() -> Result<()> {
    if already_running() {
        return Ok(());
    }
    let config = config_path()?;
    init_logging(&config);
    register();
    let settings = Settings::load(config.is_file().then_some(config.as_path())).unwrap_or_default();
    let http = HttpClient::new(&settings.network)?;
    tracing::info!(config = %config.display(), "notifier started");

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let never = CancellationToken::new();
        // Last known state per channel: true = live. Missing = not known yet,
        // so channels already live when the notifier starts are announced once.
        let mut live: HashMap<String, bool> = HashMap::new();
        loop {
            let channels = load_channels(&config);
            live.retain(|name, _| channels.contains(name));
            for name in channels {
                let resolver = KickResolver::new(http.clone(), name.clone());
                let now = match resolver.resolve(&never).await {
                    Ok(stream) => {
                        if went_live(live.get(&name).copied(), true) {
                            announce(&name, stream.title.as_deref(), stream.category.as_deref());
                        }
                        Some(true)
                    }
                    Err(Error::ChannelOffline(_) | Error::ChannelNotFound(_)) => Some(false),
                    // A failed check says nothing about the channel: keep its last state.
                    Err(e) => {
                        tracing::warn!(channel = %name, error = %e, "check failed");
                        None
                    }
                };
                if let Some(now) = now {
                    live.insert(name, now);
                }
            }
            tokio::time::sleep(POLL_EVERY).await;
        }
    })
}

/// A live result is news unless the channel was already known to be live.
fn went_live(was: Option<bool>, now: bool) -> bool {
    now && was != Some(true)
}

fn announce(channel: &str, title: Option<&str>, category: Option<&str>) {
    tracing::info!(channel, "went live");
    let fallback = format!("kick.com/{channel}");
    if let Err(e) = notify(&format!("{channel} is live"), title.unwrap_or(&fallback), category.unwrap_or("")) {
        tracing::warn!(channel, error = %e, "could not show the notification");
    }
}

/// Shows a notification. Clicking it (as a popup or later in the Action
/// Center) launches `kickcapture-notify open` through the registered
/// protocol, so it works even if this process is gone by then.
#[cfg(windows)]
fn notify(summary: &str, line1: &str, line2: &str) -> Result<()> {
    use windows::{
        Data::Xml::Dom::XmlDocument,
        UI::Notifications::{ToastNotification, ToastNotificationManager},
        core::HSTRING,
    };
    let text = |t: &str| if t.is_empty() { String::new() } else { format!("<text>{}</text>", xml_escape(t)) };
    let xml = format!(
        r#"<toast activationType="protocol" launch="{PROTOCOL}:open"><visual><binding template="ToastGeneric">{}{}{}</binding></visual></toast>"#,
        text(summary),
        text(line1),
        text(line2)
    );
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    // While this process runs, a click also lands here, and Windows lets the
    // notification's owner change the focused window: a launched `open`
    // process is refused that. Only focuses; `open` starts the app.
    toast.Activated(&windows::Foundation::TypedEventHandler::new(|_, _| {
        focus_app();
        Ok(())
    }))?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?.Show(&toast)?;
    // Windows drops a toast whose sender exits right away (`test`).
    std::thread::sleep(Duration::from_millis(500));
    Ok(())
}

/// Stream titles go into the toast XML as text.
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

#[cfg(not(windows))]
fn notify(summary: &str, line1: &str, line2: &str) -> Result<()> {
    notify_rust::Notification::new().summary(summary).body(&format!("{line1}
{line2}")).show()?;
    Ok(())
}

/// The app's executable: installed (and built) next to the notifier.
const APP_EXE: &str = if cfg!(windows) { "kickcapture-app.exe" } else { "kickcapture-app" };

/// Brings the running app to the front, or starts it.
fn open_app() {
    if focus_app() {
        return;
    }
    let exe = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(APP_EXE)));
    match exe {
        Some(exe) if exe.is_file() => {
            if let Err(e) = Command::new(&exe).spawn() {
                tracing::warn!(error = %e, "could not start the app");
            }
        }
        _ => tracing::warn!("the app is not next to the notifier ({APP_EXE})"),
    }
}

/// Finds the app's main window by its process's executable name (the
/// window title alone also matches an Explorer window on the KickCapture folder).
#[cfg(windows)]
fn focus_app() -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HWND, LPARAM},
        System::Threading::{AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
        UI::{
            Input::KeyboardAndMouse::{KEYEVENTF_KEYUP, VK_MENU, keybd_event},
            WindowsAndMessaging::{BringWindowToTop, EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow, SwitchToThisWindow},
        },
    };

    unsafe extern "system" fn visit(hwnd: HWND, found: LPARAM) -> i32 {
        // SAFETY: called by EnumWindows with a live window; `found` points at the caller's HWND.
        unsafe {
            if IsWindowVisible(hwnd) == 0 || GetWindowTextLengthW(hwnd) == 0 {
                return 1;
            }
            // A debug build's console window reports the app's process id too.
            let mut class = [0u16; 64];
            let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            if String::from_utf16_lossy(&class[..n.max(0) as usize]) == "ConsoleWindowClass" {
                return 1;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return 1;
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(process);
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            if ok && Path::new(&path).file_name().is_some_and(|n| n.eq_ignore_ascii_case(APP_EXE)) {
                *(found as *mut HWND) = hwnd;
                return 0; // stop
            }
            1
        }
    }

    let mut found: HWND = std::ptr::null_mut();
    // SAFETY: `visit` only writes `found`, which outlives the call.
    unsafe {
        EnumWindows(Some(visit), &mut found as *mut HWND as LPARAM);
        if found.is_null() {
            return false;
        }
        if IsIconic(found) != 0 {
            ShowWindow(found, SW_RESTORE);
        }
        // Windows only lets the process that owns the focus (or one it
        // allowed) switch windows. A notification click should allow us;
        // if Windows refuses anyway, try the usual workarounds: share the
        // focused window's input queue, an Alt press, and Alt+Tab's switch.
        // shortcut: verified only with synthetic clicks, which Windows refused
        // (the window is restored, the taskbar flashes); check with a real click.
        let mut how = "plain";
        SetForegroundWindow(found);
        for attempt in 0..5 {
            if GetForegroundWindow() == found {
                break;
            }
            how = "workaround";
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(300));
            }
            let me = GetCurrentThreadId();
            let owner = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
            let attached = owner != 0 && owner != me && AttachThreadInput(me, owner, 1) != 0;
            keybd_event(VK_MENU as u8, 0, 0, 0);
            keybd_event(VK_MENU as u8, 0, KEYEVENTF_KEYUP, 0);
            SetForegroundWindow(found);
            BringWindowToTop(found);
            // What Alt+Tab uses; activates even where the call above is refused.
            SwitchToThisWindow(found, 1);
            if attached {
                AttachThreadInput(me, owner, 0);
            }
        }
        tracing::info!(front = GetForegroundWindow() == found, how, "app brought to the front");
    }
    true
}

#[cfg(not(windows))]
fn focus_app() -> bool {
    false
}

fn test() -> Result<()> {
    register();
    notify("KickCapture", "Live notifications are working.", "Click to open the app.")?;
    println!("test notification sent; clicking it opens the app");
    Ok(())
}

fn install() -> Result<()> {
    let exe = std::env::current_exe()?;
    let name = std::env::var("USERNAME").context("USERNAME is not set")?;
    let user = std::env::var("USERDOMAIN").map_or(name.clone(), |domain| format!(r"{domain}\{name}"));
    // schtasks reads task XML reliably only as UTF-16 with a BOM.
    let xml: Vec<u8> = std::iter::once(0xFEFF).chain(task_xml(&exe, &user).encode_utf16()).flat_map(u16::to_le_bytes).collect();
    let file = std::env::temp_dir().join("kickcapture-notify-task.xml");
    std::fs::write(&file, xml)?;
    let created = tool("schtasks", &["/create", "/tn", TASK, "/xml", &file.to_string_lossy(), "/f"]);
    let _ = std::fs::remove_file(&file);
    created?;
    // Older versions started from the Run key; the task replaces it.
    let _ = reg(&["delete", RUN_KEY, "/v", RUN_VALUE, "/f"]);
    register();
    tool("schtasks", &["/run", "/tn", TASK])?;
    println!("installed: the notifier runs now and at every sign-in, and is restarted within a minute if it stops ({})", exe.display());
    Ok(())
}

/// The scheduled task: starts the notifier at sign-in, and every minute
/// starts it again unless it is still running (IgnoreNew), which revives
/// it after a crash or a kill. Only while this user is signed in, with no
/// time limit and on battery too.
fn task_xml(exe: &Path, user: &str) -> String {
    let user = xml_escape(user);
    let exe = xml_escape(&exe.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>KickCapture: notifies when a saved channel goes live.</Description></RegistrationInfo>
  <Triggers>
    <LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger>
    <TimeTrigger>
      <Repetition><Interval>PT1M</Interval><StopAtDurationEnd>false</StopAtDurationEnd></Repetition>
      <StartBoundary>2000-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>"{exe}"</Command></Exec></Actions>
</Task>"#
    )
}

fn uninstall() -> Result<()> {
    // Missing entries are fine: uninstalling twice is not an error.
    // The task goes first so it cannot revive the process killed below.
    let _ = tool("schtasks", &["/delete", "/tn", TASK, "/f"]);
    let _ = reg(&["delete", RUN_KEY, "/v", RUN_VALUE, "/f"]);
    let _ = reg(&["delete", &format!(r"HKCU\Software\Classes\AppUserModelId\{APP_ID}"), "/f"]);
    let _ = reg(&["delete", &format!(r"HKCU\Software\Classes\{PROTOCOL}"), "/f"]);
    let exe = std::env::current_exe()?;
    let image = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "kickcapture-notify.exe".into());
    let mut kill = Command::new("taskkill");
    kill.args(["/F", "/IM", &image, "/FI", &format!("PID ne {}", std::process::id())]);
    no_window(&mut kill);
    let _ = kill.output();
    println!("uninstalled: the notifier is stopped and no longer starts at sign-in");
    Ok(())
}

/// Lets notifications from this unpackaged exe show as "KickCapture" with
/// the app icon (Windows needs the name registered under the app id), and
/// registers the protocol a click launches. Rewritten at every start so the
/// paths follow the exe.
fn register() {
    if !cfg!(windows) {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let key = format!(r"HKCU\Software\Classes\{PROTOCOL}");
        let _ = reg(&["add", &key, "/ve", "/d", "URL:KickCapture Notifier", "/f"]);
        let _ = reg(&["add", &key, "/v", "URL Protocol", "/d", "", "/f"]);
        let _ = reg(&["add", &format!(r"{key}\shell\open\command"), "/ve", "/d", &format!("\"{}\" open", exe.display()), "/f"]);
    }
    let key = format!(r"HKCU\Software\Classes\AppUserModelId\{APP_ID}");
    let _ = reg(&["add", &key, "/v", "DisplayName", "/t", "REG_SZ", "/d", "KickCapture", "/f"]);
    // Installed: next to the exe. From a build: the workspace assets.
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
    let icon = [
        exe_dir.map(|d| d.join("assets/icons/icon-256.png")),
        Some(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/icons/icon-256.png"))),
    ]
    .into_iter()
    .flatten()
    .find(|p| p.is_file())
    .and_then(|p| p.canonicalize().ok());
    if let Some(icon) = icon {
        let icon = icon.to_string_lossy().trim_start_matches(r"\\?\").to_owned();
        let _ = reg(&["add", &key, "/v", "IconUri", "/t", "REG_SZ", "/d", &icon, "/f"]);
    }
}

fn reg(args: &[&str]) -> Result<()> {
    tool("reg", args)
}

/// Runs a Windows command-line tool without a console window.
fn tool(program: &str, args: &[&str]) -> Result<()> {
    let mut c = Command::new(program);
    c.args(args);
    no_window(&mut c);
    let out = c.output().with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        bail!("{program} {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn no_window(_c: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        _c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
}

/// Logs to `kickcapture-notify.log` next to the configuration.
fn init_logging(config: &Path) {
    let Some(dir) = config.parent() else { return };
    let _ = std::fs::create_dir_all(dir);
    let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("kickcapture-notify.log")) else { return };
    let filter = tracing_subscriber::EnvFilter::try_from_env("KICKCAPTURE_LOG").unwrap_or_else(|_| "info".into());
    let _ = tracing_subscriber::fmt().with_ansi(false).with_env_filter(filter).with_writer(Mutex::new(file)).try_init();
}

/// One notifier per user session (a named mutex held until exit).
#[cfg(windows)]
fn already_running() -> bool {
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
    };
    let name: Vec<u16> = "Local\\KickCaptureNotifier\0".encode_utf16().collect();
    // SAFETY: a valid NUL-terminated name; the handle is kept for the process lifetime.
    unsafe {
        CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        GetLastError() == ERROR_ALREADY_EXISTS
    }
}

#[cfg(not(windows))]
fn already_running() -> bool {
    false
}

/// A windowless exe has no console: borrow the terminal's when started from one,
/// so `install`/`uninstall` can print.
fn attach_console() {
    #[cfg(windows)]
    // SAFETY: plain Win32 call; failing (no parent console) is fine.
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announces_only_new_live_states() {
        assert!(went_live(None, true), "live at start is announced once");
        assert!(went_live(Some(false), true), "offline -> live");
        assert!(!went_live(Some(true), true), "still live");
        assert!(!went_live(Some(false), false));
        assert!(!went_live(None, false));
    }

    #[test]
    fn titles_cannot_break_the_toast_xml() {
        assert_eq!(xml_escape(r#"<b>"Tom & Jerry's"</b>"#), "&lt;b&gt;&quot;Tom &amp; Jerry&apos;s&quot;&lt;/b&gt;");
    }
}
