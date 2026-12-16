//! The native Windows tray app: tray icon, typed Ask, Status, Retry, Stop and
//! Quit, plus the first-run explanation and its offline Demo.
//!
//! This module is the only place that creates windows. The session runs on a
//! worker thread (`agent`), so stopping and quitting stay responsive while a
//! model or capture call is in flight.

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::OnceLock;

use freefall_client_core::backend::Backends;
use freefall_client_core::fakes;
use freefall_client_core::safety::UserEvent;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, DEFAULT_GUI_FONT, GetStockObject, GetSysColorBrush,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CREATESTRUCTW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowW, GWLP_USERDATA, GetCursorPos, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowTextW, HICON, HMENU, IDC_ARROW, IDI_APPLICATION,
    IsDialogMessageW, KillTimer, LoadCursorW, LoadIconW, MB_ICONERROR, MB_OK, MENU_ITEM_FLAGS,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOWNORMAL, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP, WM_NCCREATE, WM_NCDESTROY,
    WM_RBUTTONUP, WM_SETFONT, WM_TIMER, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME,
    WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::PCWSTR;

use crate::agent::{Phase, Status, Worker};
use crate::tray::{
    self, ASK_TITLE, DEMO_REQUEST, FIRST_RUN_TEXT, FIRST_RUN_TITLE, STATUS_TITLE, Settings, TRAY_TITLE,
};

const CLASS_NAME: &str = "FreefallWindow";
const TRAY_ICON_ID: u32 = 1;
const TIMER_ID: usize = 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_SHOW: u32 = WM_APP + 3;

// Menu and dialog control ids. The E2E test posts WM_COMMAND with these ids to
// the hidden tray window, after proving the Start menu shortcut launches it.
const CMD_ASK: u32 = 1001;
const CMD_STATUS: u32 = 1002;
const CMD_RETRY: u32 = 1003;
const CMD_STOP: u32 = 1004;
const CMD_QUIT: u32 = 1005;

const IDOK: u32 = 1;
const IDCANCEL: u32 = 2;
const ONBOARD_DEMO: u32 = 101;
const ONBOARD_QUIT: u32 = 103;

const ASK_INPUT: u32 = 201;
const ASK_OUTPUT: u32 = 202;
const STATUS_OUTPUT: u32 = 301;

// Standard control styles not all exposed as typed constants by windows-rs.
const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_AUTOVSCROLL: u32 = 0x0040;
const ES_MULTILINE: u32 = 0x0004;
const ES_READONLY: u32 = 0x0800;
const BS_PUSHBUTTON: u32 = 0;
const BS_DEFPUSHBUTTON: u32 = 1;
// Shell notification messages sent as the callback's lParam low word.
const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;

static CLASS: OnceLock<Vec<u16>> = OnceLock::new();

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn class_name() -> PCWSTR {
    PCWSTR(CLASS.get_or_init(|| wide(CLASS_NAME)).as_ptr())
}

fn pcwstr(text: &[u16]) -> PCWSTR {
    PCWSTR(text.as_ptr())
}

fn shell() -> Result<HINSTANCE, String> {
    let module = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    Ok(HINSTANCE(module.0))
}

/// Start the tray app. The process stays in the notification area; closing
/// Ask or Status hides only that window. Quit stops our brain child and exits.
pub fn run() -> i32 {
    // One instance per signed-in user. A second launch shows the first
    // instance's Ask window (or its first-run window) instead of starting a
    // second brain.
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let clean_user: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let mutex_name = format!(
        "Local\\FreefallTray-{}",
        if clean_user.is_empty() { "user" } else { &clean_user },
    );
    let mutex_w = wide(&mutex_name);
    let mutex = match unsafe { CreateMutexW(None, true, pcwstr(&mutex_w)) } {
        Ok(h) => h,
        Err(e) => {
            fatal("Freefall could not start", &format!("The per-user instance lock failed: {e}"));
            return 1;
        }
    };
    // GetLastError must be read before any other Win32 call.
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already {
        let class_w = wide(CLASS_NAME);
        let title_w = wide(TRAY_TITLE);
        let mut existing = HWND(null_mut());
        for _ in 0..20 {
            if let Ok(h) = unsafe { FindWindowW(pcwstr(&class_w), pcwstr(&title_w)) } {
                existing = h;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if existing.0 != null_mut() {
            let _ = unsafe { PostMessageW(Some(existing), WM_SHOW, WPARAM(0), LPARAM(0)) };
        }
        let _ = unsafe { CloseHandle(mutex) };
        return 0;
    }

    if let Err(e) = super::init() {
        let _ = unsafe { CloseHandle(mutex) };
        fatal("Freefall could not start", &e);
        return 1;
    }
    if let Err(e) = register_class() {
        let _ = unsafe { CloseHandle(mutex) };
        fatal("Freefall could not start", &e);
        return 1;
    }
    let result = run_app();
    let _ = unsafe { CloseHandle(mutex) };
    result
}

fn run_app() -> i32 {
    let paths = super::brain::paths();
    let settings = tray::load_settings(&paths.settings);
    let initial = Status::initial(settings);
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("freefall-tray.exe"));
    let worker = Worker::start(
        initial,
        exe,
        paths.log.clone(),
        backends,
        launch,
        Some(monitor),
    );
    let app = Rc::new(RefCell::new(TrayApp::new(worker, settings, paths.settings.clone())));
    let tray = match app.borrow_mut().create_tray(&app) {
        Ok(h) => h,
        Err(e) => {
            fatal("Freefall could not start", &e);
            return 1;
        }
    };
    let added = app.borrow_mut().add_tray_icon();
    if let Err(e) = added {
        let _ = unsafe { DestroyWindow(tray) };
        fatal("Freefall could not start", &e);
        return 1;
    }
    let started = {
        let mut a = app.borrow_mut();
        let s = a.settings;
        if s.onboarded {
            a.worker.start_session(s.demo, None);
            None
        } else {
            a.show_onboarding(&app).err()
        }
    };
    if let Some(e) = started {
        quit_app(&app);
        fatal("Freefall could not start", &e);
        return 1;
    }
    unsafe {
        let _ = SetTimer(Some(tray), TIMER_ID, 100, None);
    }

    let mut msg = MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 == 0 || r.0 == -1 {
            break;
        }
        let dialogs = {
            let a = app.borrow();
            [a.onboarding, a.ask, a.status_window].into_iter().flatten().collect::<Vec<_>>()
        };
        let mut handled = false;
        for dialog in dialogs {
            if unsafe { IsDialogMessageW(dialog, &msg) }.as_bool() {
                handled = true;
                break;
            }
        }
        if !handled {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    // The windows normally shut down through Quit; this also covers WM_QUIT.
    app.borrow_mut().worker.quit();
    let _ = unsafe { KillTimer(Some(tray), TIMER_ID) };
    0
}

fn register_class() -> Result<(), String> {
    let hinstance = shell()?;
    let class = class_name();
    let icon = match unsafe { LoadIconW(None, IDI_APPLICATION) } {
        Ok(i) => i,
        Err(_) => HICON(null_mut()),
    };
    let cursor = match unsafe { LoadCursorW(None, IDC_ARROW) } {
        Ok(c) => c,
        Err(_) => windows::Win32::UI::WindowsAndMessaging::HCURSOR(null_mut()),
    };
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: Default::default(),
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: icon,
        hCursor: cursor,
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
        lpszMenuName: PCWSTR(std::ptr::null()),
        lpszClassName: class,
        hIconSm: icon,
    };
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        return Err("the Freefall window class could not be registered".into());
    }
    Ok(())
}

fn backends(demo: bool) -> Result<Backends, String> {
    if demo {
        Ok(fakes::backends(None).0)
    } else {
        super::init()?;
        super::backends(None)
    }
}

fn launch(cmd: &tray::BrainCommand) -> Result<std::process::Child, String> {
    super::brain::spawn(cmd)
}

fn monitor() -> Result<Box<dyn FnMut() -> Vec<UserEvent>>, String> {
    let m = super::monitor::Monitor::start()?;
    Ok(Box::new(move || m.drain()))
}

fn fatal(title: &str, text: &str) {
    let t = wide(title);
    let x = wide(text);
    unsafe {
        let _ = MessageBoxW(
            None,
            pcwstr(&x),
            pcwstr(&t),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn center_rect(width: i32, height: i32) -> (i32, i32) {
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    ((sw - width) / 2, (sh - height) / 2)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tray,
    Onboarding,
    Ask,
    Status,
}

struct WindowState {
    kind: Kind,
    app: Rc<RefCell<TrayApp>>,
}

fn state(hwnd: HWND) -> Option<&'static WindowState> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WindowState;
    if p.is_null() { None } else { Some(unsafe { &*p }) }
}

struct TrayApp {
    worker: Worker,
    status: Status,
    settings: Settings,
    settings_path: PathBuf,
    hinstance: HINSTANCE,
    icon: HICON,
    tray: Option<HWND>,
    onboarding: Option<HWND>,
    ask: Option<HWND>,
    status_window: Option<HWND>,
    ask_input: Option<HWND>,
    ask_output: Option<HWND>,
    status_output: Option<HWND>,
    icon_added: bool,
    quitting: bool,
}

impl TrayApp {
    fn new(worker: Worker, settings: Settings, settings_path: PathBuf) -> Self {
        let hinstance = match shell() {
            Ok(h) => h,
            Err(_) => HINSTANCE(null_mut()),
        };
        let icon = match unsafe { LoadIconW(None, IDI_APPLICATION) } {
            Ok(i) => i,
            Err(_) => HICON(null_mut()),
        };
        TrayApp {
            worker,
            status: Status::initial(settings),
            settings,
            settings_path,
            hinstance,
            icon,
            tray: None,
            onboarding: None,
            ask: None,
            status_window: None,
            ask_input: None,
            ask_output: None,
            status_output: None,
            icon_added: false,
            quitting: false,
        }
    }

    fn create_tray(&mut self, app: &Rc<RefCell<TrayApp>>) -> Result<HWND, String> {
        let hwnd = create_window_for(
            Kind::Tray,
            TRAY_TITLE,
            0,
            0,
            0,
            0,
            self.hinstance,
            app.clone(),
        )?;
        self.tray = Some(hwnd);
        Ok(hwnd)
    }

    fn add_tray_icon(&mut self) -> Result<(), String> {
        let Some(tray) = self.tray else {
            return Err("the tray window was not created".into());
        };
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = tray;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = self.icon;
        copy_tip(&mut nid.szTip, &self.status.tray_tip());
        if !unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool() {
            return Err("the notification-area icon could not be added".into());
        }
        self.icon_added = true;
        Ok(())
    }

    fn update_tip(&mut self) {
        let Some(tray) = self.tray else { return };
        if !self.icon_added {
            return;
        }
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = tray;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_TIP;
        copy_tip(&mut nid.szTip, &self.status.tray_tip());
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
            // Explorer may have restarted: put the icon back.
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = self.icon;
            let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
        }
    }

    fn remove_tray_icon(&mut self) {
        let Some(tray) = self.tray.take() else { return };
        if self.icon_added {
            let mut nid = NOTIFYICONDATAW::default();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = tray;
            nid.uID = TRAY_ICON_ID;
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
            self.icon_added = false;
        }
    }

    fn poll(&mut self) {
        let mut latest = None;
        while let Ok(s) = self.worker.statuses().try_recv() {
            latest = Some(s);
        }
        if let Some(s) = latest
            && s != self.status
        {
            self.status = s;
            self.update_tip();
            self.refresh_windows();
        }
    }

    fn refresh_windows(&self) {
        let text = self.status.summary();
        if let Some(h) = self.ask_output {
            set_text(h, &text);
        }
        if let Some(h) = self.status_output {
            set_text(h, &text);
        }
    }

    fn show_onboarding(&mut self, app: &Rc<RefCell<TrayApp>>) -> Result<(), String> {
        if let Some(h) = self.onboarding {
            unsafe {
                let _ = ShowWindow(h, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(h);
            }
            return Ok(());
        }
        let (w, h) = (720, 600);
        let (x, y) = center_rect(w, h);
        let hwnd = create_window_for(
            Kind::Onboarding,
            FIRST_RUN_TITLE,
            w,
            h,
            x,
            y,
            self.hinstance,
            app.clone(),
        )?;
        let _ = create_control(
            hwnd,
            "EDIT",
            FIRST_RUN_TEXT,
            edit_multiline_style(),
            0,
            20,
            20,
            680,
            470,
            self.hinstance,
        )?;
        let _demo = create_control(
            hwnd,
            "BUTTON",
            "Try Demo",
            button_style(false),
            ONBOARD_DEMO,
            20,
            512,
            120,
            32,
            self.hinstance,
        )?;
        let _cont = create_control(
            hwnd,
            "BUTTON",
            "Continue",
            button_style(true),
            IDOK,
            152,
            512,
            120,
            32,
            self.hinstance,
        )?;
        let _quit = create_control(
            hwnd,
            "BUTTON",
            "Quit",
            button_style(false),
            ONBOARD_QUIT,
            284,
            512,
            120,
            32,
            self.hinstance,
        )?;
        self.onboarding = Some(hwnd);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(())
    }

    fn show_ask(&mut self, app: &Rc<RefCell<TrayApp>>) -> Result<(), String> {
        if let Some(h) = self.onboarding {
            unsafe {
                let _ = ShowWindow(h, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(h);
            }
            return Ok(());
        }
        if let Some(h) = self.ask {
            self.refresh_windows();
            unsafe {
                let _ = ShowWindow(h, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(h);
                if let Some(input) = self.ask_input {
                    let _ = SetFocus(Some(input));
                }
            }
            return Ok(());
        }
        let (w, h) = (640, 500);
        let (x, y) = center_rect(w, h);
        let hwnd = create_window_for(
            Kind::Ask,
            ASK_TITLE,
            w,
            h,
            x,
            y,
            self.hinstance,
            app.clone(),
        )?;
        let _label = create_control(
            hwnd,
            "STATIC",
            "Request",
            static_style(),
            0,
            16,
            16,
            200,
            20,
            self.hinstance,
        )?;
        let input = create_control(
            hwnd,
            "EDIT",
            "",
            input_style(),
            ASK_INPUT,
            16,
            40,
            608,
            26,
            self.hinstance,
        )?;
        let _ask = create_control(
            hwnd,
            "BUTTON",
            "Ask",
            button_style(true),
            IDOK,
            16,
            78,
            90,
            30,
            self.hinstance,
        )?;
        let _close = create_control(
            hwnd,
            "BUTTON",
            "Close",
            button_style(false),
            IDCANCEL,
            114,
            78,
            90,
            30,
            self.hinstance,
        )?;
        let _label = create_control(
            hwnd,
            "STATIC",
            "Status and answer",
            static_style(),
            0,
            16,
            122,
            200,
            20,
            self.hinstance,
        )?;
        let output = create_control(
            hwnd,
            "EDIT",
            "",
            edit_multiline_style(),
            ASK_OUTPUT,
            16,
            146,
            608,
            338,
            self.hinstance,
        )?;
        self.ask = Some(hwnd);
        self.ask_input = Some(input);
        self.ask_output = Some(output);
        set_text(output, &self.status.summary());
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(input));
        }
        Ok(())
    }

    fn show_status(&mut self, app: &Rc<RefCell<TrayApp>>) -> Result<(), String> {
        let text = self.status.summary();
        if let Some(h) = self.status_window {
            if let Some(out) = self.status_output {
                set_text(out, &text);
            }
            unsafe {
                let _ = ShowWindow(h, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(h);
            }
            return Ok(());
        }
        let (w, h) = (640, 520);
        let (x, y) = center_rect(w, h);
        let hwnd = create_window_for(
            Kind::Status,
            STATUS_TITLE,
            w,
            h,
            x,
            y,
            self.hinstance,
            app.clone(),
        )?;
        let output = create_control(
            hwnd,
            "EDIT",
            &text,
            edit_multiline_style(),
            STATUS_OUTPUT,
            16,
            16,
            608,
            440,
            self.hinstance,
        )?;
        let _close = create_control(
            hwnd,
            "BUTTON",
            "Close",
            button_style(true),
            IDCANCEL,
            16,
            468,
            90,
            30,
            self.hinstance,
        )?;
        self.status_window = Some(hwnd);
        self.status_output = Some(output);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(())
    }

    fn save_settings(&mut self, onboarded: bool, demo: bool) -> Result<(), String> {
        let s = Settings { onboarded, demo };
        tray::save_settings(&self.settings_path, s)?;
        self.settings = s;
        Ok(())
    }

    fn window_destroyed(&mut self, kind: Kind, hwnd: HWND) {
        match kind {
            Kind::Onboarding => {
                if self.onboarding == Some(hwnd) {
                    self.onboarding = None;
                }
            }
            Kind::Ask => {
                if self.ask == Some(hwnd) {
                    self.ask = None;
                    self.ask_input = None;
                    self.ask_output = None;
                }
            }
            Kind::Status => {
                if self.status_window == Some(hwnd) {
                    self.status_window = None;
                    self.status_output = None;
                }
            }
            Kind::Tray => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_window_for(
    kind: Kind,
    title: &str,
    width: i32,
    height: i32,
    x: i32,
    y: i32,
    hinstance: HINSTANCE,
    app: Rc<RefCell<TrayApp>>,
) -> Result<HWND, String> {
    let state = Box::new(WindowState { kind, app });
    let ptr = Box::into_raw(state);
    let title_w = wide(title);
    let style = if kind == Kind::Tray {
        WS_OVERLAPPED
    } else {
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU
    };
    let exstyle = if kind == Kind::Tray {
        WINDOW_EX_STYLE(0)
    } else {
        WS_EX_DLGMODALFRAME
    };
    let hwnd = unsafe {
        CreateWindowExW(
            exstyle,
            class_name(),
            pcwstr(&title_w),
            style,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(hinstance),
            Some(ptr as *const c_void),
        )
    };
    match hwnd {
        Ok(h) => Ok(h),
        Err(e) => Err(format!("cannot create the {title} window: {e}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn create_control(
    parent: HWND,
    class: &str,
    text: &str,
    style: u32,
    id: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    hinstance: HINSTANCE,
) -> Result<HWND, String> {
    let class_w = wide(class);
    let text_w = wide(text);
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            pcwstr(&class_w),
            pcwstr(&text_w),
            WINDOW_STYLE(style),
            x,
            y,
            w,
            h,
            Some(parent),
            Some(HMENU(id as isize as *mut c_void)),
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| format!("cannot create the {class} control: {e}"))?;
    let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
    unsafe {
        SendMessageW(
            hwnd,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
    Ok(hwnd)
}

fn static_style() -> u32 {
    WS_CHILD.0 | WS_VISIBLE.0
}

fn input_style() -> u32 {
    WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL
}

fn edit_multiline_style() -> u32 {
    WS_CHILD.0
        | WS_VISIBLE.0
        | WS_BORDER.0
        | WS_VSCROLL.0
        | WS_TABSTOP.0
        | ES_MULTILINE
        | ES_READONLY
        | ES_AUTOVSCROLL
}

fn button_style(default: bool) -> u32 {
    WS_CHILD.0
        | WS_VISIBLE.0
        | WS_TABSTOP.0
        | if default {
            BS_DEFPUSHBUTTON
        } else {
            BS_PUSHBUTTON
        }
}

fn set_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    let _ = unsafe { SetWindowTextW(hwnd, pcwstr(&w)) };
}

fn get_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 2048];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn copy_tip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (i, c) in text.encode_utf16().take(dst.len() - 1).enumerate() {
        dst[i] = c;
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let p = cs.lpCreateParams as *mut WindowState;
            if !p.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, p as isize);
            }
            // DefWindowProcW also stores the title: returning TRUE on its own
            // leaves every window without one (Windows 10 22H2).
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_NCDESTROY {
            let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
            if !p.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(p));
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }
    let Some(st) = state(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let app = st.app.clone();
    let kind = st.kind;

    match kind {
        Kind::Tray => {
            if msg == WM_TIMER {
                if let Ok(mut a) = app.try_borrow_mut() {
                    a.poll();
                }
                return LRESULT(0);
            }
            if msg == WM_SHOW {
                if let Ok(mut a) = app.try_borrow_mut() {
                    if let Some(h) = a.onboarding {
                        unsafe {
                            let _ = ShowWindow(h, SW_SHOWNORMAL);
                            let _ = SetForegroundWindow(h);
                        }
                    } else {
                        let _ = a.show_ask(&app);
                    }
                }
                return LRESULT(0);
            }
            if msg == WM_TRAY {
                let mouse = (lparam.0 as u32) & 0xFFFF;
                if mouse == WM_LBUTTONUP || mouse == NIN_SELECT || mouse == NIN_KEYSELECT {
                    if let Ok(mut a) = app.try_borrow_mut() {
                        if let Some(h) = a.onboarding {
                            unsafe {
                                let _ = ShowWindow(h, SW_SHOWNORMAL);
                                let _ = SetForegroundWindow(h);
                            }
                        } else {
                            let _ = a.show_ask(&app);
                        }
                    }
                } else if mouse == WM_RBUTTONUP || mouse == WM_CONTEXTMENU {
                    show_menu(&app, hwnd);
                }
                return LRESULT(0);
            }
            if msg == WM_COMMAND {
                let id = (wparam.0 & 0xFFFF) as u32;
                if id == CMD_QUIT {
                    quit_app(&app);
                } else if let Ok(mut a) = app.try_borrow_mut() {
                    a.poll();
                    match id {
                        CMD_ASK => {
                            let _ = a.show_ask(&app);
                        }
                        CMD_STATUS => {
                            let _ = a.show_status(&app);
                        }
                        CMD_RETRY => a.worker.retry(),
                        CMD_STOP => a.worker.stop_task(),
                        _ => {}
                    }
                }
                return LRESULT(0);
            }
            if msg == WM_CLOSE {
                quit_app(&app);
                return LRESULT(0);
            }
            if msg == WM_DESTROY {
                if let Ok(mut a) = app.try_borrow_mut() {
                    a.remove_tray_icon();
                }
                // remove_tray_icon takes the HWND, so keep the physical
                // window handle for NIM_DELETE here too.
                let mut nid = NOTIFYICONDATAW::default();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = TRAY_ICON_ID;
                let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
        }
        Kind::Onboarding => {
            if msg == WM_COMMAND {
                let id = (wparam.0 & 0xFFFF) as u32;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if code == 0 {
                    match id {
                        IDOK => {
                            choose_onboarding(&app, false);
                        }
                        ONBOARD_DEMO => {
                            choose_onboarding(&app, true);
                        }
                        ONBOARD_QUIT | IDCANCEL => {
                            quit_app(&app);
                        }
                        _ => {}
                    }
                }
                return LRESULT(0);
            }
            if msg == WM_CLOSE {
                quit_app(&app);
                return LRESULT(0);
            }
            if msg == WM_DESTROY {
                if let Ok(mut a) = app.try_borrow_mut() {
                    a.window_destroyed(kind, hwnd);
                }
                return LRESULT(0);
            }
        }
        Kind::Ask => {
            if msg == WM_COMMAND {
                let id = (wparam.0 & 0xFFFF) as u32;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if code == 0 {
                    match id {
                        IDOK => {
                            submit_ask(&app);
                        }
                        IDCANCEL => {
                            let _ = unsafe { DestroyWindow(hwnd) };
                        }
                        _ => {}
                    }
                }
                return LRESULT(0);
            }
            if msg == WM_CLOSE {
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            if msg == WM_DESTROY {
                if let Ok(mut a) = app.try_borrow_mut() {
                    a.window_destroyed(kind, hwnd);
                }
                return LRESULT(0);
            }
        }
        Kind::Status => {
            if msg == WM_COMMAND {
                let id = (wparam.0 & 0xFFFF) as u32;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if code == 0 && (id == IDCANCEL || id == IDOK) {
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
                return LRESULT(0);
            }
            if msg == WM_CLOSE {
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            if msg == WM_DESTROY {
                if let Ok(mut a) = app.try_borrow_mut() {
                    a.window_destroyed(kind, hwnd);
                }
                return LRESULT(0);
            }
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn choose_onboarding(app: &Rc<RefCell<TrayApp>>, demo: bool) {
    let windows = {
        let mut a = match app.try_borrow_mut() {
            Ok(a) => a,
            Err(_) => return,
        };
        if let Err(e) = a.save_settings(true, demo) {
            let title = wide("Freefall setup");
            let text = wide(&format!("Settings could not be saved: {e}"));
            unsafe {
                let _ = MessageBoxW(None, pcwstr(&text), pcwstr(&title), MB_OK | MB_ICONERROR);
            }
            return;
        }
        let onboarding = a.onboarding.take();
        a.status.phase = Phase::Starting;
        a.status.demo = demo;
        a.status.line = if demo { "Starting Demo".into() } else { "Starting".into() };
        a.update_tip();
        if demo {
            a.worker.start_session(true, Some(DEMO_REQUEST.to_string()));
        } else {
            a.worker.start_session(false, None);
        }
        onboarding
    };
    if let Some(h) = windows {
        let _ = unsafe { ShowWindow(h, SW_HIDE) };
        let _ = unsafe { DestroyWindow(h) };
    }
}

fn submit_ask(app: &Rc<RefCell<TrayApp>>) {
    let (hwnd, text) = {
        let a = match app.try_borrow() {
            Ok(a) => a,
            Err(_) => return,
        };
        let Some(input) = a.ask_input else { return };
        (input, get_text(input))
    };
    if text.trim().is_empty() {
        return;
    }
    {
        let mut a = match app.try_borrow_mut() {
            Ok(a) => a,
            Err(_) => return,
        };
        if a.status.phase == Phase::Running {
            a.status.line = "A task is running. Press Stop first.".into();
            a.refresh_windows();
            return;
        }
        a.worker.ask(&text);
        a.status.error = None;
        a.status.answer.clear();
        a.status.task = text.trim().to_string();
        a.status.last_request = Some(text.trim().to_string());
        a.status.phase = Phase::Starting;
        a.status.line = "Sending request".into();
        a.update_tip();
        a.refresh_windows();
    }
    set_text(hwnd, "");
    // Put focus back in the request field for a follow-up.
    if let Ok(a) = app.try_borrow()
        && let Some(input) = a.ask_input
    {
        let _ = unsafe { SetFocus(Some(input)) };
    }
}

fn show_menu(app: &Rc<RefCell<TrayApp>>, tray: HWND) {
    let menu = match build_menu(app) {
        Ok(m) => m,
        Err(_) => return,
    };
    let mut pt = windows::Win32::Foundation::POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let _ = unsafe { SetForegroundWindow(tray) };
    let flags = TPM_RETURNCMD.0 | TPM_RIGHTBUTTON.0;
    let cmd = unsafe { TrackPopupMenuEx(menu, flags, pt.x, pt.y, tray, None) };
    let _ = unsafe { DestroyMenu(menu) };
    let _ = unsafe { PostMessageW(Some(tray), 0, WPARAM(0), LPARAM(0)) };
    let id = cmd.0 as u32;
    if id == 0 {
        return;
    }
    if id == CMD_QUIT {
        quit_app(app);
        return;
    }
    if let Ok(mut a) = app.try_borrow_mut() {
        a.poll();
        match id {
            CMD_ASK => {
                let _ = a.show_ask(app);
            }
            CMD_STATUS => {
                let _ = a.show_status(app);
            }
            CMD_RETRY => a.worker.retry(),
            CMD_STOP => a.worker.stop_task(),
            _ => {}
        }
    }
}

fn build_menu(app: &Rc<RefCell<TrayApp>>) -> Result<HMENU, String> {
    let a = app.borrow();
    let s = &a.status;
    let menu = unsafe { CreatePopupMenu() }.map_err(|e| format!("cannot create the tray menu: {e}"))?;
    let result = fill_menu(menu, s);
    if let Err(e) = result {
        let _ = unsafe { DestroyMenu(menu) };
        return Err(e);
    }
    Ok(menu)
}

fn fill_menu(menu: HMENU, s: &Status) -> Result<(), String> {
    append_menu(menu, MF_STRING | MF_GRAYED, 0, &s.menu_status())?;
    append_menu(
        menu,
        if s.can_ask() { MF_STRING } else { MF_STRING | MF_GRAYED },
        CMD_ASK,
        "Ask…",
    )?;
    append_menu(menu, MF_STRING, CMD_STATUS, "Status…")?;
    append_menu(menu, MF_SEPARATOR, 0, "")?;
    append_menu(
        menu,
        if s.can_retry() { MF_STRING } else { MF_STRING | MF_GRAYED },
        CMD_RETRY,
        "Retry",
    )?;
    append_menu(
        menu,
        if s.can_stop() { MF_STRING } else { MF_STRING | MF_GRAYED },
        CMD_STOP,
        "Stop",
    )?;
    append_menu(menu, MF_SEPARATOR, 0, "")?;
    append_menu(menu, MF_STRING, CMD_QUIT, "Quit Freefall")?;
    Ok(())
}

fn append_menu(menu: HMENU, flags: MENU_ITEM_FLAGS, id: u32, text: &str) -> Result<(), String> {
    let w = wide(text);
    unsafe { AppendMenuW(menu, flags, id as usize, pcwstr(&w)) }
        .map_err(|e| format!("cannot add {text} to the tray menu: {e}"))
}

fn quit_app(app: &Rc<RefCell<TrayApp>>) {
    let (windows, tray_hwnd) = {
        let mut a = match app.try_borrow_mut() {
            Ok(a) => a,
            Err(_) => return,
        };
        if a.quitting {
            return;
        }
        a.quitting = true;
        a.worker.quit();
        let windows = [a.onboarding.take(), a.ask.take(), a.status_window.take()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        let tray = a.tray.take();
        (windows, tray)
    };
    for h in windows {
        let _ = unsafe { DestroyWindow(h) };
    }
    if let Some(tray) = tray_hwnd {
        let _ = unsafe { DestroyWindow(tray) };
    }
    unsafe { PostQuitMessage(0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_control_styles_are_children_without_a_console() {
        assert_ne!(edit_multiline_style() & WS_CHILD.0, 0);
        assert_ne!(edit_multiline_style() & ES_READONLY, 0);
        assert_ne!(input_style() & WS_TABSTOP.0, 0);
        assert_ne!(button_style(true) & BS_DEFPUSHBUTTON, 0);
        assert_eq!(button_style(false) & BS_DEFPUSHBUTTON, 0);
    }
}
