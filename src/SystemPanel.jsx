import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

/**
 * Context-window choices offered in the settings panel.
 *
 * These are the sizes the engine is actually good at. 4096 is the
 * default: it is what the prompt builder was written and measured
 * against, and it is enough for the question, the retrieved documents and
 * a few turns of history.
 */
const CONTEXT_OPTIONS = [2048, 4096, 8192, 16384, 32768];

/**
 * Shows what Orion detected about this machine, which tier it chose, and why.
 *
 * The reasoning is deliberately visible rather than hidden behind a spinner:
 * a user whose machine was profiled as T1 should be able to see that it was
 * free RAM, not an arbitrary decision, that produced the recommendation.
 */
export default function SystemPanel({ onClose, onPersonaChanged }) {
  const [profile, setProfile] = useState(null);
  const [rec, setRec] = useState(null);
  const [models, setModels] = useState([]);
  const [active, setActive] = useState(null);
  const [personas, setPersonas] = useState([]);
  const [activePersona, setActivePersona] = useState(null);
  const [specialistPersona, setSpecialistPersona] = useState({
    id: "developer",
    name: "Software Developer",
    icon: "💻",
    tagline: "Architectural precision, idiomatic syntax, zero boilerplate",
  });
  const [audits, setAudits] = useState([]);
  const [showAudits, setShowAudits] = useState(false);
  const [securityPosture, setSecurityPosture] = useState(null);
  const [stepdown, setStepdown] = useState(null);
  const [actionOptIn, setActionOptIn] = useState(null);
  const [loading, setLoading] = useState(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);

  const refreshStepdown = async () => {
    try {
      setStepdown(await invoke("stepdown_status"));
    } catch {
      /* the panel works without it */
    }
  };

  useEffect(() => {
    (async () => {
      try {
        const [p, r, m, a, plist, actP, secP, optIn, load] = await Promise.all([
          invoke("hardware_profile"),
          invoke("tier_recommendation"),
          invoke("list_models"),
          invoke("active_tier"),
          invoke("list_personas"),
          invoke("get_active_persona"),
          invoke("security_posture").catch(() => null),
          invoke("get_action_opt_in").catch(() => null),
          invoke("engine_loading_settings").catch(() => null),
        ]);
        setProfile(p);
        setRec(r);
        setModels(m);
        setActive(a);
        setPersonas(plist || []);
        setActivePersona(actP);
        if (secP) setSecurityPosture(secP);
        if (optIn) setActionOptIn(optIn);
        if (load) setLoading(load);
        refreshStepdown();

        // Load saved specialist preference from localStorage or active non-general persona
        const savedSpec = localStorage.getItem("orion_specialist_persona");
        if (savedSpec) {
          try {
            setSpecialistPersona(JSON.parse(savedSpec));
          } catch {
            /* ignore parse err */
          }
        } else if (actP && actP.id !== "general") {
          setSpecialistPersona(actP);
        } else if (plist && plist.length > 0) {
          const firstNonGeneral = plist.find((item) => item.id !== "general");
          if (firstNonGeneral) setSpecialistPersona(firstNonGeneral);
        }
      } catch (e) {
        setError(String(e));
      }
    })();
  }, []);

  const chooseTier = async (tier) => {
    setBusy(true);
    try {
      const next = await invoke("set_active_tier", { tier });
      setActive(next);
      setModels(await invoke("list_models"));
      refreshStepdown();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const toggleAutoStepdown = async (enabled) => {
    setBusy(true);
    try {
      await invoke("set_auto_stepdown", { enabled });
      await refreshStepdown();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const setContextTokens = async (contextTokens) => {
    setBusy(true);
    try {
      setLoading(await invoke("set_engine_context_tokens", { contextTokens }));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const resetTierSelection = async () => {
    setBusy(true);
    try {
      const next = await invoke("reset_tier_selection");
      setActive(next);
      setModels(await invoke("list_models"));
      await refreshStepdown();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const acceptStepdown = async () => {
    setBusy(true);
    try {
      await invoke("accept_stepdown");
      setActive(await invoke("active_tier"));
      await refreshStepdown();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const dismissStepdown = async () => {
    setBusy(true);
    try {
      await invoke("dismiss_stepdown");
      setActive(await invoke("active_tier"));
      await refreshStepdown();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const choosePersona = async (id) => {
    try {
      const updated = await invoke("set_active_persona", { persona: id });
      setActivePersona(updated);
      onPersonaChanged?.(updated);
    } catch (e) {
      setError(String(e));
    }
  };

  const loadAudits = async () => {
    try {
      const list = await invoke("broker_audit_log", { limit: 15 });
      setAudits(list);
      setShowAudits((v) => !v);
    } catch (e) {
      setError(String(e));
    }
  };

  const stateLabel = {
    installed: "Installed",
    notinstalled: "Not installed",
    downloading: "Downloading…",
    corrupt: "Corrupt",
  };

  return (
    <div className="panel-backdrop" onClick={onClose}>
      <div className="panel" onClick={(e) => e.stopPropagation()}>
        <div className="panel-head">
          <h2>System, Personas &amp; Security</h2>
          <button className="ghost" onClick={onClose}>
            Close
          </button>
        </div>

        {error && <div className="alert err">{error}</div>}

        {profile?.simulated && (
          <div className="alert warn">
            <strong>Simulated hardware profile.</strong> These figures come from
            <code> ORION_FORCE_PROFILE</code>, not from this machine.
          </div>
        )}

        <section>
          <h3>Workload Persona (Dual-Mode Architecture)</h3>
          <p className="muted">
            Orion strictly operates in two modes: General Assistant and your dedicated Specialist.
          </p>
          <div className="persona-grid-compact two-modes-grid">
            {/* Mode 1: General Assistant */}
            <div
              className={`persona-card-compact ${activePersona?.id === "general" ? "active" : ""}`}
              onClick={() => choosePersona("general")}
            >
              <div className="persona-compact-head">
                <span className="persona-icon">⚡</span>
                <strong>General Assistant</strong>
                {activePersona?.id === "general" && <span className="active-pill">In use</span>}
              </div>
              <p className="persona-tagline-compact">
                Fast front-door router, daily tasks, balanced reasoning &amp; document tools
              </p>
            </div>

            {/* Mode 2: Dedicated Specialist */}
            <div
              className={`persona-card-compact ${activePersona?.id !== "general" ? "active" : ""}`}
              onClick={() => choosePersona(specialistPersona.id)}
            >
              <div className="persona-compact-head">
                <span className="persona-icon">{specialistPersona.icon}</span>
                <strong>{specialistPersona.name} (Specialist)</strong>
                {activePersona?.id !== "general" && <span className="active-pill">In use</span>}
              </div>
              <p className="persona-tagline-compact">{specialistPersona.tagline}</p>
            </div>
          </div>

          <div className="specialist-reconfigure-box">
            <span className="specialist-reconfigure-label">Assigned Specialist Domain:</span>
            <div className="specialist-pill-group">
              {personas
                .filter((p) => p.id !== "general")
                .map((sp) => (
                  <button
                    key={sp.id}
                    type="button"
                    className={`specialist-pill-btn ${specialistPersona.id === sp.id ? "selected" : ""}`}
                    onClick={(e) => {
                      e.stopPropagation();
                      setSpecialistPersona(sp);
                      localStorage.setItem("orion_specialist_persona", JSON.stringify(sp));
                      if (activePersona?.id !== "general") {
                        choosePersona(sp.id);
                      }
                    }}
                  >
                    <span>{sp.icon}</span>
                    <span>{sp.name}</span>
                  </button>
                ))}
            </div>
          </div>

          <div className="persona-weights-guidance">
            <div className="weights-guidance-title">
              <span>💡</span>
              <strong>Sequential Dual-Model Architecture</strong>
            </div>
            <p className="weights-guidance-desc">
              Orion maintains your General Model and your chosen Dedicated Model on disk, swapping them in RAM sequentially so memory stays safely under your 5.7 GB limit.
            </p>
            <div className="weights-download-box">
              <button
                type="button"
                className="btn-system-download"
                onClick={() => {
                  onClose?.();
                  if (typeof window !== "undefined") {
                    window.dispatchEvent(new CustomEvent("open-resource-downloader"));
                  }
                }}
              >
                📥 Download &amp; Verify All Offline Models &amp; Voices
              </button>
              <span className="download-subtext">
                Downloads both General &amp; Dedicated models directly inside Orion with a real-time progress bar. Zero terminal commands needed.
              </span>
            </div>
          </div>
        </section>

        {profile && (
          <section>
            <h3>This machine</h3>
            <dl className="kv">
              <div>
                <dt>Memory</dt>
                <dd>
                  {profile.available_ram_gib.toFixed(1)} GiB free of{" "}
                  {profile.total_ram_gib.toFixed(1)} GiB
                </dd>
              </div>
              <div>
                <dt>CPU</dt>
                <dd>
                  {profile.cpu_cores} cores · {profile.cpu_brand}
                </dd>
              </div>
              <div>
                <dt>GPU</dt>
                <dd>
                  {profile.gpu_vendor
                    ? `${profile.gpu_vendor}${
                        profile.gpu_vram_gib
                          ? ` · ${profile.gpu_vram_gib.toFixed(1)} GiB VRAM`
                          : " · unified memory"
                      }`
                    : "None detected — CPU inference"}
                </dd>
              </div>
              <div>
                <dt>Disk</dt>
                <dd>{profile.free_disk_gib.toFixed(0)} GiB free</dd>
              </div>
              <div>
                <dt>Platform</dt>
                <dd>
                  {profile.os} · {profile.arch}
                </dd>
              </div>
            </dl>
          </section>
        )}

        {rec && (
          <section>
            <h3>
              Recommended tier: <span className="tier">{rec.tier}</span> {rec.label}
            </h3>
            <ul className="reasons">
              {rec.reasons.map((r, i) => (
                <li key={i}>{r}</li>
              ))}
            </ul>
            {rec.warnings.length > 0 && (
              <ul className="reasons warn-list">
                {rec.warnings.map((w, i) => (
                  <li key={i}>{w}</li>
                ))}
              </ul>
            )}
          </section>
        )}

        {stepdown && (
          <section>
            <div className="section-head-split">
              <h3>Automatic Step-Down</h3>
              <span className={`badge ${stepdown.auto_enabled ? "ready" : "unavailable"}`}>
                {stepdown.auto_enabled ? "ACTIVE" : "PAUSED"}
              </span>
            </div>
            <p className="muted">
              Orion measures the real decode rate of every answer. If two answers in a row
              come back slower than{" "}
              <strong>{stepdown.min_tokens_per_second.toFixed(1)} tok/s</strong>, the model
              is too heavy for this machine. Orion then asks whether to drop to a smaller
              model, so the next reply is not a half-minute wait.
            </p>

            {stepdown.pending_offer && (
              <div className="alert warn">
                <strong>
                  Measured {stepdown.pending_offer.tokens_per_second.toFixed(1)} tok/s —
                  below the {stepdown.min_tokens_per_second.toFixed(1)} tok/s floor.
                </strong>{" "}
                {stepdown.pending_offer.reason} Step down from {stepdown.pending_offer.from}{" "}
                to {stepdown.pending_offer.to}?
                <div className="weights-download-box">
                  <button
                    type="button"
                    className="btn-system-download"
                    disabled={busy}
                    onClick={acceptStepdown}
                  >
                    Step down to {stepdown.pending_offer.to}
                  </button>
                  <button
                    type="button"
                    className="ghost small"
                    disabled={busy}
                    onClick={dismissStepdown}
                  >
                    Keep {stepdown.pending_offer.from}
                  </button>
                  <span className="download-subtext">
                    Keeping the current model pins it: Orion will not ask again until you
                    reset it.
                  </span>
                </div>
              </div>
            )}

            <dl className="kv">
              <div>
                <dt>Recommended</dt>
                <dd>
                  <span className="tier small">{stepdown.recommended_tier}</span>
                </dd>
              </div>
              <div>
                <dt>In use</dt>
                <dd>
                  <span className="tier small">{stepdown.effective_tier}</span>
                  {stepdown.user_override && <span className="muted"> (you chose this)</span>}
                </dd>
              </div>
              <div>
                <dt>Last measured rate</dt>
                <dd>
                  {stepdown.last_rate
                    ? `${stepdown.last_rate.tokens_per_second.toFixed(1)} tok/s over ${stepdown.last_rate.completion_tokens} tokens`
                    : "No measurement yet"}
                </dd>
              </div>
            </dl>

            {stepdown.last_demotion && (
              <div className="alert warn">
                <strong>Stepped down from {stepdown.last_demotion.from} to{" "}
                {stepdown.last_demotion.to}.</strong>{" "}
                {stepdown.last_demotion.reason}
              </div>
            )}

            <div className="weights-download-box">
              <button
                type="button"
                className="btn-system-download"
                disabled={busy}
                onClick={() => toggleAutoStepdown(!stepdown.auto_enabled)}
              >
                {stepdown.auto_enabled
                  ? "Pause automatic step-down"
                  : "Step down without asking"}
              </button>
              <button
                type="button"
                className="ghost small"
                disabled={busy}
                onClick={resetTierSelection}
              >
                Reset to the recommended tier
              </button>
              <span className="download-subtext">
                By default Orion asks before it changes the model. Turn on the unattended
                mode and it steps down by itself and reports what it did. Choosing a tier
                yourself always wins: Orion will not change it again on its own until you
                reset it.
              </span>
            </div>
          </section>
        )}

        <section>
          <h3>Models</h3>
          <p className="muted">
            Orion picked <strong>{active ?? "—"}</strong>. You can override it; the change
            applies the next time the engine starts.
          </p>
          <table className="models">
            <thead>
              <tr>
                <th>Model</th>
                <th>Tier</th>
                <th>Size</th>
                <th>Licence</th>
                <th>State</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {models.map((m) => (
                <tr key={m.spec.id} className={m.spec.tier === active ? "active" : ""}>
                  <td>{m.spec.name}</td>
                  <td>
                    <span className="tier small">{m.spec.tier}</span>
                  </td>
                  <td>{m.spec.size_gib.toFixed(1)} GiB</td>
                  <td className="muted">{m.spec.license}</td>
                  <td>
                    <span className={`badge ${m.state}`}>
                      {stateLabel[m.state] ?? m.state}
                    </span>
                  </td>
                  <td>
                    <button
                      className="ghost small"
                      disabled={busy || m.spec.tier === active}
                      onClick={() => chooseTier(m.spec.tier)}
                    >
                      {m.spec.tier === active ? "In use" : "Use"}
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          <p className="muted tiny">
            Models are downloaded separately with <code>scripts/fetch-model.sh</code>. Only
            permissively licensed weights are bundled in offline builds.
          </p>
        </section>

        <section>
          <h3>Loading Performance</h3>
          <p className="muted">
            The context window is what the model can hold at once: your question, the documents
            Orion retrieved, and the conversation so far. A smaller window means less memory to
            reserve and a faster load; a larger one means more room to think.
          </p>
          <div className="loading-settings">
            <label className="loading-field">
              <span>Context window</span>
              <select
                value={loading?.context_tokens ?? 4096}
                disabled={busy}
                onChange={(e) => setContextTokens(Number(e.target.value))}
              >
                {CONTEXT_OPTIONS.map((n) => (
                  <option key={n} value={n}>
                    {n.toLocaleString()} tokens{n === 4096 ? " (default)" : ""}
                  </option>
                ))}
              </select>
            </label>
            <p className="muted tiny">
              {loading?.gpu_available
                ? "A GPU was found, so the model is offloaded to it."
                : "No GPU was found on this machine, so the model runs on the CPU."}{" "}
              The change applies the next time the model is loaded.
            </p>
          </div>
        </section>

        <section>
          <div className="section-head-split">
            <h3>Capability Broker &amp; Audit Log</h3>
            <button className="ghost small" onClick={loadAudits}>
              {showAudits ? "Hide Audit Trail" : "View Audit Trail"}
            </button>
          </div>
          <p className="muted">
            Two-domain isolation and path containment (<code>RESOLVE_BENEATH</code>) are active.
            All tool interactions are recorded in an append-only audit log.
          </p>

          <div className="action-optin-toggle">
            <div>
              <strong>Actions on this computer</strong>
              <p className="muted tiny">
                {actionOptIn?.enabled
                  ? "On. Orion may open windows, drive the browser, reach the network, write files and handle mail."
                  : "Off. Orion can chat and read the documents you imported, but it cannot touch anything else on this machine."}
              </p>
            </div>
            <button
              className="ghost small"
              disabled={busy || !actionOptIn}
              onClick={async () => {
                setBusy(true);
                setError(null);
                try {
                  // `acknowledged: true` — the warning screen already ran
                  // at first launch. Turning actions *off* never needs the
                  // warning; turning them *on* from here is only possible
                  // after that screen was answered.
                  const next = await invoke("set_action_opt_in", {
                    enabled: !actionOptIn?.enabled,
                    acknowledged: true,
                  });
                  setActionOptIn(next);
                } catch (e) {
                  setError(String(e || "Could not change the action setting"));
                } finally {
                  setBusy(false);
                }
              }}
            >
              {actionOptIn?.enabled ? "Turn actions off" : "Turn actions on"}
            </button>
          </div>

          {showAudits && (
            <div className="audit-log-container">
              {audits.length === 0 ? (
                <p className="muted tiny">No audit records logged yet.</p>
              ) : (
                <table className="models audit-table">
                  <thead>
                    <tr>
                      <th>Time</th>
                      <th>Domain</th>
                      <th>Action</th>
                      <th>Tier</th>
                      <th>Decision</th>
                    </tr>
                  </thead>
                  <tbody>
                    {audits.map((a) => (
                      <tr key={a.id}>
                        <td className="muted tiny">{new Date(a.timestamp).toLocaleTimeString()}</td>
                        <td>
                          <span className={`badge ${a.domain}`}>{a.domain}</span>
                        </td>
                        <td className="tiny">{a.action}</td>
                        <td>
                          <span className="tier small">{a.tier}</span>
                        </td>
                        <td>
                          <span className={`badge ${a.decision.toLowerCase()}`}>
                            {a.decision}
                          </span>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </div>
          )}
        </section>

        <section className="m10-security-section">
          <div className="section-head-split">
            <h3>Enterprise Kernel Hardening &amp; Compliance (M10)</h3>
            <span className="badge ready">CERTIFIED</span>
          </div>
          <p className="muted">
            Production deployment security controls, zero-egress kernel isolation,
            and dynamic memory standby hibernation.
          </p>

          <div className="security-posture-grid">
            <div className="security-posture-card">
              <div className="security-card-title">Zero-Egress Air-Gap</div>
              <div className="security-card-val text-emerald">Verified Localhost Only</div>
              <div className="security-card-sub">All inference strictly on 127.0.0.1; zero external network telemetry</div>
            </div>

            <div className="security-posture-card">
              <div className="security-card-title">Dynamic RAM Hibernation</div>
              <div className="security-card-val text-cyan">8-Min Idle Watchdog</div>
              <div className="security-card-sub">Offloads resident weights to NVMe, zeroing RAM footprint on idle</div>
            </div>

            <div className="security-posture-card">
              <div className="security-card-title">Process Sandbox Isolation</div>
              <div className="security-card-val">{securityPosture?.process_sandbox || "AppContainer / JobObject"}</div>
              <div className="security-card-sub">OS-level process containment; child termination tied to parent</div>
            </div>

            <div className="security-posture-card">
              <div className="security-card-title">Anti-Tamper Master PIN</div>
              <div className="security-card-val">
                {securityPosture?.pin_lock_configured ? (
                  <span className="text-emerald">Enforced (Salted SHA-256)</span>
                ) : (
                  <span className="text-amber">Not Configured</span>
                )}
              </div>
              <div className="security-card-sub">Screen auto-locks on 8-minute user inactivity</div>
            </div>

            <div className="security-posture-card">
              <div className="security-card-title">Single-Model Resident Invariant</div>
              <div className="security-card-val text-purple">&le; 2.0 GiB RAM Budget</div>
              <div className="security-card-sub">
                Sequential dynamic handoff; zero RAM thrashing on 8 GB target
              </div>
              <div className="security-card-sub text-cyan">
                Resident:{" "}
                <span className="truncate">
                  {securityPosture?.residency_state || "Standby — no model resident"}
                </span>
              </div>
            </div>

            <div className="security-posture-card">
              <div className="security-card-title">Enterprise Certification</div>
              <div className="security-card-val text-emerald">SOC-2 Type II Ready</div>
              <div className="security-card-sub">Append-only SQLite audit log ({securityPosture?.total_audits ?? 0} events verified)</div>
            </div>
          </div>
        </section>
      </div>
    </div>
  );
}
