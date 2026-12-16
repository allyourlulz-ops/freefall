//! OS-neutral decisions for the Windows tray app.
//!
//! The Win32 shell lives in `win::tray`; everything that decides what the app
//! says, what it persists and how it starts the bundled brain is here so it is
//! tested on any OS.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Settings {
    pub onboarded: bool,
    pub demo: bool,
}

/// `onboarded=1` and `demo=1`, one per line. Anything else is off.
pub fn parse_settings(text: &str) -> Settings {
    let mut s = Settings::default();
    for line in text.lines() {
        match line.trim() {
            "onboarded=1" => s.onboarded = true,
            "demo=1" => s.demo = true,
            _ => {}
        }
    }
    s
}

pub fn render_settings(s: Settings) -> String {
    format!(
        "onboarded={}\ndemo={}\n",
        u8::from(s.onboarded),
        u8::from(s.demo),
    )
}

pub fn load_settings(path: &Path) -> Settings {
    std::fs::read_to_string(path)
        .map(|text| parse_settings(&text))
        .unwrap_or_default()
}

pub fn save_settings(path: &Path, s: Settings) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::write(path, render_settings(s)).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// What the tray app starts when the user has finished the first run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrainCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Demo removes inherited provider keys and picks `fake:demo`; no network.
    pub demo: bool,
    pub log: PathBuf,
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
pub fn brain_command(
    exe: &Path,
    demo: bool,
    port: u16,
    python_override: Option<PathBuf>,
    log: PathBuf,
) -> Result<BrainCommand, String> {
    let bundled = exe
        .parent()
        .and_then(Path::parent)
        .map(|install| install.join("brain").join("python").join("python.exe"));
    let program = match bundled {
        Some(p) if p.is_file() => p,
        other => python_override
            .filter(|p| p.is_file())
            .ok_or_else(|| match other {
                Some(p) => format!(
                    "the bundled brain is missing at {}; reinstall Freefall",
                    p.display()
                ),
                None => "the bundled brain is missing; reinstall Freefall".into(),
            })?,
    };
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
    if demo {
        // Fake planner, fake decider and fake speech: no key, no network.
        args.extend(
            [
                "--provider",
                "fake:demo",
                "--decider",
                "fake",
                "--stt",
                "fake:",
            ]
            .map(String::from),
        );
    }
    Ok(BrainCommand {
        program,
        args,
        demo,
        log,
    })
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

    #[test]
    fn settings_round_trip_and_unknown_values_are_off() {
        let s = Settings {
            onboarded: true,
            demo: true,
        };
        assert_eq!(parse_settings(&render_settings(s)), s);
        assert_eq!(parse_settings("onboarded=yes\ndemo=0\n"), Settings::default());
        assert_eq!(parse_settings(""), Settings::default());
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

        let normal = brain_command(&exe, false, BRAIN_PORT, None, root.join("brain.log")).unwrap();
        assert_eq!(normal.program, python);
        assert!(!normal.demo);
        let has =
            |args: &[String], a: &str, b: &str| args.windows(2).any(|w| w[0].as_str() == a && w[1].as_str() == b);
        assert!(has(&normal.args, "--host", "127.0.0.1"));
        assert!(has(&normal.args, "--port", "8765"));
        assert!(!normal.args.iter().any(|a| a.as_str() == "--provider"));

        let demo = brain_command(&exe, true, 4567, None, root.join("brain.log")).unwrap();
        assert_eq!(demo.program, python);
        assert!(demo.demo);
        assert!(has(&demo.args, "--port", "4567"));
        assert!(has(&demo.args, "--provider", "fake:demo"));
        assert!(has(&demo.args, "--decider", "fake"));
        assert!(has(&demo.args, "--stt", "fake:"));
        assert!(!demo.args.iter().any(|a| a.contains("http")));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_bundled_brain_is_named() {
        let exe = std::env::temp_dir().join("freefall-no-install").join("bin").join("freefall-windows.exe");
        let err = brain_command(&exe, false, BRAIN_PORT, None, exe.with_extension("log")).unwrap_err();
        assert!(err.contains("bundled brain is missing"), "{err}");
        assert!(err.contains("reinstall Freefall"), "{err}");
    }

    #[test]
    fn demo_can_pick_a_free_loopback_port() {
        let port = free_port().unwrap();
        assert_ne!(port, 0);
    }
}
