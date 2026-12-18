import { useState, useEffect, useMemo } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  IconGlobe,
  IconShield,
  IconRotateCw,
  IconCopy,
  IconCheck,
  IconZap,
  IconX,
  IconLock,
} from "./Icons";
import ActionConfirmation from "./ActionConfirmation";

/**
 * Strip the internal reference labels out of a page's semantic tree.
 *
 * The tree carries `[ref: e12]` markers so the model can target an
 * element. Those markers are Orion's own handles, and Orion's rules say
 * they never reach the user — so the panel shows the page's words and
 * keeps the handles to itself.
 */
function withoutReferences(text) {
  if (!text) return "";
  return String(text).replace(/\[ref:[^\]]*\]/g, "").replace(/[ \t]+$/gm, "");
}

/**
 * How an element is named to the user.
 *
 * The accessible name is what a person would call the control. When the
 * page gives no name, the role is the honest description.
 */
function elementLabel(element) {
  const name = (element?.name || "").trim();
  if (name) return name;
  const role = (element?.role || "element").trim();
  return role.charAt(0).toUpperCase() + role.slice(1);
}

/**
 * The browser panel.
 *
 * # WHAT THIS SHOWS
 *
 * Only what the browser has actually been asked for and has actually
 * returned. There is no sample page: the panel used to open on a page
 * of canned Yahoo Finance text with a made-up share price on it, which
 * looked exactly like a real reading and was not one. Now the panel
 * starts empty and says so, and it fills in only when the backend
 * reports a real page.
 *
 * The elements on the page come from the browser's own accessibility
 * tree, and pressing one is a real press: the reference is resolved
 * against the browser's DOM at the moment it happens, so a reference
 * that no longer resolves is an error rather than a click somewhere
 * else.
 */
export default function BrowserStudio({ isOpen, onClose, onInjectContextToChat }) {
  const [urlInput, setUrlInput] = useState("");
  const [page, setPage] = useState(null);
  const [pageHistory, setPageHistory] = useState([]);
  const [historyIndex, setHistoryIndex] = useState(-1);
  const [taskInput, setTaskInput] = useState("");
  const [loading, setLoading] = useState(false);
  const [copied, setCopied] = useState(false);
  const [statusMessage, setStatusMessage] = useState(null);
  // The element chosen to receive text, and the text itself.
  const [typeTarget, setTypeTarget] = useState("");
  const [typeText, setTypeText] = useState("");
  // A navigation is a network request, so the broker holds it for
  // approval. Before Phase 1 the browser navigated straight away and the
  // audit row for it never reached the database.
  const [pendingConfirmation, setPendingConfirmation] = useState(null);

  // Status info
  const [profilePath, setProfilePath] = useState("~/.orion/browser_profile");

  /**
   * Show a page the backend reported.
   *
   * A page is only ever set from something the backend read, so the
   * panel cannot show a page that was never loaded.
   */
  const applyPage = (snapshot, url) => {
    if (!snapshot) return false;
    setPage(snapshot);
    setStatusMessage(null);
    const target = url || snapshot.url;
    if (target) {
      setPageHistory((prev) => [...prev.slice(0, historyIndex + 1), target]);
      setHistoryIndex((prev) => prev + 1);
    }
    return true;
  };

  useEffect(() => {
    if (!isOpen) return;
    invoke("browser_status")
      .then((st) => {
        if (st?.profile_path) setProfilePath(st.profile_path);
      })
      .catch(() => {});
    // Whatever the browser already has, if anything. This is a cache
    // read: it asks the backend what was last loaded, and shows nothing
    // when the answer is "nothing".
    invoke("browser_last_page")
      .then((last) => {
        if (last) applyPage(last);
      })
      .catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isOpen]);

  const currentUrl = page?.url || "";

  const handleNavigate = async (target) => {
    let raw = (target || urlInput).trim();
    if (!raw) return;

    // If the user enters a search query instead of a URL, route it to a
    // search engine rather than treating it as a host name.
    let finalUrl = raw;
    if (!raw.startsWith("http://") && !raw.startsWith("https://")) {
      if (raw.includes(".") && !raw.includes(" ")) {
        finalUrl = `https://${raw}`;
      } else {
        finalUrl = `https://www.google.com/search?q=${encodeURIComponent(raw)}`;
      }
    }

    setLoading(true);
    setStatusMessage(null);

    try {
      const result = await invoke("browser_navigate", { url: finalUrl });
      // The command returns the page together with the broker's verdict.
      if (result?.confirmation) {
        // The navigation is waiting for the user. The page is *not*
        // loaded, so the panel says so instead of showing a stand-in.
        setPendingConfirmation({ ...result.confirmation, url: finalUrl });
        return;
      }
      if (!applyPage(result?.snapshot, finalUrl)) {
        setStatusMessage(`Nothing came back for ${finalUrl}.`);
      }
    } catch (e) {
      setStatusMessage(`Could not open ${finalUrl.replace(/^https?:\/\//, "")}: ${e}`);
    } finally {
      setLoading(false);
    }
  };

  /**
   * Read the page that the confirmed action left behind.
   *
   * The confirmation runs the action in the backend. The page it found
   * is kept there, so it can be read back without another request.
   */
  const loadConfirmedPage = async () => {
    try {
      const last = await invoke("browser_last_page");
      if (applyPage(last)) return;
    } catch {
      // Fall through to the honest message below.
    }
    setStatusMessage("The action was allowed, but there is nothing to show.");
  };

  /**
   * Press an element on the page.
   *
   * The reference is internal: it is sent to the backend and never
   * shown. The name the user sees is the element's accessible name.
   */
  const handleElementClick = async (element) => {
    setLoading(true);
    setStatusMessage(null);
    try {
      const result = await invoke("browser_click", {
        elementRef: element.ref_id,
        elementLabel: elementLabel(element),
      });
      if (result?.confirmation) {
        setPendingConfirmation(result.confirmation);
        return;
      }
      if (!applyPage(result?.page)) {
        await loadConfirmedPage();
      }
    } catch (e) {
      setStatusMessage(`Could not press ${elementLabel(element)}: ${e}`);
    } finally {
      setLoading(false);
    }
  };

  /**
   * Type into an element on the page.
   */
  const handleElementType = async () => {
    if (!typeTarget || !typeText) return;
    const element = (page?.interactive_refs || []).find(
      (ref) => ref.ref_id === typeTarget,
    );
    if (!element) return;

    setLoading(true);
    setStatusMessage(null);
    try {
      const result = await invoke("browser_type", {
        elementRef: element.ref_id,
        text: typeText,
        elementLabel: elementLabel(element),
      });
      if (result?.confirmation) {
        setPendingConfirmation(result.confirmation);
        return;
      }
      setTypeText("");
      if (!applyPage(result?.page)) {
        await loadConfirmedPage();
      }
    } catch (e) {
      setStatusMessage(`Could not type into ${elementLabel(element)}: ${e}`);
    } finally {
      setLoading(false);
    }
  };

  const handleBack = () => {
    if (historyIndex > 0) {
      const prevUrl = pageHistory[historyIndex - 1];
      setHistoryIndex(historyIndex - 1);
      setUrlInput(prevUrl);
      handleNavigate(prevUrl);
    }
  };

  const pageText = useMemo(
    () => withoutReferences(page?.semantic_tree_text || ""),
    [page],
  );

  const handleCopyPage = () => {
    navigator.clipboard.writeText(pageText);
    setCopied(true);
    setTimeout(() => setCopied(false), 1600);
  };

  const handleAnalyzeWithOrion = () => {
    if (!onInjectContextToChat) return;
    if (!page) {
      setStatusMessage("There is no page to analyse yet.");
      return;
    }
    const directive = taskInput.trim()
      ? `Addressing this request: "${taskInput.trim()}"`
      : "Provide a structured executive summary with key facts, numbers, and takeaways.";

    // The tree goes to the model with its references intact: the model
    // needs them to target an element. They are not part of what the
    // model is asked to say back.
    const promptText = `Please analyze the current webpage:\n\n**Title:** ${page.title || "Web Page"}\n**URL:** ${page.url || currentUrl}\n\n\`\`\`text\n${page.semantic_tree_text || ""}\n\`\`\`\n\n${directive}`;
    onInjectContextToChat(promptText);
    onClose();
  };

  if (!isOpen) return null;

  const interactive = page?.interactive_refs || [];

  return (
    <div className="email-modal-backdrop" onClick={onClose}>
      <div
        className="email-modal-dialog modern-browser-dialog"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
      >
        {/* Top Browser Header */}
        <div className="email-modal-header browser-top-header">
          <div className="email-header-title-wrap">
            <div className="email-header-icon-box browser-icon-box">
              <IconGlobe size={18} />
            </div>
            <div>
              <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
                <h3>Orion Browser</h3>
                <span className="browser-header-pill profile-pill" title="Private isolated profile directory">
                  <IconLock size={11} />
                  <span>Sandbox: {profilePath.split(/[\\/]/).pop() || "browser_profile"}</span>
                </span>
              </div>
              <p className="email-header-sub">
                Isolated sandbox session • Zero history or password tracking • Real-time AI extraction
              </p>
            </div>
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
            <button
              type="button"
              className="email-close-btn"
              onClick={onClose}
              title="Close browser (Esc)"
              aria-label="Close"
            >
              <IconX size={15} />
            </button>
          </div>
        </div>

        {/* Browser Omnibar & Navigation Controls */}
        <div className="modern-browser-nav-bar">
          <div className="modern-nav-buttons">
            <button
              type="button"
              className="modern-nav-btn"
              onClick={handleBack}
              disabled={historyIndex <= 0 || loading}
              title="Back"
            >
              ←
            </button>
            <button
              type="button"
              className="modern-nav-btn"
              onClick={() => handleNavigate(currentUrl)}
              disabled={loading || !currentUrl}
              title="Reload page"
            >
              <IconRotateCw size={13} className={loading ? "spin" : ""} />
            </button>
          </div>

          {/* Omnibar Input */}
          <form
            className="modern-omnibar-form"
            onSubmit={(e) => {
              e.preventDefault();
              handleNavigate(urlInput);
            }}
          >
            <div className="modern-omnibar-wrap">
              <IconShield size={13} className="text-emerald" />
              <input
                type="text"
                className="modern-omnibar-input"
                value={urlInput}
                onChange={(e) => setUrlInput(e.target.value)}
                placeholder="Enter web address or search query (e.g. 'mahindra stock price')..."
                disabled={loading}
              />
            </div>
            <button
              type="submit"
              className="modern-btn-go"
              disabled={loading}
            >
              {loading ? "Loading..." : "Go"}
            </button>
          </form>

          {/* Quick Shortcuts */}
          <div className="modern-quick-shortcuts">
            <button
              type="button"
              className="modern-shortcut-chip"
              onClick={() => {
                setUrlInput("https://finance.yahoo.com/quote/M&M.NS/");
                handleNavigate("https://finance.yahoo.com/quote/M&M.NS/");
              }}
            >
              Mahindra Stock
            </button>
            <button
              type="button"
              className="modern-shortcut-chip"
              onClick={() => {
                setUrlInput("https://www.google.com");
                handleNavigate("https://www.google.com");
              }}
            >
              Google
            </button>
            <button
              type="button"
              className="modern-shortcut-chip"
              onClick={() => {
                setUrlInput("https://en.wikipedia.org/wiki/Mahindra_%26_Mahindra");
                handleNavigate("https://en.wikipedia.org/wiki/Mahindra_%26_Mahindra");
              }}
            >
              Wikipedia
            </button>
          </div>
        </div>

        {/* Clean Web Canvas / Reader Pane */}
        <div className="modern-browser-content-pane">
          <div className="modern-page-header-row">
            <div>
              <h2 className="modern-page-title">
                {page ? page.title || "Web Page" : "No page loaded"}
              </h2>
              <div className="modern-page-url">{currentUrl || "—"}</div>
            </div>

            <div style={{ display: "flex", gap: "8px" }}>
              <button
                type="button"
                className="email-secondary-btn"
                onClick={handleCopyPage}
                disabled={!page}
                title="Copy page text to clipboard"
              >
                {copied ? (
                  <>
                    <IconCheck size={12} className="text-emerald" />
                    <span>Copied</span>
                  </>
                ) : (
                  <>
                    <IconCopy size={12} />
                    <span>Copy Text</span>
                  </>
                )}
              </button>

              <button
                type="button"
                className="modern-btn-analyze-primary"
                onClick={handleAnalyzeWithOrion}
                disabled={!page}
                title="Open in Orion Chat for deep AI analysis"
              >
                <IconZap size={13} />
                <span>Analyze with Orion</span>
              </button>
            </div>
          </div>

          {/* Status notification banner */}
          {statusMessage && (
            <div className="browser-status-banner">✦ {statusMessage}</div>
          )}

          {/* The elements the page's own tree named, and the actions on them. */}
          {interactive.length > 0 && (
            <div className="browser-element-bar">
              <div className="browser-element-head">
                <span>Elements on this page</span>
                <span className="browser-element-count">{interactive.length}</span>
              </div>
              <div className="browser-element-list">
                {interactive.map((element) => (
                  <div className="browser-element-row" key={element.ref_id}>
                    <span className="browser-element-role">{element.role}</span>
                    <span className="browser-element-name">
                      {elementLabel(element)}
                    </span>
                    <button
                      type="button"
                      className="modern-shortcut-chip"
                      onClick={() => handleElementClick(element)}
                      disabled={loading}
                      title={`Press ${elementLabel(element)}`}
                    >
                      Press
                    </button>
                  </div>
                ))}
              </div>

              <div className="browser-type-row">
                <select
                  className="browser-type-target"
                  value={typeTarget}
                  onChange={(e) => setTypeTarget(e.target.value)}
                  disabled={loading}
                >
                  <option value="">Choose an element to type into…</option>
                  {interactive.map((element) => (
                    <option key={element.ref_id} value={element.ref_id}>
                      {elementLabel(element)}
                    </option>
                  ))}
                </select>
                <input
                  type="text"
                  className="modern-task-input"
                  value={typeText}
                  onChange={(e) => setTypeText(e.target.value)}
                  placeholder="Text to type into the chosen element..."
                  disabled={loading || !typeTarget}
                />
                <button
                  type="button"
                  className="modern-task-submit"
                  onClick={handleElementType}
                  disabled={loading || !typeTarget || !typeText}
                >
                  <span>Type</span>
                </button>
              </div>
            </div>
          )}

          {/* Clean Reader Box */}
          <div className="modern-page-reader-scroll">
            {page ? (
              <pre className="modern-page-text">{pageText}</pre>
            ) : (
              <p className="modern-page-text">
                Nothing has been loaded yet. Enter an address above, and the
                page Orion actually reads will appear here. Orion does not
                show a page it has not read.
              </p>
            )}
          </div>

          {/* Interactive Action Bar */}
          <div className="modern-browser-task-bar">
            <input
              type="text"
              className="modern-task-input"
              value={taskInput}
              onChange={(e) => setTaskInput(e.target.value)}
              placeholder="Tell Orion what to extract or do on this page (e.g. 'What is the stock price and market cap?')..."
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  handleAnalyzeWithOrion();
                }
              }}
            />
            <button
              type="button"
              className="modern-task-submit"
              onClick={handleAnalyzeWithOrion}
              disabled={!page}
            >
              <IconZap size={13} />
              <span>Ask Orion</span>
            </button>
          </div>
        </div>
      </div>

      {/* The broker holds a navigation for the user, because it is an
          outbound network request. Nothing is fetched until they allow it. */}
      <ActionConfirmation
        confirmation={pendingConfirmation}
        onResolved={async ({ approved }) => {
          const waitingFor = pendingConfirmation;
          setPendingConfirmation(null);
          if (!approved) {
            setStatusMessage("You declined the action. Nothing was changed.");
            return;
          }
          await loadConfirmedPage(waitingFor?.url || currentUrl);
        }}
        onDismiss={() => {
          setPendingConfirmation(null);
          setStatusMessage("The action was not approved. Nothing was changed.");
        }}
      />
    </div>
  );
}
