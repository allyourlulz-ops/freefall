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
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, CreateRoundRectRgn, GetSysColorBrush, HDC, HFONT, InvalidateRect,
    ScreenToClient, SetBkColor, SetTextColor, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, SetWindowSubclass, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CREATESTRUCTW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowW, GetClientRect, GetCursorPos, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowTextW, GWLP_USERDATA, HICON, HMENU, IDC_ARROW,
    IDI_APPLICATION, IsChild, IsDialogMessageW, KillTimer, LoadCursorW,
    LoadIconW, MB_ICONERROR, MB_OK, MENU_ITEM_FLAGS, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG,
    MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN,
    SW_HIDE, SW_SHOWNORMAL, SendMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowTextW, ShowWindow, TrackPopupMenuEx, TranslateMessage,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CONTEXTMENU, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST, WM_PAINT,
    WM_RBUTTONUP, WM_SETFONT, WM_TIMER, WNDCLASSEXW, WNDCLASS_STYLES, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_DLGMODALFRAME, WS_EX_TOOLWINDOW, WS_OVERLAPPED, WS_POPUP, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE,
};
use windows::core::PCWSTR;

use super::ui::{self, Look};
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

pub(crate) const IDOK: u32 = 1;
pub(crate) const IDCANCEL: u32 = 2;
pub(crate) const ONBOARD_DEMO: u32 = 101;
pub(crate) const ONBOARD_QUIT: u32 = 103;

const ASK_INPUT: u32 = 201;
const ASK_OUTPUT: u32 = 202;
const STATUS_OUTPUT: u32 = 301;

/// The editable Ask field shows this until it is focused (or replaced).
const ASK_PLACEHOLDER: &str = "Ask Freefall to do something…";
const MY_MOUSELEAVE: u32 = 0x02A3;

// Standard control styles not all exposed as typed constants by windows-rs.
const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_AUTOVSCROLL: u32 = 0x0040;
const ES_MULTILINE: u32 = 0x0004;
const ES_READONLY: u32 = 0x0800;
const BS_OWNERDRAW: u32 = 0x000B;
// Shell notification messages sent as the callback's lParam low word.
const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;

static CLASS: OnceLock<Vec<u16>> = OnceLock::new();

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A multiline EDIT needs CRLF line endings; LF alone joins every line.
fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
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
        if !existing.0.is_null() {
            let _ = unsafe { PostMessageW(Some(existing), WM_SHOW, WPARAM(0), LPARAM(0)) };
        }        let _ = unsafe { CloseHandle(mutex) };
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
    let exe_dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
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
    // The look: Inter from bin\fonts, GDI+ and the theme, once the tray window
    // (the timer's owner) exists.
    ui::start(tray, &exe_dir);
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
            [
                a.onboarding.map(|h| (h, Kind::Onboarding)),
                a.ask.map(|h| (h, Kind::Ask)),
                a.status_window.map(|h| (h, Kind::Status)),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
        };
        // Enter and Esc: ownerdraw buttons cannot be the dialog manager's
        // default/cancel button, so route them to the focused dialog.
        if msg.message == WM_KEYDOWN && (msg.wParam.0 == 0x0D || msg.wParam.0 == 0x1B) {
            let focus = unsafe { GetFocus() };
            if let Some((win, kind)) =
                dialogs.iter().find(|(d, _)| unsafe { IsChild(*d, focus).as_bool() })
            {
                let id = if msg.wParam.0 == 0x0D && *kind != Kind::Status {
                    IDOK
                } else {
                    IDCANCEL
                };
                let _ = unsafe { PostMessageW(Some(*win), WM_COMMAND, WPARAM(id as usize), LPARAM(0)) };
                continue;
            }
        }
        let mut handled = false;
        for (dialog, _) in dialogs {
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
    ui::stop();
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
        style: WNDCLASS_STYLES(0x0002_0000), // CS_DROPSHADOW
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
pub(crate) enum Kind {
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
    /// The Ask input currently shows ASK_PLACEHOLDER, not a request.
    placeholder: bool,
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
            placeholder: false,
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
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: tray,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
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
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: tray,
            uID: TRAY_ICON_ID,
            uFlags: NIF_TIP,
            ..Default::default()
        };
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
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: tray,
                uID: TRAY_ICON_ID,
                ..Default::default()
            };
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
        let text = crlf(&self.status.summary());
        if let Some(h) = self.ask_output {
            set_text(h, &text);
        }
        if let Some(h) = self.status_output {
            set_text(h, &text);
        }
        for h in [self.ask, self.status_window].into_iter().flatten() {
            let _ = unsafe { InvalidateRect(Some(h), None, false) };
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
        let (w, h) = (800, 760);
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
        let l = ui::layout(Kind::Onboarding, w, h);
        let s = l.s;
        let _ = create_control(
            hwnd,
            "EDIT",
            FIRST_RUN_TEXT,
            edit_multiline_style(),
            0,
            l.edit,
            self.hinstance,
            ui::font(400, (13.0 * s) as i32),
        )?;
        let mut default = None;
        let mut buttons: Vec<HWND> = Vec::new();
        for (id, text, rect, look) in &l.buttons {
            let button = create_control(
                hwnd,
                "BUTTON",
                text,
                button_style(*look),
                *id,
                *rect,
                self.hinstance,
                ui::font(600, (14.0 * s) as i32),
            )?;
            unsafe {
                let _ = SetWindowSubclass(button, Some(button_subclass), 1, 0);
            }
            buttons.push(button);
            if *id == IDOK {
                default = Some(button);
            }
        }
        self.onboarding = Some(hwnd);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
            if let Some(b) = default {
                let _ = SetFocus(Some(b));
            }
            // The first tab stop is focused while the window shows; repaint the
            // buttons so none keeps a focus ring it no longer has.
            for b in buttons {
                let _ = InvalidateRect(Some(b), None, false);
            }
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
        let (w, h) = (800, 620);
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
        let l = ui::layout(Kind::Ask, w, h);
        let s = l.s;
        let input = create_control(
            hwnd,
            "EDIT",
            ASK_PLACEHOLDER,
            input_style(),
            ASK_INPUT,
            l.input.unwrap_or_default(),
            self.hinstance,
            ui::font(400, (15.0 * s) as i32),
        )?;
        self.placeholder = true;
        ui::set_placeholder(true);
        let output = create_control(
            hwnd,
            "EDIT",
            "",
            edit_multiline_style(),
            ASK_OUTPUT,
            l.edit,
            self.hinstance,
            ui::font(400, (13.0 * s) as i32),
        )?;
        let mut made: Vec<HWND> = Vec::new();
        for (id, text, rect, look) in &l.buttons {
            let button = create_control(
                hwnd,
                "BUTTON",
                text,
                button_style(*look),
                *id,
                *rect,
                self.hinstance,
                ui::font(600, (14.0 * s) as i32),
            )?;
            unsafe {
                let _ = SetWindowSubclass(button, Some(button_subclass), 1, 0);
            }
            made.push(button);
        }
        self.ask = Some(hwnd);
        self.ask_input = Some(input);
        self.ask_output = Some(output);
        set_text(output, &crlf(&self.status.summary()));
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(input));
            for b in made {
                let _ = InvalidateRect(Some(b), None, false);
            }
        }
        Ok(())
    }

    fn show_status(&mut self, app: &Rc<RefCell<TrayApp>>) -> Result<(), String> {
        let text = self.status.summary();
        if let Some(h) = self.status_window {
            if let Some(out) = self.status_output {
                set_text(out, &crlf(&text));
            }
            unsafe {
                let _ = ShowWindow(h, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(h);
            }
            return Ok(());
        }
        let (w, h) = (800, 620);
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
        let l = ui::layout(Kind::Status, w, h);
        let s = l.s;
        let output = create_control(
            hwnd,
            "EDIT",
            &text,
            edit_multiline_style(),
            STATUS_OUTPUT,
            l.edit,
            self.hinstance,
            ui::font(400, (13.0 * s) as i32),
        )?;
        let mut close = None;
        let mut made: Vec<HWND> = Vec::new();
        for (id, caption, rect, look) in &l.buttons {
            let button = create_control(
                hwnd,
                "BUTTON",
                caption,
                button_style(*look),
                *id,
                *rect,
                self.hinstance,
                ui::font(600, (14.0 * s) as i32),
            )?;
            unsafe {
                let _ = SetWindowSubclass(button, Some(button_subclass), 1, 0);
            }
            made.push(button);
            if *id == IDCANCEL {
                close = Some(button);
            }
        }
        self.status_window = Some(hwnd);
        self.status_output = Some(output);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
            if let Some(b) = close {
                let _ = SetFocus(Some(b));
            }
            for b in made {
                let _ = InvalidateRect(Some(b), None, false);
            }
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
        ui::forget(hwnd);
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
        WS_POPUP | WS_SYSMENU | WS_CLIPCHILDREN
    };
    let exstyle = if kind == Kind::Tray {
        WINDOW_EX_STYLE(0)
    } else {
        WS_EX_TOOLWINDOW | WS_EX_DLGMODALFRAME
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
    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => return Err(format!("cannot create the {title} window: {e}")),
    };
    if kind != Kind::Tray {
        // Rounded glass corners (also on Windows 10, where DWM does not round).
        let s = (width as f32 / 800.0).max(0.5);
        let r = (36.0 * s) as i32;
        let region = unsafe { CreateRoundRectRgn(0, 0, width + 1, height + 1, r, r) };
        unsafe {
            let _ = SetWindowRgn(hwnd, Some(region), true);
        }
    }
    Ok(hwnd)
}

#[allow(clippy::too_many_arguments)]
fn create_control(
    parent: HWND,
    class: &str,
    text: &str,
    style: u32,
    id: u32,
    rect: RECT,
    hinstance: HINSTANCE,
    font: HFONT,
) -> Result<HWND, String> {
    let class_w = wide(class);
    let shown = if class.eq_ignore_ascii_case("EDIT") && style & ES_MULTILINE != 0 {
        crlf(text)
    } else {
        text.to_string()
    };
    let text_w = wide(&shown);
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            pcwstr(&class_w),
            pcwstr(&text_w),
            WINDOW_STYLE(style),
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            Some(parent),
            Some(HMENU(id as isize as *mut c_void)),
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| format!("cannot create the {class} control: {e}"))?;
    unsafe {
        SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
    }
    Ok(hwnd)
}

fn input_style() -> u32 {
    WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL
}

fn edit_multiline_style() -> u32 {
    WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL
}

fn button_style(_look: Look) -> u32 {
    WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW
}

/// Hover for the owner-drawn buttons: animate the fill at 60 fps and skip the
/// erase (the button paints every pixel of its own rect).
unsafe extern "system" fn button_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                ui::hover(hwnd, true);
                let mut track = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut track);
            }
            MY_MOUSELEAVE => ui::hover(hwnd, false),
            WM_ERASEBKGND => return LRESULT(1),
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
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

    // The dialogs: glass controls, custom paint, drag by the header.
    if kind != Kind::Tray {
        // Every pixel of a dialog is painted into its cached glass.
        if msg == WM_ERASEBKGND {
            return LRESULT(1);
        }
        if msg == WM_CTLCOLOREDIT || msg == WM_CTLCOLORSTATIC {
            let p = ui::palette();
            let hdc = HDC(wparam.0 as *mut c_void);
            let edit = msg == WM_CTLCOLOREDIT;
            let bg = if edit { p.field } else { p.card };
            let ink = if edit && ui::is_placeholder() { p.ink2 } else { p.ink };
            unsafe {
                SetTextColor(hdc, ui::colorref(ink));
                SetBkColor(hdc, ui::colorref(bg));
            }
            return LRESULT(ui::brush(bg).0 as isize);
        }
        if msg == WM_NCHITTEST {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let mut pt = POINT { x, y };
            let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
            let mut rc = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut rc) };
            let s = (rc.right as f32 / 800.0).max(0.5);
            let limit = if kind == Kind::Onboarding { 210.0 } else { 84.0 };
            if pt.y < (limit * s) as i32 {
                return LRESULT(2); // HTCAPTION
            }
        }
        if msg == WM_PAINT {
            let status = app.try_borrow().ok().map(|a| a.status.clone());
            ui::paint(hwnd, kind, status.as_ref());
            return LRESULT(0);
        }
        if msg == WM_DRAWITEM {
            let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            ui::draw_button(hwnd, kind, dis);
            return LRESULT(1);
        }
    }

    match kind {
        Kind::Tray => {
            if msg == WM_TIMER {
                if wparam.0 == ui::TIMER_ANIM {
                    ui::tick();
                    return LRESULT(0);
                }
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
                let nid = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: TRAY_ICON_ID,
                    ..Default::default()
                };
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
                } else if id == ASK_INPUT && (code == 0x0100 || code == 0x0200) {
                    // EN_SETFOCUS clears the placeholder; EN_KILLFOCUS puts it
                    // back when the field is empty.
                    if let Ok(mut a) = app.try_borrow_mut()
                        && let Some(input) = a.ask_input
                    {
                        if code == 0x0100 {
                            if a.placeholder {
                                a.placeholder = false;
                                ui::set_placeholder(false);
                                set_text(input, "");
                                let _ = unsafe { InvalidateRect(Some(input), None, false) };
                            }
                        } else if get_text(input).trim().is_empty() {
                            a.placeholder = true;
                            ui::set_placeholder(true);
                            set_text(input, ASK_PLACEHOLDER);
                            let _ = unsafe { InvalidateRect(Some(input), None, false) };
                        }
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
                    a.placeholder = false;
                    ui::set_placeholder(false);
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
    if text.trim().is_empty() || text == ASK_PLACEHOLDER {
        return;
    }
    {
        let mut a = match app.try_borrow_mut() {
            Ok(a) => a,
            Err(_) => return,
        };
        a.placeholder = false;
        ui::set_placeholder(false);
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
        assert_ne!(button_style(Look::Primary) & BS_OWNERDRAW, 0);
        assert_ne!(button_style(Look::Glass) & BS_OWNERDRAW, 0);
        assert_ne!(button_style(Look::Ghost) & WS_TABSTOP.0, 0);
    }
}
