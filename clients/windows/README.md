# Freefall for Windows

The Windows client: the shared Rust core (`../core`) plus real Windows
backends. The installed app has two binaries:

- `freefall-windows` — the headless CLI, unchanged. It talks to the brain over
  the loopback WebSocket like the macOS app does.
- `freefall-tray` — the native tray app. The Start menu shortcut launches it;
  it runs the long-lived session and the same CLI stays available in `bin\`.

```
freefall-windows [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
                 [--mode dry-run|background|guide] [--private APP] [--seconds N]
freefall-windows --fake ...      # fake backends, any OS: nothing captured or touched
```

## Tray app and first run

One tray instance runs per signed-in user (a per-user mutex in the session
namespace). Starting Freefall again from Start opens the running instance's
Ask window; it does not start a second brain. The tray menu has typed **Ask…**,
**Status…**, **Set up…** (the onboarding page again, with the saved choices;
Continue restarts the brain the app started with the new model, decider or
keys), **Retry**, **Stop** and **Quit Freefall**. It also lists the displays
(`Display 1 (1920×1080)`, the chosen one checked) and up to eight running apps
(`Private: notepad`): picking one saves it and restarts the session with the
new scope. The tray tooltip, the menu's Status line, the Status window and the
Ask and Status summaries show the scope and recipient: `Screen → OpenAI`,
`Private: Safari → OpenAI`, `Shared with OpenAI when you ask` while idle, and
`Stays on this PC` when nothing leaves the PC.

On first launch, before any brain starts, the onboarding page has four tabs
(Agent, What is sent, Permissions, Voice) and an optional Practice page. The
Agent tab runs each agent CLI's own status command (through `freefall setup
--json`: categories only), picks the provider, the safety checker and the MCP
tunnel, and saves keys. It also has the Share pickers (each display found,
**Whole screen** and the running apps as **Private: NAME**): the picked
display and Private app go with `check` and `continue`. The What is sent tab
is a gate: Continue needs the
disclosure accepted for everyone who receives data. The Permissions tab lists
what applies on Windows. Voice keeps spoken replies off by default. The page
offers **Try Demo** on every tab and **Finish** on Practice:

- **Try Demo**: a scripted model on this PC with a simulated screen. It needs
  no API key, makes no network connection and dry-runs one request without
  posting input to any app. The Demo brain always runs as its own loopback
  child; it never borrows a separately started brain.
- **Continue** / **Finish**: starts the normal dry-run session with the picked
  provider, decider and speech to text. The CLI's `--mode drive` refusal is
  unchanged; this tray milestone does not enable Drive.
- **Quit**: exits without starting a brain.

Freefall stops only the brain child it started itself. That child exits when
the tray app quits or goes away (its stdin closes and
`FREEFALL_EXIT_WITH_APP=1` is set). A brain someone started separately on
127.0.0.1:8765 is used as is, is shown as "already running (not managed by
Freefall)", and keeps running when Freefall quits. The tray never kills or
restarts a brain it did not start. The user's settings and `brain.log` live
under `%LOCALAPPDATA%\Freefall`.

Esc twice and the tray's **Stop** stop the current task; **Retry** resends the
last request; **Quit** removes the tray icon and stops our brain child. The
CLI and `--fake` keep their existing behaviour.

### Models, keys and sharing

`settings.ini` holds `onboarded=1`, `demo=1`, the picked `provider`, `model`,
`decider`, `stt`, `voice` (spoken replies, off by default), `accepted` (who
the user agreed to), the MCP `tunnel` address, the shared `display` (1 = the
primary monitor, written only when it is not 1), the `private` app name and
the comma-separated `exclude` list of apps hidden from capture. Unknown
values are ignored. The tunnel token is never written there.

API keys are never in `settings.ini`: each is one generic credential in the
Windows Credential Manager, target `Freefall|<KEY>`, e.g. `Freefall|OPENAI_API_KEY`
(`credentials.rs`). The app hands saved keys only to the brain child it starts,
in that child's environment, with their names in `FREEFALL_APP_KEYS`. A brain
someone else started gets none of them, and the status summary says so.

The brain is started with `--provider` (the picked provider and model),
`--decider` (the picked safety checker: `local`, `openai:gpt-6-luna`,
`structured:<provider spec>` or `jev:...`) and `--stt` when one was picked;
Demo keeps `fake:demo`, `fake` and `fake:` and gets no key.

The first run sends the page the first-run text plus the setup catalog
(`firstRun` and `onboarding`: providers, decider choices, saved key names, the
disclosure, the settings so far, the displays (`displays`) and the running
apps (`apps`)). The page posts `check` with its choices;
the app runs the brain's `freefall setup --json` in the background (agent
categories, a trusted cloudflared, permissions and the tunnel check, no key in
its arguments) and posts `checks` (or `checksError`) for that selection. The
page can post `saveKey` and `forgetKey`; the app answers `keySaved`, never a
key value. `continue` may carry `settings` and the accepted recipients; the
app checks them again (a recipient not accepted asks for the disclosure
again), saves the tunnel token in the Credential Manager and starts the brain.
`freefall setup --json` (brain side, `src/freefall/setup.py`) reports the same
catalog with who receives data, the disclosure text, agent CLI categories and
the tunnel check, using names only.

## Look

The tray dialogs (first run, Ask and Status) are WebView2 windows hosting a
React 19 page from `clients/windows/ui`, built with Vite and Tailwind CSS v4
into `bin\ui\` and served from the `freefall://` custom protocol (WebView2
loads it as `http://freefall.localhost`). The typeface is Inter (SIL OFL),
bundled in `bin\fonts\`. The look is the Liquid Glass kit at
github.com/bilalgursen/liquid-glass, its WebGL2 engine copied verbatim: a
scene of a deep wall, four colour discs and a scrim; clear glass pills and
buttons that bend it; frosted panes for the first-run text and the summary;
and a status pill in the window header. The Windows app theme picks dark or
light (`FREEFALL_UI_THEME=dark|light` overrides it for one run). Motion
(`motion`, pinned 15.0.3, imported from `motion/react`; MIT, bundled into
`bin\ui\`) moves the page like the kit's own glass: the selected onboarding tab
is one lens that slides between the tabs on a spring (the kit's
`SPRINGS.slide`), a new page's title, line and panel arrive out of the kit's
swap blur (`glass-in`, 0.38 s), the voice switch's knob springs like the
kit's press and the status pill's dot eases to its new phase's colour.
`prefers-reduced-motion` makes each change instant.

The page and the tray app talk in JSON. The page posts `ready`, `ask`,
`demo`, `continue`, `saveKey`, `forgetKey`, `quit`, `close` and `drag`; the
tray app posts the status, the first-run text with the setup catalog
(`onboarding`) and the answer to a key (`keySaved`). Esc and Enter are handled in the page (Esc
quits the first run and closes Ask or Status; Enter continues the first run
and sends the Ask request), and dragging the header moves the window. The
windows are per-monitor DPI aware and rounded.

WebView2 is the Evergreen runtime: present on Windows 11, and installed on
Windows 10 by Microsoft Edge updates. The page makes no network requests;
the tray app passes `--disable-background-networking` and the other WebView2
switches that keep background traffic off (`FREEFALL_UI_BROWSER_ARGS` appends
extra switches for one run, as the MSI proof's debugging port does).

Dry-run is the default. Full screen is the default capture scope; `--private
APP` (the executable name, e.g. `notepad`) binds the session to the topmost
running instance of that app (pid plus process creation time). The client
prints what it shares before the first frame, and Windows draws its yellow
capture border around it while the run lasts. Esc twice stops everything.

Command results and replies go to stdout. The exit status is 0 when the task
is done, when you stopped it with Esc twice, or when there was no `--text`
(a connection check); 1 when the brain stopped the task, `--seconds` ran out
first or the run failed (no brain, for one), with the reason on stderr; 2 for bad arguments, including a blank
`--text`. The Linux client (`freefall-linux`) shares this runner.

If every build script fails on Windows with `LNK1104: cannot open file
...build_script_build-*.exe`, the checkout path is too long: files under
`clients\target` add about 130 characters, and the linker cannot open paths
over 260. Clone to a shorter path, or point Cargo at a short folder for the
session:

```powershell
$env:CARGO_TARGET_DIR = "C:\ft"
```

## What each part does

| Part | Windows API | Decisions (tested on any OS) |
|---|---|---|
| Process identity, window list | `OpenProcess` + `GetProcessTimes` (exited processes refused), `EnumWindows`, `IsWindowVisible`, `IsIconic`, `DWMWA_CLOAKED`, `DWMWA_EXTENDED_FRAME_BOUNDS` | `winlist.rs` |
| Displays and coordinates | `EnumDisplayMonitors`, `GetDpiForMonitor` (`MDT_EFFECTIVE_DPI`): monitors in global points with their own scale; re-read for every frame (a change closes the streams) | core `privacy.rs`, `gate.rs`; `win/capture.rs` |
| Capture, full screen | Windows.Graphics.Capture monitor item of the picked display, D3D11 staging readback, WIC JPEG; excluded apps' windows blacked out | `frame.rs` (crop, blacken, downscale to 1920 wide), core `gate.rs` (changed rect, 1 s heartbeat) |
| Capture, Private mode | one capture item per top-level window of the target, composited on black; no window or a failed window capture means no frame; `Frame.owner` is the target; the owner and start time are re-read before and after each read and sharing stops when the app exits, is replaced or is excluded | `frame.rs` (composite), `winlist.rs` (paint order, excluded bindings), core `privacy.rs`, `session.rs` |
| Accessibility | `IUIAutomation`, `ElementFromHandleBuildCache` on the target's windows, one cache request (control view, subtree) | `uia.rs` (`to_ax`, rect mapping, re-locating an element) |
| Secure fields | `IsPassword` cached; the value is never in the cache request and is read afterwards for plain fields only, never for a password field or under one; a password field is never acted on by element | `uia.rs` (`reads_value`, `plan_act`) |
| Act, background | `InvokePattern`, `TogglePattern`, `SelectionItemPattern`, `ExpandCollapsePattern`, `ValuePattern.SetValue`, `SetFocus`; raw lines as messages posted to the target's own windows (`WindowFromPoint` checked against the target; keys go to the target thread's focus window, or, when Windows reports none because the app is in the background, its caret window, active window, then topmost window). The pointer never moves. Shortcuts with modifiers need drive mode. | `uia.rs` (`plan_act`), `background.rs`, `winlist.rs` (`first_window`) |
| Act, drive | `SendInput`, every record tagged `EVENT_TAG` in `dwExtraInfo`; refused while the user holds left or right Shift, Ctrl, Alt or Win (keys the agent holds itself are left out); in Private mode every point and press must be on the target's window and keys go out only while it is in front; punctuation through `VkKeyScanExW` on the foreground layout | `keys.rs` (`drive`, `modifier_guard`, `require_on_target`) |
| Held keys and buttons | what the agent holds (`hold control`, `hold mouse`) is tracked and let go of on Esc twice, takeover, `release all`, a `SendInput` that Windows cuts short (including a character left half typed) and exit; `computer.input.nack` lists what was released | core `plan::Held`, `Input::release_all`; `keys.rs` |
| Esc twice, takeover | `WH_KEYBOARD_LL` and `WH_MOUSE_LL` on their own thread, never swallowing input; the session polls them between brain messages and before every command; if the hook loop fails (`GetMessageW` returns -1) the session stops as if Esc was pressed twice | `hooks.rs`, core `safety.rs`, `session.rs` (`poll_user`) |

Esc twice stops the session in every mode. Takeover (user input interrupting
the agent) applies while commands run or the agent holds a key or button,
and not in background or guide mode, as in the macOS app: the rest of the
batch never runs and held keys are let go.

Esc twice may not reach Freefall while a window running as administrator
has focus: Windows does not pass input meant for an elevated window to a
non-elevated process's hooks. Click a normal window first, or close the
terminal running `freefall-windows`. The client says so before the first frame.

Drive mode needs a consent UI the headless binary does not have, so
`freefall-windows` refuses `--mode drive` today (TODO in
`clients/core/src/runner.rs`). The drive fixes above are tested with fakes on
any OS and, on the Windows runner, by `tests/e2e_windows.rs`; none has run on
a real desktop yet.

The session sends `platform: "windows"` in `session.create`, so the brain plans
ctrl shortcuts (`cmd` is the Windows key there), the safety gate confirms
Shift+Delete and checks other combos for risk, and typed text goes through
the Windows shell deny rules.

Coordinates: the client is per-monitor DPI aware (v2). Displays report their
rect in global points and their own scale (`GetDpiForMonitor`), so a 150%
monitor and a 100% monitor share one coordinate space; the session sends
those points in `session.create`, plans regions, keep and hide rects in
points, and the Windows client converts them to pixels (`pt × scale`) at grab
time. Windows report their rects in global points too (the physical-pixel
rect converted through the monitor showing most of the window). Whole-display
sharing captures the picked display (`--display N`, the tray picker or the
setup page; default 1, the primary monitor). In Private mode `--private APP`
binds the topmost visible instance of that app. Monitors are re-read for
every frame: when one is added, removed, moved, resized or changes DPI the
capture streams close and a fresh one opens for the next frame; if the picked
display is gone the session gets no frame and never captures another display.

Frame change gate: the core gate (`clients/core/src/gate.rs`, the same
256×160 luma grid, threshold 6 and changed rect in frame pixels as the macOS
app) runs on every captured frame after downscaling. A frame with no change
is not sent (`Change::Quiet`); the first frame after a change carries the
changed rect in `changed_rect`, and a frame changed after more than 1 s
carries an empty rect as a heartbeat (the same picture). `--exclude-app NAME`
(repeatable) or the `exclude=` setting hides those apps: their visible
windows are blacked out in full-screen frames, and in Private mode an
excluded or vanished target stops sharing (the tray shows "Sharing stopped"
and why) instead of being sent.

## Tests

```
make test-windows      # every decision above, on any OS
make check-windows     # the real backends type-check for x86_64-pc-windows-msvc, warnings denied
make test-clients      # plus the real brain: tests/brain_platform.rs checks ctrl is planned for this client
```

`packaging/check-msi-tray.ps1` is the clean-install proof on an interactive
Windows 10 22H2 or Windows 11 x64 desktop. It installs the MSI, checks the
Start menu shortcut and the staged page, launches it, reads the first-run
explanation, checks the Agent page's model picker names who receives data and
its Share pickers (Whole screen, shares display 1),
that Continue waits for the disclosure to be accepted, steps through the
Permissions and Voice tabs (spoken replies off by default) and picks another
model to see the new recipient ask again, runs the offline Demo, proves one
tray instance, typed Ask, Status, Stop, Retry and Quit, checks Demo makes
only loopback connections and the status summary shows its sharing scope
(`Sharing: Stays on this PC`), starts a separate brain to prove it is used but
never owned, runs the installed CLI, and uninstalls. The dialogs are driven over the WebView2
DevTools protocol on a loopback port (`FREEFALL_UI_BROWSER_ARGS` adds
`--remote-debugging-port=9222` to the app's own WebView2 switches for that
run): the script reads the page text and clicks and types in its controls.

```
powershell -NoProfile -ExecutionPolicy Bypass -File clients/windows/packaging/check-msi-tray.ps1 `
  -Msi clients/windows/packaging/out/Freefall-0.2.0-x64.msi
```

The `msi` CI job runs it after building the MSI. It needs the interactive
runner desktop (the same one the Rust Windows E2E tests use).

`tests/e2e_windows.rs` runs on a real Windows desktop only (the
`windows-latest` CI job sets `FREEFALL_WINDOWS_E2E=1`): it starts the brain
with a scripted fake model and the fixture app (`src/bin/fixture.rs`: a Name
field, a Password field holding a known secret, a button), binds to the
fixture in Private mode, types into the field and presses the button through
UI Automation, and checks that the fixture saw the press, the secret never
appeared in any tree, every read and frame was the fixture's, a full-screen
frame is a JPEG of the primary display, and the hooks turn the user's Esc
twice into a stop while ignoring the agent's own tagged Esc.

## What has run on real Windows

On a Windows 10 22H2 (build 19045) x64 desktop, `cargo test --locked
--manifest-path clients/Cargo.toml -p freefall-windows` passes the
OS-neutral decisions and `tests/brain_platform.rs`; the four desktop tests
in `tests/e2e_windows.rs` skip until `FREEFALL_WINDOWS_E2E=1` is set.
`packaging/build-msi.ps1` built `Freefall-0.2.0-x64.msi`, and
`packaging/check-msi-tray.ps1` passed its clean-install proof there:
install, Start menu shortcut, first-run explanation, the Agent page's
model picker naming the recipient, Continue waiting for the disclosure
(and asking again when another model names a new recipient), the
Permissions and Voice tabs, no-key Demo, one tray instance, typed Ask and
Status, Stop, Retry, Quit stopping only its own brain child, a separate
brain used but never owned, the installed CLI and uninstall. The proof
passed again on the rebuilt MSI with the Motion-assisted page (sha256
`5A331756F45079D9C3AF3999947E505CE33AB1AC4CBA3FFC0371A961A013ADDC`): the
lens sliding between the onboarding tabs, the page arrivals, the voice
switch and the status dot all went through the same eight steps. The proof
passed again on the MSI with display sharing, the tray picker, change-gated
frames, exclusions and Private-mode checks (sha256
`2FC63785C0E8BFC6382DFFD25E6E7364242E679F1D183004599ADE78C8FAF932`): the
onboarding Agent page's Share pickers (**Whole screen**, shares display 1)
and the status summary's sharing scope line (`Sharing: Stays on this PC`),
with the new unit tests for the scope line, the exclusion and running-app
lists, `blacken` and the settings round trip, all went through the same
eight steps. The proof
drives the WebView2 pages over the WebView2 DevTools
protocol on a loopback port the tray app adds for that run
(`FREEFALL_UI_BROWSER_ARGS`), and reads the installed CLI's output, so it
does not need the .NET UI Automation client-side providers. The machine
needs the WebView2 Evergreen runtime (here 159.0.4402.55).

Still first tested on a real desktop by `FREEFALL_WINDOWS_E2E=1` (the
`windows-latest` CI job): capture (monitor and per-window, the first-frame
wait, resize handling), the WIC JPEG settings, the UIA cache request and
pattern calls, posted background messages, SendInput, the hooks, and the
fixture's element numbering. The OS-neutral modules listed above are fully
tested on any OS.

## Packaging

`packaging/build-msi.ps1` builds `Freefall-<version>-x64.msi` (WiX 5, pinned):
the release CLI and tray app in `bin\` (added to PATH), the tray dialogs'
page in `bin\ui\` (Node.js builds `clients/windows/ui` with `npm ci`,
`npm run typecheck` and `vite build`), the Inter typeface in `bin\fonts\` with its OFL licence, a
Start menu shortcut to `freefall-tray.exe`, a standalone CPython in
`brain\python\` checked against the SHA-256 you pass, the brain installed into
it from this checkout with its exactly pinned dependencies (wheels only), and
`freefall-brain.cmd` to start it on loopback. No path of the build machine
ships: the client is built with `--remap-path-prefix` for the checkout and
the cargo home, pip installs with `--no-compile`, `direct_url.json` and the
`Scripts\` launchers are removed, byte-code is compiled once with
`python -B -m compileall -f -s <stage> -p brain\python --invalidation-mode unchecked-hash`,
the brain runs with `-B`, and the build fails if any staged file still names
the checkout, the stage folder or the cargo home. It builds a file; it does
not sign, upload or publish. The `msi` CI job runs it and then
`packaging/check-msi-tray.ps1` when the `FREEFALL_PY_URL` and
`FREEFALL_PY_SHA256` repository variables are set.

```
pwsh clients/windows/packaging/build-msi.ps1 -PythonUrl <install_only archive URL> -PythonSha256 <hex>
```
