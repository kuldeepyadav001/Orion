import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { IconShield, IconAlertTriangle, IconCheck, IconX } from "./Icons";

/**
 * The confirmation prompt for a capability that needs the user's approval.
 *
 * # WHY THIS EXISTS
 *
 * The capability broker decides on its own whether an action is safe enough
 * to run (T0, T1) or whether the user has to approve it first (T2, T3).
 * Before Phase 1 the broker was never consulted by the desktop commands, so
 * nothing ever asked the user, and the ticket that the broker issued was
 * returned as a plain description that never ran anything.
 *
 * This component is the other half of that fix: it shows what the broker
 * wants to do, in plain words, and asks.
 *
 * # EXACTLY ONCE
 *
 * The ticket is claimed on the backend under a lock, so a double click, or
 * two windows answering the same ticket, cannot run the action twice. The
 * second attempt is refused by the backend and reported here.
 */

const TIER_LABEL = {
  T2: "Destructive action",
  T3: "System-level action",
  BLOCKED: "Blocked action",
};

export default function ActionConfirmation({
  confirmation,
  onResolved,
  onDismiss,
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);
  // The step currently being approved.
  //
  // A multi-step plan is approved one step at a time: the backend runs
  // the step the user allowed and hands back the next one, and the same
  // dialog asks about that. The step the user is looking at is local
  // state, because it changes without the parent knowing.
  const [step, setStep] = useState(null);

  // A new confirmation replaces whatever was being asked about.
  const current = step ?? confirmation;

  if (!current) return null;

  const { ticket_id: ticketId, tier, prompt } = current;

  const resolve = async (approved) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      if (approved) {
        const outcome = await invoke("broker_confirm_ticket", { ticketId });
        // The backend says another step of the same plan needs its own
        // approval. The dialog stays open and asks about that one.
        if (outcome?.status === "step_approved") {
          setStep({
            ticket_id: outcome.ticket_id,
            tier: outcome.tier,
            prompt: outcome.prompt,
            success_message: current.success_message,
            failure_message: current.failure_message,
          });
          return;
        }
        setStep(null);
        onResolved?.({
          approved: true,
          result: outcome?.result ?? String(outcome ?? ""),
        });
      } else {
        await invoke("broker_reject_ticket", { ticketId });
        setStep(null);
        onResolved?.({ approved: false, result: "You declined this action." });
      }
    } catch (e) {
      // The refusal is real and must be shown. A ticket that was already
      // used, or that expired, says so.
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className="email-modal-backdrop"
      style={{ zIndex: 1200 }}
      role="presentation"
      onClick={onDismiss ? () => onDismiss() : undefined}
    >
      <div
        className="email-modal-dialog"
        role="alertdialog"
        aria-modal="true"
        aria-label="Confirm action"
        onClick={(e) => e.stopPropagation()}
        style={{ maxWidth: "520px" }}
      >
        <div className="modern-browser-header">
          <div className="modern-browser-header-left">
            <div
              className="modern-browser-icon-wrap"
              style={{ background: "rgba(245, 158, 11, 0.15)", color: "#f59e0b" }}
            >
              <IconShield size={16} />
            </div>
            <div>
              <div className="modern-browser-title">
                {TIER_LABEL[tier] || "Confirm this action"}
              </div>
              <div className="modern-browser-subtitle">
                Orion needs your permission before it acts on your computer.
              </div>
            </div>
          </div>
          <div className="modern-browser-header-actions">
            {onDismiss ? (
              <button
                type="button"
                className="email-close-btn"
                onClick={onDismiss}
                aria-label="Close"
              >
                <IconX size={15} />
              </button>
            ) : null}
          </div>
        </div>

        <div style={{ padding: "20px 22px", display: "flex", flexDirection: "column", gap: "14px" }}>
          <div
            style={{
              display: "flex",
              gap: "10px",
              alignItems: "flex-start",
              padding: "12px 14px",
              borderRadius: "10px",
              background: "rgba(245, 158, 11, 0.08)",
              border: "1px solid rgba(245, 158, 11, 0.25)",
              color: "#fbbf24",
              fontSize: "13px",
              lineHeight: 1.5,
            }}
          >
            <IconAlertTriangle size={15} />
            <pre
              style={{
                margin: 0,
                fontFamily: "inherit",
                whiteSpace: "pre-wrap",
                wordBreak: "break-word",
              }}
            >
              {prompt}
            </pre>
          </div>

          <div
            style={{
              fontSize: "11px",
              color: "var(--text-dim)",
              display: "flex",
              alignItems: "center",
              gap: "6px",
            }}
          >
            <span
              style={{
                fontWeight: 700,
                padding: "2px 6px",
                borderRadius: "5px",
                background: "rgba(245, 158, 11, 0.18)",
                color: "#fbbf24",
              }}
            >
              {tier}
            </span>
            <span>
              This action runs once, and only if you allow it. Every decision is
              written to the audit trail.
            </span>
          </div>

          {error ? (
            <div
              style={{
                padding: "8px 12px",
                borderRadius: "8px",
                background: "rgba(239, 68, 68, 0.12)",
                border: "1px solid rgba(239, 68, 68, 0.3)",
                color: "#fca5a5",
                fontSize: "12px",
              }}
            >
              {error}
            </div>
          ) : null}

          <div style={{ display: "flex", gap: "8px", justifyContent: "flex-end" }}>
            <button
              type="button"
              className="email-secondary-btn"
              onClick={() => resolve(false)}
              disabled={busy}
            >
              Deny
            </button>
            <button
              type="button"
              className="email-done-btn"
              onClick={() => resolve(true)}
              disabled={busy}
              style={{ display: "inline-flex", alignItems: "center", gap: "6px" }}
            >
              <IconCheck size={13} />
              <span>{busy ? "Working..." : "Allow once"}</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
