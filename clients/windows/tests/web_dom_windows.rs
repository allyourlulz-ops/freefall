//! The opt-in browser DOM perception on a real Windows desktop, against a
//! local page in a separate Vivaldi (or Chrome, Edge or Chromium) profile.
//! The page is served on loopback; the browser is started with a loopback
//! Chrome DevTools endpoint and its own temporary profile. The bound page is
//! read through the endpoint, never another tab or profile, and is acted on
//! without the OS pointer. Chromium accessibility is also turned on through
//! UI Automation, so an ordinary UI Automation read sees the page's roles.
//!
//! This opens a browser window, so it only runs when
//! FREEFALL_WEB_DOM_FIXTURE=1 (set FREEFALL_WEB_DOM_BROWSER to override the
//! browser executable); elsewhere it returns at once.
#![cfg(windows)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, WindowInfo, element_table};
use freefall_client_core::protocol::DisplayInfo;
use freefall_windows::win::{self, probe};
use freefall_windows::winlist;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

const PAGE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Freefall DOM Fixture TOKEN</title>
<style>
body { font-family: sans-serif; margin: 18px; font-size: 14px; }
p, label, button, a { margin: 6px 0; }
#shadow-host { margin: 6px 0; }
</style>
</head>
<body>
<h1>Freefall DOM Fixture</h1>
<p>DOM perception fixture TOKEN</p>
<button id="send" aria-label="Send report" aria-description="Sends the report to the team">Send</button>
<a id="more-link" href="#more">More details</a><br>
<input id="search" type="text" aria-label="Search items" placeholder="Search items">
<label><input id="remember" type="checkbox" aria-label="Remember me"> Remember me</label>
<div id="shadow-host"></div>
<input id="password" type="password" aria-label="Password" value="hunter2">
<p id="status">Nothing yet</p>
<p id="typed">Nothing typed</p>
<script>
const root = document.getElementById('shadow-host').attachShadow({mode: 'open'});
const shadowButton = document.createElement('button');
shadowButton.setAttribute('aria-label', 'Inside shadow');
shadowButton.textContent = 'Inside shadow';
shadowButton.addEventListener('click', () => {
  document.getElementById('status').textContent = 'Clicked shadow';
});
root.appendChild(shadowButton);
document.getElementById('send').addEventListener('click', () => {
  document.getElementById('status').textContent = 'Clicked send report';
});
document.getElementById('search').addEventListener('input', (e) => {
  document.getElementById('typed').textContent = 'Typed: ' + e.target.value;
});
</script>
</body>
</html>
"##;

fn enabled() -> bool {
    if std::env::var("FREEFALL_WEB_DOM_FIXTURE").as_deref() != Ok("1") {
        eprintln!("skipped: set FREEFALL_WEB_DOM_FIXTURE=1 on a Windows desktop with a Chromium browser");
        return false;
    }
    true
}

fn browser_exe() -> PathBuf {
    if let Ok(path) = std::env::var("FREEFALL_WEB_DOM_BROWSER") {
        let path = PathBuf::from(path);
        assert!(path.is_file(), "FREEFALL_WEB_DOM_BROWSER is not a file: {}", path.display());
        return path;
    }
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(local) = &local {
        candidates.push(local.join(r"Vivaldi\Application\vivaldi.exe"));
    }
    candidates.push(PathBuf::from(r"C:\Program Files\Vivaldi\Application\vivaldi.exe"));
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\Vivaldi\Application\vivaldi.exe"));
    candidates.push(PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"));
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"));
    candidates.push(PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"));
    candidates.push(PathBuf::from(r"C:\Program Files\Chromium\Application\chrome.exe"));
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .expect("no Vivaldi, Chrome, Edge or Chromium executable found; set FREEFALL_WEB_DOM_BROWSER")
}

fn free_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{}", std::process::id(), nanos)
}

fn reply(stream: &mut TcpStream, body: &str, status: &str, content_type: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Serve the fixture page on loopback until `stop` is set.
fn serve(page: String) -> (u16, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the fixture server");
    listener.set_nonblocking(true).expect("nonblocking fixture server");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("/");
                    if path == "/favicon.ico" {
                        reply(&mut stream, "", "204 No Content", "image/x-icon");
                    } else {
                        reply(&mut stream, &page, "200 OK", "text/html; charset=utf-8");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
    });
    (port, stop)
}

fn kill(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

struct Browser {
    child: Child,
    profile: PathBuf,
    stop: Arc<AtomicBool>,
    pid: Option<u32>,
}

impl Drop for Browser {
    fn drop(&mut self) {
        kill(self.child.id());
        if let Some(pid) = self.pid
            && pid != self.child.id()
        {
            kill(pid);
        }
        let _ = self.child.wait();
        self.stop.store(true, Ordering::Relaxed);
        for _ in 0..30 {
            if std::fs::remove_dir_all(&self.profile).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn flatten<'a>(nodes: &'a [AxNode], out: &mut Vec<&'a AxNode>) {
    for n in nodes {
        out.push(n);
        flatten(&n.children, out);
    }
}

fn nodes(nodes: &[AxNode]) -> Vec<&AxNode> {
    let mut out = Vec::new();
    flatten(nodes, &mut out);
    out
}

fn dom_node<'a>(nodes: &[&'a AxNode], role: &str, title: &str) -> Option<&'a AxNode> {
    nodes.iter().copied().find(|n| {
        n.source == Some("dom")
            && n.backend_id.is_some()
            && n.role == role
            && n.title.as_deref() == Some(title)
    })
}

fn aria_node<'a>(nodes: &[&'a AxNode], role: &str, title: &str) -> Option<&'a AxNode> {
    nodes.iter().copied().find(|n| {
        n.source == Some("dom") && n.role == role && n.title.as_deref() == Some(title)
    })
}

fn has_text(nodes: &[AxNode], text: &str) -> bool {
    nodes.iter().any(|n| {
        n.title.as_deref() == Some(text)
            || n.label.as_deref() == Some(text)
            || n.value.as_deref() == Some(text)
            || has_text(&n.children, text)
    })
}

fn summary(nodes: &[AxNode]) -> Vec<String> {
    nodes
        .iter()
        .filter(|n| n.source == Some("dom"))
        .take(60)
        .map(|n| format!("{} {:?} backend={:?}", n.role, n.title, n.backend_id))
        .collect()
}

fn wait_window(token: &str, timeout: Duration) -> (isize, WindowInfo) {
    let wanted = format!("Freefall DOM Fixture {token}");
    let deadline = Instant::now() + timeout;
    loop {
        for (hwnd, w) in probe::windows() {
            if !w.on_screen || !winlist::is_chromium_class(&probe::class_name(probe::hwnd(hwnd))) {
                continue;
            }
            let title = probe::title(hwnd);
            if title.contains(&wanted) {
                return (hwnd, w);
            }
        }
        assert!(
            Instant::now() < deadline,
            "no Chromium window titled {wanted:?} appeared; windows: {:?}",
            probe::windows()
                .into_iter()
                .filter(|(_, w)| w.on_screen)
                .take(12)
                .map(|(h, _)| probe::title(h))
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn area(a: [f64; 4], b: [f64; 4]) -> f64 {
    let w = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let h = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
}

fn display_for(window: [f64; 4], displays: &[DisplayInfo]) -> DisplayInfo {
    displays
        .iter()
        .max_by(|a, b| {
            let ra = [a.origin[0], a.origin[1], a.width_pt, a.height_pt];
            let rb = [b.origin[0], b.origin[1], b.width_pt, b.height_pt];
            area(window, ra).total_cmp(&area(window, rb))
        })
        .expect("no display")
        .clone()
}

#[test]
fn the_bound_browser_page_is_read_and_acted_on_through_the_dom() {
    if !enabled() {
        return;
    }
    win::init().unwrap();
    let token = free_token();
    let page = PAGE.replace("TOKEN", &token);
    let (port, stop) = serve(page);
    let browser = browser_exe();
    let profile = std::env::temp_dir().join(format!("freefall-web-dom-{}", free_token()));
    std::fs::create_dir_all(&profile).unwrap();
    let url = format!("http://127.0.0.1:{port}/");
    let child = Command::new(&browser)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--disable-extensions",
            "--remote-debugging-port=0",
            "--window-size=1100,800",
            "--window-position=60,60",
            "--new-window",
        ])
        .arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("start {}: {e}", browser.display()));
    let mut proc = Browser {
        child,
        profile,
        stop,
        pid: None,
    };

    let (hwnd, info) = wait_window(&token, Duration::from_secs(30));
    let target = info.owner;
    proc.pid = Some(target.pid);
    eprintln!(
        "web dom fixture: window {hwnd} rect {:?} pid {} title {:?}",
        info.rect,
        target.pid,
        probe::title(hwnd)
    );
    for child in probe::child_windows(hwnd) {
        let class = probe::class_name(probe::hwnd(child));
        let mut r = RECT::default();
        // SAFETY: a plain read of a child window's rectangle.
        unsafe {
            let _ = GetWindowRect(probe::hwnd(child), &mut r);
        }
        eprintln!(
            "web dom fixture: child {child} class {class:?} rect [{},{},{},{}]",
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top
        );
    }
    let ports = win::dom::loopback_listeners(target.pid);
    eprintln!("web dom fixture: target listeners {ports:?}");
    for port in &ports {
        eprintln!(
            "web dom fixture: port {port} version {:?}",
            freefall_client_core::dom::devtools_version(*port, Duration::from_millis(400))
        );
    }
    for (h, w) in probe::windows().into_iter().filter(|(_, w)| w.on_screen).take(40) {
        let class = probe::class_name(probe::hwnd(h));
        if winlist::is_chromium_class(&class) {
            eprintln!(
                "web dom fixture: chromium window {h} pid {} title {:?} listeners {:?}",
                w.owner.pid,
                probe::title(h),
                win::dom::loopback_listeners(w.owner.pid)
            );
        }
    }
    let displays = win::capture::display_list();
    let display = display_for(info.rect, &displays);
    let region = [display.origin[0], display.origin[1], display.width_pt, display.height_pt];
    let frame = [
        info.rect[2].round().max(1.0) as u32,
        info.rect[3].round().max(1.0) as u32,
    ];
    let window_frame = freefall_client_core::dom::frame_rect(info.rect, region, frame)
        .expect("the bound window lies inside its display");
    eprintln!("web dom fixture: region {region:?} frame {frame:?} window frame {window_frame:?}");
    for port in &ports {
        let pages = freefall_client_core::dom::page_targets(*port, Duration::from_millis(500))
            .unwrap_or_else(|e| panic!("page targets error: {e}"));
        eprintln!("web dom fixture: pages {pages:?}");
        let page = freefall_client_core::dom::bound_page(&pages, &probe::title(hwnd))
            .unwrap_or_else(|| panic!("no bound page in {pages:?}"));
        eprintln!("web dom fixture: bound page {page:?}");
        let mut cdp = freefall_client_core::dom::Cdp::connect(*port, &page.ws_path, Duration::from_millis(500))
            .unwrap_or_else(|e| panic!("connect error: {e}"));
        let _ = cdp.call("Accessibility.enable", serde_json::json!({}), Duration::from_millis(800));
        let _ = cdp.call("DOM.enable", serde_json::json!({}), Duration::from_millis(800));
        let eval = cdp
            .call(
                "Runtime.evaluate",
                serde_json::json!({
                    "expression": freefall_client_core::dom::VIEWPORT_JS,
                    "returnByValue": true,
                    "awaitPromise": false
                }),
                Duration::from_millis(800),
            )
            .unwrap_or_else(|e| panic!("viewport evaluation error: {e}"));
        let vp_value = eval
            .get("result")
            .and_then(|r| r.get("value"))
            .unwrap_or(&serde_json::Value::Null);
        let vp = freefall_client_core::dom::Viewport::parse(vp_value);
        eprintln!(
            "web dom fixture: vp raw {vp_value} parsed {vp:?} rect {:?}",
            vp.and_then(|v| v.frame_rect(region, frame))
        );
        let metrics = cdp
            .call(
                "Runtime.evaluate",
                serde_json::json!({
                    "expression": "({screenX:window.screenX,screenY:window.screenY,outerWidth:window.outerWidth,outerHeight:window.outerHeight,screenLeft:window.screenLeft,screenTop:window.screenTop,innerWidth:window.innerWidth,innerHeight:window.innerHeight,devicePixelRatio:window.devicePixelRatio})",
                    "returnByValue": true,
                    "awaitPromise": false
                }),
                Duration::from_millis(800),
            )
            .unwrap_or_else(|e| panic!("metrics evaluation error: {e}"));
        eprintln!(
            "web dom fixture: page metrics {}",
            metrics.get("result").and_then(|r| r.get("value")).unwrap_or(&serde_json::Value::Null)
        );
        let snap = cdp
            .call(
                "DOMSnapshot.captureSnapshot",
                serde_json::json!({"computedStyles": [], "includePaintOrder": false, "includeDOMRects": true}),
                Duration::from_millis(800),
            )
            .unwrap_or_else(|e| panic!("DOM snapshot error: {e}"));
        eprintln!(
            "web dom fixture: snapshot keys {:?} documents {}",
            snap.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()),
            snap.get("documents").and_then(|v| v.as_array()).map_or(0, Vec::len)
        );
        let ax = cdp
            .call("Accessibility.getFullAXTree", serde_json::json!({}), Duration::from_millis(800))
            .unwrap_or_else(|e| panic!("AX tree error: {e}"));
        eprintln!(
            "web dom fixture: ax keys {:?} nodes {}",
            ax.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()),
            ax.get("nodes").and_then(|v| v.as_array()).map_or(0, Vec::len)
        );
        if let Some(vp) = vp {
            let mapped = freefall_client_core::dom::nodes_from_cdp(
                &ax,
                &snap,
                &vp,
                region,
                frame,
                window_frame,
                target,
            );
            eprintln!(
                "web dom fixture: mapped {:?}",
                mapped.as_ref().map(|(n, v)| (n.len(), *v))
            );
        }
        let mut probe_ax = win::ax::WinAx::new(false, true).unwrap();
        let _ = probe_ax.tree(target, region, frame);
        let mut uia_only = win::ax::WinAx::new(false, false).unwrap();
        if let Ok(tree) = uia_only.tree(target, region, frame) {
            for n in nodes(&tree) {
                if n.role == "document"
                    || n.role == "window"
                    || n.title.as_deref() == Some("Send report")
                    || n.title.as_deref() == Some("Search items")
                {
                    eprintln!(
                        "web dom fixture: uia role {} title {:?} rect {:?} source {:?} backend {:?}",
                        n.role, n.title, n.rect, n.source, n.backend_id
                    );
                }
            }
        }
        let r = freefall_client_core::dom::read_page(
            &mut cdp,
            Duration::from_millis(800),
            region,
            frame,
            window_frame,
            target,
        );
        match &r {
            Ok((n, v, vp)) => eprintln!("web dom fixture: direct read {} nodes, view {v:?}, vp {vp:?}", n.len()),
            Err(e) => panic!("direct read error: {e}"),
        }
    }

    let mut ax = win::ax::WinAx::new(false, true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(35);
    let tree = loop {
        match ax.tree(target, region, frame) {
            Ok(tree) if dom_node(&nodes(&tree), "button", "Send report").is_some() => break tree,
            Ok(tree) => eprintln!("web dom fixture: no DOM rows yet: {:?}", summary(&tree)),
            Err(e) => eprintln!("web dom fixture: tree failed: {e}"),
        }
        assert!(Instant::now() < deadline, "the bound page's DOM rows never arrived");
        std::thread::sleep(Duration::from_millis(500));
    };

    // DOM roles, names, ARIA text, shadow DOM and semantic locators.
    let all = nodes(&tree);
    let send = dom_node(&all, "button", "Send report").expect("the send button");
    eprintln!("web dom fixture: send {send:?}");
    assert_eq!(send.label.as_deref(), Some("Sends the report to the team"));
    assert_eq!(send.locator.as_deref(), Some(r#"role=button[name="Send report"]"#));
    assert!(send.backend_id.is_some(), "a DevTools row carries its backend node");
    let more = dom_node(&all, "link", "More details").expect("the link");
    assert_eq!(more.locator.as_deref(), Some(r#"role=link[name="More details"]"#));
    let search = dom_node(&all, "field", "Search items").expect("the search field");
    assert_eq!(search.placeholder.as_deref(), Some("Search items"));
    assert_eq!(search.locator.as_deref(), Some(r#"role=textbox[name="Search items"]"#));
    let remember = dom_node(&all, "checkbox", "Remember me").expect("the checkbox");
    assert_eq!(remember.locator.as_deref(), Some(r#"role=checkbox[name="Remember me"]"#));
    let shadow = dom_node(&all, "button", "Inside shadow").expect("the shadow DOM button");
    assert_eq!(shadow.locator.as_deref(), Some(r#"role=button[name="Inside shadow"]"#));
    assert!(has_text(&tree, &format!("Freefall DOM Fixture {token}")), "the page's own text is read");
    assert!(has_text(&tree, "Nothing yet"), "the status text is read");
    assert!(
        !all.iter().any(|n| n.title.as_deref() == Some("Password") || n.value.as_deref() == Some("hunter2")),
        "the password field is never listed: {:?}",
        summary(&tree)
    );
    assert!(!has_text(&tree, "hunter2"), "the password value is never read");
    assert!(all.iter().all(|n| n.owner == Some(target)), "only the bound app's nodes");

    // The brain's numbered element table keeps the DOM rows and locators.
    let (table, _) = element_table(&tree, target, frame);
    let send_row = table
        .iter()
        .find(|e| e.source.as_deref() == Some("dom") && e.title.as_deref() == Some("Send report"))
        .unwrap_or_else(|| panic!("no DOM send button in {table:?}"));
    assert_eq!(send_row.role, "button");
    assert_eq!(send_row.label.as_deref(), Some("Sends the report to the team"));
    assert_eq!(send_row.locator.as_deref(), Some(r#"role=button[name="Send report"]"#));
    assert!(send_row.n.is_some());
    assert!(
        !table.iter().any(|e| e.title.as_deref() == Some("Password") || e.value.as_deref() == Some("hunter2")),
        "the password field is never in the table"
    );
    let search_row = table
        .iter()
        .find(|e| e.source.as_deref() == Some("dom") && e.title.as_deref() == Some("Search items"))
        .unwrap_or_else(|| panic!("no DOM search field in {table:?}"));

    // Acting on the element table's row clicks the page's own button.
    let via = ax.act(target, send_row, &AxAction::Press).expect("press the page's send button");
    assert!(matches!(via, "dom-press" | "ax-press"), "pressed through {via}");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Ok(tree) = ax.tree(target, region, frame)
            && has_text(&tree, "Clicked send report")
        {
            break;
        }
        assert!(Instant::now() < deadline, "the page's button handler never ran");
        std::thread::sleep(Duration::from_millis(250));
    }

    // Typing into the page's field through the element table updates it.
    let via = ax
        .act(target, search_row, &AxAction::Insert("hello".into()))
        .expect("type into the page's search field");
    assert!(matches!(via, "dom-insert" | "ax-value" | "ax-insert"), "typed through {via}");
    let deadline = Instant::now() + Duration::from_secs(12);
    let after_insert = loop {
        if let Ok(tree) = ax.tree(target, region, frame) {
            let search = dom_node(&nodes(&tree), "field", "Search items");
            if search.and_then(|n| n.value.as_deref()) == Some("hello") || has_text(&tree, "Typed: hello") {
                break tree;
            }
        }
        assert!(Instant::now() < deadline, "the page's field never took the typed text");
        std::thread::sleep(Duration::from_millis(250));
    };
    let after_insert_nodes = nodes(&after_insert);
    let search_now = dom_node(&after_insert_nodes, "field", "Search items").expect("the search field after typing");
    assert_eq!(search_now.value.as_deref(), Some("hello"));
    assert!(!has_text(&after_insert, "hunter2"), "the password value is still never read");

    // UI Automation was turned on for the bound Chromium window: an ordinary
    // UIA read now finds the page's button and its ARIA locator, with the
    // same on-screen rectangle as the DOM row.
    let mut uia = win::ax::WinAx::new(false, false).unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    let uia_send = loop {
        if let Ok(tree) = uia.tree(target, region, frame)
            && let Some(button) = aria_node(&nodes(&tree), "button", "Send report")
        {
            break button.clone();
        }
        assert!(Instant::now() < deadline, "UI Automation never saw the page's button");
        std::thread::sleep(Duration::from_millis(250));
    };
    assert_eq!(uia_send.source, Some("dom"));
    assert_eq!(uia_send.locator.as_deref(), Some(r#"role=button[name="Send report"]"#));
    for (uia_rect, dom_rect) in uia_send.rect.iter().zip(send.rect) {
        assert!(
            (*uia_rect - dom_rect).abs() <= 8,
            "UIA rect {:?} does not match the DOM rect {:?}",
            uia_send.rect,
            send.rect
        );
    }
    eprintln!("web dom fixture: passed with {}", browser.display());
}
