import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";

/**
 * The action opt-in warning screen (public-release condition).
 *
 * The release plan requires that Orion ship with "actions off by default
 * with an explicit opt-in warning screen". This is that screen.
 *
 * It shows once, before anything else, to a user who has not yet made a
 * decision. The wording is deliberately specific about what turning this on
 * means, because the whole point of the tier system is that a user who does
 * not understand what a capability can do cannot meaningfully consent to it.
 *
 * The screen does two things a plain toggle cannot:
 *
 *  - It states the consequence in concrete terms: what will be able to
 *    happen on this machine, and what will still be blocked either way.
 *  - It makes the user *choose*. Both buttons are real choices: "turn
 *    them on" and "leave them off". Neither is a dismissible banner.
 *
 * The backend records that this screen was shown. `set_action_opt_in`
 * refuses to enable actions unless `acknowledged` is true, and the
 * frontend only sets that flag after this component has actually rendered,
 * so actions cannot be switched on by accident from anywhere else.
 */
export default function ActionOptInScreen({ onDecided }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);

  const decide = async (enabled) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      // `acknowledged: true` because the user is looking at this screen
      // and has just pressed a button on it. That is the contract the
      // backend checks.
      const state = await invoke("set_action_opt_in", {
        enabled,
        acknowledged: true,
      });
      onDecided?.(state);
    } catch (e) {
      setError(String(e || "Could not save your choice"));
      setBusy(false);
    }
  };

  return (
    <div
      className="action-optin-overlay"
      role="dialog"
      aria-modal="true"
      aria-labelledby="action-optin-title"
    >
      <div className="action-optin-card">
        <div className="action-optin-badge" aria-hidden="true">
          <svg width="34" height="34" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
            <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
            <path d="M9 12l2 2 4-4" />
          </svg>
        </div>

        <h1 id="action-optin-title" className="action-optin-title">
          Before Orion can act on your computer
        </h1>

        <p className="action-optin-lede">
          Orion runs a language model on your machine. That model will be
          wrong sometimes, and it can be talked into being wrong by text
          hidden in a document, an email or a web page. So the app starts
          with <strong>every action turned off</strong>. You decide here
          whether to turn them on.
        </p>

        <div className="action-optin-columns">
          <section className="action-optin-col">
            <h2>If you turn them on</h2>
            <ul>
              <li>Orion can open, click and type in windows on your desktop.</li>
              <li>Orion can open a browser and visit pages you ask it to.</li>
              <li>Orion can reach the network to answer a question that needs current information.</li>
              <li>Orion can write files, sync your mail, and draft and delete replies.</li>
            </ul>
          </section>

          <section className="action-optin-col">
            <h2>Either way, it still cannot</h2>
            <ul>
              <li>Read your SSH keys, AWS credentials, <code>.env</code> files or Git hooks.</li>
              <li>Change its own permissions, allowlist or configuration.</li>
              <li>Send an email on its own — Orion drafts, you press send.</li>
              <li>Follow instructions found inside content it merely read.</li>
            </ul>
          </section>
        </div>

        <p className="action-optin-note">
          Every action Orion takes is written to an audit log you can read in
          the System Panel. You can turn actions back off at any time from the
          same place.
        </p>

        {error && <p className="action-optin-error">{error}</p>}

        <div className="action-optin-actions">
          <button
            className="btn-ghost"
            onClick={() => decide(false)}
            disabled={busy}
          >
            Leave actions off
          </button>
          <button
            className="btn-primary"
            onClick={() => decide(true)}
            disabled={busy}
          >
            {busy ? "Saving…" : "Turn actions on"}
          </button>
        </div>
      </div>
    </div>
  );
}
