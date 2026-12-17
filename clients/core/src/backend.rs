//! The OS seams. Each client implements these for its platform; `fakes`
//! implements them for tests on any OS.

use crate::plan::{PlannedEvent, PointerSpeed};
use crate::privacy::{AxNode, CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{AxElement, DisplayInfo, Mode};

/// One encoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The process the pixels came from: Some(binding) for a Private-mode
    /// frame built only from that process's windows, None for full screen.
    pub owner: Option<TargetBinding>,
    /// What the change gate says about this frame.
    pub change: Change,
}

/// The change gate's verdict for one captured frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Send the frame: the changed region `[x, y, w, h]` in frame pixels
    /// (`[]` = heartbeat, the same picture as the last frame).
    Send(Vec<i64>),
    /// Nothing changed and the heartbeat is not due: send nothing.
    Quiet,
}

impl Default for Change {
    fn default() -> Self {
        Change::Send(Vec::new())
    }
}

pub trait Capture {
    fn displays(&self) -> Vec<DisplayInfo>;
    /// `[x, y, w, h]` of a display in global points.
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]>;
    /// Top-level windows with their owning process (for Private mode).
    fn windows(&self) -> Vec<WindowInfo>;
    /// App instances hidden from capture (`--exclude-app NAME`, the
    /// `exclude=` setting): never sent, even in a full-screen frame.
    fn excluded(&self) -> Vec<TargetBinding> {
        Vec::new()
    }
    /// Capture what `plan` allows: its region, masked to `plan.keep` when set
    /// and blacked out where `plan.hide` says. Windows: Windows.Graphics.Capture
    /// (per window in Private mode). Linux: X11 per-window capture, or the
    /// ScreenCast portal on Wayland.
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum AxAction {
    Press,
    Focus,
    Insert(String),
}

pub trait Accessibility {
    /// The bound target's accessibility tree, rects in pixels of the frame
    /// that shows `region` at `frame` size. Reads only that process.
    /// Windows: UI Automation. Linux: AT-SPI.
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String>;
    /// Act on an element without the pointer (invoke, focus, set value).
    /// Returns the `observed.via` value: ax-press, ax-focus, ax-insert, ax-value.
    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String>;
    /// Background `press control+a`: select all the text in the target's
    /// focused text field (never a password field) and verify that the
    /// selection covers the whole field. Returns the field's description for
    /// the local log, or None when the target has no focused text field.
    fn select_all(&mut self, _target: TargetBinding) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Background `type` after a verified select-all: replace the field's
    /// text with `text` and verify the field now holds it. Refuses when the
    /// selection changed (`stale_target`) or the write cannot be verified
    /// (`replacement_unverified`), never appending to an ambiguous field.
    fn replace_selection(&mut self, _target: TargetBinding, _text: &str) -> Result<(), String> {
        Err("replacement_unverified".into())
    }
}

pub trait Input {
    /// `input_backend` in session.create.
    fn name(&self) -> &'static str;
    /// Post events. Background mode delivers to `target` only (no pointer
    /// takeover); drive mode posts system input. Returns `observed.via`.
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String>;
    /// Keys and buttons the agent holds down now (`plan::Held::names`). A
    /// backend that posts system input tracks them, leaves them out of its
    /// "user holds a modifier" check, and lets go of them in `release_all`.
    fn held(&self) -> Vec<String> {
        Vec::new()
    }
    /// Let go of everything the agent holds; returns what was released. The
    /// session calls it on Esc twice, user takeover, a failed post, `release
    /// all` and exit. A backend whose post fails part way through also
    /// releases before returning the error.
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Let go as a stop does (Esc twice, takeover, a failed post, exit): a
    /// held mouse button first goes back to where it went down
    /// (`Held::let_go_events`), so the control it was dragged onto does not
    /// fire. Backends that hold a button override it.
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_all()
    }
    /// How fast the agent's pointer moves in Drive mode. A backend that posts
    /// system input glides its own moves at this speed; the user's own mouse
    /// moves are never paced.
    fn set_pointer_speed(&mut self, speed: PointerSpeed) {
        let _ = speed;
    }
}

/// What `open "name"` names on this OS: an app or a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenKind {
    App,
    Folder,
}

impl OpenKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OpenKind::App => "app",
            OpenKind::Folder => "folder",
        }
    }
}

/// The desktop around the session: opening apps and folders, and where the
/// pointer and the frontmost app are (`client.state`, instant commands).
pub trait Desktop {
    /// The app or folder `open "name"` names, without launching it.
    fn resolve_open(&self, name: &str) -> Option<OpenKind>;
    /// Open it. `activate`: bring an app to the front (Drive); background
    /// opens without taking focus.
    fn open(&mut self, name: &str, activate: bool) -> Result<(), String>;
    /// The user's pointer in global points; None when it cannot be read.
    fn pointer(&self) -> Option<[f64; 2]> {
        None
    }
    /// The frontmost app instance (its pid plus start time).
    fn frontmost(&self) -> Option<TargetBinding> {
        None
    }
}

/// The clipboard: `copy X Y W H` puts the brain's picture on it.
pub trait Clipboard {
    /// Put the PNG on the clipboard, replacing what was there.
    fn write_png(&mut self, png: &[u8]) -> Result<(), String>;
}

/// A client without a desktop (the Linux preview): no app or folder opens and
/// there is no pointer or clipboard.
pub struct NoDesktop;

impl Desktop for NoDesktop {
    fn resolve_open(&self, _name: &str) -> Option<OpenKind> {
        None
    }
    fn open(&mut self, _name: &str, _activate: bool) -> Result<(), String> {
        Err("bad_command: this client cannot open apps or folders".into())
    }
}

pub struct NoClipboard;

impl Clipboard for NoClipboard {
    fn write_png(&mut self, _png: &[u8]) -> Result<(), String> {
        Err("copy_failed".into())
    }
}

/// Every OS seam a client needs, boxed so the session is OS-neutral.
pub struct Backends {
    pub capture: Box<dyn Capture>,
    pub ax: Box<dyn Accessibility>,
    pub input: Box<dyn Input>,
    pub probe: Box<dyn ProcessProbe>,
    pub desktop: Box<dyn Desktop>,
    pub clipboard: Box<dyn Clipboard>,
}
