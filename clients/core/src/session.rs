//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends, Change};
use crate::clipboard;
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::plan::{self, Mapping, PointerSpeed};
use crate::privacy::{self, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, UserEvent};
use crate::transport::{Incoming, Transport};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "freefall-windows/0.1".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// How long `ConfirmPolicy::Ask` waits for Now or Cancel (1-10 s): the
    /// brain's own countdown is capped by it (Settings).
    pub confirm_countdown: f64,
    /// How fast the agent's pointer moves in Drive mode.
    pub pointer_speed: PointerSpeed,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            confirm_countdown: 10.0,
            pointer_speed: PointerSpeed::Normal,
            platform: platform_of(client_name).map(str::to_string),
        }
    }
}

/// A confirmation waiting for the page: Now approves it, Cancel or the end of
/// the countdown denies it.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingConfirm {
    pub confirm_id: String,
    pub summary: String,
    /// Seconds it waits: the brain's countdown, capped by Settings.
    pub countdown_s: f64,
    /// Session time it arrived.
    pub at: f64,
}

impl PendingConfirm {
    pub fn remaining(&self, now: f64) -> f64 {
        (self.at + self.countdown_s - now).max(0.0)
    }
}

/// What `client.state` last sent: the same state is not sent again.
type StateKey = (Vec<String>, Option<String>, i64, i64, Option<bool>);

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

const KEEP_FRAMES: usize = 16;
const KEEP_TABLES: usize = 8;

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    guard: FrameGuard,
    tables: VecDeque<(String, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    arbiter: InputArbiter,
    in_flight: Vec<String>,
    stopped: bool,
    /// Background `press control+a` selected the whole focused field: the next
    /// `type` replaces it through accessibility (never as an append).
    selected_all: Option<TargetBinding>,
    /// The confirmation the page is showing, if one waits for Now or Cancel.
    pending: Option<PendingConfirm>,
    /// What `client.state` last sent.
    last_state: Option<StateKey>,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, mut b: Backends) -> Self {
        b.input.set_pointer_speed(cfg.pointer_speed);
        let guard = FrameGuard::new(&cfg.scope);
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            frames: VecDeque::new(),
            guard,
            tables: VecDeque::new(),
            last_table: None,
            table_serial: 0,
            arbiter: InputArbiter::new(),
            in_flight: Vec::new(),
            stopped: false,
            selected_all: None,
            pending: None,
            last_state: None,
            monitor: None,
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Why sharing stopped (Private mode: the selected app is gone, changed
    /// owner or was excluded), or None while it is fine.
    pub fn capture_stopped(&self) -> Option<&str> {
        self.guard.tripped()
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // element tables need a bound target
        }
        // The brain uses the first display until the frame metadata arrives:
        // the picked display goes first.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows") {
            let picked = self.cfg.scope.display();
            if let Some(index) = displays.iter().position(|d| d.id == picked) {
                displays[..=index].rotate_right(1);
            }
        }
        let create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
        };
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(BrainEvent::SessionCreated(c)) = self.pump(deadline - Instant::now())? {
                return Ok(c);
            }
        }
        Err("no session.created from the brain".into())
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))
    }

    /// Ask the brain to stop the task with this id (`task.finish`). The tray's
    /// Stop keeps the session open when it knows the active task, so the next
    /// request reuses the same backends; a task that has not become active yet
    /// is stopped by closing the session instead. A stop also lets go of
    /// whatever the agent holds and denies a confirmation still waiting
    /// (never left unanswered).
    pub fn finish_task(&mut self, task_id: &str) -> Result<(), String> {
        self.release_input();
        if self.pending.is_some() {
            self.answer_confirm(false)?;
        }
        self.send(ev::TASK_FINISH, &json!({ "task_id": task_id }))
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    /// The chosen display is re-read before every frame: when it is gone
    /// nothing is captured (never another display). In Private mode a target
    /// with no on-screen window or an excluded target stops sharing for good.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        let display = self.cfg.scope.display();
        let Some(bounds) = self.b.capture.display_bounds(display) else {
            self.log.push(format!("no frame: display {display} is gone"));
            return Ok(false);
        };
        let windows = self.b.capture.windows();
        let excluded = self.b.capture.excluded();
        let plan = match privacy::plan_capture_excluding(&self.cfg.scope, bounds, &windows, &excluded) {
            Ok(p) => p,
            Err(privacy::Refusal::ExcludedTarget) => {
                self.guard.trip("the selected app is excluded from capture");
                self.log
                    .push("capture stopped: the selected app is excluded from capture".into());
                return Ok(false);
            }
            Err(why) => {
                if self.cfg.scope.binding().is_some() {
                    let line = match why {
                        privacy::Refusal::NoTargetWindow => "the selected app is no longer on screen",
                        privacy::Refusal::ExcludedTarget => "the selected app is excluded from capture",
                    };
                    self.guard.trip(line);
                    self.log.push(format!("capture stopped: {line}"));
                } else {
                    self.log.push(format!("no frame: {why:?}"));
                }
                return Ok(false);
            }
        };
        let frame = self.b.capture.grab(display, &plan)?;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        let changed = match frame.change {
            Change::Quiet => return Ok(false),
            Change::Send(rect) => rect,
        };
        self.seq += 1;
        let seq = self.seq;
        let size = [frame.width, frame.height];
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: Some(changed),
            region: private.then_some(plan.region),
            windows: plan.windows,
        };
        self.send(ev::FRAME_META, &meta)?;
        self.frames.push_back((
            seq,
            Mapping {
                region: plan.region,
                frame: size,
            },
        ));
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size)?;
        }
        Ok(true)
    }

    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        let (elements, truncated) = privacy::element_table(&tree, target, size);
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && let Some((table, _)) = self.tables.back()
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), elements.clone()));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Receive and handle at most one message.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        // A confirmation whose countdown ran out is denied before anything else.
        self.expire_confirm()?;
        let text = match self.t.recv(timeout)? {
            None | Some(Incoming::Binary(_)) => return Ok(None), // agent voice: not in this skeleton
            Some(Incoming::Closed) => return Err("brain closed the session".into()),
            Some(Incoming::Text(t)) => t,
        };
        let event = BrainEvent::parse(&text)?;
        self.handle(&event)?;
        Ok(Some(event))
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => self.session = Some(c.session.clone()),
            BrainEvent::Label(l) => self.labels.push(l.label.clone()),
            BrainEvent::Say(s) => self.said.push(s.text.clone()),
            BrainEvent::Error(e) => self.log.push(format!("brain error {}: {}", e.code, e.message)),
            BrainEvent::Commands(c) => {
                let mut results: Vec<CommandResult> = Vec::new();
                for (i, cmd) in c.cmds.iter().enumerate() {
                    // In flight: this command and the ones after it.
                    self.in_flight = c.cmds[i..].iter().map(|c| c.cmd_id.clone()).collect();
                    // The user moves first: a takeover or Esc twice since the
                    // last command NACKs the rest, which then never run.
                    if self.poll_user()? != Decision::Ignore {
                        let at = self.now();
                        results.extend(c.cmds[i..].iter().map(|c| CommandResult {
                            cmd_id: c.cmd_id.clone(),
                            ok: false,
                            at,
                            error: Some("bad_command: interrupted by the user".into()),
                            observed: None,
                        }));
                        break;
                    }
                    results.push(self.execute(cmd));
                }
                self.in_flight.clear();
                self.results.extend(results.iter().cloned());
                self.send(ev::COMMAND_RESULTS, &CommandResults { results })?;
            }
            BrainEvent::ConfirmRequest(r) => {
                let approved = match self.cfg.confirm {
                    ConfirmPolicy::Approve if !self.stopped => Some(true),
                    ConfirmPolicy::Approve => Some(false),
                    ConfirmPolicy::Deny => Some(false),
                    ConfirmPolicy::Ask => None,
                };
                if let Some(approved) = approved {
                    self.log.push(format!("confirm {:?}: {}", approved, r.summary));
                    self.send(
                        ev::CONFIRM_REPLY,
                        &ConfirmReply {
                            confirm_id: r.confirm_id.clone(),
                            approved,
                        },
                    )?;
                } else {
                    // Only one is shown: an earlier one still waiting is answered no
                    // (a confirmation is never dropped silently).
                    if self.pending.is_some() {
                        self.answer_confirm(false)?;
                    }
                    let countdown_s = safety::confirm_wait(r.countdown_s, self.cfg.confirm_countdown);
                    self.log
                        .push(format!("confirm waiting ({countdown_s} s): {}", r.summary));
                    self.pending = Some(PendingConfirm {
                        confirm_id: r.confirm_id.clone(),
                        summary: r.summary.clone(),
                        countdown_s,
                        at: self.now(),
                    });
                }
            }
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame) = match (self.binding(), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) => {
                        let tree = self.b.ax.tree(target, m.region, m.frame)?;
                        (privacy::element_table(&tree, target, m.frame).0, Some(m.frame))
                    }
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                    },
                )?;
            }
            BrainEvent::TaskUpdated(t) => {
                // A task that ended will not wait for a confirmation any more.
                if matches!(t.state.as_str(), "done" | "stopped") {
                    self.pending = None;
                }
            }
            BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = self.run(c);
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        // Open and copy act without a frame point or a bound target, and check
        // the mode themselves.
        if let Line::Open { target } = &line {
            return self.open(c, target);
        }
        if let Line::Copy { .. } = &line {
            return self.copy(c);
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        // A verified select-all lasts only for the next line of the batch.
        let selected_all = self.selected_all.take();
        if selected_all.is_some()
            && self.cfg.mode == Mode::Background
            && selected_all == target
            && let Line::Type { text } = &line
        {
            // The whole field was selected: replace it through accessibility
            // and verify the result (an ambiguous write is never an append).
            self.b.ax.replace_selection(target.unwrap(), text)?;
            return Ok(json!({ "via": "ax-value" }));
        }
        if matches!(&line, Line::Press { keys } if select_all(keys))
            && self.cfg.mode == Mode::Background
            && self.b.input.held().is_empty()
        {
            // Background cannot hold a modifier: `press control+a` is an
            // accessibility select-all, verified before it is acknowledged.
            let target = target.ok_or("no_target_app")?;
            if let Some(detail) = self.b.ax.select_all(target)? {
                self.log.push(format!("selected all: {detail}"));
                self.selected_all = Some(target);
                return Ok(json!({ "via": "ax-select-all" }));
            }
        }
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
        let mapping = self
            .frames
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, m)| *m)
            .ok_or("no_frame_mapping")?;
        let events = plan::plan(&line, &mapping)?;
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => Ok(json!({ "via": via })),
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.log.push(format!("released after a failed post: {released:?}"));
                }
                Err(e)
            }
        }
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// `open "name"`: no input events. A session with a target app opens only
    /// that app (`Notepad` is `notepad.exe`). Dry-run resolves and reports
    /// only. Background opens without bringing anything forward; Drive brings
    /// it forward; Guide never acts.
    fn open(&mut self, c: &WireCommand, name: &str) -> Result<Value, String> {
        // No bound target is needed to open something.
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, true)?;
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        let kind = self.b.desktop.resolve_open(name).ok_or("open_not_found")?;
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"], "open": kind.as_str() }));
        }
        let activate = self.cfg.mode == Mode::Drive;
        if let Err(e) = self.b.desktop.open(name, activate) {
            self.log.push(format!("open failed: {e}"));
            return Err("open_failed".into());
        }
        Ok(json!({ "via": "workspace", "open": kind.as_str() }))
    }

    /// `copy X Y W H`: the picture the brain cut from the frame goes on the
    /// clipboard. No input events. Dry-run reports only; Guide never acts.
    fn copy(&mut self, c: &WireCommand) -> Result<Value, String> {
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, true)?;
        let png = clipboard::clipboard_png(c.image.as_ref()).map_err(|e| format!("bad_command: {e}"))?;
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "copied": "picture" }));
        }
        if let Err(e) = self.b.clipboard.write_png(&png) {
            self.log.push(format!("copy failed: {e}"));
            return Err("copy_failed".into());
        }
        Ok(json!({ "via": "clipboard", "copied": "picture" }))
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        // Re-read: the element must still be there with the same role, name and frame.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let (now, _) = privacy::element_table(&tree, target, m.frame);
        let same = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let current = now.into_iter().find(same).ok_or("stale_target")?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let via = self.b.ax.act(target, &current, &action)?;
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let busy = interrupts && (!self.in_flight.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stopped = true;
                // A confirmation still waiting is denied: never left unanswered.
                if self.pending.is_some() {
                    self.answer_confirm(false)?;
                }
                NackScope::Escape
            }
        };
        self.selected_all = None;
        let released = self.release_input();
        let nack = InputNack {
            scope,
            cmd_ids: self.in_flight.clone(),
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        Ok(d)
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        let state = ClientState {
            held,
            frontmost_app: privacy::frontmost_for_wire(frontmost, &self.cfg.scope),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
        };
        self.send(ev::CLIENT_STATE, &state)
    }

    /// The confirmation the page should show, if one is waiting for Now or
    /// Cancel.
    pub fn pending_confirm(&self) -> Option<&PendingConfirm> {
        self.pending.as_ref()
    }

    /// Seconds left before the pending confirmation is denied.
    pub fn confirm_remaining(&self) -> Option<f64> {
        self.pending.as_ref().map(|p| p.remaining(self.now()))
    }

    /// Answer the pending confirmation: `Now` approves it, `Cancel` denies it.
    /// Returns whether one was waiting; the reply goes to the brain either way.
    pub fn answer_confirm(&mut self, approved: bool) -> Result<bool, String> {
        let Some(p) = self.pending.take() else {
            return Ok(false);
        };
        self.log.push(format!("confirm {:?}: {}", approved, p.summary));
        self.send(
            ev::CONFIRM_REPLY,
            &ConfirmReply {
                confirm_id: p.confirm_id,
                approved,
            },
        )?;
        Ok(true)
    }

    /// Deny the pending confirmation when its countdown ran out. Returns
    /// whether one expired and was denied.
    pub fn expire_confirm(&mut self) -> Result<bool, String> {
        match &self.pending {
            Some(p) if p.remaining(self.now()) > 0.0 => Ok(false),
            Some(_) => {
                self.log.push("confirmation timed out: denied".into());
                self.answer_confirm(false)
            }
            None => Ok(false),
        }
    }

    /// Send `client.state` when it changed: held keys, the frontmost target,
    /// consent, or the pointer by at least 50 global points. Only the target's
    /// name is ever sent (Private mode never names another app). Returns
    /// whether a state was sent; a client whose pointer cannot be read sends
    /// none.
    pub fn publish_state(&mut self) -> Result<bool, String> {
        let Some(pointer) = self.b.desktop.pointer() else {
            return Ok(false);
        };
        let held = self.b.input.held();
        let front = privacy::frontmost_for_wire(self.b.desktop.frontmost(), &self.cfg.scope);
        let consent = (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent);
        let key: StateKey = (
            held.clone(),
            front.clone(),
            (pointer[0] / 50.0).round() as i64,
            (pointer[1] / 50.0).round() as i64,
            consent,
        );
        if self.last_state.as_ref() == Some(&key) {
            return Ok(false);
        }
        self.last_state = Some(key);
        let state = ClientState {
            held,
            frontmost_app: front,
            pointer: Point {
                x: pointer[0].round(),
                y: pointer[1].round(),
            },
            drive_consent: consent,
        };
        self.send(ev::CLIENT_STATE, &state)?;
        Ok(true)
    }
}

/// `press control+a` (Windows ctrl): selecting all the text in the focused
/// field. Exactly two keys, one of them `a`.
pub fn select_all(keys: &[String]) -> bool {
    keys.len() == 2
        && keys.iter().any(|k| k.eq_ignore_ascii_case("a"))
        && keys
            .iter()
            .any(|k| matches!(k.to_ascii_lowercase().as_str(), "control" | "ctrl" | "rightcontrol"))
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}
