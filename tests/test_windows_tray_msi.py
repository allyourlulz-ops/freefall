"""The Windows MSI installs the tray app, its Start menu shortcut and the CLI."""

import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WXS = ROOT / "clients/windows/packaging/Freefall.wxs"
BUILD = ROOT / "clients/windows/packaging/build-msi.ps1"
CHECK = ROOT / "clients/windows/packaging/check-msi-tray.ps1"
CI = ROOT / ".github/workflows/ci.yml"


def test_the_start_menu_shortcut_launches_the_tray_not_the_cli():
    text = WXS.read_text(encoding="utf-8")
    assert 'Id="ProgramMenuFolder"' in text
    assert 'Id="StartMenuShortcut"' in text
    assert 'Name="Freefall"' in text
    assert "freefall-tray.exe" in text
    assert "freefall-windows.exe" not in text.split("<!-- One Start menu entry")[1]
    assert 'Description="Launch Freefall from the Windows tray"' in text
    assert '<ComponentRef Id="StartMenuShortcut" />' in text


def test_the_msi_builds_and_stages_both_binaries():
    text = BUILD.read_text(encoding="utf-8")
    assert "--bin freefall-windows --bin freefall-tray" in text
    assert "freefall-tray.exe" in text
    assert 'Copy-Item -LiteralPath (Join-Path $Root "clients\\target\\release\\freefall-tray.exe")' in text


def test_the_msi_builds_the_tray_ui_with_node_and_stages_it():
    build = BUILD.read_text(encoding="utf-8")
    assert "npm.cmd ci --no-audit --no-fund" in build
    assert "npm.cmd run typecheck" in build
    assert "npm.cmd run build" in build
    assert '$Ui = Join-Path $Root "clients\\windows\\ui"' in build
    assert 'Join-Path $Stage "bin\\ui"' in build
    assert (ROOT / "clients/windows/ui/package-lock.json").is_file()
    package = json.loads((ROOT / "clients/windows/ui/package.json").read_text(encoding="utf-8"))
    assert package["dependencies"]["react"] == "19.3.1"
    assert package["devDependencies"]["tailwindcss"] == "4.3.5"
    assert package["dependencies"]["@ui-sdk/react"] == "0.1.0-beta.13"
    assert package["dependencies"]["motion"] == "15.0.3"
    lock = json.loads((ROOT / "clients/windows/ui/package-lock.json").read_text(encoding="utf-8"))
    assert lock["packages"][""]["dependencies"]["motion"] == "15.0.3"
    assert lock["packages"]["node_modules/motion"]["version"] == "15.0.3"
    assert lock["packages"]["node_modules/framer-motion"]["version"] == "15.0.3"
    assert "node_modules/" in (ROOT / ".gitignore").read_text(encoding="utf-8")


def test_the_tray_ui_moves_with_liquid_glass_springs():
    app = (ROOT / "clients/windows/ui/src/app.tsx").read_text(encoding="utf-8")
    assert "from 'motion/react'" in app
    assert 'layoutId="onboarding-tab"' in app
    assert "visualDuration" in app
    assert "useReducedMotion" in app
    readme = (ROOT / "clients/windows/README.md").read_text(encoding="utf-8")
    assert "motion/react" in readme and "SPRINGS.slide" in readme


def test_the_tray_dialogs_are_webview2_windows_hosting_the_page():
    cargo = (ROOT / "clients/windows/Cargo.toml").read_text(encoding="utf-8")
    assert 'wry = "=0.58.2"' in cargo
    assert 'raw-window-handle = "=0.6.2"' in cargo
    web = (ROOT / "clients/windows/src/win/web.rs").read_text(encoding="utf-8")
    assert '"freefall".to_string()' in web
    assert "with_ipc_handler(handler)" in web
    assert "with_theme(" in web
    assert "--disable-background-networking" in web
    assert "FREEFALL_UI_BROWSER_ARGS" in web
    lock = (ROOT / "clients/Cargo.lock").read_text(encoding="utf-8")
    assert 'name = "wry"\nversion = "0.58.2"' in lock
    assert 'name = "raw-window-handle"\nversion = "0.6.2"' in lock
    readme = (ROOT / "clients/windows/README.md").read_text(encoding="utf-8")
    assert "WebView2" in readme and "React 19" in readme
    assert "clients/windows/ui" in readme and "bin\\ui" in readme


def test_ci_proves_the_clean_x64_msi_install():
    ci = CI.read_text(encoding="utf-8")
    assert "clients/windows/packaging/check-msi-tray.ps1" in ci
    check = CHECK.read_text(encoding="utf-8")
    for step in [
        "clean x64 MSI install",
        "Start menu launches",
        "Demo needs no key or network",
        "one instance per user",
        "Stop, Retry",
        "Quit stops only the child brain",
        "separately started brain",
        "clean uninstall",
    ]:
        assert step in check, step
    assert "msiexec.exe" in check
    assert "Get-NetTCPConnection" in check
    assert "fake:demo" in check
    assert "already running (not managed by Freefall)" in check
    assert "--fake --text" in check
    assert "ok=true" in check
    # The dialogs are WebView2 pages: the proof drives them over the loopback
    # DevTools protocol instead of Win32 edit and button controls.
    assert "FREEFALL_UI_BROWSER_ARGS" in check
    assert "$CdpPort = 9222" in check
    assert '"--remote-debugging-port=$CdpPort"' in check
    assert "Runtime.evaluate" in check
    assert "Invoke-PageClick" in check
    assert "Set-AskText" in check
    assert "EditControl" not in check
    assert "BM_CLICK" not in check
    # The proof reads the disclosure gate: Continue waits until the disclosure
    # is accepted, and a new recipient asks again.
    for needle in [
        "Data goes to OpenRouter",
        "Test-PageButton",
        "Click-Disclosure",
        "New since you last agreed: OpenAI.",
        "You agreed: Freefall may send to OpenAI.",
    ]:
        assert needle in check, needle


def test_the_windows_app_keeps_keys_in_the_credential_manager():
    creds = (ROOT / "clients/windows/src/credentials.rs").read_text(encoding="utf-8")
    assert 'TARGET_PREFIX: &str = "Freefall|"' in creds
    for call in ["CredWriteW", "CredReadW", "CredDeleteW", "CRED_TYPE_GENERIC", "CRED_PERSIST_LOCAL_MACHINE"]:
        assert call in creds, call
    cargo = (ROOT / "clients/windows/Cargo.toml").read_text(encoding="utf-8")
    assert "Win32_Security_Credentials" in cargo
    readme = (ROOT / "clients/windows/README.md").read_text(encoding="utf-8")
    assert "Windows Credential Manager" in readme and "Freefall|OPENAI_API_KEY" in readme
    assert "FREEFALL_APP_KEYS" in readme
    assert "an external brain" in readme or "A brain\nsomeone else started gets none of them" in readme


def test_the_windows_setup_rules_mirror_the_brain():
    sharing = (ROOT / "clients/windows/src/sharing.rs").read_text(encoding="utf-8")
    for name in ["OpenRouter", "OpenAI", "Anthropic", "Gemini", "DeepSeek", "Local", "ChatGPT plan", "Demo"]:
        assert f'name: "{name}"' in sharing, name
    for spec in ["structured:", "openai:gpt-6-luna", "jev:openrouter:typesafe/jev-1.14", "TYPESAFE_API_KEY"]:
        assert spec in sharing, spec
    assert "TUNNEL_ACCOUNT" in sharing and "FREEFALL_TUNNEL_TOKEN" in sharing
    assert "fn external_brain_note" in sharing
    setup = (ROOT / "src/freefall/setup.py").read_text(encoding="utf-8")
    for name in ["OpenRouter", "ChatGPT plan", "TYPESAFE_API_KEY"]:
        assert name in setup, name
    accounts = (ROOT / "src/freefall/accounts.py").read_text(encoding="utf-8")
    assert "MCP_AGENTS" in accounts and "cloudflared" in accounts and "tunnel_issue" in accounts


def test_the_msi_bundles_inter_for_the_tray_look():
    build = BUILD.read_text(encoding="utf-8")
    # The typeface is listed by literal path: a checkout whose path holds [ ]
    # must not be read as a wildcard.
    assert 'Get-ChildItem -LiteralPath (Join-Path $Here "fonts") -Filter "Inter-*.otf"' in build
    assert "OFL.txt" in build
    for name in ("Inter-Regular.otf", "Inter-Medium.otf", "Inter-SemiBold.otf"):
        assert (ROOT / "clients/windows/packaging/fonts" / name).is_file(), name
    readme = (ROOT / "clients/windows/README.md").read_text(encoding="utf-8")
    assert "Liquid Glass" in readme and "Inter" in readme


def test_windows_sharing_picks_a_display_or_private_app_and_shows_the_scope():
    sharing = (ROOT / "clients/windows/src/sharing.rs").read_text(encoding="utf-8")
    assert "pub fn menu_bar_title" in sharing
    assert '"Screen → {}"' in sharing
    assert '"Private: {a} → {}"' in sharing
    assert '"Shared with {} when you ask"' in sharing
    assert '"Private: only {a}, stays on this PC"' in sharing
    tray = (ROOT / "clients/windows/src/tray.rs").read_text(encoding="utf-8")
    assert "pub fn scope_title" in tray
    for line in ["display=", "private=", "exclude="]:
        assert line in tray, line
    win_tray = (ROOT / "clients/windows/src/win/tray.rs").read_text(encoding="utf-8")
    for needle in ["CMD_DISPLAY_BASE", "CMD_APP_BASE", "picker_displays", "picker_apps", "pick_scope"]:
        assert needle in win_tray, needle
    app = (ROOT / "clients/windows/ui/src/app.tsx").read_text(encoding="utf-8")
    for needle in ["displays?:", "apps?:", "Whole screen", "Private: {name}", "private: privateApp"]:
        assert needle in app, needle
    web = (ROOT / "clients/windows/src/win/web.rs").read_text(encoding="utf-8")
    assert '"displays": displays' in web and '"apps": apps' in web
    gate = (ROOT / "clients/core/src/gate.rs").read_text(encoding="utf-8")
    assert "pub struct FrameGate" in gate and "pub const THRESHOLD: i32 = 6" in gate
    privacy = (ROOT / "clients/core/src/privacy.rs").read_text(encoding="utf-8")
    assert "pub fn plan_capture_excluding" in privacy and "ExcludedTarget" in privacy
    check = CHECK.read_text(encoding="utf-8")
    for needle in ["Whole screen", "Shares display 1", "Sharing: Stays on this PC"]:
        assert needle in check, needle
    readme = (ROOT / "clients/windows/README.md").read_text(encoding="utf-8")
    for needle in ["--display N", "--exclude-app", "changed_rect", "Frame change gate", "Display 1 (1920×1080)"]:
        assert needle in readme, needle


def test_the_readme_names_the_tray_lifecycle():
    text = (ROOT / "clients/windows/README.md").read_text(encoding="utf-8")
    assert "freefall-tray" in text
    assert "Try Demo" in text
    assert "no API key" in text and "no network" in text
    assert "instance runs per signed-in user" in text
    assert "stops only the brain child it started" in text
