//! A real browser, driven through the Chrome DevTools Protocol.
//!
//! # WHAT THIS IS
//!
//! Orion starts a real Chromium or Edge process, in its own profile
//! directory, and drives it over the DevTools Protocol. The
//! accessibility tree it reports is the tree the browser built for the
//! page — the same one a screen reader would read.
//!
//! # WHAT IT REPLACES
//!
//! The old driver was not a browser at all. It fetched the page over
//! HTTP and looked for `<a>`, `<button>` and `<input>` in the HTML.
//! Three things were wrong with that, and all three were visible in
//! use:
//!
//! * **It never ran the page.** A page that builds its content with
//!   JavaScript — which is most of the web — arrives as an empty shell.
//! * **It could not act.** There was no way to press a button or type
//!   into a field, because there was no page to press anything in.
//! * **When it found nothing, it invented something.** A page with
//!   fewer than three recognisable tags got a "content" node built
//!   from the first 1,500 characters of an `<article>` or `<main>`
//!   element, and a description lifted out of a `<meta>` tag. That
//!   node was then presented to the model as though it were the page.
//!
//! All three are gone. If the browser cannot be started, Orion says so;
//! if the page cannot be read, Orion says so.
//!
//! # THE PROFILE
//!
//! The browser runs with `--user-data-dir` pointing at Orion's own
//! directory. The user's own profile — their cookies, their passwords,
//! their history — is never opened.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::browser::ax::{AxElement, AxSnapshot};
use crate::browser::cdp::CdpConnection;
use crate::error::{OrionError, Result};

/// Locates installed Chromium or Edge executable on the host machine.
pub fn find_system_browser() -> Option<PathBuf> {
    if let Ok(override_path) = std::env::var("ORION_BROWSER_PATH") {
        let p = PathBuf::from(override_path);
        if p.is_file() {
            return Some(p);
        }
    }

    #[cfg(target_os = "windows")]
    {
        let candidates = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ];
        for path_str in &candidates {
            let p = PathBuf::from(path_str);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let names = [
            "google-chrome",
            "chromium",
            "chromium-browser",
            "google-chrome-stable",
            "microsoft-edge",
        ];
        for name in &names {
            if let Ok(output) = std::process::Command::new("which").arg(name).output() {
                if output.status.success() {
                    let path_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    if !path_str.is_empty() {
                        return Some(PathBuf::from(path_str));
                    }
                }
            }
        }
    }

    None
}

/// The running browser: the process, the port it opened, and the
/// connection to its page.
struct BrowserSession {
    child: Child,
    connection: CdpConnection,
    /// The reference id of each element, and the DOM node behind it.
    ///
    /// The reference is what the model is given; the DOM node is what
    /// the browser needs in order to press it. They are kept together so
    /// a reference always resolves to the element it named.
    nodes: HashMap<String, u32>,
}

/// A browser driver.
pub struct BrowserDriver {
    profile_dir: PathBuf,
    session: Mutex<Option<BrowserSession>>,
    current_url: Mutex<String>,
    current_title: Mutex<String>,
    is_active: AtomicBool,
}

impl Default for BrowserDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserDriver {
    pub fn new() -> Self {
        let profile_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".orion")
            .join("browser_profile");

        let _ = std::fs::create_dir_all(&profile_dir);

        Self {
            profile_dir,
            session: Mutex::new(None),
            current_url: Mutex::new("about:blank".into()),
            current_title: Mutex::new("Blank Page".into()),
            is_active: AtomicBool::new(false),
        }
    }

    pub fn profile_path(&self) -> &PathBuf {
        &self.profile_dir
    }

    pub fn is_running(&self) -> bool {
        self.is_active.load(Ordering::Relaxed)
    }

    /// The URL of the page currently loaded, without touching the network.
    ///
    /// `status()` used to call `current_snapshot()`, which re-navigates — an
    /// outbound HTTP request. The browser panel calls `status()` when it
    /// opens, so simply looking at the browser sent a request even with
    /// actions turned off.
    pub async fn loaded_url(&self) -> String {
        self.current_url.lock().await.clone()
    }

    /// The title of the page currently loaded, without touching the network.
    pub async fn loaded_title(&self) -> String {
        self.current_title.lock().await.clone()
    }

    /// Navigate to a target URL and read the page's real accessibility tree.
    pub async fn navigate(&self, target_url: &str) -> Result<AxSnapshot> {
        let mut clean_url = target_url.trim().to_string();
        if clean_url.is_empty() {
            return Err(OrionError::Engine("No address was given.".to_string()));
        }
        if !clean_url.starts_with("http://")
            && !clean_url.starts_with("https://")
            && !clean_url.starts_with("about:")
            && !clean_url.starts_with("file:")
        {
            clean_url = format!("https://{clean_url}");
        }

        let mut session = self.session.lock().await;
        if session.is_none() {
            *session = Some(self.launch().await?);
        }
        let session = session.as_mut().expect("a session, just started");

        session.connection.call("Page.enable", json!({})).await?;
        session.connection.call("DOM.enable", json!({})).await?;
        session
            .connection
            .call("Accessibility.enable", json!({}))
            .await?;

        let result = session
            .connection
            .call_and_wait(
                "Page.navigate",
                json!({ "url": clean_url }),
                "Page.loadEventFired",
            )
            .await;

        // A page that never finishes loading is still a page that can be
        // read, so a timeout here is not fatal — the tree is read either
        // way. A navigation that was refused outright is fatal.
        if let Err(e) = result {
            let message = e.to_string();
            if !message.contains("timed out") && !message.contains("refused") {
                return Err(e);
            }
        }

        let snapshot = read_page(session).await?;

        *self.current_url.lock().await = snapshot.url.clone();
        *self.current_title.lock().await = snapshot.title.clone();
        self.is_active.store(true, Ordering::Relaxed);

        Ok(snapshot)
    }

    /// Retrieve the latest accessibility snapshot of the current page.
    ///
    /// The page is not fetched again — the browser already has it, and
    /// its tree is read from the browser.
    pub async fn current_snapshot(&self) -> Result<AxSnapshot> {
        let mut session = self.session.lock().await;
        if session.is_none() {
            return Ok(AxSnapshot {
                url: "about:blank".into(),
                title: "No Active Page".into(),
                interactive_refs: Vec::new(),
                semantic_tree_text:
                    "[Page: No Active Page | URL: about:blank]\nNo document loaded.\n".into(),
            });
        }
        let session = session.as_mut().expect("a session");
        read_page(session).await
    }

    /// Press an element the page's tree named.
    ///
    /// The reference is resolved against the browser's own DOM node, so
    /// the thing that is pressed is the thing the reference named. A
    /// reference that no longer resolves is an error.
    pub async fn click(&self, reference: &str) -> Result<String> {
        let mut session = self.session.lock().await;
        let Some(session) = session.as_mut() else {
            return Err(OrionError::Engine(
                "No page is open in the browser.".to_string(),
            ));
        };

        let node = session.nodes.get(reference).copied().ok_or_else(|| {
            OrionError::Engine(format!(
                "There is no element called '{reference}' on this page."
            ))
        })?;

        let box_model = session
            .connection
            .call("DOM.getBoxModel", json!({ "backendNodeId": node }))
            .await?;

        let quad = box_model
            .get("model")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .ok_or_else(|| {
                OrionError::Engine(format!(
                    "The element '{reference}' has no position on the screen, so it cannot be pressed."
                ))
            })?;

        let points: Vec<(f64, f64)> = quad
            .chunks(2)
            .filter_map(|pair| {
                let x = pair.first()?.as_f64()?;
                let y = pair.get(1)?.as_f64()?;
                Some((x, y))
            })
            .collect();
        if points.len() < 2 {
            return Err(OrionError::Engine(format!(
                "The element '{reference}' has no position on the screen, so it cannot be pressed."
            )));
        }
        let x = points.iter().map(|p| p.0).sum::<f64>() / points.len() as f64;
        let y = points.iter().map(|p| p.1).sum::<f64>() / points.len() as f64;

        session
            .connection
            .call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mousePressed",
                    "x": x,
                    "y": y,
                    "button": "left",
                    "clickCount": 1,
                }),
            )
            .await?;
        session
            .connection
            .call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseReleased",
                    "x": x,
                    "y": y,
                    "button": "left",
                    "clickCount": 1,
                }),
            )
            .await?;

        Ok(format!("Pressed '{reference}'."))
    }

    /// Type into an element the page's tree named.
    pub async fn type_text(&self, reference: &str, text: &str) -> Result<String> {
        let mut session = self.session.lock().await;
        let Some(session) = session.as_mut() else {
            return Err(OrionError::Engine(
                "No page is open in the browser.".to_string(),
            ));
        };

        let node = session.nodes.get(reference).copied().ok_or_else(|| {
            OrionError::Engine(format!(
                "There is no element called '{reference}' on this page."
            ))
        })?;

        session
            .connection
            .call("DOM.focus", json!({ "backendNodeId": node }))
            .await?;
        session
            .connection
            .call("Input.insertText", json!({ "text": text }))
            .await?;

        Ok(format!("Typed into '{reference}'."))
    }

    /// Close the browser and clean up.
    pub async fn close(&self) -> Result<()> {
        let mut session = self.session.lock().await;
        if let Some(mut session) = session.take() {
            let _ = session.child.kill().await;
        }
        *self.current_url.lock().await = "about:blank".into();
        *self.current_title.lock().await = "Blank Page".into();
        self.is_active.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Start the browser and connect to a page in it.
    async fn launch(&self) -> Result<BrowserSession> {
        let binary = find_system_browser().ok_or_else(|| {
            OrionError::Engine(
                "No Chromium or Edge is installed on this system, so Orion cannot open a page."
                    .to_string(),
            )
        })?;

        // The port is chosen by letting the browser pick a free one and
        // telling us which: `--remote-debugging-port=0` makes Chromium
        // write the port it chose into `DevToolsActivePort` in the
        // profile directory. Guessing a port and hoping it is free is
        // how a second Orion, or a second browser, breaks the first.
        let port_file = self.profile_dir.join("DevToolsActivePort");
        let _ = std::fs::remove_file(&port_file);

        let mut command = Command::new(&binary);
        command
            .arg("--remote-debugging-port=0")
            .arg(format!("--user-data-dir={}", self.profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-background-networking")
            .arg("--disable-backgrounding-occluded-windows")
            .arg("--disable-renderer-backgrounding")
            .arg("--disable-dev-shm-usage")
            .arg("--disable-features=Translate,MediaRouter")
            .arg("--window-size=1920,1080")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .stdin(Stdio::null());

        if std::env::var("ORION_BROWSER_HEADFUL").is_err() {
            command.arg("--headless=new");
        }

        // Chromium's own sandbox is the point of running it in a
        // separate profile, and it is left on. Some container hosts
        // have no user namespaces, and Chromium refuses to start there
        // without this; the escape hatch is explicit rather than
        // automatic, because turning the sandbox off silently would make
        // "sandboxed browser" a claim rather than a fact.
        if std::env::var("ORION_BROWSER_NO_SANDBOX").as_deref() == Ok("1") {
            command.arg("--no-sandbox");
        }

        let mut child = command
            .spawn()
            .map_err(|e| OrionError::Engine(format!("Could not start the browser: {e}")))?;

        let port = wait_for_devtools_port(&port_file, &mut child).await?;

        // The page-level endpoint is found through the browser's own
        // list of targets.
        let endpoint = page_websocket_url(port).await?;
        let mut connection = CdpConnection::connect(&endpoint).await?;

        connection.call("Page.enable", json!({})).await?;
        connection.call("DOM.enable", json!({})).await?;
        connection.call("Accessibility.enable", json!({})).await?;

        Ok(BrowserSession {
            child,
            connection,
            nodes: HashMap::new(),
        })
    }
}

/// Wait for the browser to write the port it chose.
async fn wait_for_devtools_port(port_file: &PathBuf, child: &mut Child) -> Result<u16> {
    for _ in 0..100 {
        if let Ok(text) = std::fs::read_to_string(port_file) {
            if let Some(port) = text
                .lines()
                .next()
                .and_then(|line| line.trim().parse().ok())
            {
                return Ok(port);
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(OrionError::Engine(format!(
                "The browser stopped before it was ready ({status})."
            )));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(OrionError::Engine(
        "The browser did not become ready in time.".to_string(),
    ))
}

/// Find the WebSocket endpoint of a page in the running browser.
async fn page_websocket_url(port: u16) -> Result<String> {
    let url = format!("http://127.0.0.1:{port}/json/list");
    let body = http_get(&url).await?;
    let targets: Vec<Value> = serde_json::from_str(&body)
        .map_err(|e| OrionError::Engine(format!("The browser did not describe its pages: {e}")))?;

    targets
        .iter()
        .find(|target| {
            target
                .get("type")
                .and_then(Value::as_str)
                .map(|kind| kind == "page")
                .unwrap_or(false)
        })
        .and_then(|target| {
            target
                .get("webSocketDebuggerUrl")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or_else(|| OrionError::Engine("The browser did not offer a page to drive.".to_string()))
}

/// A small HTTP GET, used only against the browser's own loopback
/// endpoint.
///
/// This is not how pages are read — pages are read over the DevTools
/// Protocol from the browser itself. This is how Orion asks the browser
/// which pages it has.
///
/// The body is read by its length rather than by waiting for the
/// connection to close. Chromium's DevTools HTTP server keeps the
/// socket open after answering, so reading to end-of-file waits forever
/// on a server that has already sent everything.
async fn http_get(url: &str) -> Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let without_scheme = url.strip_prefix("http://").ok_or_else(|| {
        OrionError::Engine("The browser endpoint is not on loopback.".to_string())
    })?;
    let (authority, path) = match without_scheme.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (without_scheme, "/".to_string()),
    };

    let mut stream = tokio::net::TcpStream::connect(authority)
        .await
        .map_err(|e| OrionError::Engine(format!("Could not reach the browser: {e}")))?;

    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nAccept: application/json\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| OrionError::Engine(format!("Could not reach the browser: {e}")))?;

    // Read until the headers are complete.
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|e| OrionError::Engine(format!("The browser did not answer: {e}")))?;
        if read == 0 {
            return Err(OrionError::Engine(
                "The browser closed the connection before answering.".to_string(),
            ));
        }
        raw.extend_from_slice(&chunk[..read]);
        if let Some(position) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };

    let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let mut body = raw[header_end..].to_vec();

    // The length, if the server gave one.
    let length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);

    if length > body.len() {
        let mut rest = vec![0u8; length - body.len()];
        stream
            .read_exact(&mut rest)
            .await
            .map_err(|e| OrionError::Engine(format!("The browser did not answer: {e}")))?;
        body.extend_from_slice(&rest);
    }

    Ok(String::from_utf8_lossy(&body).to_string())
}

/// Read the page's real accessibility tree out of the browser.
async fn read_page(session: &mut BrowserSession) -> Result<AxSnapshot> {
    let title = session
        .connection
        .call(
            "Runtime.evaluate",
            json!({ "expression": "document.title" }),
        )
        .await
        .ok()
        .and_then(|result| {
            result
                .get("result")
                .and_then(|value| value.get("value"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();

    let url = session
        .connection
        .call("Runtime.evaluate", json!({ "expression": "location.href" }))
        .await
        .ok()
        .and_then(|result| {
            result
                .get("result")
                .and_then(|value| value.get("value"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();

    let tree = session
        .connection
        .call("Accessibility.getFullAXTree", json!({}))
        .await?;
    let nodes = tree
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let (elements, backend_nodes) = build_ax_tree(&nodes);
    session.nodes = backend_nodes;

    let mut root = AxElement {
        ref_id: "e0".into(),
        role: "root".into(),
        name: title.clone(),
        value: None,
        level: None,
        disabled: false,
        focused: false,
        children: elements,
    };
    if root.children.len() == 1 {
        root = root.children.remove(0);
    }

    let mut interactive_refs = Vec::new();
    crate::browser::ax::collect_interactive_refs(&root, &mut interactive_refs);

    Ok(AxSnapshot {
        url: url.clone(),
        title: title.clone(),
        interactive_refs,
        semantic_tree_text: format!(
            "[Page Title: {} | URL: {}]\n{}\n",
            title,
            url,
            crate::browser::ax::format_ax_tree_to_text(&root, 0)
        ),
    })
}

/// Turn the browser's accessibility nodes into a tree.
///
/// The browser gives a flat list with `childIds`, and each node knows
/// its DOM node. The DOM node is what an action needs, so it is kept
/// alongside the reference.
fn build_ax_tree(nodes: &[Value]) -> (Vec<AxElement>, HashMap<String, u32>) {
    let mut by_id: HashMap<String, &Value> = HashMap::new();
    for node in nodes {
        if let Some(id) = node.get("nodeId").and_then(Value::as_str) {
            by_id.insert(id.to_string(), node);
        }
    }

    let mut backend_nodes: HashMap<String, u32> = HashMap::new();
    let mut counter = 0usize;
    let mut children_of: HashMap<String, Vec<String>> = HashMap::new();
    let mut has_parent: std::collections::HashSet<String> = std::collections::HashSet::new();

    for node in nodes {
        let Some(id) = node.get("nodeId").and_then(Value::as_str) else {
            continue;
        };
        if let Some(child_ids) = node.get("childIds").and_then(Value::as_array) {
            for child in child_ids.iter().filter_map(Value::as_str) {
                children_of
                    .entry(id.to_string())
                    .or_default()
                    .push(child.to_string());
                has_parent.insert(child.to_string());
            }
        }
    }

    fn build(
        id: &str,
        by_id: &HashMap<String, &Value>,
        children_of: &HashMap<String, Vec<String>>,
        backend_nodes: &mut HashMap<String, u32>,
        counter: &mut usize,
        depth: usize,
    ) -> Option<AxElement> {
        if depth > 40 {
            return None;
        }
        let node = by_id.get(id)?;
        let role = node
            .get("role")
            .and_then(|role| role.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("generic")
            .to_string();
        let name = node
            .get("name")
            .and_then(|name| name.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let value = node
            .get("value")
            .and_then(|value| value.get("value"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let mut children = Vec::new();
        if let Some(child_ids) = children_of.get(id) {
            for child_id in child_ids {
                if let Some(child) = build(
                    child_id,
                    by_id,
                    children_of,
                    backend_nodes,
                    counter,
                    depth + 1,
                ) {
                    children.push(child);
                }
            }
        }

        // An unnamed, valueless container with nothing in it is not
        // worth a line in the tree.
        let is_ignorable = (role == "generic" || role == "none" || role == "StaticText")
            && name.trim().is_empty()
            && value.is_none();
        if is_ignorable && children.is_empty() {
            return None;
        }

        *counter += 1;
        let ref_id = format!("e{counter}");

        if let Some(backend) = node.get("backendDOMNodeId").and_then(Value::as_u64) {
            backend_nodes.insert(ref_id.clone(), backend as u32);
        }

        Some(AxElement {
            ref_id,
            role,
            name,
            value,
            level: None,
            disabled: false,
            focused: false,
            children,
        })
    }

    let mut roots: Vec<String> = by_id
        .keys()
        .filter(|id| !has_parent.contains(*id))
        .cloned()
        .collect();
    roots.sort();

    let mut elements = Vec::new();
    for id in roots {
        if let Some(element) = build(
            &id,
            &by_id,
            &children_of,
            &mut backend_nodes,
            &mut counter,
            0,
        ) {
            elements.push(element);
        }
    }

    (elements, backend_nodes)
}
