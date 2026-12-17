//! OS-neutral decisions for the Windows tray app.
//!
//! The Win32 shell lives in `win::tray`; everything that decides what the app
//! says, what it persists and how it starts the bundled brain is here so it is
//! tested on any OS. Keys are not here: they live in the Windows Credential
//! Manager (`credentials`) and reach only the brain the app starts.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::credentials;
use crate::sharing;

use freefall_client_core::plan::PointerSpeed;
use freefall_client_core::protocol::Mode;
use freefall_client_core::safety::ConfirmPolicy;

/// The loopback brain port the Windows CLI has always used.
pub const BRAIN_PORT: u16 = 8765;

pub const FIRST_RUN_TITLE: &str = "Welcome to Freefall";
pub const ASK_TITLE: &str = "Ask Freefall";
pub const STATUS_TITLE: &str = "Freefall status";
pub const TRAY_TITLE: &str = "Freefall";

pub const FIRST_RUN_TEXT: &str = "\
Freefall lets you type what you want done and plans it on this PC.

What Freefall shares
Freefall shares screen frames and the requests you type with the brain on this PC. With a real model, the brain sends those frames and requests to the model provider or local model you configured. Nothing is captured or sent before you choose Continue or Try Demo, and Freefall has not started its brain yet.
Freefall only stops a brain it started itself; a brain you started separately keeps running when Freefall quits.

Try Demo (no key, no network)
Try Demo uses a scripted model on this PC and a simulated screen. It needs no API key and makes no network connection. It dry-runs one request: it shows what it would do and clicks or types nothing in your apps.

Stop and quit
Stop in the tray stops the current task. Quit stops the brain Freefall started. Esc twice also stops a run.";

/// The first-run request: the scripted Demo model plans it and posts nothing.
pub const DEMO_REQUEST: &str =
    "Find the most obvious button on screen and say what it does. Dry run: do not change anything.";

/// Settings persisted once per signed-in user (`%LOCALAPPDATA%\Freefall`).
/// Keys are never written here: they live in the Windows Credential Manager
/// (`credentials`), one generic credential per key account. The MCP tunnel
/// token is not written here either, only its address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub onboarded: bool,
    pub demo: bool,
    /// The provider picked in setup (`OpenRouter`, `OpenAI`, ...), or a
    /// `vendor:model` spec.
    pub provider: String,
    /// The model id; empty = the provider's default.
    pub model: String,
    /// The safety checker spec (`local`, `openai:gpt-6-luna`, ...).
    pub decider: String,
    /// The speech-to-text spec; empty = the brain's default.
    pub stt: String,
    /// Also speak replies; off by default.
    pub voice: bool,
    /// Who the user agreed to receive data: None before the first
    /// acceptance, Some(empty) when accepted with nobody named.
    pub accepted: Option<Vec<String>>,
    /// The MCP tunnel address (wss://...), never the token.
    pub tunnel_url: String,
    /// The display shared in full screen (`--display`); 1 = primary.
    pub display: u32,
    /// The app shared in Private mode (its executable name); empty = whole screen.
    pub private_app: String,
    /// Apps hidden from capture (executable names).
    pub exclude: Vec<String>,
    /// The input mode of the desktop app: dry-run (default), background,
    /// drive (needs `drive_consent`) or guide (never acts).
    pub mode: Mode,
    /// The explicit opt-in for Drive mode (the real pointer and keyboard).
    pub drive_consent: bool,
    /// Ask before sending, deleting, paying or entering a password (the page
    /// shows Now and Cancel; a timeout denies). Off: never asks.
    pub confirm: bool,
    /// How long a confirmation waits, in seconds (1-10): if the user does not
    /// choose Now, it is denied.
    pub countdown: u32,
    /// How fast the agent's pointer moves in Drive mode (the user's own
    /// mouse is never paced).
    pub pointer_speed: PointerSpeed,
    /// Let Freefall draw on the screen: shapes, ink and the answer card on
    /// the click-through overlay. On by default.
    pub drawings: bool,
    /// The drawing layer reaches the model's frames (`draw.visible`, full
    /// screen only, never Private). On by default.
    pub drawings_visible: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            onboarded: false,
            demo: false,
            provider: "OpenRouter".into(),
            model: String::new(),
            decider: "local".into(),
            stt: String::new(),
            voice: false,
            accepted: None,
            tunnel_url: String::new(),
            display: 1,
            private_app: String::new(),
            exclude: Vec::new(),
            mode: Mode::DryRun,
            drive_consent: false,
            confirm: true,
            countdown: 3,
            pointer_speed: PointerSpeed::Normal,
            drawings: true,
            drawings_visible: true,
        }
    }
}

impl Settings {
    /// The planner spec the brain is started with (`openrouter:...`).
    pub fn spec(&self) -> String {
        sharing::provider_spec(&self.provider, &self.model)
    }

    /// The key accounts the brain the app starts gets, in its environment:
    /// the selected provider's key, the decider's key and the OpenAI key
    /// (speech to text and the safety check), each once. Demo gets none.
    pub fn brain_key_accounts(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        if self.demo {
            return out;
        }
        let mut add = |a: Option<&'static str>| {
            if let Some(a) = a
                && !out.contains(&a)
            {
                out.push(a);
            }
        };
        add(sharing::provider_named(&self.provider).and_then(|p| p.key_account));
        add(sharing::decider_key(&self.decider));
        add(Some("OPENAI_API_KEY"));
        if !self.tunnel_url.is_empty() {
            add(Some(sharing::TUNNEL_ACCOUNT));
        }
        out
    }

    /// Who receives data with these settings: the planner's company (with
    /// the model's company when a router forwards it), the Local model's
    /// server when it is not on this PC, and OpenAI when its key is saved.
    /// Demo is scripted (fake planner, decider and speech): nobody.
    pub fn recipients(&self) -> Vec<String> {
        if self.demo {
            return Vec::new();
        }
        sharing::recipients(
            &self.provider,
            Some(&self.model),
            None,
            self.key_accounts_saved().iter().any(|a| a == "OPENAI_API_KEY"),
            std::env::var("FREEFALL_OLLAMA_BASE_URL").ok().as_deref(),
            false,
        )
    }

    /// The key accounts among the brain's that hold a saved credential.
    pub fn key_accounts_saved(&self) -> Vec<String> {
        credentials::saved(&self.brain_key_accounts())
    }

    /// What the tray shows of the active scope and recipient: "Screen →
    /// OpenAI", "Private: Safari → OpenAI", "Shared with … when you ask".
    pub fn scope_title(&self, active: bool) -> String {
        let private = (!self.private_app.trim().is_empty()).then_some(self.private_app.as_str());
        sharing::menu_bar_title(private, &self.recipients(), active)
    }

    /// The input mode of a session: Drive needs its explicit opt-in, else it
    /// is refused (never silently Dry-run).
    pub fn input_mode(&self) -> Result<Mode, String> {
        if self.mode == Mode::Drive && !self.drive_consent {
            return Err("Drive mode needs Allow Drive mode in Set up… first".into());
        }
        Ok(self.mode)
    }

    /// The confirmation policy: the page shows Now and Cancel when
    /// confirmations are on, else every confirmation is denied.
    pub fn confirm_policy(&self) -> ConfirmPolicy {
        if self.confirm {
            ConfirmPolicy::Ask
        } else {
            ConfirmPolicy::Deny
        }
    }
}

/// A spec the settings or the page may send (a model, decider or speech to
/// text): letters, digits and `: _ - . / @`, at most 200 characters.
pub fn valid_spec(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-' | '.' | '/' | '@'))
}

/// `onboarded=1`, `demo=1`, `provider=...`, `model=...`, `decider=...`,
/// `stt=...`, `voice=1`, `accepted=...` (line absent = never accepted,
/// `accepted=` = accepted with nobody) and `tunnel=...`. Anything else, or an
/// unknown value, is ignored.
pub fn parse_settings(text: &str) -> Settings {
    let mut s = Settings::default();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "onboarded" => s.onboarded = value == "1",
            "demo" => s.demo = value == "1",
            "provider" => {
                if let Some(p) = sharing::provider_named(value) {
                    s.provider = p.name.into();
                } else if value.contains(':') && valid_spec(value) {
                    s.provider = value.to_string();
                }
            }
            "model" => {
                if value.len() <= 200 && !value.chars().any(|c| c.is_control()) {
                    s.model = value.to_string();
                }
            }
            "decider" => {
                if value.is_empty() {
                    s.decider = "local".into();
                } else if valid_spec(value) {
                    s.decider = value.to_string();
                }
            }
            "stt" => {
                if value.is_empty() || valid_spec(value) {
                    s.stt = value.to_string();
                }
            }
            "voice" => s.voice = value == "1",
            "accepted" => {
                s.accepted = sharing::Consent::parse(Some(value))
                    .accepted
                    .map(|set| set.into_iter().collect());
            }
            "tunnel" if value.is_empty() || sharing::tunnel_url_issue(value).is_none() => {
                s.tunnel_url = value.to_string();
            }
            "display" => {
                if let Ok(n) = value.parse::<u32>()
                    && n >= 1
                {
                    s.display = n;
                }
            }
            "private" => {
                let v = value.trim();
                if v.len() <= 200 && !v.chars().any(|c| c.is_control()) {
                    s.private_app = if valid_spec(v) { v.to_string() } else { String::new() };
                }
            }
            "exclude" => {
                s.exclude = value
                    .split(',')
                    .map(str::trim)
                    .filter(|n| !n.is_empty() && n.len() <= 200 && valid_spec(n))
                    .map(str::to_string)
                    .collect();
            }
            "mode" => {
                if let Some(m) = Mode::parse(value) {
                    s.mode = m;
                }
            }
            "drive" => s.drive_consent = value == "1",
            "confirm" => {
                if value == "1" {
                    s.confirm = true;
                } else if value == "0" {
                    s.confirm = false;
                }
            }
            "countdown" => {
                if let Ok(n) = value.parse::<u32>()
                    && (1..=10).contains(&n)
                {
                    s.countdown = n;
                }
            }
            "pointer_speed" => {
                if let Some(p) = PointerSpeed::parse(value) {
                    s.pointer_speed = p;
                }
            }
            "drawings" => {
                if value == "1" {
                    s.drawings = true;
                } else if value == "0" {
                    s.drawings = false;
                }
            }
            "drawings_visible" => {
                if value == "1" {
                    s.drawings_visible = true;
                } else if value == "0" {
                    s.drawings_visible = false;
                }
            }
            _ => {}
        }
    }
    s
}

pub fn render_settings(s: &Settings) -> String {
    let mut out = format!("onboarded={}\ndemo={}\n", u8::from(s.onboarded), u8::from(s.demo));
    if !s.provider.is_empty() {
        out.push_str(&format!("provider={}\n", s.provider));
    }
    if !s.model.is_empty() {
        out.push_str(&format!("model={}\n", s.model));
    }
    out.push_str(&format!("decider={}\n", s.decider));
    if !s.stt.is_empty() {
        out.push_str(&format!("stt={}\n", s.stt));
    }
    out.push_str(&format!("voice={}\n", u8::from(s.voice)));
    if let Some(accepted) = &s.accepted {
        out.push_str(&format!("accepted={}\n", accepted.join(",")));
    }
    if !s.tunnel_url.is_empty() {
        out.push_str(&format!("tunnel={}\n", s.tunnel_url));
    }
    if s.display != 1 {
        out.push_str(&format!("display={}\n", s.display));
    }
    if !s.private_app.is_empty() {
        out.push_str(&format!("private={}\n", s.private_app));
    }
    if !s.exclude.is_empty() {
        out.push_str(&format!("exclude={}\n", s.exclude.join(",")));
    }
    out.push_str(&format!("mode={}\n", s.mode.as_str()));
    out.push_str(&format!("drive={}\n", u8::from(s.drive_consent)));
    out.push_str(&format!("confirm={}\n", u8::from(s.confirm)));
    out.push_str(&format!("countdown={}\n", s.countdown));
    out.push_str(&format!("pointer_speed={}\n", s.pointer_speed.as_str()));
    out.push_str(&format!("drawings={}\n", u8::from(s.drawings)));
    out.push_str(&format!("drawings_visible={}\n", u8::from(s.drawings_visible)));
    out
}

pub fn load_settings(path: &Path) -> Settings {
    std::fs::read_to_string(path)
        .map(|text| parse_settings(&text))
        .unwrap_or_default()
}

pub fn save_settings(path: &Path, s: &Settings) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::write(path, render_settings(s)).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// What the tray app starts when the user has finished setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrainCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Demo removes inherited provider keys and picks `fake:demo`; no network.
    pub demo: bool,
    pub log: PathBuf,
    /// Keys from the Windows Credential Manager, for the brain the app
    /// starts only: they go into that child's environment (never into
    /// arguments or a file), with the names in FREEFALL_APP_KEYS.
    pub env: Vec<(String, String)>,
}

impl BrainCommand {
    /// For tests and the Windows launcher: the child's arguments, including
    /// the loopback host and port.
    pub fn serve_args(&self) -> &[String] {
        &self.args
    }
}

/// The bundled CPython of an installed Freefall, or a test/development
/// interpreter passed as `python_override`.
pub fn python_program(exe: &Path, python_override: Option<PathBuf>) -> Result<PathBuf, String> {
    let bundled = exe
        .parent()
        .and_then(Path::parent)
        .map(|install| install.join("brain").join("python").join("python.exe"));
    match bundled {
        Some(p) if p.is_file() => Ok(p),
        other => Ok(python_override.filter(|p| p.is_file()).ok_or_else(|| match other {
            Some(p) => format!(
                "the bundled brain is missing at {}; reinstall Freefall",
                p.display()
            ),
            None => "the bundled brain is missing; reinstall Freefall".into(),
        })?),
    }
}

/// The brain the app starts with the chosen provider, decider and speech to
/// text (`Settings::spec`), on loopback. With Demo: a scripted planner,
/// decider and speech, no key and no network. `keys` reach this child only,
/// in its environment.
pub fn brain_command(
    exe: &Path,
    port: u16,
    python_override: Option<PathBuf>,
    log: PathBuf,
    settings: &Settings,
    keys: &[(String, String)],
) -> Result<BrainCommand, String> {
    let program = python_program(exe, python_override)?;
    let mut args = vec![
        "-B".into(),
        "-m".into(),
        "freefall.cli".into(),
        "serve".into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string(),
    ];
    let mut env: Vec<(String, String)> = Vec::new();
    if settings.demo {
        // Fake planner, fake decider and fake speech: no key, no network.
        args.extend(["--provider", "fake:demo", "--decider", "fake", "--stt", "fake:"].map(String::from));
    } else {
        args.extend(["--provider".to_string(), settings.spec()]);
        if !settings.decider.is_empty() {
            args.extend(["--decider".to_string(), settings.decider.clone()]);
        }
        if !settings.stt.is_empty() {
            args.extend(["--stt".to_string(), settings.stt.clone()]);
        }
        env = keys
            .iter()
            .filter(|(k, v)| credentials::valid_account(k) && !v.trim().is_empty())
            .map(|(k, v)| (k.clone(), v.trim().to_string()))
            .collect();
    }
    Ok(BrainCommand {
        program,
        args,
        demo: settings.demo,
        log,
        env,
    })
}

/// The brain's setup check: `freefall setup --json` with the chosen
/// provider, decider and speech to text, the key accounts saved in the
/// Windows Credential Manager (names only) and the tunnel address. The
/// token reaches the child only in its environment (`FREEFALL_TUNNEL_TOKEN`).
pub fn setup_command(
    exe: &Path,
    python_override: Option<PathBuf>,
    settings: &Settings,
    saved: &[String],
) -> Result<(PathBuf, Vec<String>), String> {
    let program = python_program(exe, python_override)?;
    let mut args = vec![
        "-B".into(),
        "-m".into(),
        "freefall.cli".into(),
        "setup".into(),
        "--json".into(),
        "--provider".into(),
    ];
    args.push(if settings.provider.is_empty() {
        "OpenRouter".into()
    } else {
        settings.provider.clone()
    });
    if !settings.model.is_empty() {
        args.extend(["--model".into(), settings.model.clone()]);
    }
    if !settings.decider.is_empty() {
        args.extend(["--decider".into(), settings.decider.clone()]);
    }
    if !settings.stt.is_empty() {
        args.extend(["--stt".into(), settings.stt.clone()]);
    }
    if settings.voice {
        args.push("--voice".into());
    }
    if !settings.tunnel_url.is_empty() {
        args.extend(["--tunnel-url".into(), settings.tunnel_url.clone()]);
    }
    for account in saved {
        if credentials::valid_account(account) {
            args.extend(["--saved".into(), account.clone()]);
        }
    }
    Ok((program, args))
}

/// A free loopback port for the Demo brain, so it never uses a brain someone
/// else started on 8765.
pub fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("cannot pick a port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("cannot read the picked port: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

/// Is something accepting TCP connections on the loopback port?
pub fn listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has(args: &[String], a: &str, b: &str) -> bool {
        args.windows(2).any(|w| w[0].as_str() == a && w[1].as_str() == b)
    }

    #[test]
    fn settings_round_trip_and_unknown_values_are_off() {
        let s = Settings {
            onboarded: true,
            demo: true,
            provider: "OpenAI".into(),
            model: "gpt-6-luna".into(),
            decider: "openai:gpt-6-luna".into(),
            stt: "fake:".into(),
            voice: true,
            accepted: Some(vec!["Google".into(), "OpenAI".into()]),
            tunnel_url: "wss://abc.trycloudflare.com".into(),
            display: 2,
            private_app: "notepad".into(),
            exclude: vec!["keepass".into()],
            mode: Mode::Background,
            drive_consent: true,
            confirm: false,
            countdown: 7,
            pointer_speed: PointerSpeed::Slow,
            drawings: false,
            drawings_visible: false,
        };
        assert_eq!(parse_settings(&render_settings(&s)), s);
        assert_eq!(parse_settings("onboarded=yes\ndemo=0\n"), Settings::default());
        assert_eq!(parse_settings(""), Settings::default());
        // An unknown provider or a bad decider is ignored, never stored.
        assert_eq!(parse_settings("provider=refused"), Settings::default());
        let s = parse_settings("provider=openai\ndecider=local;rm\naccepted=\nvoice=1\n");
        assert_eq!(s.provider, "OpenAI");
        assert_eq!(s.decider, "local");
        assert_eq!(s.accepted, Some(Vec::new())); // accepted with nobody
        assert!(s.voice);
        assert_eq!(parse_settings("tunnel=ws://evil.example").tunnel_url, "");
        assert_eq!(
            parse_settings("tunnel=wss://abc.trycloudflare.com").tunnel_url,
            "wss://abc.trycloudflare.com"
        );
        // A line that looks like a secret is never read into settings.
        assert!(!render_settings(&parse_settings("token=not-a-key\nkey=sk-1\n")).contains("sk-1"));
        // Demo is scripted, so nobody receives data and nothing is accepted.
        assert!(Settings { demo: true, ..Settings::default() }.recipients().is_empty());
        let s = Settings { provider: "Local".into(), ..Settings::default() };
        assert!(s.recipients().iter().all(|r| r != "OpenRouter" && r != "OpenAI"));
        // The sharing scope: display, Private app and excluded apps.
        let scope = parse_settings("display=2\nprivate=notepad\nexclude=keepass,1password\n");
        assert_eq!((scope.display, scope.private_app.as_str()), (2, "notepad"));
        assert_eq!(scope.exclude, vec!["keepass".to_string(), "1password".to_string()]);
        assert_eq!(parse_settings("display=0\n").display, 1);
        let bad = parse_settings("private=not a name\nexclude=keepass,bad name!,ok.exe\n");
        assert_eq!(bad.private_app, "", "an invalid app name is ignored");
        assert_eq!(bad.exclude, vec!["keepass".to_string(), "ok.exe".to_string()]);
        let screen = Settings { provider: "OpenAI".into(), ..Settings::default() };
        assert_eq!(screen.scope_title(true), "Screen → OpenAI");
        assert_eq!(screen.scope_title(false), "Shared with OpenAI when you ask");
        let private = Settings {
            provider: "OpenAI".into(),
            private_app: "Safari".into(),
            ..Settings::default()
        };
        assert_eq!(private.scope_title(true), "Private: Safari → OpenAI");
        assert_eq!(Settings { demo: true, ..Settings::default() }.scope_title(true), "Stays on this PC");
    }

    #[test]
    fn the_input_mode_is_opt_in_and_confirmations_wait_for_now_or_cancel() {
        let d = Settings::default();
        assert_eq!(
            (d.mode, d.drive_consent, d.confirm, d.countdown, d.pointer_speed),
            (Mode::DryRun, false, true, 3, PointerSpeed::Normal)
        );
        assert_eq!(d.input_mode().unwrap(), Mode::DryRun);
        // Drive is refused until the user opts in (never silently dry-run).
        let drive = Settings { mode: Mode::Drive, ..Settings::default() };
        assert!(drive.input_mode().unwrap_err().contains("Allow Drive mode"));
        let ok = Settings { mode: Mode::Drive, drive_consent: true, ..Settings::default() };
        assert_eq!(ok.input_mode().unwrap(), Mode::Drive);
        assert_eq!(ok.confirm_policy(), ConfirmPolicy::Ask);
        assert_eq!(Settings { confirm: false, ..Settings::default() }.confirm_policy(), ConfirmPolicy::Deny);
        // Guide is a valid non-acting mode and needs no consent.
        assert_eq!(Settings { mode: Mode::Guide, ..Settings::default() }.input_mode().unwrap(), Mode::Guide);
        // The file round-trip keeps mode, consent, countdown and pointer speed.
        let s = Settings {
            mode: Mode::Guide,
            drive_consent: true,
            confirm: false,
            countdown: 10,
            pointer_speed: PointerSpeed::Fast,
            ..Settings::default()
        };
        assert_eq!(parse_settings(&render_settings(&s)), s);
        let p = parse_settings(
            "mode=background\nmode=bogus\ndrive=1\nconfirm=0\ncountdown=99\ncountdown=4\npointer_speed=slow\n",
        );
        assert_eq!(
            (p.mode, p.drive_consent, p.confirm, p.countdown, p.pointer_speed),
            (Mode::Background, true, false, 4, PointerSpeed::Slow)
        );
        // Unknown values leave the defaults alone.
        let p = parse_settings("mode=bogus\ndrive=yes\nconfirm=yes\ncountdown=0\npointer_speed=warp\n");
        assert_eq!(p, Settings::default());
    }

    #[test]
    fn drawing_settings_default_on_and_round_trip() {
        let d = Settings::default();
        assert!(d.drawings && d.drawings_visible);
        let s = Settings {
            drawings: false,
            drawings_visible: false,
            ..Settings::default()
        };
        assert_eq!(parse_settings(&render_settings(&s)), s);
        let p = parse_settings("drawings=0\ndrawings_visible=yes\ndrawings=bogus\n");
        assert_eq!((p.drawings, p.drawings_visible), (false, true));
        let p = parse_settings("drawings=1\ndrawings_visible=0\n");
        assert_eq!((p.drawings, p.drawings_visible), (true, false));
    }

    #[test]
    fn the_first_run_explains_sharing_and_offers_the_safe_demo() {
        let text = FIRST_RUN_TEXT.to_lowercase();
        for word in [
            "screen frames",
            "requests you type",
            "nothing is captured or sent",
            "try demo",
            "no key, no network",
            "dry-runs",
            "clicks or types nothing",
            "quit stops the brain",
        ] {
            assert!(text.contains(word), "missing {word:?} in first-run text");
        }
        assert!(DEMO_REQUEST.contains("Dry run"));
    }

    #[test]
    fn the_bundled_brain_is_started_on_loopback() {
        let root = std::env::temp_dir().join("freefall-tray-command");
        let exe = root.join("bin").join("freefall-windows.exe");
        let python = root.join("brain").join("python").join("python.exe");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, b"fixture").unwrap();

        let normal =
            brain_command(&exe, BRAIN_PORT, None, root.join("brain.log"), &Settings::default(), &[]).unwrap();
        assert_eq!(normal.program, python);
        assert!(!normal.demo);
        assert!(has(&normal.args, "--host", "127.0.0.1"));
        assert!(has(&normal.args, "--port", "8765"));
        assert!(has(&normal.args, "--provider", "openrouter:google/gemini-3.1-flash-lite"));
        assert!(has(&normal.args, "--decider", "local"));
        assert!(!normal.args.iter().any(|a| a == "--stt"));
        assert!(normal.env.is_empty());

        let s = Settings {
            provider: "OpenAI".into(),
            model: "gpt-6-luna".into(),
            decider: "openai:gpt-6-luna".into(),
            stt: "fake:".into(),
            ..Settings::default()
        };
        let keys = vec![("OPENAI_API_KEY".to_string(), "sk-test".to_string())];
        let picked = brain_command(&exe, BRAIN_PORT, None, root.join("brain.log"), &s, &keys).unwrap();
        assert!(has(&picked.args, "--provider", "openai:gpt-6-luna"));
        assert!(has(&picked.args, "--decider", "openai:gpt-6-luna"));
        assert!(has(&picked.args, "--stt", "fake:"));
        // The key goes to the child's environment only, never into arguments.
        assert_eq!(picked.env, keys);
        assert!(!picked.args.iter().any(|a| a.contains("sk-test")));

        let demo_settings = Settings {
            demo: true,
            ..Settings::default()
        };
        let demo = brain_command(&exe, 4567, None, root.join("brain.log"), &demo_settings, &keys).unwrap();
        assert_eq!(demo.program, python);
        assert!(demo.demo);
        assert!(has(&demo.args, "--port", "4567"));
        assert!(has(&demo.args, "--provider", "fake:demo"));
        assert!(has(&demo.args, "--decider", "fake"));
        assert!(has(&demo.args, "--stt", "fake:"));
        assert!(demo.env.is_empty(), "Demo gets no key at all");
        assert!(!demo.args.iter().any(|a| a.contains("http")));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_bundled_brain_is_named() {
        let exe = std::env::temp_dir().join("freefall-no-install").join("bin").join("freefall-windows.exe");
        let err =
            brain_command(&exe, BRAIN_PORT, None, exe.with_extension("log"), &Settings::default(), &[]).unwrap_err();
        assert!(err.contains("bundled brain is missing"), "{err}");
        assert!(err.contains("reinstall Freefall"), "{err}");
    }

    #[test]
    fn demo_can_pick_a_free_loopback_port() {
        let port = free_port().unwrap();
        assert_ne!(port, 0);
    }

    #[test]
    fn the_setup_check_passes_the_picked_model_and_saved_key_names() {
        let root = std::env::temp_dir().join("freefall-tray-setup");
        let exe = root.join("bin").join("freefall-windows.exe");
        let python = root.join("brain").join("python").join("python.exe");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, b"fixture").unwrap();
        let s = Settings {
            provider: "OpenRouter".into(),
            model: "google/gemini-3.1-flash-lite".into(),
            decider: "structured:openrouter:google/gemini-3.1-flash-lite".into(),
            stt: "fake:".into(),
            voice: true,
            tunnel_url: "wss://abc.trycloudflare.com".into(),
            ..Settings::default()
        };
        let saved = vec!["OPENROUTER_API_KEY".to_string(), "not valid".to_string()];
        let (program, args) = setup_command(&exe, None, &s, &saved).unwrap();
        assert_eq!(program, python);
        assert!(has(&args, "-m", "freefall.cli"));
        assert!(args.iter().any(|a| a == "setup") && args.iter().any(|a| a == "--json"));
        assert!(has(&args, "--provider", "OpenRouter"));
        assert!(has(&args, "--model", "google/gemini-3.1-flash-lite"));
        assert!(has(&args, "--decider", "structured:openrouter:google/gemini-3.1-flash-lite"));
        assert!(has(&args, "--stt", "fake:"));
        assert!(has(&args, "--tunnel-url", "wss://abc.trycloudflare.com"));
        assert!(args.contains(&"--voice".to_string()));
        assert_eq!(args.iter().filter(|a| a.as_str() == "--saved").count(), 1);
        assert!(has(&args, "--saved", "OPENROUTER_API_KEY"));
        let _ = std::fs::remove_dir_all(root);
    }
}
