//! Sandboxed Browser Automation Engine (Milestone 8).
//!
//! Enforces:
//! 1. Isolated Dedicated Profile: Runs with `--user-data-dir=~/.orion/browser_profile`.
//!    Personal cookies, passwords, and sessions are never accessible.
//! 2. Accessibility Tree Navigation: Reads the semantic AX tree, not screenshots.
//! 3. Two-Domain Boundary: External web content is strictly `Domain::Untrusted`.
//!    Indirect prompt injections in web pages cannot trigger tool actions.
//! 4. Capability Broker Gating: Navigation and web actions logged in SQLite `audit_log` (T2).

pub mod ax;
pub mod cdp;
pub mod driver;

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::browser::ax::AxSnapshot;
use crate::browser::driver::BrowserDriver;
use crate::error::Result;

/// Status summary of the sandboxed browser subsystem.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserStatus {
    pub is_active: bool,
    pub profile_path: String,
    pub current_url: String,
    pub browser_binary: Option<String>,
}

/// Coordinates sandboxed browser automation under Capability Broker supervision.
pub struct BrowserManager {
    driver: Arc<BrowserDriver>,
    history: Mutex<Vec<String>>,
    /// The page that was last loaded, kept so it can be read back without
    /// another network request.
    last_snapshot: Mutex<Option<AxSnapshot>>,
}

impl Default for BrowserManager {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserManager {
    pub fn new() -> Self {
        Self {
            driver: Arc::new(BrowserDriver::new()),
            last_snapshot: Mutex::new(None),
            history: Mutex::new(Vec::new()),
        }
    }

    /// Retrieve active status of the headless browser.
    ///
    /// This reads Orion's own state and nothing else. It used to call
    /// `current_snapshot()`, which re-navigates — an outbound HTTP request —
    /// so merely opening the browser panel sent a request even with actions
    /// turned off.
    pub async fn status(&self) -> BrowserStatus {
        let binary_path = driver::find_system_browser().map(|p| p.to_string_lossy().to_string());

        BrowserStatus {
            is_active: self.driver.is_running(),
            profile_path: self.driver.profile_path().to_string_lossy().to_string(),
            current_url: self.driver.loaded_url().await,
            browser_binary: binary_path,
        }
    }

    /// Navigate to a target web page and return its semantic Accessibility tree snapshot.
    pub async fn navigate(&self, url: &str) -> Result<AxSnapshot> {
        let snapshot = self.driver.navigate(url).await?;
        self.history.lock().await.push(url.to_string());
        // The page is kept so it can be shown again without another request.
        //
        // Before Phase 1 a navigation that had to be confirmed by the user
        // ran in the background and the panel never learned what it found,
        // because the only way to read the page was to fetch it again.
        *self.last_snapshot.lock().await = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// The page that was last loaded, without touching the network.
    ///
    /// This is a cache read, not a fetch: it makes no outbound request, so
    /// it needs no confirmation. It returns `None` when nothing has been
    /// loaded yet, which is the honest answer rather than a made-up page.
    pub async fn last_page(&self) -> Option<AxSnapshot> {
        self.last_snapshot.lock().await.clone()
    }

    /// Retrieve the current Accessibility tree snapshot.
    ///
    /// The page is not fetched again — the browser already has it, and
    /// its tree is read from the browser. The result is cached, so the
    /// panel can show the page again without another read.
    pub async fn snapshot(&self) -> Result<AxSnapshot> {
        let snapshot = self.driver.current_snapshot().await?;
        *self.last_snapshot.lock().await = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// Press an element on the page the browser is showing.
    ///
    /// The reference is one the browser's own accessibility tree gave,
    /// and it is resolved against the browser's DOM, so the thing
    /// pressed is the thing the reference named.
    ///
    /// The page is read again afterwards. A click usually changes what
    /// is on the screen, and a panel that still showed the old page
    /// would be showing the user something that is no longer there.
    /// The read is of the page the browser already has, so it makes no
    /// request; if it fails, the click still stands.
    pub async fn click(&self, element_ref: &str) -> Result<String> {
        let result = self.driver.click(element_ref).await;
        if result.is_ok() {
            self.refresh_page().await;
        }
        result
    }

    /// Type into an element on the page the browser is showing.
    ///
    /// The page is read again afterwards, for the same reason a click
    /// re-reads it: what the user sees afterwards is what the panel
    /// must show.
    pub async fn type_text(&self, element_ref: &str, text: &str) -> Result<String> {
        let result = self.driver.type_text(element_ref, text).await;
        if result.is_ok() {
            self.refresh_page().await;
        }
        result
    }

    /// Re-read the page the browser is showing, and cache it.
    ///
    /// A failure here is not fatal: the action that triggered it has
    /// already happened, and the panel can show the previous page until
    /// the next read succeeds.
    async fn refresh_page(&self) {
        if let Ok(snapshot) = self.driver.current_snapshot().await {
            *self.last_snapshot.lock().await = Some(snapshot);
        }
    }

    /// Close active session.
    pub async fn close(&self) -> Result<()> {
        self.driver.close().await
    }
}
