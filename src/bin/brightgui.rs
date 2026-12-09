#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! brightgui — a small desktop GUI for brightctl (eframe/egui).
//!
//! Controls monitor brightness via DDC/CI (external monitors) or the WMI
//! laptop-panel fallback, with a dark amber "sun" theme.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use brightctl::{autostart, config::Config, icon, monitors, wmi};
use eframe::egui;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HWND, LPARAM, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, EnumDisplayDevicesW, GetMonitorInfoW, MonitorFromPoint, DISPLAY_DEVICEW,
    DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::ColorSystem::{GetDeviceGammaRamp, SetDeviceGammaRamp};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, IsWindowVisible, PostMessageW,
    SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, WM_PAINT, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

/// Throttle for DDC/CI hardware writes while interacting.
const DDC_WRITE_INTERVAL: Duration = Duration::from_millis(80);
/// Throttle for WMI (PowerShell) writes; those calls are slow.
const WMI_WRITE_INTERVAL: Duration = Duration::from_millis(400);
/// How often to poll hardware for externally changed brightness.
const REFRESH_INTERVAL: Duration = Duration::from_secs(3);
/// How long the big readout stays highlighted after a change.
const HIGHLIGHT_FOR: Duration = Duration::from_millis(1200);
/// Debounce window for tray-icon clicks (tray-icon sends Down and Up clicks).
const TRAY_CLICK_DEBOUNCE: Duration = Duration::from_millis(250);
/// Popup flyout size in logical points.
const POPUP_WIDTH: f32 = 300.0;
const POPUP_HEIGHT: f32 = 88.0;
/// Default Full-mode window size in logical points (NativeOptions in main);
/// restored when switching back to Full mode from Popup mode.
const FULL_WINDOW_SIZE: [f32; 2] = [440.0, 452.0];

// Theme colors.
const BG: egui::Color32 = egui::Color32::from_rgb(0x10, 0x10, 0x14);
const CARD: egui::Color32 = egui::Color32::from_rgb(0x19, 0x1b, 0x21);
const CARD_STROKE: egui::Color32 = egui::Color32::from_rgb(0x26, 0x2a, 0x33);
const WIDGET_FILL: egui::Color32 = egui::Color32::from_rgb(0x21, 0x24, 0x2c);
const WIDGET_HOVER: egui::Color32 = egui::Color32::from_rgb(0x28, 0x2c, 0x35);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(0xff, 0xb7, 0x4d);
const ACCENT_DIM: egui::Color32 = egui::Color32::from_rgb(0xb0, 0x86, 0x3e);
const TEXT: egui::Color32 = egui::Color32::from_rgb(0xe8, 0xe8, 0xea);
/// Secondary text; kept light for readability on the dark card background.
const TEXT_DIM: egui::Color32 = egui::Color32::from_rgb(0xb9, 0xc0, 0xcb);
/// Midway between TEXT_DIM and TEXT, for the enlarged settings labels.
const TEXT_MID: egui::Color32 = egui::Color32::from_rgb(0xd0, 0xd4, 0xda);
const ERROR: egui::Color32 = egui::Color32::from_rgb(0xef, 0x53, 0x50);

/// Size of the enlarged settings-row labels (checkbox-style rows).
const LABEL_SIZE: f32 = 17.5;
/// Gamma ramp length: 256 entries per R/G/B channel.
const GAMMA_RAMP_LEN: usize = 768;
/// Width of the night-mode strength slider.
const NIGHT_SLIDER_WIDTH: f32 = 120.0;

/// Coordinate that parks the main window fully off-screen instead of
/// hiding it. Rationale: eframe 0.29 turns egui repaint timers into
/// `window.request_redraw()`, winit 0.30 latches that as an internal paint
/// (RDW_INTERNALPAINT), and Windows never converts an internal paint into
/// WM_PAINT for a hidden window — the redraw request is never consumed,
/// eframe leaves the control flow at `Poll` and the event loop busy-spins
/// at ~100% of one core for as long as the window stays hidden (upstream
/// egui #7776, fixed only in eframe 0.34 via PR #7905). A window parked at
/// (-32000, -32000) with the tool-window ex-style is invisible to the
/// user, absent from the taskbar and Alt-Tab, but still "visible" to the
/// OS, so WM_PAINT keeps flowing and the event loop sleeps normally.
const OFFSCREEN_COORD: i32 = -32000;

/// Outer position the window had before it was parked off-screen
/// (i32::MAX = nothing saved). Recorded by [`hide_main_window`] because
/// `last_full_pos` is only filled while the window is on screen.
static PARKED_X: AtomicI32 = AtomicI32::new(i32::MAX);
static PARKED_Y: AtomicI32 = AtomicI32::new(i32::MAX);

/// Whether a window rect means "parked off-screen by [`hide_main_window`]".
fn rect_is_parked(rect: &RECT) -> bool {
    rect.left <= OFFSCREEN_COORD && rect.top <= OFFSCREEN_COORD
}

/// The outer position saved by the last park, in physical pixels.
fn parked_pos() -> Option<egui::Pos2> {
    let x = PARKED_X.load(Ordering::Relaxed);
    (x != i32::MAX).then(|| egui::pos2(x as f32, PARKED_Y.load(Ordering::Relaxed) as f32))
}

/// Hide the main window (tray mode): one shared helper for the
/// start-hidden path, the close-to-tray path and the Popup-mode close
/// paths. Parks the window off-screen (see OFFSCREEN_COORD) instead of
/// hiding it; the show paths move it back with their OuterPosition
/// commands, falling back to [`parked_pos`] where they do not set one.
fn hide_main_window(ctx: &egui::Context) {
    let Some(hwnd) = find_main_window() else {
        // The native window does not exist yet (earliest startup frames):
        // fall back to the egui hide; enforce_start_hidden retries anyway.
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        return;
    };
    unsafe {
        // Remember where the window came from; re-parking must not
        // overwrite the saved position with the off-screen rect.
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() && !rect_is_parked(&rect) {
            PARKED_X.store(rect.left, Ordering::Relaxed);
            PARKED_Y.store(rect.top, Ordering::Relaxed);
        }
        // Tool-window while parked: no taskbar button, not in Alt-Tab.
        // The app-window bit must be cleared as well: winit (re-)adds
        // WS_EX_APPWINDOW on its style refreshes, and with both bits set
        // Windows still shows a taskbar button for the parked window.
        // Full-mode show paths restore both via window_style_needed.
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let _ = SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (ex_style | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize),
        );
        let _ = SetWindowPos(
            hwnd,
            None,
            OFFSCREEN_COORD,
            OFFSCREEN_COORD,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Which transport the GUI is driving. The concrete transport is OWNED by
/// the hardware worker thread; this enum is what the worker holds.
enum Transport {
    /// One or more DDC/CI capable monitors.
    Ddc(monitors::MonitorSet),
    /// The single internal laptop panel (slow PowerShell writes).
    Wmi,
}

/// Which transport is in use, without owning it: the UI thread only needs
/// the tag for labels and throttle tuning.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TransportKind {
    /// One or more DDC/CI capable monitors.
    Ddc,
    /// The single internal laptop panel (slow PowerShell writes).
    Wmi,
}

/// The [`TransportKind`] tag for a concrete transport.
fn transport_kind(transport: &Transport) -> TransportKind {
    match transport {
        Transport::Ddc(_) => TransportKind::Ddc,
        Transport::Wmi => TransportKind::Wmi,
    }
}

/// A DDC/CI capable monitor with its description.
#[derive(Clone)]
struct CapableMonitor {
    /// Index into the underlying [`monitors::MonitorSet`].
    index: usize,
    description: String,
}

/// Which monitors a write targets (indexes into the capable list).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    /// Every capable monitor.
    All,
    /// One capable monitor by position in the capable list.
    Single(usize),
}

/// Map a selection to indexes into the capable monitor list.
fn target_indices(selection: Selection, count: usize) -> Vec<usize> {
    match selection {
        Selection::All => (0..count).collect(),
        Selection::Single(i) => vec![i],
    }
}

/// Round a slider value into a hardware percent (0..=100).
fn to_percent(value: f32) -> u8 {
    value.round().clamp(0.0, 100.0) as u8
}

/// Keyboard shortcut mapping: Left/Right = ±1, Up/Down = ±5.
fn key_delta(key: egui::Key) -> Option<i32> {
    match key {
        egui::Key::ArrowLeft => Some(-1),
        egui::Key::ArrowRight => Some(1),
        egui::Key::ArrowDown => Some(-5),
        egui::Key::ArrowUp => Some(5),
        _ => None,
    }
}

// ------------------------------------------------------------------------
// Localization (RU/EN)
// ------------------------------------------------------------------------

/// UI language. Defaults to Russian; persisted in the config as "ru"/"en".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Ru,
    En,
}

impl Default for Lang {
    fn default() -> Self {
        Lang::Ru
    }
}

impl Lang {
    /// Parse the config-file representation; anything unknown is Russian.
    fn from_str(value: &str) -> Lang {
        match value {
            "en" => Lang::En,
            _ => Lang::Ru,
        }
    }

    /// The config-file representation ("ru"/"en").
    fn as_str(self) -> &'static str {
        match self {
            Lang::Ru => "ru",
            Lang::En => "en",
        }
    }

    /// The other language (the header toggle switches between exactly two).
    fn switched(self) -> Lang {
        match self {
            Lang::Ru => Lang::En,
            Lang::En => Lang::Ru,
        }
    }

    /// Translate a message key. Both languages are filled in a single arm
    /// per key, so adding a key without a translation is a compile error.
    fn tr(self, key: Str) -> &'static str {
        let (ru, en) = match key {
            Str::WindowTitle => ("Яркость монитора", "Monitor Brightness"),
            Str::TrayOpen => ("Открыть", "Open"),
            Str::TrayAutostart => ("Автозапуск", "Autostart"),
            Str::TrayQuit => ("Выход", "Quit"),
            Str::AllMonitors => ("Все мониторы", "All monitors"),
            Str::InternalDisplay => ("Внутренний дисплей", "Internal display"),
            Str::Refresh => ("Обновить", "Refresh"),
            Str::MonitorN => ("Монитор: ", "Monitor: "),
            Str::RememberBrightness => (
                "Запоминать яркость и применять при запуске",
                "Remember brightness and apply at startup",
            ),
            Str::AutostartWithWindows => ("Автозапуск с Windows", "Launch at Windows startup"),
            Str::NightMode => ("Ночной режим", "Night mode"),
            Str::NightModeStatus => ("Ночной режим: ", "Night mode: "),
            Str::HotkeysHint => ("Горячие клавиши: ← → ±1, ↑ ↓ ±5", "Hotkeys: ← → ±1, ↑ ↓ ±5"),
            Str::ReadingMonitors => ("Чтение мониторов…", "Reading monitors…"),
            Str::FailedToGetBrightness => {
                ("Не удалось получить яркость", "Failed to get brightness")
            }
            Str::Retry => ("Повторить", "Retry"),
            Str::ErrorPrefix => ("Ошибка: ", "Error: "),
            Str::ExternalChange => (
                "Яркость изменена извне: ",
                "Brightness changed externally: ",
            ),
            Str::ConfigPrefix => ("Конфиг: ", "Config: "),
            Str::AutostartPrefix => ("Автозапуск: ", "Autostart: "),
            Str::EnumerateFailed => (
                "Не удалось перечислить мониторы: ",
                "Failed to enumerate monitors: ",
            ),
            Str::NoDdcWmi => (
                "Мониторы с DDC/CI не найдены, WMI недоступен: ",
                "No DDC/CI monitors found, WMI unavailable: ",
            ),
        };
        match self {
            Lang::Ru => ru,
            Lang::En => en,
        }
    }
}

/// Every user-facing message key; [`Lang::tr`] must cover all of them for
/// both languages (compile-checked by the match arms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Str {
    /// Main window title (also the FindWindowW key and tray tooltip).
    WindowTitle,
    /// Tray menu: open the main window.
    TrayOpen,
    /// Tray menu: autostart checkbox.
    TrayAutostart,
    /// Tray menu: quit.
    TrayQuit,
    /// Header/selector: every capable monitor at once.
    AllMonitors,
    /// Header: the single WMI laptop panel.
    InternalDisplay,
    /// Header button: re-enumerate monitors.
    Refresh,
    /// Selector prefix: "Монитор: {description}".
    MonitorN,
    /// Settings row 1: remember and restore brightness.
    RememberBrightness,
    /// Settings row 2: Windows autostart.
    AutostartWithWindows,
    /// Settings row 3: night mode label.
    NightMode,
    /// Night mode error status prefix.
    NightModeStatus,
    /// Idle status hint about the hotkeys.
    HotkeysHint,
    /// Starting screen while monitors are being enumerated.
    ReadingMonitors,
    /// Failed screen title.
    FailedToGetBrightness,
    /// Failed screen retry button.
    Retry,
    /// Write error prefix.
    ErrorPrefix,
    /// External brightness change status prefix (the percent follows).
    ExternalChange,
    /// Config save error prefix.
    ConfigPrefix,
    /// Autostart error prefix.
    AutostartPrefix,
    /// Monitor enumeration failure prefix.
    EnumerateFailed,
    /// No DDC/CI and no WMI failure prefix.
    NoDdcWmi,
}

impl Str {
    /// Every key, so tests can assert both languages stay complete.
    #[cfg(test)]
    const ALL: [Str; 22] = [
        Str::WindowTitle,
        Str::TrayOpen,
        Str::TrayAutostart,
        Str::TrayQuit,
        Str::AllMonitors,
        Str::InternalDisplay,
        Str::Refresh,
        Str::MonitorN,
        Str::RememberBrightness,
        Str::AutostartWithWindows,
        Str::NightMode,
        Str::NightModeStatus,
        Str::HotkeysHint,
        Str::ReadingMonitors,
        Str::FailedToGetBrightness,
        Str::Retry,
        Str::ErrorPrefix,
        Str::ExternalChange,
        Str::ConfigPrefix,
        Str::AutostartPrefix,
        Str::EnumerateFailed,
        Str::NoDdcWmi,
    ];
}

/// Free-form translation helper used across the file: `tr(lang, Str::X)`.
fn tr(lang: Lang, key: Str) -> &'static str {
    lang.tr(key)
}

/// Read one monitor's brightness percent, if possible.
fn monitor_percent(set: &monitors::MonitorSet, index: usize) -> Option<u32> {
    let (min, current, max) = set.get_brightness(index).ok()?;
    monitors::percent_for_level(min, current, max)
}

/// Messages sent from the UI thread to the hardware worker thread.
#[derive(Clone)]
enum WorkerMsg {
    /// (Re-)enumerate monitors and report the resulting transport.
    Init,
    /// Write a brightness percent to the selected monitor(s).
    Set { percent: u8, selection: Selection },
    /// Read the current brightness of the selected monitor.
    Query {
        kind: ReadKind,
        selection: Selection,
        /// UI-side write counter at send time, echoed back so the UI can
        /// discard reads that raced a newer write.
        gen: u64,
        /// UI-side enumeration epoch at send time, echoed back so the UI
        /// can discard reads that raced a re-enumeration.
        epoch: u64,
    },
    /// Persist settings to config.json (the worker owns all file writes).
    SaveConfig {
        brightness: Option<u8>,
        restore_on_start: bool,
        /// Config language ("ru"/"en") as chosen in the UI.
        language: Option<String>,
        /// Night-mode warm filter state to persist.
        night_mode: bool,
        night_strength: u8,
    },
    /// Enable or disable the night-mode warm gamma filter. Applied and
    /// restored on the worker thread only.
    Night {
        enabled: bool,
        /// Filter strength 0..=100.
        strength: u8,
    },
}

/// What kind of read a [`WorkerMsg::Query`] asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadKind {
    /// Periodic follow of externally changed brightness.
    Background,
    /// One-shot read to sync the slider after a monitor selection change.
    Selection,
}

/// Events sent back from the worker thread to the UI thread.
enum WorkerEvent {
    /// Enumeration finished; the UI can build its running screen.
    Ready {
        transport: TransportKind,
        capable: Vec<CapableMonitor>,
        /// Brightness read from the first capable monitor, if any.
        initial: f32,
    },
    /// Enumeration failed.
    InitFailed(String),
    /// A write finished; `previous` is the committed value before it.
    Written {
        previous: u8,
        percent: u8,
        result: Result<(), String>,
    },
    /// A read finished.
    Read {
        kind: ReadKind,
        selection: Selection,
        gen: u64,
        epoch: u64,
        percent: u8,
    },
    /// A config save requested by the UI finished.
    ConfigResult(Result<(), String>),
    /// The night-mode warm filter failed to apply; carries the localized
    /// status message ready for the status line.
    NightFailed(String),
}

/// State shared between the UI thread and the hardware worker thread.
struct WorkerShared {
    /// Events produced by the worker, drained by the UI thread each frame.
    events: Mutex<Vec<WorkerEvent>>,
    /// Whether successful writes should be persisted to config.json.
    save_on_change: AtomicBool,
    /// UI context, used only to wake the event loop after new events.
    egui: egui::Context,
    /// UI language mirror (0 = Ru, 1 = En): the worker reads it when it
    /// formats user-facing messages and when it persists the config.
    lang: AtomicU8,
    /// Night-mode mirror of the UI state, read by the worker when a
    /// successful brightness write re-persists the whole config.
    night_mode: AtomicBool,
    night_strength: AtomicU8,
    /// Original gamma ramps saved before the first night-mode apply, keyed
    /// by display device name. Kept here so the UI thread can restore them
    /// synchronously right before the process exits.
    night_originals: Mutex<Vec<(String, [u16; GAMMA_RAMP_LEN])>>,
}

impl WorkerShared {
    /// Record an event and wake the UI so it drains it promptly.
    fn push(&self, event: WorkerEvent) {
        self.lock_events().push(event);
        // request_redraw on a HIDDEN window spins winit's loop at ~100% of
        // one core: the redraw flag is set but RedrawRequested is never
        // delivered nor cleared for invisible windows, so about_to_wait
        // busy-loops on it. Only a visible window may schedule an egui
        // repaint here; a hidden one is woken by the WM_PAINT post below.
        if main_window_visible() {
            self.egui.request_repaint();
        }
        // request_repaint alone cannot wake a hidden window (see
        // wake_hidden_main_window).
        wake_hidden_main_window();
    }

    /// Drain all pending events (called once per frame on the UI thread).
    fn take_events(&self) -> Vec<WorkerEvent> {
        std::mem::take(&mut *self.lock_events())
    }

    /// Whether successful writes should be persisted (read by the worker).
    fn saving(&self) -> bool {
        self.save_on_change.load(Ordering::Relaxed)
    }

    /// The current UI language (mirrored from the UI thread).
    fn lang(&self) -> Lang {
        match self.lang.load(Ordering::Relaxed) {
            1 => Lang::En,
            _ => Lang::Ru,
        }
    }

    /// Mirror the UI language into the worker state.
    fn set_lang(&self, lang: Lang) {
        self.lang.store(
            match lang {
                Lang::Ru => 0,
                Lang::En => 1,
            },
            Ordering::Relaxed,
        );
    }

    /// The current language as its config-file representation.
    fn config_language(&self) -> Option<String> {
        Some(self.lang().as_str().to_owned())
    }

    fn lock_events(&self) -> std::sync::MutexGuard<'_, Vec<WorkerEvent>> {
        // Recover from poisoning: a panicked worker must not take the GUI
        // thread down with it.
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_night_originals(
        &self,
    ) -> std::sync::MutexGuard<'_, Vec<(String, [u16; GAMMA_RAMP_LEN])>> {
        self.night_originals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Last user-visible status line.
enum Status {
    Idle,
    Info(String),
    Error(String),
}

/// What the user asked for during a `Running::draw` pass, resolved by
/// BrightApp afterwards (things it owns: tray menu, window title, refresh).
#[derive(Default)]
struct DrawActions {
    /// The «Обновить»/Refresh button was pressed.
    refresh: bool,
    /// The language toggle was pressed; carries the language being switched
    /// to. BrightApp must adopt it, then retitle the window and rebuild the
    /// tray menu (the config save and the worker language mirror were
    /// already handled inside draw).
    lang_switched: Option<Lang>,
}

/// What the window is currently showing.
enum Screen {
    /// The worker thread is (re-)enumerating monitors.
    Starting,
    /// Enumeration failed (or no usable transport); offer a retry button.
    Failed(String),
    /// Normal operation.
    Running(Running),
}

/// Which shape the main window currently has.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WinMode {
    /// The normal window: title bar, resizable, taskbar button.
    Full,
    /// The compact tray flyout: borderless, small, tool-window styled.
    Popup,
}

/// Live state for the normal operating screen.
///
/// Also the single source of truth shared by the main window (in Full and
/// Popup mode) and the hotkeys: every brightness change funnels through the
/// same request/flush/write path here.
struct Running {
    /// Transport tag only: the transport itself lives on the worker thread.
    transport: TransportKind,
    capable: Vec<CapableMonitor>,
    selection: Selection,
    slider: f32,
    /// Last percent value successfully written (for status messages).
    committed: u8,
    /// Value waiting to be written (throttled), if any.
    pending: Option<f32>,
    last_write: Option<Instant>,
    dragging: bool,
    slider_focused: bool,
    changed_at: Option<Instant>,
    next_refresh: Instant,
    status: Status,
    /// Persist the committed brightness after every successful write.
    save_on_change: bool,
    /// Current window mode: full window or compact tray flyout.
    mode: WinMode,
    /// Popup-mode position in logical points, captured from the tray click.
    popup_pos: Option<egui::Pos2>,
    /// Commands to the hardware/config worker thread.
    tx: Sender<WorkerMsg>,
    /// Shared worker state (the save flag lives here).
    shared: Arc<WorkerShared>,
    /// Current enumeration epoch, sent with every query so stale reads can
    /// be discarded after a re-enumeration.
    epoch: u64,
    /// Bumped on every `Set` sent; lets the UI discard reads that raced a
    /// newer write.
    write_gen: u64,
    /// Header hover dropdown over the monitor list is currently open.
    menu_open: bool,
    /// Force-close deadline for the hover dropdown once hover has left both
    /// the anchor label and the menu (grace for the travel gap).
    menu_grace_until: Option<Instant>,
}

/// Night-mode UI state owned by BrightApp and mutated from the settings
/// rows; the filter itself is applied by the worker thread.
struct NightUi {
    on: bool,
    /// Warm filter strength 0..=100.
    strength: u8,
}

/// Tray icon plus the menu items that need handles later.
struct TrayUi {
    /// Keeping the TrayIcon alive is what keeps the tray icon visible;
    /// dropping it removes the icon.
    _icon: TrayIcon,
    autostart_item: CheckMenuItem,
    open_id: MenuId,
    autostart_id: MenuId,
    quit_id: MenuId,
}

/// The eframe app: owns the screen state and rebuilds it on refresh.
struct BrightApp {
    screen: Screen,
    tray: Option<TrayUi>,
    /// Saved brightness to apply once at startup, if restore-on-start is on.
    pending_apply: Option<u8>,
    /// Night mode to reapply once at startup, if it was left on.
    pending_night: Option<(bool, u8)>,
    initial_applied: bool,
    /// UI language, mirrored into the worker for message formatting.
    lang: Lang,
    /// Night-mode toggle state as shown in the settings rows.
    night: NightUi,
    /// Actual Windows autostart registry state, reflected by the GUI toggle.
    autostart_on: bool,
    /// DWM styling was already applied to the main window.
    dwm_done: bool,
    /// The tool-window ex-style must be re-applied after a window mode
    /// switch (Popup mode sets it, Full mode clears it).
    window_style_needed: bool,
    /// Last known Full-mode inner size, restored when leaving Popup mode.
    /// Kept on the App (not the per-enumeration Running state) so it
    /// survives a re-enumeration.
    last_full_size: [f32; 2],
    /// Last known Full-mode outer position, if the window reported one.
    last_full_pos: Option<egui::Pos2>,
    last_tray_click: Option<Instant>,
    /// `--tray`/`--minimized`: start with the main window hidden.
    start_hidden: bool,
    /// Frames rendered so far while enforcing the hidden start.
    hide_frames: u32,
    /// The start-hidden enforcement period is over.
    start_hidden_enforced: bool,
    /// UI-side queues fed by the tray listener threads. The global tray-icon
    /// receivers are single-consumer: the listener threads must FORWARD
    /// events here, or update() would never see them.
    menu_rx: Receiver<MenuEvent>,
    tray_rx: Receiver<TrayIconEvent>,
    /// Commands for the hardware/config worker thread.
    tx: Sender<WorkerMsg>,
    /// Shared worker state: event queue, save flag, repaint handle.
    shared: Arc<WorkerShared>,
    /// Counts worker (re-)enumerations; lets stale reads be discarded.
    epoch: u64,
    /// UI state carried across a re-enumeration until the worker reports.
    carry: Option<(WinMode, Option<egui::Pos2>, bool)>,
}

impl BrightApp {
    fn new(cc: &eframe::CreationContext<'_>, config: Config) -> Self {
        apply_style(&cc.egui_ctx);
        install_symbol_font(&cc.egui_ctx);

        let start_hidden = parse_start_hidden();
        let lang = Lang::from_str(config.language.as_deref().unwrap_or("ru"));
        let night = NightUi {
            on: config.night_mode,
            strength: config.night_strength,
        };
        let pending_apply = if config.restore_on_start {
            config.brightness
        } else {
            None
        };
        // Reapply the warm filter after the worker reports Ready, mirroring
        // how the saved brightness is routed through the worker.
        let pending_night = config.night_mode.then_some((true, config.night_strength));

        // Hardware/config worker thread: it owns the transport and performs
        // every DDC/CI IOCTL, WMI call and config.json write, so the UI
        // thread never blocks on hardware or disk.
        let shared = Arc::new(WorkerShared {
            events: Mutex::new(Vec::new()),
            save_on_change: AtomicBool::new(config.restore_on_start),
            egui: cc.egui_ctx.clone(),
            lang: AtomicU8::new(match lang {
                Lang::Ru => 0,
                Lang::En => 1,
            }),
            night_mode: AtomicBool::new(config.night_mode),
            night_strength: AtomicU8::new(config.night_strength),
            night_originals: Mutex::new(Vec::new()),
        });
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_worker(rx, shared.clone());
        // Kick off the initial enumeration; the UI shows Screen::Starting
        // until the worker reports back.
        let _ = tx.send(WorkerMsg::Init);

        // Tray must be created on the main thread and is kept alive in the
        // App struct: dropping it would remove the icon again.
        let tray = create_tray(lang);
        // Forwarding queues: listener threads push tray events here, and
        // poll_tray_events drains them on the UI thread (the global
        // tray-icon receivers are single-consumer — see poll_tray_events).
        let (menu_tx, menu_rx) = std::sync::mpsc::channel();
        let (tray_tx, tray_rx) = std::sync::mpsc::channel();
        listen_for_tray_events(&cc.egui_ctx, menu_tx, tray_tx);

        Self {
            screen: Screen::Starting,
            tray,
            pending_apply,
            pending_night,
            initial_applied: false,
            lang,
            night,
            autostart_on: autostart::is_enabled(),
            dwm_done: false,
            window_style_needed: false,
            last_full_size: FULL_WINDOW_SIZE,
            last_full_pos: None,
            last_tray_click: None,
            start_hidden,
            hide_frames: 0,
            start_hidden_enforced: false,
            menu_rx,
            tray_rx,
            tx,
            shared,
            epoch: 0,
            carry: None,
        }
    }

    /// Enforce the hidden start for the first frames: eframe 0.29 shows
    /// every window after its first painted frame (`post_rendering` →
    /// `set_visible(true)`, the anti-white-flash hack), overriding the
    /// viewport builder, so the park-off-screen must be repeated until
    /// that first show has been parked as well.
    fn enforce_start_hidden(&mut self, ctx: &egui::Context) {
        if self.start_hidden_enforced {
            return;
        }
        if !self.start_hidden {
            self.start_hidden_enforced = true;
            return;
        }
        self.hide_frames += 1;
        if self.hide_frames > 10 {
            self.start_hidden_enforced = true;
            return;
        }
        hide_main_window(ctx);
    }

    /// Re-run enumeration on the worker thread; carried-over UI state is
    /// re-applied when the worker reports back (see poll_worker_events).
    fn refresh(&mut self) {
        // Carry over state that must survive a re-enumeration.
        self.carry = match &self.screen {
            Screen::Running(r) => Some((r.mode, r.popup_pos, r.save_on_change)),
            _ => None,
        };
        self.screen = Screen::Starting;
        let _ = self.tx.send(WorkerMsg::Init);
    }

    /// Apply the saved settings once, on the first update pass that has a
    /// ready transport: the saved brightness (routed through the worker like
    /// every other write) and the night-mode warm filter if it was left on.
    fn apply_saved_settings(&mut self) {
        if self.initial_applied || !matches!(self.screen, Screen::Running(_)) {
            return;
        }
        self.initial_applied = true;
        let saved = self.pending_apply.take();
        if let (Some(saved), Screen::Running(r)) = (saved, &mut self.screen) {
            r.slider = f32::from(saved);
            r.request(f32::from(saved), true);
        }
        if let Some((enabled, strength)) = self.pending_night.take() {
            let _ = self.tx.send(WorkerMsg::Night { enabled, strength });
        }
    }

    /// Drain events from the hardware worker thread and fold them into the
    /// UI state: status line, committed value, externally changed slider.
    fn poll_worker_events(&mut self) {
        for event in self.shared.take_events() {
            match event {
                WorkerEvent::Ready {
                    transport,
                    capable,
                    initial,
                } => {
                    self.epoch += 1;
                    let carried = self.carry.take();
                    let (mode, popup_pos, save_on_change) =
                        carried.unwrap_or((WinMode::Full, None, self.shared.saving()));
                    self.shared
                        .save_on_change
                        .store(save_on_change, Ordering::Relaxed);
                    self.screen = Screen::Running(Running::from_init(
                        self.tx.clone(),
                        self.shared.clone(),
                        self.epoch,
                        transport,
                        capable,
                        initial,
                        save_on_change,
                        mode,
                        popup_pos,
                    ));
                }
                WorkerEvent::InitFailed(message) => {
                    self.screen = Screen::Failed(message);
                }
                WorkerEvent::Written {
                    previous,
                    percent,
                    result,
                } => {
                    if let Screen::Running(running) = &mut self.screen {
                        match result {
                            Ok(()) => {
                                // Do not race the hardware with an immediate
                                // refresh read.
                                running.next_refresh = Instant::now() + REFRESH_INTERVAL;
                                running.status = Status::Info(format!("{previous}% → {percent}%"));
                                running.committed = percent;
                                running.changed_at = Some(Instant::now());
                            }
                            Err(e) => {
                                running.status = Status::Error(format!(
                                    "{}{e}",
                                    tr(self.lang, Str::ErrorPrefix)
                                ));
                            }
                        }
                    }
                }
                WorkerEvent::Read {
                    kind,
                    selection,
                    gen,
                    epoch,
                    percent,
                } => {
                    if let Screen::Running(running) = &mut self.screen {
                        // Discard reads that raced a newer write, a newer
                        // enumeration or a selection change, or that were
                        // taken while the user is interacting.
                        if epoch != running.epoch
                            || gen != running.write_gen
                            || selection != running.selection
                            || running.dragging
                            || running.pending.is_some()
                        {
                            continue;
                        }
                        let value = f32::from(percent);
                        match kind {
                            ReadKind::Background => {
                                if (value - running.slider).abs() >= 1.0 {
                                    running.slider = value;
                                    running.changed_at = Some(Instant::now());
                                    running.status = Status::Info(format!(
                                        "{}{percent}%",
                                        tr(self.lang, Str::ExternalChange)
                                    ));
                                }
                            }
                            ReadKind::Selection => {
                                running.slider = value;
                                running.changed_at = Some(Instant::now());
                            }
                        }
                    }
                }
                WorkerEvent::ConfigResult(Err(e)) => {
                    if let Screen::Running(running) = &mut self.screen {
                        running.status =
                            Status::Error(format!("{}{e}", tr(self.lang, Str::ConfigPrefix)));
                    }
                }
                WorkerEvent::ConfigResult(Ok(())) => {}
                WorkerEvent::NightFailed(message) => {
                    if let Screen::Running(running) = &mut self.screen {
                        running.status = Status::Error(message);
                    }
                }
            }
        }
    }

    /// Drain tray menu and tray icon events without blocking.
    fn poll_tray_events(&mut self, ctx: &egui::Context) {
        let Some(tray) = &self.tray else {
            return;
        };
        // Clone the handles out first: muda items are refcounted, and the
        // borrow of self must end before toggle_autostart mutates self.
        let open_id = tray.open_id.clone();
        let autostart_id = tray.autostart_id.clone();
        let quit_id = tray.quit_id.clone();
        let autostart_item = tray.autostart_item.clone();
        while let Ok(event) = self.menu_rx.try_recv() {
            if event.id == open_id {
                self.open_full_window(ctx);
            } else if event.id == autostart_id {
                self.toggle_autostart(&autostart_item);
            } else if event.id == quit_id {
                // Restore the original gamma ramps synchronously before the
                // process exits: std::process::exit skips destructors and
                // would leave the warm filter active on the desktop.
                restore_night_ramps(&self.shared.night_originals);
                std::process::exit(0);
            }
        }
        while let Ok(event) = self.tray_rx.try_recv() {
            if let TrayIconEvent::Click {
                id: _,
                position,
                rect,
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
            } = event
            {
                self.toggle_popup(position, rect, ctx);
            }
        }
    }

    /// Left tray click toggles the compact Popup-mode window; the icon rect
    /// decides where it appears. With the Full window showing, the click
    /// only brings it to the front (the tray menu opens it from anywhere).
    fn toggle_popup(
        &mut self,
        position: tray_icon::dpi::PhysicalPosition<f64>,
        rect: tray_icon::Rect,
        ctx: &egui::Context,
    ) {
        // tray-icon sends one Click for button-down and one for button-up;
        // only the Up event reaches us here, but debounce anyway.
        if self
            .last_tray_click
            .is_some_and(|t| t.elapsed() < TRAY_CLICK_DEBOUNCE)
        {
            return;
        }
        self.last_tray_click = Some(Instant::now());
        let Screen::Running(running) = &mut self.screen else {
            return;
        };
        // Ask the OS about visibility: that also covers the startup frames
        // where eframe force-shows the window (anti-white-flash) and any
        // state we did not set ourselves.
        let visible = main_window_visible();
        if running.mode == WinMode::Popup && visible {
            // Popup flyout showing: hide it back into the tray.
            running.force_flush_pending();
            hide_main_window(ctx);
            return;
        }
        if running.mode == WinMode::Full && visible {
            // Full window showing: just bring it to the front.
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            return;
        }
        // Hidden (either mode): enter Popup mode and show the flyout.
        let pos = clamp_popup_position(position, rect, ctx);
        // The user explicitly asked for the window: stop the start-hidden
        // enforcement. Its park budget counts update() calls, and a parked
        // window gets almost none, so the budget can stay armed for many
        // minutes; without this, the next frame would re-park this popup
        // right after it opened (the disappearing-first-click bug).
        self.start_hidden_enforced = true;
        running.popup_pos = Some(pos);
        running.mode = WinMode::Popup;
        self.window_style_needed = true;
        // Re-apply the DWM styling after the decoration switch.
        self.dwm_done = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(false));
        // The popup no longer hides on focus loss, so keep it usable above
        // other windows while it is open (cleared again on entering Full).
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::AlwaysOnTop,
        ));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
            POPUP_WIDTH,
            POPUP_HEIGHT,
        )));
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    /// Tray menu «Открыть»/Open: show the main window in Full mode,
    /// restoring the saved full-window geometry after a Popup-mode visit.
    fn open_full_window(&mut self, ctx: &egui::Context) {
        // Explicit show request: stop the start-hidden enforcement (see
        // toggle_popup) so its remaining park frames cannot undo this.
        self.start_hidden_enforced = true;
        // A parked (off-screen) window must be moved back on screen before
        // it can be focused: Visible(true) alone would no-op on it and
        // Focus would target an invisible window. last_full_pos is only
        // recorded while the window is on screen, so fall back to the
        // position saved by hide_main_window before the park.
        if !main_window_visible() {
            if let Some(pos) = self.last_full_pos.or(parked_pos()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
            }
            self.window_style_needed = true;
        }
        if let Screen::Running(running) = &mut self.screen {
            if running.mode == WinMode::Popup {
                running.mode = WinMode::Full;
                self.window_style_needed = true;
                // Re-apply the DWM styling after the decoration switch.
                self.dwm_done = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::Normal,
                ));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                    self.last_full_size[0],
                    self.last_full_size[1],
                )));
                if let Some(pos) = self.last_full_pos {
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
                }
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Toggle the Windows autostart registry value; keep tray checkbox and
    /// GUI toggle in sync with the real state.
    fn toggle_autostart(&mut self, autostart_item: &CheckMenuItem) {
        let enable = !self.autostart_on;
        match autostart::set_enabled(enable) {
            Ok(()) => {
                self.autostart_on = enable;
                autostart_item.set_checked(enable);
            }
            Err(e) => {
                autostart_item.set_checked(self.autostart_on);
                if let Screen::Running(r) = &mut self.screen {
                    r.status = Status::Error(format!("{}{e}", tr(self.lang, Str::AutostartPrefix)));
                }
            }
        }
    }

    /// Close (X) hides the window into the tray; only with a working tray,
    /// otherwise the window really closes so the app never strands the user.
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.tray.is_none() {
            return;
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            hide_main_window(ctx);
            if let Screen::Running(r) = &mut self.screen {
                // No further frame may come for a while (the window is now
                // hidden), so commit what the user set so far.
                r.force_flush_pending();
            }
        }
    }

    /// React to a UI language switch: rebuild the tray menu with translated
    /// labels (tray-icon 0.14 exposes set_menu for exactly this), update the
    /// tray tooltip and retitle the main window. The MenuIds stay the same,
    /// so poll_tray_events keeps routing events unchanged. If the rebuild
    /// fails, the tray keeps the previous language — logging only, the GUI
    /// itself is already switched.
    fn on_lang_switched(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        if let Some(tray) = &mut self.tray {
            match build_tray_menu(lang) {
                Ok((menu, autostart_item)) => {
                    autostart_item.set_checked(self.autostart_on);
                    tray._icon.set_menu(Some(Box::new(menu)));
                    tray.autostart_item = autostart_item;
                }
                Err(e) => eprintln!("brightgui: меню трея не обновлено: {e}"),
            }
            if let Err(e) = tray._icon.set_tooltip(Some(tr(lang, Str::WindowTitle))) {
                eprintln!("brightgui: подсказка трея не обновлена: {e}");
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(
            tr(lang, Str::WindowTitle).to_owned(),
        ));
    }

    /// One-time Win11 window dressing (dark caption, rounded corners,
    /// themed caption colors) via DWM, found by the exact window title.
    fn apply_dwm_style(&mut self) {
        if self.dwm_done {
            return;
        }
        let Some(hwnd) = find_main_window() else {
            return; // window not enumerable yet; retry on the next frame
        };
        self.dwm_done = true;
        unsafe {
            let immersive_dark: u32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &immersive_dark as *const u32 as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const DWM_WINDOW_CORNER_PREFERENCE as *const std::ffi::c_void,
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            // COLORREF = 0x00BBGGRR.
            for (attribute, rgb) in [
                (DWMWA_CAPTION_COLOR, 0x00_14_10_10u32), // #101014
                (DWMWA_BORDER_COLOR, 0x00_33_2a_26u32),  // #262a33
                (DWMWA_TEXT_COLOR, 0x00_ea_e8_e8u32),    // #e8e8ea
            ] {
                let color = COLORREF(rgb);
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    attribute,
                    &color as *const COLORREF as *const std::ffi::c_void,
                    std::mem::size_of::<COLORREF>() as u32,
                );
            }
        }
    }
}

/// Set or clear the tool-window ex-style on the main window after a mode
/// switch: the Popup-mode flyout must not take a taskbar button or show up
/// in Alt-Tab, Full mode must have both (egui 0.29 does not expose
/// skip-taskbar); retried until the native window exists.
fn apply_window_mode_style(mode: WinMode, needed: &mut bool) {
    if !*needed {
        return;
    }
    let Some(hwnd) = find_main_window() else {
        return; // window not enumerable yet this frame; retry
    };
    *needed = false;
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let ex_style = match mode {
            // Popup: tool-window, no taskbar button. winit re-adds
            // WS_EX_APPWINDOW on its style refreshes, so clear it here too
            // (the tool-window bit alone does not drop the button).
            WinMode::Popup => {
                (ex_style | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize)
            }
            // Full: an ordinary window — tool-window off, app-window on.
            WinMode::Full => {
                (ex_style & !(WS_EX_TOOLWINDOW.0 as isize)) | WS_EX_APPWINDOW.0 as isize
            }
        };
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style);
    }
}

/// NUL-terminated UTF-16 copy of `text`, for passing runtime strings to
/// wide-string Win32 APIs (the `w!` macro only takes literals).
fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Find the main window by title. Both localized titles are tried because
/// the user can switch the UI language at any time.
fn find_main_window() -> Option<HWND> {
    for title in [
        tr(Lang::Ru, Str::WindowTitle),
        tr(Lang::En, Str::WindowTitle),
    ] {
        let wide = wide_null(title);
        if let Ok(hwnd) = unsafe { FindWindowW(None, PCWSTR::from_raw(wide.as_ptr())) } {
            return Some(hwnd);
        }
    }
    None
}

/// Whether the main window is currently visible to the USER, straight from
/// the OS: enumerated, not hidden, and not parked off-screen (a parked
/// window passes IsWindowVisible — see hide_main_window). egui 0.29 does
/// not expose window visibility, and the OS answer also covers the startup
/// frames where eframe force-shows the window (anti-white-flash) regardless
/// of our own state.
fn main_window_visible() -> bool {
    let Some(hwnd) = find_main_window() else {
        return false;
    };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() && rect_is_parked(&rect) {
            return false;
        }
    }
    true
}

/// Wake the main window's frame loop while the user cannot see it (hidden
/// or parked off-screen): Windows never sends WM_PAINT for a hidden
/// window, and eframe 0.29 only runs update() from
/// RedrawRequested (its repaint timers merely end in
/// window.request_redraw(), which is suppressed for hidden windows), so
/// request_repaint alone would let tray and worker events pile up unseen.
/// Posting WM_PAINT makes winit validate the (empty) update region and emit
/// RedrawRequested, which runs one update() pass. A visible window repaints
/// on its own and extra WM_PAINTs would only cause redundant full redraws,
/// so post only while the window is HIDDEN. Called from the tray listener
/// threads and the worker thread right after request_repaint; this replaces
/// the former polling pump thread (removed with the popup viewport: its
/// 15 ms root-frame repaint role is obsolete, and polling while hidden is
/// strictly worse than posting when an event actually arrives).
fn wake_hidden_main_window() {
    let Some(hwnd) = find_main_window() else {
        return; // window not enumerable yet; nothing to wake
    };
    unsafe {
        if !main_window_visible() {
            let _ = PostMessageW(hwnd, WM_PAINT, WPARAM(0), LPARAM(0));
        }
    }
}

// ------------------------------------------------------------------------
// Hardware/config worker thread
// ------------------------------------------------------------------------

/// What the worker owns between messages: the transport plus the monitor
/// list and the last committed value for the status messages.
struct WorkerCtx {
    transport: Transport,
    capable: Vec<CapableMonitor>,
    /// Last successfully written percent (for the "a% → b%" status).
    committed: u8,
}

/// Spawn the background worker that OWNS the monitor transport: every
/// DDC/CI IOCTL, WMI call and config.json write happens on this thread, so
/// the eframe UI thread never blocks on hardware or disk.
fn spawn_worker(rx: Receiver<WorkerMsg>, shared: Arc<WorkerShared>) {
    std::thread::Builder::new()
        .name("brightctl-worker".to_owned())
        .spawn(move || worker_loop(rx, shared))
        .expect("failed to spawn the brightgui worker thread");
}

/// Worker main loop. Bursts are coalesced (only the latest `Set` of a burst
/// is executed), so a fast slider drag produces at most one hardware write
/// per throttle tick.
fn worker_loop(rx: Receiver<WorkerMsg>, shared: Arc<WorkerShared>) {
    let mut state: Option<WorkerCtx> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(first) => {
                for msg in coalesce_batch(first, &rx) {
                    worker_handle(msg, &mut state, &shared);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Drain whatever is already queued and collapse any burst of `Set`/`Night`
/// requests into the latest one of each; both are idempotent state writes
/// where only the newest value matters.
fn coalesce_batch(first: WorkerMsg, rx: &Receiver<WorkerMsg>) -> Vec<WorkerMsg> {
    let mut batch = vec![first];
    while let Ok(msg) = rx.try_recv() {
        batch.push(msg);
    }
    let last_set = batch
        .iter()
        .rposition(|m| matches!(m, WorkerMsg::Set { .. }))
        .map(|pos| batch[pos].clone());
    let last_night = batch
        .iter()
        .rposition(|m| matches!(m, WorkerMsg::Night { .. }))
        .map(|pos| batch[pos].clone());
    if last_set.is_none() && last_night.is_none() {
        return batch;
    }
    let mut kept: Vec<WorkerMsg> = batch
        .into_iter()
        .filter(|m| !matches!(m, WorkerMsg::Set { .. } | WorkerMsg::Night { .. }))
        .collect();
    if let Some(msg) = last_set {
        kept.push(msg);
    }
    if let Some(msg) = last_night {
        kept.push(msg);
    }
    kept
}

/// Execute one worker message.
fn worker_handle(msg: WorkerMsg, state: &mut Option<WorkerCtx>, shared: &WorkerShared) {
    match msg {
        WorkerMsg::Init => {
            *state = None;
            match worker_init(shared.lang()) {
                Ok((transport, capable, initial)) => {
                    let committed = to_percent(initial);
                    let kind = transport_kind(&transport);
                    *state = Some(WorkerCtx {
                        transport,
                        capable: capable.clone(),
                        committed,
                    });
                    shared.push(WorkerEvent::Ready {
                        transport: kind,
                        capable,
                        initial,
                    });
                }
                Err(message) => shared.push(WorkerEvent::InitFailed(message)),
            }
        }
        WorkerMsg::Set { percent, selection } => {
            let Some(st) = state else { return };
            let previous = st.committed;
            let result = worker_write_percent(st, percent, selection);
            if result.is_ok() {
                st.committed = percent;
                // Persist the committed brightness when restore-on-start is
                // enabled. Failures are logged, never fatal. Language and
                // night-mode mirrors are kept current by the UI thread.
                if shared.saving() {
                    let config = Config {
                        brightness: Some(percent),
                        restore_on_start: true,
                        language: shared.config_language(),
                        night_mode: shared.night_mode.load(Ordering::Relaxed),
                        night_strength: shared.night_strength.load(Ordering::Relaxed),
                    };
                    if let Err(e) = config.save() {
                        eprintln!("brightgui: сохранение конфига не удалось: {e}");
                    }
                }
            }
            shared.push(WorkerEvent::Written {
                previous,
                percent,
                result,
            });
        }
        WorkerMsg::Query {
            kind,
            selection,
            gen,
            epoch,
        } => {
            let Some(st) = state else { return };
            if let Some(percent) = worker_read_percent(st, selection) {
                shared.push(WorkerEvent::Read {
                    kind,
                    selection,
                    gen,
                    epoch,
                    percent,
                });
            }
        }
        WorkerMsg::SaveConfig {
            brightness,
            restore_on_start,
            language,
            night_mode,
            night_strength,
        } => {
            let config = Config {
                brightness,
                restore_on_start,
                language,
                night_mode,
                night_strength,
            };
            let result = config.save();
            shared.push(WorkerEvent::ConfigResult(result));
        }
        WorkerMsg::Night { enabled, strength } => {
            if let Err(e) = worker_night(shared, enabled, strength) {
                shared.push(WorkerEvent::NightFailed(format!(
                    "{}{e}",
                    tr(shared.lang(), Str::NightModeStatus)
                )));
            }
        }
    }
}

/// Enumerate DDC/CI monitors (or fall back to WMI) — the worker-thread
/// counterpart of the former init_screen(). Error prefixes follow the UI
/// language current at enumeration time.
fn worker_init(lang: Lang) -> Result<(Transport, Vec<CapableMonitor>, f32), String> {
    let set = monitors::MonitorSet::enumerate()
        .map_err(|e| format!("{}{e}", tr(lang, Str::EnumerateFailed)))?;

    let mut capable = Vec::new();
    for i in 0..set.len() {
        if set.get_brightness(i).is_ok() {
            let description = set.description(i);
            capable.push(CapableMonitor {
                index: i,
                description,
            });
        }
    }

    if capable.is_empty() {
        // No DDC/CI anywhere: the laptop internal panel fallback.
        let percent = wmi::get_percent().map_err(|e| format!("{}{e}", tr(lang, Str::NoDdcWmi)))?;
        return Ok((Transport::Wmi, Vec::new(), f32::from(percent)));
    }

    let initial = monitor_percent(&set, capable[0].index).map_or(50.0, |p| p as f32);
    Ok((Transport::Ddc(set), capable, initial))
}

/// Write `percent` to the selected monitor(s).
///
/// On DDC failure the monitor set is re-enumerated once and the write is
/// retried once before the error surfaces.
fn worker_write_percent(
    st: &mut WorkerCtx,
    percent: u8,
    selection: Selection,
) -> Result<(), String> {
    match &mut st.transport {
        Transport::Wmi => wmi::set_percent(percent),
        Transport::Ddc(set) => {
            let mut first_err: Option<String> = None;
            for pos in target_indices(selection, st.capable.len()) {
                let index = st.capable[pos].index;
                if set.set_percent(index, percent).is_err() {
                    // Re-enumerate once and retry once.
                    match monitors::MonitorSet::enumerate() {
                        Ok(fresh) => *set = fresh,
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(format!("DDC/CI: {e}"));
                            }
                            continue;
                        }
                    }
                    if let Err(e) = set.set_percent(index, percent) {
                        if first_err.is_none() {
                            first_err = Some(format!("DDC/CI: {e}"));
                        }
                    }
                }
            }
            first_err.map_or(Ok(()), Err)
        }
    }
}

/// Read the current brightness percent of the selected monitor, if possible.
fn worker_read_percent(st: &WorkerCtx, selection: Selection) -> Option<u8> {
    match &st.transport {
        Transport::Wmi => wmi::get_percent().ok(),
        Transport::Ddc(set) => match selection {
            Selection::All => None,
            Selection::Single(pos) => st
                .capable
                .get(pos)
                .and_then(|m| monitor_percent(set, m.index))
                .map(|p| p as u8),
        },
    }
}

// ------------------------------------------------------------------------
// Night mode: gamma-ramp warm filter
// ------------------------------------------------------------------------

/// Build a warm gamma ramp for the given night-mode strength (0..=100).
///
/// The identity ramp is `i * 257`. Red is untouched, green is scaled down by
/// up to 35% and blue by up to 70%, so higher strengths look warmer. Each
/// channel is clamped to 0..=65535 and forced strictly increasing —
/// SetDeviceGammaRamp rejects non-monotonic ramps. Strength 0 is the exact
/// identity ramp. Layout: 256 red entries, then green, then blue.
fn warm_ramp(strength: u8) -> [u16; GAMMA_RAMP_LEN] {
    let f = f32::from(strength.min(100)) / 100.0;
    let scales = [1.0_f32, 1.0 - 0.35 * f, 1.0 - 0.70 * f];
    let mut ramp = [0u16; GAMMA_RAMP_LEN];
    for (channel, scale) in scales.iter().enumerate() {
        let base = channel * 256;
        let mut prev: u16 = 0;
        for i in 0..256usize {
            let raw = (i as f32) * 257.0 * scale;
            let mut value = raw.clamp(0.0, 65535.0) as u16;
            if i > 0 && value <= prev {
                // Keep the ramp strictly increasing.
                value = prev.saturating_add(1);
            }
            ramp[base + i] = value;
            prev = value;
        }
    }
    ramp
}

/// Device names of every display attached to the desktop, via
/// EnumDisplayDevicesW (e.g. `\\.\DISPLAY1`).
fn attached_display_names() -> Vec<String> {
    let mut names = Vec::new();
    unsafe {
        for i in 0..64u32 {
            let mut device = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if !EnumDisplayDevicesW(None, i, &mut device, 0).as_bool() {
                break;
            }
            if device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0 {
                let len = device
                    .DeviceName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(device.DeviceName.len());
                names.push(String::from_utf16_lossy(&device.DeviceName[..len]));
            }
        }
    }
    names
}

/// Handle the worker `Night` message: apply the warm ramp to every attached
/// display, or restore the saved originals when disabled.
fn worker_night(shared: &WorkerShared, enabled: bool, strength: u8) -> Result<(), String> {
    if enabled {
        apply_warm_ramps(shared, strength)
    } else {
        restore_night_ramps(&shared.night_originals);
        Ok(())
    }
}

/// Apply the warm gamma ramp to every attached display. The original ramp of
/// each display is captured once, before the first warm apply, so it can be
/// restored when night mode is disabled and right before the process exits.
fn apply_warm_ramps(shared: &WorkerShared, strength: u8) -> Result<(), String> {
    let ramp = warm_ramp(strength);
    let names = attached_display_names();
    if names.is_empty() {
        return Err("no attached display devices".to_owned());
    }
    let mut first_err: Option<String> = None;
    let mut originals = shared.lock_night_originals();
    for name in names {
        let wide = wide_null(&name);
        let device = PCWSTR::from_raw(wide.as_ptr());
        // windows 0.58: CreateDCW returns HDC directly; an invalid handle
        // means the device could not be opened.
        let hdc = unsafe { CreateDCW(PCWSTR::null(), device, PCWSTR::null(), None) };
        if hdc.is_invalid() {
            if first_err.is_none() {
                first_err = Some(format!("CreateDCW({name}) failed"));
            }
            continue;
        }
        unsafe {
            // Save the original ramp once per display, before the first
            // warm apply. If the read fails, restore for this display is
            // simply skipped later (nothing was saved).
            if !originals.iter().any(|(saved, _)| *saved == name) {
                let mut original = [0u16; GAMMA_RAMP_LEN];
                if GetDeviceGammaRamp(hdc, original.as_mut_ptr().cast()).as_bool() {
                    originals.push((name.clone(), original));
                }
            }
            if !SetDeviceGammaRamp(hdc, ramp.as_ptr().cast()).as_bool() && first_err.is_none() {
                first_err = Some(format!(
                    "SetDeviceGammaRamp({name}) failed (error {})",
                    GetLastError().0
                ));
            }
            let _ = DeleteDC(hdc);
        }
    }
    first_err.map_or(Ok(()), Err)
}

/// Restore every saved original gamma ramp and clear the saved list.
///
/// Runs on the worker thread when night mode is disabled, and on the UI
/// thread right before the process exits (the tray Quit path), which is why
/// it only touches the shared list and Win32 directly.
fn restore_night_ramps(originals: &Mutex<Vec<(String, [u16; GAMMA_RAMP_LEN])>>) {
    let mut list = originals
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (name, ramp) in list.drain(..) {
        let wide = wide_null(&name);
        let device = PCWSTR::from_raw(wide.as_ptr());
        unsafe {
            // windows 0.58: CreateDCW returns HDC directly.
            let hdc = CreateDCW(PCWSTR::null(), device, PCWSTR::null(), None);
            if !hdc.is_invalid() {
                let _ = SetDeviceGammaRamp(hdc, ramp.as_ptr().cast());
                let _ = DeleteDC(hdc);
            }
        }
    }
}

impl Running {
    /// Build the running screen from a worker `Ready` report.
    fn from_init(
        tx: Sender<WorkerMsg>,
        shared: Arc<WorkerShared>,
        epoch: u64,
        transport: TransportKind,
        capable: Vec<CapableMonitor>,
        initial: f32,
        save_on_change: bool,
        mode: WinMode,
        popup_pos: Option<egui::Pos2>,
    ) -> Self {
        Self {
            transport,
            capable,
            selection: Selection::Single(0),
            slider: initial,
            committed: to_percent(initial),
            pending: None,
            last_write: None,
            dragging: false,
            slider_focused: false,
            changed_at: None,
            next_refresh: Instant::now() + REFRESH_INTERVAL,
            status: Status::Idle,
            save_on_change,
            mode,
            popup_pos,
            tx,
            shared,
            epoch,
            write_gen: 0,
            menu_open: false,
            menu_grace_until: None,
        }
    }

    fn throttle_interval(&self) -> Duration {
        match self.transport {
            TransportKind::Wmi => WMI_WRITE_INTERVAL,
            TransportKind::Ddc => DDC_WRITE_INTERVAL,
        }
    }

    /// Queue a value for writing; `force` writes immediately (drag release).
    fn request(&mut self, value: f32, force: bool) {
        self.pending = Some(value);
        if force {
            self.flush_pending();
        }
    }

    /// Hand the pending value to the worker thread if the throttle window
    /// has elapsed. The UI thread never performs hardware or file I/O: it
    /// only sends a command and keeps animating.
    fn flush_pending(&mut self) {
        let Some(value) = self.pending else { return };
        let ready = self
            .last_write
            .map_or(true, |t| t.elapsed() >= self.throttle_interval());
        if !ready {
            return;
        }
        self.pending = None;
        self.send_set(value);
    }

    /// Commit any pending value right away, bypassing the throttle. Used on
    /// the hide paths (close-to-tray, popup ✕/Esc, tray toggle): the window
    /// may not run another frame until the next tray or worker event, so
    /// hiding is treated like a drag release.
    fn force_flush_pending(&mut self) {
        if let Some(value) = self.pending.take() {
            self.send_set(value);
        }
    }

    /// Send one write command to the worker thread right away.
    fn send_set(&mut self, value: f32) {
        let percent = to_percent(value);
        self.last_write = Some(Instant::now());
        self.write_gen += 1;
        let _ = self.tx.send(WorkerMsg::Set {
            percent,
            selection: self.selection,
        });
    }

    /// Turn restore-on-save on or off; the config file is updated on the
    /// worker thread so the setting survives a crash.
    fn set_save_on_change(&mut self, on: bool, lang: Lang, night: &NightUi) {
        self.save_on_change = on;
        self.shared.save_on_change.store(on, Ordering::Relaxed);
        self.send_save_config(lang, night.on, night.strength);
    }

    /// Send a full config snapshot to the worker thread for persisting.
    /// Every settings change goes through here so the JSON file always holds
    /// a complete, self-consistent state.
    fn send_save_config(&mut self, lang: Lang, night_mode: bool, night_strength: u8) {
        // Mirror the language and night-mode state for the worker's own
        // write-on-success path before queuing the save.
        self.shared.set_lang(lang);
        self.shared.night_mode.store(night_mode, Ordering::Relaxed);
        self.shared
            .night_strength
            .store(night_strength, Ordering::Relaxed);
        let brightness = self.save_on_change.then_some(self.committed);
        let _ = self.tx.send(WorkerMsg::SaveConfig {
            brightness,
            restore_on_start: self.save_on_change,
            language: Some(lang.as_str().to_owned()),
            night_mode,
            night_strength,
        });
    }

    /// Toggle the night-mode warm filter (or change its strength while it
    /// is on): send the gamma command to the worker and persist the new
    /// state on the worker thread.
    fn set_night(&mut self, enabled: bool, strength: u8, lang: Lang) {
        let _ = self.tx.send(WorkerMsg::Night { enabled, strength });
        self.send_save_config(lang, enabled, strength);
    }

    /// Stepper / keyboard step (±1, ±5), throttled write.
    fn step(&mut self, delta: i32) {
        let target = (self.slider + delta as f32).clamp(0.0, 100.0);
        if (target - self.slider).abs() < f32::EPSILON {
            return;
        }
        self.slider = target;
        self.changed_at = Some(Instant::now());
        self.request(target, false);
    }

    /// The slider moved in the UI (label always follows; DDC also queues a
    /// throttled write, WMI waits for the drag release).
    fn slider_changed_in_ui(&mut self) {
        self.changed_at = Some(Instant::now());
        if matches!(self.transport, TransportKind::Ddc) {
            self.request(self.slider, false);
        }
    }

    /// Drag released: always write the final value.
    fn slider_released(&mut self, value: f32) {
        self.slider = value;
        self.dragging = false;
        self.changed_at = Some(Instant::now());
        self.request(value, true);
    }

    /// Shared slider interaction used by BOTH the main window and the tray
    /// popup: tracks dragging, queues throttled writes while moving and
    /// force-writes the final value on release.
    fn slider_interaction(&mut self, response: &egui::Response) {
        if response.drag_started() {
            self.dragging = true;
        }
        let stopped = response.drag_stopped();
        if stopped {
            self.dragging = false;
        }
        if response.changed() && !stopped {
            self.slider_changed_in_ui();
        }
        if stopped {
            self.slider_released(self.slider);
        }
    }

    /// Follow external brightness changes (monitor buttons, hotkeys of other
    /// apps) by requesting a hardware read every `REFRESH_INTERVAL`. The
    /// read runs on the worker thread; the fresh value arrives later as a
    /// `WorkerEvent::Read` and is applied in poll_worker_events.
    fn background_refresh(&mut self, focused: bool) {
        if !focused || self.dragging || self.pending.is_some() {
            return;
        }
        if Instant::now() < self.next_refresh {
            return;
        }
        self.next_refresh = Instant::now() + REFRESH_INTERVAL;
        let _ = self.tx.send(WorkerMsg::Query {
            kind: ReadKind::Background,
            selection: self.selection,
            gen: self.write_gen,
            epoch: self.epoch,
        });
    }

    /// Switch the selected monitor and sync the slider to its real value.
    /// The read runs on the worker thread and lands via `WorkerEvent::Read`.
    fn sync_slider_to_selection(&mut self) {
        if let (TransportKind::Ddc, Selection::Single(pos)) = (self.transport, self.selection) {
            if self.capable.get(pos).is_some() {
                let _ = self.tx.send(WorkerMsg::Query {
                    kind: ReadKind::Selection,
                    selection: self.selection,
                    gen: self.write_gen,
                    epoch: self.epoch,
                });
            }
        }
    }

    /// When the event loop should next wake up.
    fn repaint_delay(&self) -> Duration {
        let mut delay = REFRESH_INTERVAL;
        if self.pending.is_some() {
            let wait = self.last_write.map_or(Duration::ZERO, |t| {
                self.throttle_interval().saturating_sub(t.elapsed())
            });
            // Writes happen on the worker thread, so the loop only needs to
            // poll the throttle window here; ~30 fps is plenty, and drag
            // input events keep the frames coming on their own.
            delay = delay.min(wait.max(Duration::from_millis(33)));
        }
        delay
    }

    /// Draw the whole screen; returns what the user asked for during the
    /// pass (refresh, language switch) for BrightApp to resolve.
    /// `autostart_on` lives on the App so the tray checkbox stays in sync;
    /// `lang` and `night` are owned by the App too and mirrored to the
    /// worker here.
    fn draw(
        &mut self,
        ctx: &egui::Context,
        tray: Option<&TrayUi>,
        autostart_on: &mut bool,
        lang: Lang,
        night: &mut NightUi,
    ) -> DrawActions {
        let mut actions = DrawActions::default();
        egui::CentralPanel::default()
            .frame(card_frame())
            .show(ctx, |ui| {
                // Header: description + hover dropdown + language toggle +
                // transport badge + refresh button. The description doubles
                // as the monitor picker; it is drawn in explicit white.
                ui.horizontal(|ui| {
                    let desc = match (self.transport, self.selection) {
                        (TransportKind::Ddc, Selection::All) => {
                            tr(lang, Str::AllMonitors).to_string()
                        }
                        (TransportKind::Ddc, Selection::Single(pos)) => self
                            .capable
                            .get(pos)
                            .map_or_else(String::new, |m| m.description.clone()),
                        (TransportKind::Wmi, _) => tr(lang, Str::InternalDisplay).to_string(),
                    };
                    let desc_response = ui.add(
                        egui::Label::new(
                            egui::RichText::new(&desc)
                                .strong()
                                .color(egui::Color32::WHITE),
                        )
                        .truncate()
                        .selectable(false),
                    );
                    self.draw_monitor_hover_menu(ui, &desc_response, lang);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Rightmost control: the language toggle, showing
                        // the language it switches TO.
                        let toggle_label = match lang {
                            Lang::Ru => "EN",
                            Lang::En => "RU",
                        };
                        if ui
                            .add(egui::Button::new(
                                egui::RichText::new(toggle_label).small().color(TEXT_DIM),
                            ))
                            .clicked()
                        {
                            let new_lang = lang.switched();
                            self.shared.set_lang(new_lang);
                            self.send_save_config(new_lang, night.on, night.strength);
                            actions.lang_switched = Some(new_lang);
                        }
                        self.badge(ui);
                        if ui
                            .add(egui::Button::new(
                                egui::RichText::new(tr(lang, Str::Refresh))
                                    .small()
                                    .color(TEXT_DIM),
                            ))
                            .clicked()
                        {
                            actions.refresh = true;
                        }
                    });
                });

                // Monitor selector for multi-monitor setups.
                if self.capable.len() > 1 {
                    self.draw_selector(ui, lang);
                }

                // Big readout.
                let shown = self.pending.unwrap_or(self.slider).round() as i32;
                let accent = self
                    .changed_at
                    .map_or(false, |t| t.elapsed() < HIGHLIGHT_FOR);
                ui.vertical_centered(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{shown}%"))
                            .monospace()
                            .size(34.0)
                            .color(if accent { ACCENT } else { TEXT }),
                    );
                });

                self.draw_slider_row(ui);

                // Steppers.
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 3.0 * ui.spacing().item_spacing.x) / 4.0;
                    for (label, delta) in [("−5", -5), ("−1", -1), ("+1", 1), ("+5", 5)] {
                        if ui.add_sized([w, 26.0], egui::Button::new(label)).clicked() {
                            self.step(delta);
                        }
                    }
                });

                // Presets.
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 3.0 * ui.spacing().item_spacing.x) / 4.0;
                    for preset in [25u8, 50, 75, 100] {
                        let current = to_percent(self.slider) == preset;
                        let mut text = egui::RichText::new(preset.to_string()).color(if current {
                            ACCENT
                        } else {
                            TEXT
                        });
                        if current {
                            text = text.strong();
                        }
                        let chip = egui::Button::new(text)
                            .fill(if current {
                                egui::Color32::from_rgba_unmultiplied(0xff, 0xb7, 0x4d, 30)
                            } else {
                                WIDGET_FILL
                            })
                            .stroke(egui::Stroke::new(
                                if current { 1.5_f32 } else { 1.0_f32 },
                                if current { ACCENT } else { CARD_STROKE },
                            ))
                            .rounding(egui::Rounding::same(8.0));
                        if ui.add_sized([w, 24.0], chip).clicked() {
                            self.slider = f32::from(preset);
                            self.changed_at = Some(Instant::now());
                            self.request(self.slider, false);
                        }
                    }
                });

                // Status line.
                let (text, color) = match &self.status {
                    Status::Idle => (tr(lang, Str::HotkeysHint).to_string(), TEXT_DIM),
                    Status::Info(s) => (s.clone(), TEXT_DIM),
                    Status::Error(s) => (s.clone(), ERROR),
                };
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new(text).small().color(color));
                });

                // Settings toggles at the bottom; labels are deliberately
                // larger than body text (17.5pt, mid-tone).
                ui.add_space(2.0);
                ui.separator();
                ui.horizontal(|ui| {
                    let mut restore = self.save_on_change;
                    if toggle_switch(ui, &mut restore).changed() {
                        self.set_save_on_change(restore, lang, night);
                    }
                    ui.label(
                        egui::RichText::new(tr(lang, Str::RememberBrightness))
                            .size(LABEL_SIZE)
                            .color(TEXT_MID),
                    );
                });
                ui.horizontal(|ui| {
                    let mut enable = *autostart_on;
                    if toggle_switch(ui, &mut enable).changed() {
                        match autostart::set_enabled(enable) {
                            Ok(()) => {
                                *autostart_on = enable;
                                if let Some(t) = tray {
                                    t.autostart_item.set_checked(enable);
                                }
                            }
                            Err(e) => {
                                self.status =
                                    Status::Error(format!("{}{e}", tr(lang, Str::AutostartPrefix)));
                            }
                        }
                    }
                    ui.label(
                        egui::RichText::new(tr(lang, Str::AutostartWithWindows))
                            .size(LABEL_SIZE)
                            .color(TEXT_MID),
                    );
                });
                // Night mode: warm gamma filter, applied by the worker; the
                // strength slider appears only while it is enabled.
                ui.horizontal(|ui| {
                    if toggle_switch(ui, &mut night.on).changed() {
                        self.set_night(night.on, night.strength, lang);
                    }
                    ui.label(
                        egui::RichText::new(tr(lang, Str::NightMode))
                            .size(LABEL_SIZE)
                            .color(TEXT_MID),
                    );
                    if night.on {
                        let mut strength = f32::from(night.strength);
                        let slider = egui::Slider::new(&mut strength, 0.0..=100.0)
                            .custom_formatter(|value, _| format!("{value:.0}%"));
                        let response = ui.add_sized([NIGHT_SLIDER_WIDTH, 18.0], slider);
                        if response.changed() {
                            night.strength = strength.round().clamp(0.0, 100.0) as u8;
                            self.set_night(true, night.strength, lang);
                        }
                    }
                });
            });
        actions
    }

    /// The header description doubles as a hover dropdown: hovering it shows
    /// the list of controllable monitors (even a single one); clicking a row
    /// switches the controlled monitor through the same path as the
    /// ComboBox selector below.
    fn draw_monitor_hover_menu(&mut self, ui: &mut egui::Ui, anchor: &egui::Response, lang: Lang) {
        let over_anchor = anchor.hovered();
        if over_anchor {
            self.menu_open = true;
            self.menu_grace_until = None;
        }
        if !self.menu_open {
            return;
        }

        // Build the rows outside the Area closure to keep borrows simple.
        let rows: Vec<(String, Selection, bool)> = match self.transport {
            TransportKind::Ddc => {
                let mut rows: Vec<_> = self
                    .capable
                    .iter()
                    .enumerate()
                    .map(|(pos, m)| {
                        (
                            format!("{}. {}", pos + 1, m.description),
                            Selection::Single(pos),
                            self.selection == Selection::Single(pos),
                        )
                    })
                    .collect();
                if self.capable.len() > 1 {
                    rows.push((
                        tr(lang, Str::AllMonitors).to_owned(),
                        Selection::All,
                        self.selection == Selection::All,
                    ));
                }
                rows
            }
            // The single WMI panel is listed for completeness; its
            // selection never changes anything, so the click is a no-op
            // that just closes the menu.
            TransportKind::Wmi => {
                vec![(
                    tr(lang, Str::InternalDisplay).to_owned(),
                    Selection::Single(0),
                    true,
                )]
            }
        };

        let menu_id = egui::Id::new("brightgui-monitor-menu");
        let mut clicked: Option<Selection> = None;
        let mut menu_hovered = false;
        egui::Area::new(menu_id)
            .order(egui::Order::Foreground)
            .fixed_pos(anchor.rect.left_bottom())
            .show(ui.ctx(), |ui| {
                egui::Frame::none()
                    .fill(CARD)
                    .rounding(egui::Rounding::same(8.0))
                    .stroke(egui::Stroke::new(1.0_f32, CARD_STROKE))
                    .inner_margin(egui::Margin::same(4.0))
                    .show(ui, |ui| {
                        ui.set_min_width(anchor.rect.width().max(150.0));
                        // The global selection.bg_fill doubles as the slider
                        // fill (amber), which would render the selected row
                        // as amber-on-amber. In egui 0.29 a selected
                        // selectable_label paints its background from
                        // selection.bg_fill and its text from
                        // selection.stroke.color, so scope a black
                        // background with amber text for this menu only;
                        // the panel itself stays dark.
                        ui.style_mut().visuals.selection.bg_fill = egui::Color32::BLACK;
                        ui.style_mut().visuals.selection.stroke =
                            egui::Stroke::new(1.0_f32, ACCENT);
                        for (label, selection, selected) in &rows {
                            if ui.selectable_label(*selected, label).clicked() {
                                clicked = Some(*selection);
                            }
                        }
                        // Hover zone covering the whole menu contents.
                        menu_hovered = ui
                            .interact(ui.min_rect(), menu_id.with("hover"), egui::Sense::hover())
                            .hovered();
                    });
            });

        // Close when the pointer leaves label and menu; a short grace
        // window absorbs single-frame hover gaps while travelling between
        // them (their rects touch, so this is rare).
        if clicked.is_some() {
            self.menu_open = false;
            self.menu_grace_until = None;
        } else if over_anchor || menu_hovered {
            self.menu_grace_until = None;
        } else {
            let deadline = self
                .menu_grace_until
                .get_or_insert_with(|| Instant::now() + Duration::from_millis(200));
            if Instant::now() >= *deadline {
                self.menu_open = false;
                self.menu_grace_until = None;
            }
        }
        if self.menu_grace_until.is_some() {
            // Keep ticking until the grace window expires. Hidden windows
            // are woken by event posts, not by timers (see
            // wake_hidden_main_window).
            if main_window_visible() {
                ui.ctx().request_repaint_after(Duration::from_millis(80));
            }
        }

        if let Some(selection) = clicked {
            if self.selection != selection {
                self.selection = selection;
                self.sync_slider_to_selection();
            }
        }
    }

    /// Transport badge ("DDC/CI" or "WMI").
    fn badge(&self, ui: &mut egui::Ui) {
        let label = match self.transport {
            TransportKind::Ddc => "DDC/CI",
            TransportKind::Wmi => "WMI",
        };
        let chip = egui::Button::new(egui::RichText::new(label).small().strong().color(ACCENT))
            .fill(egui::Color32::from_rgba_unmultiplied(0xff, 0xb7, 0x4d, 28))
            .stroke(egui::Stroke::new(
                1.0_f32,
                egui::Color32::from_rgba_unmultiplied(0xff, 0xb7, 0x4d, 90),
            ))
            .rounding(egui::Rounding::same(9.0));
        ui.add(chip);
    }

    /// Dropdown over capable monitors plus "All monitors".
    fn draw_selector(&mut self, ui: &mut egui::Ui, lang: Lang) {
        let before = self.selection;
        let selected = match self.selection {
            Selection::All => tr(lang, Str::AllMonitors).to_string(),
            Selection::Single(pos) => self
                .capable
                .get(pos)
                .map_or_else(|| "?".to_string(), |m| m.description.clone()),
        };
        egui::ComboBox::from_id_salt("brightgui-monitor-select")
            .selected_text(format!("{}{selected}", tr(lang, Str::MonitorN)))
            .show_ui(ui, |ui| {
                // The global selection.bg_fill doubles as the slider fill
                // (amber), which would render the selected row as
                // amber-on-amber. In egui 0.29 a selected selectable_value
                // paints its background from selection.bg_fill and its text
                // from selection.stroke.color, so scope a black background
                // with amber text for this dropdown only.
                ui.style_mut().visuals.selection.bg_fill = egui::Color32::BLACK;
                ui.style_mut().visuals.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT);
                for (pos, m) in self.capable.iter().enumerate() {
                    ui.selectable_value(
                        &mut self.selection,
                        Selection::Single(pos),
                        &m.description,
                    );
                }
                ui.selectable_value(
                    &mut self.selection,
                    Selection::All,
                    tr(lang, Str::AllMonitors),
                );
            });
        if before != self.selection {
            self.sync_slider_to_selection();
        }
    }

    /// Full-width slider flanked by two hand-drawn suns.
    fn draw_slider_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let sun_w = 30.0;
            let row_h = 30.0;
            let slider_w = ui.available_width() - 2.0 * sun_w - 2.0 * ui.spacing().item_spacing.x;

            let (left_rect, _) =
                ui.allocate_exact_size(egui::vec2(sun_w, row_h), egui::Sense::hover());
            draw_sun(ui.painter(), left_rect.center(), 4.5, ACCENT_DIM, false);

            let response = ui.add_sized(
                [slider_w, row_h],
                egui::Slider::new(&mut self.slider, 0.0..=100.0)
                    .show_value(false)
                    .handle_shape(egui::style::HandleShape::Circle),
            );
            self.slider_focused = response.has_focus();
            self.slider_interaction(&response);

            let (right_rect, _) =
                ui.allocate_exact_size(egui::vec2(sun_w, row_h), egui::Sense::hover());
            draw_sun(ui.painter(), right_rect.center(), 7.5, ACCENT, true);
        });
    }

    /// The compact tray popup, drawn into the main window while it is in
    /// Popup mode: percent readout, small sun and a slider that shares the
    /// exact same write path as the full window. Esc and the ✕ button hide
    /// the window back into the tray.
    fn draw_popup(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.force_flush_pending();
            hide_main_window(ctx);
            return;
        }
        egui::CentralPanel::default()
            .frame(popup_frame())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
                    draw_sun(ui.painter(), rect.center(), 6.5, ACCENT, true);
                    let shown = self.pending.unwrap_or(self.slider).round() as i32;
                    ui.label(
                        egui::RichText::new(format!("{shown}%"))
                            .monospace()
                            .strong()
                            .size(17.0)
                            .color(TEXT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let close = egui::Button::new(egui::RichText::new("✕").color(TEXT_DIM))
                            .fill(egui::Color32::TRANSPARENT);
                        if ui.add(close).clicked() {
                            self.force_flush_pending();
                            hide_main_window(ctx);
                        }
                    });
                });
                let response = ui.add_sized(
                    [ui.available_width(), 28.0],
                    egui::Slider::new(&mut self.slider, 0.0..=100.0)
                        .show_value(false)
                        .handle_shape(egui::style::HandleShape::Circle),
                );
                self.slider_focused = response.has_focus();
                self.slider_interaction(&response);
            });
    }
}

impl eframe::App for BrightApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.enforce_start_hidden(ctx);
        self.apply_dwm_style();
        self.poll_worker_events();
        self.apply_saved_settings();
        self.poll_tray_events(ctx);
        self.handle_close_request(ctx);

        let mut retry = false;
        match &mut self.screen {
            Screen::Starting => {
                // The worker is (re-)enumerating monitors; poll until it
                // reports back.
                egui::CentralPanel::default()
                    .frame(card_frame())
                    .show(ctx, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(60.0);
                            ui.label(
                                egui::RichText::new(tr(self.lang, Str::ReadingMonitors))
                                    .small()
                                    .color(TEXT_DIM),
                            );
                        });
                    });
                // A hidden window gets no repaint timers (see the comment at
                // the Running branch below); the worker's Ready event wakes
                // it via wake_hidden_main_window instead.
                if main_window_visible() {
                    ctx.request_repaint_after(Duration::from_millis(33));
                }
            }
            Screen::Failed(message) => {
                retry = failed_screen(ctx, message, self.lang);
                if main_window_visible() {
                    ctx.request_repaint_after(Duration::from_secs(1));
                }
            }
            Screen::Running(running) => {
                if let Some(delta) = key_step(ctx, running.slider_focused) {
                    running.step(delta);
                }
                running.flush_pending();

                // Remember the full-window geometry while it is in Full
                // mode, so a later switch to Popup mode can restore it.
                // Skipped while the window is parked off-screen: a parked
                // window reports (-32000, -32000) here and would poison the
                // saved position.
                if running.mode == WinMode::Full && main_window_visible() {
                    let (inner_size, outer_pos) = ctx.input(|i| {
                        let vp = i.viewport();
                        (
                            vp.inner_rect.map(|r| [r.width(), r.height()]),
                            vp.outer_rect.map(|r| r.min),
                        )
                    });
                    if let Some(size) = inner_size {
                        self.last_full_size = size;
                    }
                    if let Some(pos) = outer_pos {
                        self.last_full_pos = Some(pos);
                    }
                }

                let focused = ctx.input(|i| i.viewport().focused);
                // Popup mode deliberately does NOT hide on focus loss: the
                // Windows tray flyout (hidden-icons popup) closes around the
                // time the user presses the popup slider, and the resulting
                // focus shuffle used to hide the popup mid-interaction.
                // Dismissal is via the ✕ button, Esc, or the tray toggle.
                running.background_refresh(focused.unwrap_or(true));

                // Apply or clear the tool-window ex-style after a mode
                // switch (retried until the native window accepts it).
                if self.window_style_needed {
                    apply_window_mode_style(running.mode, &mut self.window_style_needed);
                }

                // In Popup mode the compact flyout content is drawn into
                // the main window itself; it shares the same Running state,
                // so slider, hotkeys and popup all drive one throttled
                // write path.
                let actions = if running.mode == WinMode::Popup {
                    running.draw_popup(ctx);
                    DrawActions::default()
                } else {
                    running.draw(
                        ctx,
                        self.tray.as_ref(),
                        &mut self.autostart_on,
                        self.lang,
                        &mut self.night,
                    )
                };
                retry = actions.refresh;

                // Popup mode stays lively at ~7 fps (150 ms) while visible;
                // a pending write shortens that further (repaint_delay).
                // Full mode keeps the plain pacing.
                //
                // A HIDDEN window schedules no repaints at all: eframe 0.29
                // turns repaint timers into window.request_redraw(), which
                // winit suppresses for hidden windows, degenerating the
                // event loop into a busy spin (~100% of one core). Real
                // events reach a hidden window through the WM_PAINT posts
                // in WorkerShared::push and the tray listener threads (see
                // wake_hidden_main_window); showing the window again
                // requests its own repaint. A window parked off-screen
                // (hide_main_window) counts as hidden here; unlike a truly
                // hidden window it could consume timers, but keeping them
                // off preserves the near-zero idle CPU of tray mode.
                if main_window_visible() {
                    let delay = if running.mode == WinMode::Popup {
                        running.repaint_delay().min(Duration::from_millis(150))
                    } else {
                        running.repaint_delay()
                    };
                    ctx.request_repaint_after(delay);
                }

                // Borrow of `running` ends above; the tray-menu rebuild and
                // window retitle need the whole App.
                if let Some(new_lang) = actions.lang_switched {
                    // Adopt the new language first: on_lang_switched reads it
                    // from self when rebuilding the tray and retitling.
                    self.lang = new_lang;
                    self.on_lang_switched(ctx);
                }
            }
        }
        if retry {
            self.refresh();
        }
    }

    /// Normal exit path (no tray / real window close): restore the original
    /// gamma ramps if night mode is still active. The tray Quit path cannot
    /// use this (std::process::exit skips destructors) and restores
    /// synchronously right before exiting instead.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        restore_night_ramps(&self.shared.night_originals);
    }
}

/// Global keyboard shortcuts, skipped while the slider owns the arrows.
fn key_step(ctx: &egui::Context, slider_focused: bool) -> Option<i32> {
    let mut delta = None;
    ctx.input(|input| {
        for key in [
            egui::Key::ArrowLeft,
            egui::Key::ArrowRight,
            egui::Key::ArrowUp,
            egui::Key::ArrowDown,
        ] {
            if input.key_pressed(key) {
                delta = key_delta(key);
            }
        }
    });
    if slider_focused {
        None
    } else {
        delta
    }
}

/// Error card with a retry button; returns true when the user clicks it.
fn failed_screen(ctx: &egui::Context, message: &str, lang: Lang) -> bool {
    let mut retry = false;
    egui::CentralPanel::default()
        .frame(card_frame())
        .show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(56.0);
                ui.label(
                    egui::RichText::new(tr(lang, Str::FailedToGetBrightness))
                        .strong()
                        .color(TEXT),
                );
                ui.add_space(6.0);
                ui.label(egui::RichText::new(message).small().color(TEXT_DIM));
                ui.add_space(16.0);
                let button =
                    egui::Button::new(egui::RichText::new(tr(lang, Str::Retry)).color(TEXT))
                        .fill(WIDGET_FILL)
                        .stroke(egui::Stroke::new(1.0_f32, ACCENT_DIM))
                        .rounding(egui::Rounding::same(8.0));
                if ui.add(button).clicked() {
                    retry = true;
                }
            });
        });
    retry
}

/// Register "Segoe UI Symbol" as a fallback font so glyphs missing from egui's
/// bundled fonts (arrows ← → ↑ ↓ etc.) render instead of showing tofu boxes.
/// Best-effort: if the font file is not present, egui defaults stay in effect.
fn install_symbol_font(ctx: &egui::Context) {
    const CANDIDATES: [&str; 3] = [
        "C:\\Windows\\Fonts\\seguisym.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
    ];
    for path in CANDIDATES {
        if let Ok(data) = std::fs::read(path) {
            // Start from egui's bundled fonts and APPEND the system font as a
            // last-resort fallback; replacing the default set would lose
            // Cyrillic coverage from the bundled fonts.
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "symbol_fallback".to_owned(),
                egui::FontData::from_owned(data),
            );
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .push("symbol_fallback".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}

/// Dark amber theme applied once at startup.
fn apply_style(ctx: &egui::Context) {
    ctx.style_mut(|style| {
        // Larger, more readable text across the board.
        style.text_styles = [
            (egui::TextStyle::Body, egui::FontId::proportional(15.0)),
            (egui::TextStyle::Button, egui::FontId::proportional(14.5)),
            (egui::TextStyle::Small, egui::FontId::proportional(14.0)),
            (egui::TextStyle::Monospace, egui::FontId::monospace(15.0)),
            (egui::TextStyle::Heading, egui::FontId::proportional(20.0)),
        ]
        .into();

        let v = &mut style.visuals;
        v.dark_mode = true;
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.extreme_bg_color = CARD_STROKE; // slider rail track
        v.faint_bg_color = WIDGET_FILL;
        v.selection.bg_fill = ACCENT; // slider fill
        v.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT);
        v.widgets.noninteractive.fg_stroke.color = TEXT;
        v.widgets.noninteractive.bg_stroke.color = CARD_STROKE;
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.weak_bg_fill = WIDGET_FILL;
            w.bg_fill = WIDGET_FILL;
            w.rounding = egui::Rounding::same(8.0);
            w.fg_stroke.color = TEXT;
        }
        v.widgets.hovered.weak_bg_fill = WIDGET_HOVER;
        v.widgets.hovered.bg_fill = WIDGET_HOVER;
        // Pressed widgets pick up an accent tint; everything is pill-round.
        v.widgets.active.weak_bg_fill = egui::Color32::from_rgba_unmultiplied(0xff, 0xb7, 0x4d, 42);
        v.widgets.active.bg_fill = egui::Color32::from_rgba_unmultiplied(0xff, 0xb7, 0x4d, 42);
        v.widgets.inactive.rounding = egui::Rounding::same(8.0);

        let s = &mut style.spacing;
        s.item_spacing = egui::vec2(10.0, 10.0);
        s.button_padding = egui::vec2(10.0, 5.0);
        s.slider_rail_height = 10.0;
        s.interact_size.y = 28.0;
        s.menu_margin = egui::Margin::same(6.0);
    });
    // Debug overlays are a dev-build concern; the egui method itself is
    // cfg(debug_assertions)-gated, so mirror that here.
    #[cfg(debug_assertions)]
    ctx.set_debug_on_hover(false);
}

/// The card panel used for the whole content area.
fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(CARD)
        .rounding(egui::Rounding::same(12.0))
        .stroke(egui::Stroke::new(1.0_f32, CARD_STROKE))
        .inner_margin(egui::Margin::same(14.0))
        .outer_margin(egui::Margin::same(6.0))
}

/// A small sun: filled circle plus 8 ray segments, drawn by hand.
fn draw_sun(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    color: egui::Color32,
    bright: bool,
) {
    painter.circle_filled(center, radius, color);
    let inner = radius + 2.0;
    let outer = radius + if bright { 7.0 } else { 4.0 };
    let width: f32 = if bright { 2.0 } else { 1.5 };
    let offset = if bright {
        0.0
    } else {
        std::f32::consts::FRAC_PI_8
    };
    for k in 0..8 {
        let angle = offset + k as f32 * std::f32::consts::TAU / 8.0;
        let (sin, cos) = angle.sin_cos();
        let dir = egui::vec2(cos, sin);
        painter.line_segment(
            [center + dir * inner, center + dir * outer],
            egui::Stroke::new(width, color),
        );
    }
}

fn main() -> eframe::Result<()> {
    // Held for the whole run: dropping it would release the guard.
    let _single_instance_mutex = create_single_instance_mutex();
    let start_hidden = parse_start_hidden();

    // Load the config once here: the localized window title and the window
    // height depend on it, and BrightApp::new receives it instead of
    // loading the file a second time.
    let config = Config::load();
    let lang = Lang::from_str(config.language.as_deref().unwrap_or("ru"));

    let mut viewport = egui::ViewportBuilder::default()
        // Tall enough for three settings rows (night mode added a third).
        .with_inner_size(FULL_WINDOW_SIZE)
        .with_title(tr(lang, Str::WindowTitle));
    // Same amber sun for the window icon and the tray icon.
    viewport = viewport.with_icon(std::sync::Arc::new(egui::IconData {
        rgba: icon::sun_icon_rgba(),
        width: icon::ICON_SIZE as u32,
        height: icon::ICON_SIZE as u32,
    }));
    if start_hidden {
        viewport = viewport.with_visible(false);
    }

    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "brightgui",
        options,
        Box::new(|cc| Ok(Box::new(BrightApp::new(cc, config)))),
    )
}

/// `--tray` / `--minimized`: start with the main window hidden after applying
/// the saved brightness.
fn parse_start_hidden() -> bool {
    std::env::args().skip(1).any(|arg| {
        let arg = arg.to_ascii_lowercase();
        arg == "--tray" || arg == "--minimized"
    })
}

/// Single-instance guard: a named mutex held for the whole process lifetime.
/// The caller must keep the returned handle alive (a second GUI instance
/// exits immediately).
fn create_single_instance_mutex() -> Option<windows::Win32::Foundation::HANDLE> {
    let handle = unsafe { CreateMutexW(None, false, w!("brightctl-single-instance-gui")) };
    match handle {
        Ok(handle) => {
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                std::process::exit(0);
            }
            Some(handle)
        }
        // Mutex creation failure is not fatal: run without the guard.
        Err(_) => None,
    }
}

/// Build the tray icon + right-click menu. Failures are logged and degrade to
/// a trayless windowed app instead of crashing.
fn create_tray(lang: Lang) -> Option<TrayUi> {
    match try_create_tray(lang) {
        Ok(tray) => Some(tray),
        Err(e) => {
            eprintln!("brightgui: значок в трее недоступен: {e}");
            None
        }
    }
}

/// Build the tray menu with labels for `lang`. The MenuIds are fixed
/// strings (they route the events), only the visible labels are localized.
fn build_tray_menu(lang: Lang) -> Result<(Menu, CheckMenuItem), String> {
    let menu = Menu::new();
    let open_item = MenuItem::with_id("brightctl-open", tr(lang, Str::TrayOpen), true, None);
    let autostart_item = CheckMenuItem::with_id(
        "brightctl-autostart",
        tr(lang, Str::TrayAutostart),
        true,
        autostart::is_enabled(),
        None,
    );
    let quit_item = MenuItem::with_id("brightctl-quit", tr(lang, Str::TrayQuit), true, None);
    menu.append(&open_item).map_err(|e| format!("меню: {e}"))?;
    menu.append(&autostart_item)
        .map_err(|e| format!("меню: {e}"))?;
    menu.append(&tray_icon::menu::PredefinedMenuItem::separator())
        .map_err(|e| format!("меню: {e}"))?;
    menu.append(&quit_item).map_err(|e| format!("меню: {e}"))?;
    Ok((menu, autostart_item))
}

fn try_create_tray(lang: Lang) -> Result<TrayUi, String> {
    let icon_data = icon::sun_icon_rgba();
    let tray_icon =
        tray_icon::Icon::from_rgba(icon_data, icon::ICON_SIZE as u32, icon::ICON_SIZE as u32)
            .map_err(|e| format!("иконка: {e:?}"))?;

    let (menu, autostart_item) = build_tray_menu(lang)?;

    let tray = TrayIconBuilder::new()
        .with_id("brightctl-tray")
        .with_icon(tray_icon)
        .with_tooltip(tr(lang, Str::WindowTitle))
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .map_err(|e| format!("трей: {e:?}"))?;

    Ok(TrayUi {
        _icon: tray,
        autostart_item,
        open_id: MenuId::new("brightctl-open"),
        autostart_id: MenuId::new("brightctl-autostart"),
        quit_id: MenuId::new("brightctl-quit"),
    })
}

/// Wake the egui event loop whenever a tray event arrives, even while the
/// main window is hidden, and FORWARD every event into the UI-side queues:
/// the global tray-icon receivers are single-consumer, so draining them here
/// would starve `poll_tray_events` on the UI thread. While the window is
/// hidden, request_repaint alone is not enough to get update() to run — the
/// WM_PAINT wake below is (see wake_hidden_main_window).
fn listen_for_tray_events(
    ctx: &egui::Context,
    menu_tx: std::sync::mpsc::Sender<MenuEvent>,
    tray_tx: std::sync::mpsc::Sender<TrayIconEvent>,
) {
    let menu_ctx = ctx.clone();
    std::thread::spawn(move || {
        let receiver = MenuEvent::receiver();
        while let Ok(event) = receiver.recv() {
            let _ = menu_tx.send(event);
            // Hidden windows are woken by the WM_PAINT post below; a
            // request_redraw here would spin the hidden loop (see
            // WorkerShared::push).
            if main_window_visible() {
                menu_ctx.request_repaint();
            }
            wake_hidden_main_window();
        }
    });
    let tray_ctx = ctx.clone();
    std::thread::spawn(move || {
        let receiver = TrayIconEvent::receiver();
        while let Ok(event) = receiver.recv() {
            let _ = tray_tx.send(event);
            // Same as the menu thread above: no request_redraw while hidden.
            if main_window_visible() {
                tray_ctx.request_repaint();
            }
            wake_hidden_main_window();
        }
    });
}

/// Popup visual: dark rounded card matching the main window.
fn popup_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(CARD)
        .rounding(egui::Rounding::same(10.0))
        .stroke(egui::Stroke::new(1.0_f32, CARD_STROKE))
        .inner_margin(egui::Margin::same(10.0))
}

/// Place the popup just above the tray icon (or below when there is no room
/// above), clamped into the work area of the monitor the tray lives on.
fn clamp_popup_position(
    _position: tray_icon::dpi::PhysicalPosition<f64>,
    rect: tray_icon::Rect,
    ctx: &egui::Context,
) -> egui::Pos2 {
    let scale = f64::from(ctx.pixels_per_point().max(0.5));
    let width = f64::from(POPUP_WIDTH) * scale;
    let height = f64::from(POPUP_HEIGHT) * scale;

    // Icon geometry in physical pixels.
    let icon_center_x = rect.position.x + f64::from(rect.size.width) / 2.0;
    let icon_top = rect.position.y;
    let icon_bottom = rect.position.y + f64::from(rect.size.height);

    let (left, top, right, bottom) = monitor_work_area(POINT {
        x: icon_center_x as i32,
        y: icon_bottom as i32,
    })
    .unwrap_or((
        0.0,
        0.0,
        f64::from(screen_width_px()),
        f64::from(screen_height_px()),
    ));

    let mut x = icon_center_x - width / 2.0;
    if x < left + 4.0 {
        x = left + 4.0;
    }
    if x + width > right - 4.0 {
        x = right - 4.0 - width;
    }
    let mut y = icon_top - height - 6.0; // above the tray
    if y < top + 4.0 {
        y = icon_bottom + 6.0; // taskbar at the top: drop below the icon
    }
    if y + height > bottom - 4.0 {
        y = bottom - 4.0 - height;
    }
    egui::Pos2::new((x / scale) as f32, (y / scale) as f32)
}

/// Work area (physical px) of the monitor containing `point`.
fn monitor_work_area(point: POINT) -> Option<(f64, f64, f64, f64)> {
    unsafe {
        let hmonitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        if hmonitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: RECT::default(),
            rcWork: RECT::default(),
            dwFlags: 0,
        };
        if GetMonitorInfoW(hmonitor, &mut info).as_bool() {
            let rc = &info.rcWork;
            Some((
                f64::from(rc.left),
                f64::from(rc.top),
                f64::from(rc.right),
                f64::from(rc.bottom),
            ))
        } else {
            None
        }
    }
}

/// Primary screen width in physical pixels (work-area fallback).
fn screen_width_px() -> i32 {
    unsafe { GetSystemMetrics(SM_CXSCREEN) }
}

/// Primary screen height in physical pixels (work-area fallback).
fn screen_height_px() -> i32 {
    unsafe { GetSystemMetrics(SM_CYSCREEN) }
}

/// Small toggle styled like a Win11 switch.
fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = egui::vec2(34.0, 18.0);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    let mut changed = false;
    if response.clicked() {
        *on = !*on;
        changed = true;
    }
    let painter = ui.painter();
    let track = if *on { ACCENT_DIM } else { WIDGET_FILL };
    let stroke = if response.hovered() {
        egui::Stroke::new(1.0_f32, ACCENT_DIM)
    } else {
        egui::Stroke::new(1.0_f32, CARD_STROKE)
    };
    painter.rect_filled(rect, 9.0, track);
    painter.rect_stroke(rect, 9.0, stroke);
    let knob_x = if *on {
        rect.right() - 9.0
    } else {
        rect.left() + 9.0
    };
    let knob = if *on { ACCENT } else { TEXT_DIM };
    painter.circle_filled(egui::pos2(knob_x, rect.center().y), 6.5, knob);
    if changed {
        response.mark_changed();
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_indices_all_and_single() {
        assert_eq!(target_indices(Selection::All, 3), vec![0, 1, 2]);
        assert_eq!(target_indices(Selection::Single(1), 3), vec![1]);
        assert!(target_indices(Selection::All, 0).is_empty());
    }

    #[test]
    fn to_percent_rounds_and_clamps() {
        assert_eq!(to_percent(0.0), 0);
        assert_eq!(to_percent(80.4), 80);
        assert_eq!(to_percent(80.5), 81);
        assert_eq!(to_percent(100.0), 100);
        assert_eq!(to_percent(-3.0), 0);
        assert_eq!(to_percent(142.0), 100);
    }

    #[test]
    fn key_delta_mapping() {
        assert_eq!(key_delta(egui::Key::ArrowLeft), Some(-1));
        assert_eq!(key_delta(egui::Key::ArrowRight), Some(1));
        assert_eq!(key_delta(egui::Key::ArrowUp), Some(5));
        assert_eq!(key_delta(egui::Key::ArrowDown), Some(-5));
        assert_eq!(key_delta(egui::Key::Enter), None);
    }

    #[test]
    fn coalesce_keeps_only_the_latest_set() {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(WorkerMsg::Set {
            percent: 10,
            selection: Selection::All,
        })
        .unwrap();
        tx.send(WorkerMsg::Set {
            percent: 20,
            selection: Selection::Single(0),
        })
        .unwrap();
        tx.send(WorkerMsg::Query {
            kind: ReadKind::Background,
            selection: Selection::All,
            gen: 3,
            epoch: 1,
        })
        .unwrap();
        let first = rx.try_recv().expect("first message");
        let batch = coalesce_batch(first, &rx);
        let sets: Vec<u8> = batch
            .iter()
            .filter_map(|m| match m {
                WorkerMsg::Set { percent, .. } => Some(*percent),
                _ => None,
            })
            .collect();
        assert_eq!(sets, vec![20]);
        assert_eq!(
            batch
                .iter()
                .filter(|m| matches!(m, WorkerMsg::Set { .. }))
                .count(),
            1
        );
        assert!(batch.iter().any(|m| matches!(
            m,
            WorkerMsg::Query {
                gen: 3,
                epoch: 1,
                ..
            }
        )));
    }

    #[test]
    fn coalesce_keeps_only_the_latest_night() {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(WorkerMsg::Set {
            percent: 10,
            selection: Selection::All,
        })
        .unwrap();
        tx.send(WorkerMsg::Night {
            enabled: false,
            strength: 20,
        })
        .unwrap();
        tx.send(WorkerMsg::Night {
            enabled: true,
            strength: 80,
        })
        .unwrap();
        tx.send(WorkerMsg::Night {
            enabled: true,
            strength: 100,
        })
        .unwrap();
        let first = rx.try_recv().expect("first message");
        let batch = coalesce_batch(first, &rx);
        let nights: Vec<(bool, u8)> = batch
            .iter()
            .filter_map(|m| match m {
                WorkerMsg::Night { enabled, strength } => Some((*enabled, *strength)),
                _ => None,
            })
            .collect();
        assert_eq!(nights, vec![(true, 100)]);
        // The Set and the non-coalescable message still survive.
        assert_eq!(
            batch
                .iter()
                .filter(|m| matches!(m, WorkerMsg::Set { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn warm_ramp_strength_zero_is_identity() {
        let ramp = warm_ramp(0);
        for channel in 0..3usize {
            for i in 0..256usize {
                assert_eq!(ramp[channel * 256 + i], (i * 257) as u16);
            }
        }
    }

    #[test]
    fn warm_ramp_is_strictly_increasing_per_channel() {
        for strength in [0u8, 50, 100] {
            let ramp = warm_ramp(strength);
            for channel in 0..3usize {
                for i in 1..256usize {
                    assert!(
                        ramp[channel * 256 + i] > ramp[channel * 256 + i - 1],
                        "strength {strength}, channel {channel}, index {i} not increasing"
                    );
                }
            }
        }
    }

    #[test]
    fn warm_ramp_channel_order_is_blue_green_red_mid() {
        // Layout: 256 red, then green, then blue; red is untouched, green
        // and blue are scaled down, so mid-ramp blue < green < red.
        let ramp = warm_ramp(50);
        let i = 128usize;
        assert!(ramp[2 * 256 + i] < ramp[1 * 256 + i]);
        assert!(ramp[1 * 256 + i] < ramp[0 * 256 + i]);
    }

    #[test]
    fn tr_covers_every_key_for_both_languages() {
        for key in Str::ALL {
            assert!(!Lang::Ru.tr(key).is_empty(), "missing RU: {key:?}");
            assert!(!Lang::En.tr(key).is_empty(), "missing EN: {key:?}");
        }
    }
}
