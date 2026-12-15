import { useCallback, useEffect, useRef, useState } from "react";
import Markdown from "react-markdown";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import SystemPanel from "./SystemPanel";
import DocumentList from "./DocumentList";
import DropZone from "./DropZone.jsx";
import Logo from "./Logo";
import VoiceButton from "./VoiceButton";
import OnboardingWizard from "./OnboardingWizard";
import ActionOptInScreen from "./ActionOptInScreen";
import CodeBlock from "./CodeBlock";
import { LockScreen, LockSettingsModal } from "./LockScreen";
import { ChatHistoryList } from "./ChatSidebar";
import DocumentCard from "./DocumentCard";
import EmailStudio from "./EmailStudio";
import BrowserStudio from "./BrowserStudio";
import DesktopAutomationStudio from "./DesktopAutomationStudio";
import ActionConfirmation from "./ActionConfirmation";
import AiOrb from "./AiOrb";
import {
  IconMessageSquare,
  IconLibrary,
  IconMail,
  IconGlobe,
  IconMonitor,
  IconMoreVertical,
  IconPaperclip,
  IconPlus,
  IconPencil,
  IconFileSpreadsheet,
  IconFileText,
  IconFilePdf,
  IconLock,
  IconShield,
  IconSettings,
  IconSend,
  IconZap,
  IconVolume2,
  IconVolumeX,
  IconCopy,
  IconCheck,
  IconRotateCw,
  IconSquare,
} from "./Icons";
import {
  extractDocBlock,
  enrichDocumentSpec,
  parseMarkdownTable,
  parseMarkdownSections,
  parseMarkdownDocument,
  compileDocumentFromSpec,
  buildExcelDocument,
  buildWordDocument,
  buildPdfDocument,
} from "./documentGenerator";

/**
 * Clean markdown, backticks, code blocks, and citations from text before speech synthesis.
 */
function cleanForSpeech(text) {
  if (!text) return "";
  return text
    .replace(/```[\s\S]*?```/g, "") // strip code blocks
    .replace(/`([^`]+)`/g, "$1") // inline code backticks
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1") // links -> title
    .replace(/\[(?:chunk|citation):[^\]]+\]/g, "") // strip citations
    .replace(/\[\d+\]/g, "") // strip numeric citation markers [1], [2]
    .replace(/^#+\s+/gm, "") // headings
    .replace(/[*_~]/g, "") // formatting
    .replace(/\s+/g, " ")
    .trim();
}

const FOLLOWUP_CHIPS = {
  developer: [
    "Explain architectural trade-offs & edge cases",
    "Show full production-ready code with types",
    "Analyze time and memory complexity benchmarks",
    "Compile this solution into an executive PDF report",
  ],
  researcher: [
    "Structure empirical findings into a comparison table",
    "Detail potential counterarguments & data boundaries",
    "Synthesize key strategic recommendations",
    "Compile this analysis into an executive PDF report",
  ],
  creative: [
    "Develop deeper character backstories & motives",
    "Enhance atmospheric worldbuilding & pacing",
    "Write an alternative dramatic resolution",
    "Compile this narrative into a formatted document",
  ],
  general: [
    "Compile this into an executive PDF report",
    "Break down into actionable implementation steps",
    "Format key metrics into a comparison table",
    "Explain technical trade-offs with an analogy",
  ],
};

const markdownComponents = {
  code(props) {
    const { children, className } = props;
    if (className && className.includes("orion-doc")) {
      return null;
    }
    const match = /language-(\w+)/.exec(className || "");
    const isBlock = match || (typeof children === "string" && children.includes("\n"));
    if (isBlock) {
      return (
        <CodeBlock
          language={match ? match[1] : ""}
          code={String(children).replace(/\n$/, "")}
        />
      );
    }
    return (
      <code className="inline-code">
        {children}
      </code>
    );
  },
  pre(props) {
    if (!props.children) return null;
    return <div className="code-pre-wrap">{props.children}</div>;
  },
  table(props) {
    return (
      <div className="chat-table-wrapper">
        <table className="chat-table">{props.children}</table>
      </div>
    );
  },
  thead(props) {
    return <thead className="chat-thead">{props.children}</thead>;
  },
  tbody(props) {
    return <tbody className="chat-tbody">{props.children}</tbody>;
  },
  tr(props) {
    return <tr className="chat-tr">{props.children}</tr>;
  },
  th(props) {
    return <th className="chat-th">{props.children}</th>;
  },
  td(props) {
    return <td className="chat-td">{props.children}</td>;
  },
  blockquote(props) {
    return <blockquote className="chat-blockquote">{props.children}</blockquote>;
  },
  h1(props) {
    return <h1 className="chat-h1">{props.children}</h1>;
  },
  h2(props) {
    return <h2 className="chat-h2">{props.children}</h2>;
  },
  h3(props) {
    return <h3 className="chat-h3">{props.children}</h3>;
  },
  ul(props) {
    return <ul className="chat-ul">{props.children}</ul>;
  },
  ol(props) {
    return <ol className="chat-ol">{props.children}</ol>;
  },
  li(props) {
    return <li className="chat-li">{props.children}</li>;
  },
  hr() {
    return <hr className="chat-hr" />;
  },
  a(props) {
    const { href, children } = props;
    const handleClick = (e) => {
      e.preventDefault();
      e.stopPropagation();
      if (!href) return;
      if (window.__TAURI_INTERNALS__) {
        invoke("open_document", { path: href }).catch(() => {
          window.open(href, "_blank");
        });
      } else {
        window.open(href, "_blank", "noopener,noreferrer");
      }
    };
    return (
      <a
        href={href}
        onClick={handleClick}
        target="_blank"
        rel="noopener noreferrer"
        className="chat-link"
        title={`Open ${href}`}
      >
        {children}
        <span style={{ fontSize: "10px", marginLeft: "2px", opacity: 0.7 }}>↗</span>
      </a>
    );
  },
};

/**
 * Splits markdown content into alternating text blocks and markdown table blocks,
 * allowing zero-dependency high-fidelity table rendering without remark-gfm.
 */
function splitMarkdownAndTables(content) {
  if (!content) return [];
  const lines = content.split("\n");
  const chunks = [];
  let currentText = [];
  let currentTable = [];

  const isTableRow = (line) => {
    const trimmed = line.trim();
    return trimmed.startsWith("|") && trimmed.endsWith("|") && trimmed.length > 2;
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (isTableRow(line)) {
      if (currentText.length > 0) {
        chunks.push({ type: "text", text: currentText.join("\n") });
        currentText = [];
      }
      currentTable.push(line);
    } else {
      if (currentTable.length > 0) {
        chunks.push({ type: "table", text: currentTable.join("\n") });
        currentTable = [];
      }
      currentText.push(line);
    }
  }

  if (currentTable.length > 0) {
    chunks.push({ type: "table", text: currentTable.join("\n") });
  }
  if (currentText.length > 0) {
    chunks.push({ type: "text", text: currentText.join("\n") });
  }

  return chunks;
}

function ChatContentRenderer({ content }) {
  if (!content) return null;
  const chunks = splitMarkdownAndTables(content);

  return (
    <>
      {chunks.map((chunk, idx) => {
        if (chunk.type === "table") {
          const parsed = parseMarkdownTable(chunk.text);
          if (parsed && parsed.headers.length > 0) {
            return (
              <div key={idx} className="chat-table-wrapper">
                <table className="chat-table">
                  <thead>
                    <tr>
                      {parsed.headers.map((h, i) => (
                        <th key={i} className="chat-th">
                          {h}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {parsed.rows.map((row, rIdx) => (
                      <tr key={rIdx} className="chat-tr">
                        {row.map((cell, cIdx) => (
                          <td key={cIdx} className="chat-td">
                            {cell}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            );
          }
        }
        return (
          <Markdown key={idx} components={markdownComponents}>
            {chunk.text}
          </Markdown>
        );
      })}
    </>
  );
}

/**
 * Orion M0 shell.
 *
 * Streaming works via Tauri events rather than HTTP: the Rust core owns the
 * connection to llama-server and emits `chat://token` events as tokens arrive.
 * The webview never talks to the model directly — that keeps the sidecar's
 * port and auth token out of the frontend entirely.
 */
export default function App() {
  const [messages, setMessages] = useState([]);
  const [input, setInput] = useState("");
  const [streaming, setStreaming] = useState(false);
  const [engine, setEngine] = useState({ state: "starting", detail: "" });
  const [showSystem, setShowSystem] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [citations, setCitations] = useState([]);
  const [webResults, setWebResults] = useState(null);
  // null = no answer yet this turn; false = answered without documents.
  // Distinguishing these matters: "no sources shown" previously looked
  // identical whether the library was consulted and missed, or never
  // consulted at all. The latter was a real bug that shipped unnoticed.
  const [_grounded, setGrounded] = useState(null);
  const [library, setLibrary] = useState({ documents: 0, chunks: 0 });
  const [hotkey, setHotkey] = useState("");
  const [speaking, setSpeaking] = useState(false);
  const [autoSpeak, setAutoSpeak] = useState(true);
  const [showOnboarding, setShowOnboarding] = useState(false);
  // Global action opt-in. `null` means the state has not been read yet.
  // The warning screen is shown when the backend reports that it has never
  // been acknowledged.
  const [actionOptIn, setActionOptIn] = useState(null);
  const [persona, setPersona] = useState(null);
  const [lockStatus, setLockStatus] = useState({ enabled: false, locked: false, hint: null });
  const [showLockSettings, setShowLockSettings] = useState(false);
  const [copiedIndex, setCopiedIndex] = useState(null);
  const [modelInfo, setModelInfo] = useState(null);
  const [swapping, setSwapping] = useState(null);
  const [stepdown, setStepdown] = useState(null);
  const [stepdownOffer, setStepdownOffer] = useState(null);

  // Permanent Chat History states
  const [sessions, setSessions] = useState([]);
  const [activeSessionId, setActiveSessionId] = useState(null);
  const [activeSessionTitle, setActiveSessionTitle] = useState("New chat");
  const [sidebarTab, setSidebarTab] = useState("chats"); // "chats" | "library"
  const [isEditingTitle, setIsEditingTitle] = useState(false);
  const [editTitleValue, setEditTitleValue] = useState("");
  const [specialistPersona, setSpecialistPersona] = useState({ id: "developer", name: "Developer", icon: "💻" });
  const [showEmailStudio, setShowEmailStudio] = useState(false);
  const [showBrowserStudio, setShowBrowserStudio] = useState(false);
  const [showDesktopStudio, setShowDesktopStudio] = useState(false);
  const [webSearchEnabled, setWebSearchEnabled] = useState(false);
  const [webSearchingQuery, setWebSearchingQuery] = useState(null);
  // A spoken request that changes the computer waits here for the user's
  // permission. Before Phase 1 the chat path acted on the desktop without
  // asking, because the capability broker was never consulted.
  const [chatConfirmation, setChatConfirmation] = useState(null);

  // Flexible resizable sidebar state
  const [sidebarWidth, setSidebarWidth] = useState(() => {
    const saved = localStorage.getItem("orion_sidebar_width");
    return saved ? Math.max(210, Math.min(440, parseInt(saved, 10))) : 260;
  });
  const [isResizingSidebar, setIsResizingSidebar] = useState(false);

  // 3-Dot More Actions Menu state
  const [showMoreMenu, setShowMoreMenu] = useState(false);
  const moreMenuRef = useRef(null);

  const audioPlayerRef = useRef(null);
  const lastSourceRef = useRef("text");
  const lastUserQueryRef = useRef("");
  const autoSpeakRef = useRef(autoSpeak);
  useEffect(() => {
    autoSpeakRef.current = autoSpeak;
  }, [autoSpeak]);

  useEffect(() => {
    const savedSpec = localStorage.getItem("orion_specialist_persona");
    if (savedSpec) {
      try {
        setSpecialistPersona(JSON.parse(savedSpec));
      } catch {
        /* ignore parse err */
      }
    }
    invoke("list_personas")
      .then((list) => {
        if (!savedSpec) {
          const nonGen = list?.find((p) => p.id !== "general");
          if (nonGen) setSpecialistPersona(nonGen);
        }
      })
      .catch(() => {});
  }, []);

  // Sidebar drag resizer handlers
  const startResizing = useCallback((e) => {
    e.preventDefault();
    setIsResizingSidebar(true);
  }, []);

  useEffect(() => {
    if (!isResizingSidebar) return;
    const onMouseMove = (e) => {
      const newWidth = Math.max(210, Math.min(440, e.clientX));
      setSidebarWidth(newWidth);
    };
    const onMouseUp = () => {
      setIsResizingSidebar(false);
      localStorage.setItem("orion_sidebar_width", sidebarWidth.toString());
    };
    window.addEventListener("mousemove", onMouseMove);
    window.addEventListener("mouseup", onMouseUp);
    return () => {
      window.removeEventListener("mousemove", onMouseMove);
      window.removeEventListener("mouseup", onMouseUp);
    };
  }, [isResizingSidebar, sidebarWidth]);

  // Close 3-Dot More Menu when clicking outside or pressing Escape
  useEffect(() => {
    if (!showMoreMenu) return;
    const handleClickOutside = (e) => {
      if (moreMenuRef.current && !moreMenuRef.current.contains(e.target)) {
        setShowMoreMenu(false);
      }
    };
    const handleKeyDown = (e) => {
      if (e.key === "Escape") setShowMoreMenu(false);
    };
    window.addEventListener("mousedown", handleClickOutside);
    window.addEventListener("keydown", handleKeyDown);
    return () => {
      window.removeEventListener("mousedown", handleClickOutside);
      window.removeEventListener("keydown", handleKeyDown);
    };
  }, [showMoreMenu]);

  const refreshModelInfo = useCallback(async () => {
    try {
      const info = await invoke("active_model_info");
      setModelInfo(info);
    } catch {
      /* ignore */
    }
  }, []);

  const handleToggleMode = useCallback(
    async (targetPersonaId) => {
      try {
        // Optimistic UI state update so the toggle clicks instantly with zero perceived lag
        setPersona((prev) => ({
          ...prev,
          id: targetPersonaId,
          name:
            targetPersonaId === "general"
              ? "General Assistant"
              : specialistPersona?.name || "Specialist",
          icon:
            targetPersonaId === "general"
              ? "⚡"
              : specialistPersona?.icon || "💻",
        }));

        // Pass both persona and personaId for guaranteed compatibility across IPC
        const updated = await invoke("set_active_persona", {
          persona: targetPersonaId,
          personaId: targetPersonaId,
        });
        if (updated) {
          setPersona(updated);
        }
        refreshModelInfo();
      } catch (e) {
        console.error("Failed to switch mode:", e);
      }
    },
    [specialistPersona, refreshModelInfo],
  );

  const processDocumentOutput = useCallback(async (rawReply, lastUserQuery) => {
    if (!rawReply) return;

    // 1. Explicit orion-doc block emitted by LLM
    const extracted = extractDocBlock(rawReply);
    if (extracted) {
      try {
        // Automatically enrich spec with full conversational context to ensure zero omitted content
        const enrichedSpec = (extracted.type === "pdf" || extracted.type === "docx")
          ? enrichDocumentSpec(extracted.spec, rawReply)
          : extracted.spec;

        const doc = await compileDocumentFromSpec(extracted.type, enrichedSpec);
        const savedDoc = await invoke("save_generated_document", {
          filename: doc.filename,
          dataBase64: doc.base64,
          fileType: doc.fileType,
        });

        const cleanedText = rawReply.replace(extracted.rawBlock, "").trim();

        setMessages((prev) => {
          const next = [...prev];
          const last = next[next.length - 1];
          if (last && last.role === "assistant") {
            last.content = cleanedText || `I've prepared your document: **${doc.filename}**.`;
            last.document = {
              ...savedDoc,
              base64: doc.base64,
            };
          }
          return next;
        });
        return;
      } catch (err) {
        console.error("Failed to compile orion-doc block:", err);
      }
    }

    // 2. Conversational Intent fallback: User asked for Excel / Word / PDF or LLM generated structured content
    const query = (lastUserQuery || "").toLowerCase();
    const replyLower = rawReply.toLowerCase();
    const isExcelReq =
      query.includes("excel") ||
      query.includes("spreadsheet") ||
      query.includes(".xlsx") ||
      query.includes("sheet") ||
      replyLower.includes(".xlsx");
    const isWordReq =
      query.includes("word doc") ||
      query.includes(".docx") ||
      query.includes("word document") ||
      query.includes("proposal") ||
      replyLower.includes(".docx");
    const isPdfReq =
      query.includes("pdf") ||
      query.includes("pdf report") ||
      query.includes("export pdf") ||
      query.includes("generate pdf") ||
      query.includes("create pdf") ||
      replyLower.includes(".pdf") ||
      replyLower.includes("pdf report");

    if (isExcelReq || isWordReq || isPdfReq) {
      try {
        if (isExcelReq) {
          const table = parseMarkdownTable(rawReply);
          if (table && table.rows.length > 0) {
            const rawTitle = lastUserQuery
              ? lastUserQuery.replace(/^(?:please\s+)?(?:generate|create|write|draft|export)\s+(?:a|an)?\s*(?:excel\s+)?(?:spreadsheet\s+on\s+|model\s+on\s+)?/i, "").slice(0, 45).trim()
              : "Orion Data Export";
            const cleanTitle = rawTitle.charAt(0).toUpperCase() + rawTitle.slice(1);
            const fileSlug = cleanTitle.replace(/[^a-zA-Z0-9_-]/g, "_").replace(/_+/g, "_").slice(0, 32);
            const filename = `${fileSlug || "Spreadsheet"}.xlsx`;

            const doc = await buildExcelDocument({
              filename,
              title: cleanTitle,
              columns: table.columns,
              rows: table.rows,
              showTotals: true,
            });
            const savedDoc = await invoke("save_generated_document", {
              filename: doc.filename,
              dataBase64: doc.base64,
              fileType: doc.fileType,
            });
            setMessages((prev) => {
              const next = [...prev];
              const last = next[next.length - 1];
              if (last && last.role === "assistant") {
                last.document = { ...savedDoc, base64: doc.base64 };
              }
              return next;
            });
          }
        } else if (isWordReq) {
          const sections = parseMarkdownSections(rawReply);
          if (sections.length > 0) {
            const title = sections[0]?.heading && sections[0].heading !== "Overview"
              ? sections[0].heading
              : "Orion Technical Document";
            const fileSlug = title.replace(/[^a-zA-Z0-9_-]/g, "_").replace(/_+/g, "_").slice(0, 32);
            const filename = `${fileSlug || "Document"}.docx`;

            const doc = await buildWordDocument({
              filename,
              title,
              subtitle: `Generated by Orion Sovereign Engine • ${new Date().toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" })}`,
              sections,
            });
            const savedDoc = await invoke("save_generated_document", {
              filename: doc.filename,
              dataBase64: doc.base64,
              fileType: doc.fileType,
            });
            setMessages((prev) => {
              const next = [...prev];
              const last = next[next.length - 1];
              if (last && last.role === "assistant") {
                last.document = { ...savedDoc, base64: doc.base64 };
              }
              return next;
            });
          }
        } else if (isPdfReq) {
          const sections = parseMarkdownSections(rawReply);
          if (sections.length > 0) {
            const rawTitle = sections[0]?.heading && sections[0].heading !== "Overview"
              ? sections[0].heading
              : lastUserQuery
                ? lastUserQuery.replace(/^(?:please\s+)?(?:generate|create|write|draft|export)\s+(?:a|an)?\s*(?:pdf\s+)?(?:report\s+on\s+|document\s+on\s+)?/i, "").slice(0, 45).trim()
                : "Orion Executive Report";
            const cleanTitle = rawTitle.charAt(0).toUpperCase() + rawTitle.slice(1);
            const fileSlug = cleanTitle.replace(/[^a-zA-Z0-9_-]/g, "_").replace(/_+/g, "_").slice(0, 32);
            const filename = `${fileSlug || "Report"}.pdf`;

            const doc = await buildPdfDocument({
              filename,
              title: cleanTitle,
              subtitle: `Generated by Orion Sovereign Engine • ${new Date().toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" })}`,
              sections,
            });
            const savedDoc = await invoke("save_generated_document", {
              filename: doc.filename,
              dataBase64: doc.base64,
              fileType: doc.fileType,
            });
            setMessages((prev) => {
              const next = [...prev];
              const last = next[next.length - 1];
              if (last && last.role === "assistant") {
                last.document = { ...savedDoc, base64: doc.base64 };
              }
              return next;
            });
          }
        }
      } catch (e) {
        console.warn("Conversational document generation fallback error:", e);
      }
    }
  }, []);
  useEffect(() => {
    autoSpeakRef.current = autoSpeak;
  }, [autoSpeak]);

  const speakTextRef = useRef(null);

  const refreshSessions = useCallback(async () => {
    try {
      const list = await invoke("list_sessions");
      setSessions(list || []);
      const activeId = await invoke("get_active_session_id");
      if (activeId) {
        setActiveSessionId(activeId);
        const current = (list || []).find((s) => s.id === activeId);
        if (current) {
          setActiveSessionTitle(current.title || "New chat");
        }
      }
    } catch (err) {
      console.error("Failed to load sessions:", err);
    }
  }, []);

  const loadInitialChat = useCallback(async () => {
    try {
      const list = await invoke("list_sessions");
      setSessions(list || []);
      const activeId = await invoke("get_active_session_id");
      if (activeId) {
        setActiveSessionId(activeId);
        const current = (list || []).find((s) => s.id === activeId);
        if (current) {
          setActiveSessionTitle(current.title || "New chat");
        }
        // Storage-First: load only the most recent 50 messages from SQLite
        const storedMsgs = await invoke("get_session_messages", {
          sessionId: activeId,
          limit: 50,
        });
        if (storedMsgs && storedMsgs.length > 0) {
          setMessages(
            storedMsgs.map((m) => ({
              role: m.role,
              content: m.content,
              id: m.id,
              created_at: m.created_at,
            }))
          );
        }
      }
    } catch (err) {
      console.error("Failed to load initial chat history:", err);
    }
  }, []);

  const handleSelectSession = useCallback(
    async (sessionId) => {
      if (streaming || sessionId === activeSessionId) return;
      try {
        const storedMsgs = await invoke("switch_session", { sessionId });
        setActiveSessionId(sessionId);
        const s = sessions.find((x) => x.id === sessionId);
        if (s) setActiveSessionTitle(s.title || "New chat");
        setMessages(
          (storedMsgs || []).map((m) => ({
            role: m.role,
            content: m.content,
            id: m.id,
            created_at: m.created_at,
          }))
        );
        setCitations([]);
        setWebResults(null);
        setGrounded(null);
        setInput("");
        refreshSessions();
      } catch (err) {
        console.error("Failed to switch session:", err);
      }
    },
    [streaming, activeSessionId, sessions, refreshSessions]
  );

  const handleCreateSession = useCallback(async () => {
    if (streaming) return;
    try {
      const newSession = await invoke("create_new_session", { title: "New chat" });
      setActiveSessionId(newSession.id);
      setActiveSessionTitle(newSession.title);
      setMessages([]);
      setCitations([]);
      setWebResults(null);
      setGrounded(null);
      setInput("");
      refreshSessions();
    } catch (err) {
      console.error("Failed to create new session:", err);
    }
  }, [streaming, refreshSessions]);

  const handleRenameSession = useCallback(
    async (sessionId, newTitle) => {
      if (!newTitle || !newTitle.trim()) return;
      try {
        await invoke("rename_session", { sessionId, title: newTitle.trim() });
        setSessions((prev) =>
          prev.map((s) => (s.id === sessionId ? { ...s, title: newTitle.trim() } : s))
        );
        if (sessionId === activeSessionId) {
          setActiveSessionTitle(newTitle.trim());
        }
      } catch (err) {
        console.error("Failed to rename session:", err);
      }
    },
    [activeSessionId]
  );

  const handleDeleteSession = useCallback(async (sessionId) => {
    try {
      const res = await invoke("delete_session", { sessionId });
      setSessions(res.sessions || []);
      setActiveSessionId(res.active_session_id);
      const current = (res.sessions || []).find((s) => s.id === res.active_session_id);
      setActiveSessionTitle(current?.title || "New chat");
      setMessages(
        (res.messages || []).map((m) => ({
          role: m.role,
          content: m.content,
          id: m.id,
          created_at: m.created_at,
        }))
      );
    } catch (err) {
      console.error("Failed to delete session:", err);
    }
  }, []);

  useEffect(() => {
    let unlistenSwapping;
    let unlistenSwapped;

    listen("engine://swapping", (e) => {
      setSwapping(e.payload);
    }).then((un) => {
      unlistenSwapping = un;
    });

    listen("engine://swapped", () => {
      setSwapping(null);
      refreshModelInfo();
    }).then((un) => {
      unlistenSwapped = un;
    });

    return () => {
      unlistenSwapping?.();
      unlistenSwapped?.();
    };
  }, [refreshModelInfo]);

  // Automatic step-down: Orion measured the decode rate and found the
  // model too slow for this machine, so it is dropping to a smaller one.
  // The user is told, because a model change the user did not ask for
  // is exactly the kind of thing that must never be silent.
  useEffect(() => {
    let unlisten;
    let timer;

    listen("engine://stepdown", (e) => {
      const payload = e.payload || {};
      setStepdown(payload);
      // The notice is informational, not an error: it clears itself.
      clearTimeout(timer);
      timer = setTimeout(() => setStepdown(null), 12000);
    }).then((un) => {
      unlisten = un;
    });

    return () => {
      clearTimeout(timer);
      unlisten?.();
    };
  }, []);

  // The offer: Orion measured the model as too slow and asks whether to
  // step down to a smaller one. Nothing is loaded until the user says
  // yes, and the offer stays until they answer it.
  useEffect(() => {
    let unlisten;

    listen("engine://stepdown-offer", (e) => {
      setStepdownOffer(e.payload || {});
    }).then((un) => {
      unlisten = un;
    });

    return () => {
      unlisten?.();
    };
  }, []);

  const answerStepdownOffer = async (accept) => {
    try {
      if (accept) {
        await invoke("accept_stepdown");
      } else {
        await invoke("dismiss_stepdown");
      }
      refreshModelInfo();
    } catch {
      /* the panel shows the error; the offer stays until it is answered */
    } finally {
      setStepdownOffer(null);
    }
  };

  // Listen for live web search status
  useEffect(() => {
    let unSearch;
    let unResults;
    listen("chat://web_searching", (e) => {
      setWebSearchingQuery(e.payload?.query || "Searching web...");
    }).then((un) => {
      unSearch = un;
    });
    listen("chat://web_results", (e) => {
      setWebSearchingQuery(null);
      if (e.payload?.results && Array.isArray(e.payload.results) && e.payload.results.length > 0) {
        setWebResults({
          query: e.payload.query || "Live Web Search",
          results: e.payload.results,
        });
      } else {
        setWebResults(null);
      }
    }).then((un) => {
      unResults = un;
    });
    return () => {
      unSearch?.();
      unResults?.();
    };
  }, []);

  const refreshLockStatus = useCallback(async () => {
    try {
      const status = await invoke("lock_status");
      setLockStatus(status);
    } catch (e) {
      console.error("Failed to load lock status:", e);
    }
  }, []);

  const handleLockNow = useCallback(async () => {
    try {
      await invoke("lock_app_now");
      refreshLockStatus();
    } catch (e) {
      console.error("Failed to lock app:", e);
    }
  }, [refreshLockStatus]);

  // 8-minute user inactivity auto-lock watchdog (M10 Enterprise Hardening)
  useEffect(() => {
    if (!lockStatus?.enabled) return;

    let timeoutId = null;
    const resetTimer = () => {
      if (timeoutId) clearTimeout(timeoutId);
      if (lockStatus?.locked) return;
      timeoutId = setTimeout(() => {
        handleLockNow();
      }, 8 * 60 * 1000); // exactly 8 minutes of inactivity
    };

    resetTimer();

    const events = ["mousedown", "mousemove", "keydown", "touchstart", "scroll"];
    events.forEach((evt) => window.addEventListener(evt, resetTimer, { passive: true }));

    let unLocked;
    listen("lock://locked", () => {
      refreshLockStatus();
    }).then((un) => {
      unLocked = un;
    });

    return () => {
      if (timeoutId) clearTimeout(timeoutId);
      events.forEach((evt) => window.removeEventListener(evt, resetTimer));
      unLocked?.();
    };
  }, [lockStatus?.enabled, lockStatus?.locked, handleLockNow, refreshLockStatus]);

  const copyMessage = useCallback(async (content, index) => {
    try {
      await navigator.clipboard.writeText(content);
      setCopiedIndex(index);
      setTimeout(() => setCopiedIndex(null), 2000);
    } catch (err) {
      console.error("Failed to copy message:", err);
    }
  }, []);

  // The label is computed in Rust so it matches the chord actually
  // registered, and uses the right glyphs for this platform.
  useEffect(() => {
    invoke("hotkey_label")
      .then(setHotkey)
      .catch(() => {});

    // Read the global action opt-in state. The warning screen is shown
    // only when the backend says it has never been acknowledged, so a user
    // who already decided never sees it again.
    invoke("get_action_opt_in")
      .then(setActionOptIn)
      .catch(() => setActionOptIn({ enabled: false, acknowledged: true }));

    invoke("get_active_persona")
      .then(async (actPersona) => {
        setPersona(actPersona);
        const personaId = actPersona?.id || "general";
        try {
          const res = await invoke("check_resource_status", { persona: personaId });
          const onboardingCompleted = await invoke("get_onboarding_status");
          // If models are missing from disk OR onboarding hasn't been done, show setup wizard:
          if (!onboardingCompleted || !res.all_ready) {
            setShowOnboarding(true);
          }
        } catch {
          /* fallback */
        }
      })
      .catch(() => {});

    refreshLockStatus();
    refreshModelInfo();
    loadInitialChat();

    const handleOpenDownloader = () => setShowOnboarding(true);
    window.addEventListener("open-resource-downloader", handleOpenDownloader);
    return () => window.removeEventListener("open-resource-downloader", handleOpenDownloader);
  }, [refreshLockStatus, refreshModelInfo, loadInitialChat]);

  // Listen for automatic titling from first turn
  useEffect(() => {
    let unlistenTitled;
    listen("session://titled", (e) => {
      const { session_id, title } = e.payload || {};
      if (session_id) {
        setSessions((prev) =>
          prev.map((s) => (s.id === session_id ? { ...s, title } : s))
        );
        if (session_id === activeSessionId) {
          setActiveSessionTitle(title);
        }
      }
    }).then((un) => {
      unlistenTitled = un;
    });
    return () => unlistenTitled?.();
  }, [activeSessionId]);

  // Global Keyboard Shortcuts (Ctrl+N for new chat, Ctrl+B for sidebar toggle)
  useEffect(() => {
    const handleKeyDown = (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "n") {
        e.preventDefault();
        handleCreateSession();
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "b") {
        e.preventDefault();
        setSidebarOpen((v) => !v);
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [handleCreateSession]);

  useEffect(() => {
    refreshModelInfo();
  }, [persona, refreshModelInfo]);

  const chatRef = useRef(null);
  const taRef = useRef(null);
  // Buffers the in-flight assistant reply so we aren't re-rendering off state
  // that may lag behind a fast token stream.
  const pending = useRef("");

  /* ---------- engine status ---------- */

  // Citations arrive just before the answer streams, so the sources can be
  // shown alongside the reply rather than after it finishes.
  useEffect(() => {
    let un;
    listen("chat://citations", (e) => {
      const cites = e.payload ?? [];
      setCitations(cites);
      setGrounded(cites.length > 0);
    }).then(
      (u) => {
        un = u;
      },
    );
    return () => un?.();
  }, []);

  // Keep the header badge current so the user can see at a glance that the
  // library exists and is being consulted.
  useEffect(() => {
    let libAlive = true;
    const tick = async () => {
      try {
        const st = await invoke("library_status");
        if (libAlive) setLibrary(st);
      } catch {
        /* library not ready yet */
      }
    };
    tick();
    const id = setInterval(tick, 5000);
    return () => {
      libAlive = false;
      clearInterval(id);
    };
  }, []);

  /* ---------- TTS speech playback ---------- */

  const stopSpeaking = useCallback(() => {
    if (audioPlayerRef.current) {
      audioPlayerRef.current.pause();
      audioPlayerRef.current = null;
    }
    if (typeof window !== "undefined" && "speechSynthesis" in window) {
      window.speechSynthesis.cancel();
    }
    setSpeaking(false);
  }, []);

  const speakText = useCallback(
    async (rawText) => {
      const cleaned = cleanForSpeech(rawText);
      if (!cleaned) return;

      stopSpeaking();

      // 1. Try local Piper neural TTS first
      try {
        const audioUrl = await invoke("voice_speak", { text: cleaned });
        if (audioUrl) {
          const audio = new Audio(audioUrl);
          audioPlayerRef.current = audio;
          setSpeaking(true);

          audio.onended = () => setSpeaking(false);
          audio.onerror = () => setSpeaking(false);
          audio.onpause = () => setSpeaking(false);

          await audio.play();
          return;
        }
      } catch {
        /* Piper binary or model not installed; fallback immediately to Web Speech API */
      }

      // 2. Guaranteed fallback to native SpeechSynthesis (built into WebView2 / browsers)
      if (typeof window !== "undefined" && "speechSynthesis" in window) {
        window.speechSynthesis.cancel();
        const utterance = new SpeechSynthesisUtterance(cleaned);
        utterance.rate = 1.0;
        utterance.pitch = 1.0;

        const voices = window.speechSynthesis.getVoices();
        if (voices.length > 0) {
          const preferred =
            voices.find(
              (v) =>
                v.lang.startsWith("en") &&
                (v.name.includes("Natural") ||
                  v.name.includes("Online") ||
                  v.name.includes("David") ||
                  v.name.includes("Jenny") ||
                  v.name.includes("Google") ||
                  v.name.includes("Samantha")),
            ) || voices.find((v) => v.lang.startsWith("en"));
          if (preferred) utterance.voice = preferred;
        }

        utterance.onstart = () => setSpeaking(true);
        utterance.onend = () => setSpeaking(false);
        utterance.onerror = () => setSpeaking(false);

        window.speechSynthesis.speak(utterance);
      }
    },
    [stopSpeaking],
  );

  useEffect(() => {
    speakTextRef.current = speakText;
  }, [speakText]);

  useEffect(() => {
    let un;
    listen("voice://speak", (e) => {
      const audioUrl = e.payload;
      if (!audioUrl) return;

      if (audioPlayerRef.current) {
        audioPlayerRef.current.pause();
      }
      if (typeof window !== "undefined" && "speechSynthesis" in window) {
        window.speechSynthesis.cancel();
      }

      const audio = new Audio(audioUrl);
      audioPlayerRef.current = audio;
      setSpeaking(true);

      audio.onended = () => setSpeaking(false);
      audio.onerror = () => setSpeaking(false);
      audio.onpause = () => setSpeaking(false);

      audio.play().catch(() => setSpeaking(false));
    }).then((u) => {
      un = u;
    });

    return () => {
      un?.();
      if (audioPlayerRef.current) {
        audioPlayerRef.current.pause();
      }
    };
  }, []);

  useEffect(() => {
    let alive = true;

    const poll = async () => {
      try {
        const s = await invoke("engine_status");
        if (alive) setEngine(s);
      } catch (e) {
        if (alive) setEngine({ state: "error", detail: String(e) });
      }
    };

    poll();
    const id = setInterval(poll, 2000);
    return () => {
      alive = false;
      clearInterval(id);
    };
  }, []);

  /* ---------- token stream ---------- */

  useEffect(() => {
    const unlistenToken = listen("chat://token", (e) => {
      pending.current += e.payload;
      setMessages((prev) => {
        const next = [...prev];
        const last = next[next.length - 1];
        if (last?.role === "assistant") last.content = pending.current;
        return next;
      });
    });

    const unlistenDone = listen("chat://done", async () => {
      const fullReply = pending.current;
      pending.current = "";
      setStreaming(false);
      refreshSessions();

      if (fullReply) {
        await processDocumentOutput(fullReply, lastUserQueryRef.current);
      }

      if ((lastSourceRef.current === "voice" || autoSpeakRef.current) && fullReply.trim()) {
        speakTextRef.current?.(cleanForSpeech(fullReply));
      }
    });

    // The backend raises this when a spoken request needs the user's
    // permission before it changes anything. The prompt is shown, and the
    // ticket is claimed exactly once when the user allows it.
    const unlistenConfirmation = listen("chat://confirmation", (e) => {
      const payload = e.payload || {};
      setChatConfirmation({
        ticket_id: payload.ticket_id,
        tier: payload.tier,
        prompt: payload.prompt,
        success_message: payload.success_message,
        failure_message: payload.failure_message,
      });
      pending.current = "";
      setStreaming(false);
    });

    const unlistenErr = listen("chat://error", (e) => {
      pending.current = "";
      setStreaming(false);
      setMessages((prev) => {
        const next = [...prev];
        const last = next[next.length - 1];
        const msg = `⚠️ ${e.payload}`;
        // The same failure can arrive twice: once here from the spawned
        // generation task, and once as the send_message rejection. Showing it
        // twice made one problem look like two, which is how the duplicate
        // 503 was reported.
        if (last?.role === "assistant" && last.content === msg) return prev;
        if (last?.role === "assistant" && !last.content) last.content = msg;
        else next.push({ role: "assistant", content: msg });
        return next;
      });
    });

    return () => {
      unlistenToken.then((f) => f());
      unlistenDone.then((f) => f());
      unlistenConfirmation.then((f) => f());
      unlistenErr.then((f) => f());
    };
  }, []);

  /* ---------- autoscroll ---------- */

  useEffect(() => {
    const el = chatRef.current;
    if (!el) return;
    // Only pin to the bottom if the user is already near it.
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 120;
    if (nearBottom) el.scrollTop = el.scrollHeight;
  }, [messages]);

  /* ---------- send ---------- */

  const handleExportFromMessage = useCallback(
    async (msgIndex, format) => {
      const msg = messages[msgIndex];
      if (!msg || !msg.content) return;

      try {
        if (format === "xlsx") {
          const table = parseMarkdownTable(msg.content);
          if (table && table.rows.length > 0) {
            const doc = await buildExcelDocument({
              filename: "Data_Analysis.xlsx",
              title: "Orion Data Export",
              columns: table.columns,
              rows: table.rows,
              showTotals: true,
            });
            const savedDoc = await invoke("save_generated_document", {
              filename: doc.filename,
              dataBase64: doc.base64,
              fileType: doc.fileType,
            });
            setMessages((prev) => {
              const next = [...prev];
              next[msgIndex] = {
                ...next[msgIndex],
                document: { ...savedDoc, base64: doc.base64 },
              };
              return next;
            });
          }
        } else if (format === "pdf") {
          const docParsed = parseMarkdownDocument(msg.content);
          const safeSlug =
            docParsed.title.replace(/[^a-zA-Z0-9_-]/g, "_").replace(/_+/g, "_").slice(0, 32) ||
            "Executive_Report";
          const filename = `${safeSlug}.pdf`;
          const doc = await buildPdfDocument({
            filename,
            title: docParsed.title,
            subtitle: docParsed.subtitle,
            category: docParsed.category,
            metrics: docParsed.metrics,
            sections: docParsed.sections,
          });
          const savedDoc = await invoke("save_generated_document", {
            filename: doc.filename,
            dataBase64: doc.base64,
            fileType: doc.fileType,
          });
          setMessages((prev) => {
            const next = [...prev];
            next[msgIndex] = {
              ...next[msgIndex],
              document: { ...savedDoc, base64: doc.base64 },
            };
            return next;
          });
        } else if (format === "docx") {
          const docParsed = parseMarkdownDocument(msg.content);
          const safeSlug =
            docParsed.title.replace(/[^a-zA-Z0-9_-]/g, "_").replace(/_+/g, "_").slice(0, 32) ||
            "Technical_Document";
          const filename = `${safeSlug}.docx`;
          const doc = await buildWordDocument({
            filename,
            title: docParsed.title,
            subtitle: docParsed.subtitle,
            sections: docParsed.sections,
          });
          const savedDoc = await invoke("save_generated_document", {
            filename: doc.filename,
            dataBase64: doc.base64,
            fileType: doc.fileType,
          });
          setMessages((prev) => {
            const next = [...prev];
            next[msgIndex] = {
              ...next[msgIndex],
              document: { ...savedDoc, base64: doc.base64 },
            };
            return next;
          });
        }
      } catch (err) {
        console.error("Failed to compile document from message:", err);
      }
    },
    [messages],
  );

  const sendMessage = useCallback(
    async (textToSend, isVoice = false) => {
      const text = (textToSend ?? input).trim();
      // Deliberately NOT gated on engine.state == "ready". The engine starts on the
      // first message, so it is in standby until someone types. We also allow retrying
      // if an error occurred previously.
      if (!text || streaming) return;

      stopSpeaking();
      lastSourceRef.current = isVoice ? "voice" : "text";
      lastUserQueryRef.current = text;
      setInput("");
      pending.current = "";

      const activeSearch = webSearchEnabled;

      setMessages((prev) => [
        ...prev,
        { role: "user", content: text, isWebSearch: activeSearch },
        {
          role: "assistant",
          content: "",
          persona: persona,
          modelName: modelInfo?.file_name,
          isSpecialized: persona?.id !== "general",
        },
      ]);
      setCitations([]);
      setWebResults(null);
      setGrounded(null);
      setStreaming(true);

      // NOTE: Desktop actions are executed exclusively by the Rust
      // `detect_and_execute_desktop_action` hook inside `send_message`.
      // An earlier frontend copy of this logic launched the app here as well
      // as in the backend, so one "open notepad" spawned two windows and the
      // user saw the app flash up twice.

      try {
        const payloadMessage =
          activeSearch && !text.startsWith("[web_search]")
            ? `[web_search] ${text}`
            : text;
        await invoke("send_message", { message: payloadMessage });
      } catch (e) {
        pending.current = "";
        setStreaming(false);
        setMessages((prev) => {
          const next = [...prev];
          const msg = `⚠️ ${e}`;
          const last = next[next.length - 1];
          // chat://error may already have reported this; do not say it twice.
          if (last?.role === "assistant" && last.content === msg) return prev;
          next[next.length - 1] = { role: "assistant", content: msg };
          return next;
        });
      }
    },
    [input, streaming, stopSpeaking, persona, modelInfo, webSearchEnabled],
  );

  const send = useCallback(() => sendMessage(input, false), [sendMessage, input]);

  const regenerateLast = useCallback(() => {
    if (streaming || messages.length === 0) return;
    let lastUserText = "";
    for (let i = messages.length - 1; i >= 0; i--) {
      if (messages[i].role === "user") {
        lastUserText = messages[i].content;
        break;
      }
    }
    if (!lastUserText) return;

    setMessages((prev) => {
      const next = [...prev];
      if (next[next.length - 1]?.role === "assistant") {
        next.pop();
      }
      return next;
    });
    sendMessage(lastUserText, false);
  }, [messages, streaming, sendMessage]);

  const stop = useCallback(async () => {
    stopSpeaking();
    try {
      await invoke("cancel_generation");
    } catch {
      /* cancelling a finished stream is not an error worth surfacing */
    }
    setStreaming(false);
  }, [stopSpeaking]);

  const onKeyDown = (e) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      send();
    }
  };

  // Grow the textarea with its content, up to the CSS max-height.
  const onInput = (e) => {
    setInput(e.target.value);
    const el = taRef.current;
    if (el) {
      el.style.height = "auto";
      el.style.height = `${Math.min(el.scrollHeight, 180)}px`;
    }
  };

  const label = {
    // "Idle" means the app is open and ready to load on demand, but weights
    // have not been mapped yet. Calling it "Ready" misled users into thinking
    // inference was instantaneous before the cold-load happened.
    idle: "Standby",
    starting: "Starting engine…",
    loading: "Loading model…",
    ready: "Ready",
    error: "Engine error",
  }[engine.state] ?? engine.state;

  // These must match the classes in index.css (.dot.ok / .dot.err / .dot.warn / .dot.idle).
  // "ready" is solid green; "idle" is neutral standby; "starting"/"loading" is pulsing amber;
  // "error" is red.
  const dotClass =
    engine.state === "ready"
      ? "ok"
      : engine.state === "idle"
        ? "idle"
        : engine.state === "error"
          ? "err"
          : "warn";

  // Stable identity. An inline arrow here is recreated on every render, and
  // DropZone's listener effect depends on it: that caused one dropped file to
  // be indexed roughly 150 times. DropZone now also holds it behind a ref, so
  // this is belt and braces rather than the sole defence.
  const indexDroppedFiles = useCallback(async (paths) => {
    try {
      await invoke("add_documents", { paths });
      setLibrary(await invoke("library_status"));
    } catch (e) {
      console.error("could not index dropped files:", e);
    }
  }, []);

  // When speech recognition produces a transcript, immediately auto-send the turn.
  // This enables hands-free conversational dialogue: you speak, Orion answers aloud!
  const onTranscript = useCallback(
    (text) => {
      const clean = text.trim();
      if (!clean) return;
      sendMessage(clean, true);
    },
    [sendMessage],
  );

  const docCount = library.documents ?? 0;

  return (
    <div className="shell">
      {/* Drag-and-drop overlay. M3 built the intake path; now that M2 has
          landed, accepted files go straight into the library instead of
          being reported and discarded. */}
      <DropZone onAccepted={indexDroppedFiles} />

      {/* Sidebar: persistent, flexible & resizable */}
      <aside
        className={`sidebar ${sidebarOpen ? "" : "collapsed"} ${isResizingSidebar ? "resizing" : ""}`}
        style={{ width: sidebarOpen ? `${sidebarWidth}px` : 0 }}
      >
        <div className="side-head">
          <div className="brand">
            <Logo size={22} />
            <span className="brand-text">Orion</span>
          </div>
          <button
            className="icon-btn"
            onClick={() => setSidebarOpen((v) => !v)}
            title={sidebarOpen ? "Collapse" : "Expand"}
            aria-label="Toggle sidebar"
          >
            {sidebarOpen ? "‹" : "›"}
          </button>
        </div>

        <button
          className="btn-new"
          onClick={handleCreateSession}
          title={sidebarOpen ? "New chat (Ctrl+N)" : "New chat"}
        >
          <span className="btn-new-icon"><IconPlus size={14} /></span>
          <span className="btn-new-text">New chat</span>
          {sidebarOpen && <kbd className="btn-new-kbd">Ctrl+N</kbd>}
        </button>

        {sidebarOpen && (
          <div className="sidebar-tab-switcher">
            <button
              type="button"
              className={`sidebar-tab-btn ${sidebarTab === "chats" ? "active" : ""}`}
              onClick={() => setSidebarTab("chats")}
            >
              <IconMessageSquare size={13} />
              <span>Chats</span>
              {sessions.length > 0 && <span className="tab-pill">{sessions.length}</span>}
            </button>
            <button
              type="button"
              className={`sidebar-tab-btn ${sidebarTab === "library" ? "active" : ""}`}
              onClick={() => setSidebarTab("library")}
            >
              <IconLibrary size={13} />
              <span>Library</span>
              {docCount > 0 && <span className="tab-pill">{docCount}</span>}
            </button>
          </div>
        )}

        {sidebarOpen ? (
          sidebarTab === "chats" ? (
            <div className="side-section side-chats-section">
              <ChatHistoryList
                sessions={sessions}
                activeSessionId={activeSessionId}
                onSelectSession={handleSelectSession}
                onCreateSession={handleCreateSession}
                onDeleteSession={handleDeleteSession}
                onRenameSession={handleRenameSession}
              />
            </div>
          ) : (
            <div className="side-section">
              <div className="side-label">
                Library
                {docCount > 0 && <span className="count">{docCount}</span>}
              </div>
              <DocumentList onCountChange={(n) => setLibrary((l) => ({ ...l, documents: n }))} />
            </div>
          )
        ) : null}

        <div className="side-foot">
          {persona && (
            <button
              className="persona-pill"
              onClick={() => setShowSystem(true)}
              title="Active workload persona — click to change"
            >
              <span className="persona-pill-icon">{persona.icon}</span>
              <span className="persona-pill-text truncate">{persona.name}</span>
            </button>
          )}
          <div className="side-foot-row">
            <button className="side-link" onClick={() => setShowSystem(true)}>
              System
            </button>
            <button
              className="side-link"
              onClick={() => setShowLockSettings(true)}
              title={lockStatus?.enabled ? "Master Passcode Configured" : "Enable Master Lock"}
            >
              {lockStatus?.enabled ? (
                <>
                  <IconLock size={12} />
                  <span>Lock</span>
                </>
              ) : (
                <>
                  <IconShield size={12} />
                  <span>Lock</span>
                </>
              )}
            </button>
            {lockStatus?.enabled && (
              <button
                className="btn-quick-lock"
                onClick={handleLockNow}
                title="Lock Orion immediately"
              >
                <IconLock size={12} />
              </button>
            )}
            <div
              className="engine-chip"
              title={
                engine.detail
                  ? `${label}: ${engine.detail}`
                  : engine.state === "idle"
                    ? "Standby: model loads into memory on your first message"
                    : label
              }
            >
              <span className={`dot ${dotClass}`} />
              <span className="truncate">{label}</span>
            </div>
          </div>
        </div>

        {sidebarOpen && (
          <div
            className="sidebar-resizer"
            onMouseDown={startResizing}
            title="Drag to resize sidebar width"
          />
        )}
      </aside>

      <div className="main">
        <header className="chat-top-header">
          <div className="header-left-group">
            <button
              type="button"
              className="btn-toggle-sidebar"
              onClick={() => setSidebarOpen((v) => !v)}
              title={sidebarOpen ? "Hide sidebar (Ctrl+B)" : "Show sidebar (Ctrl+B)"}
              aria-label="Toggle sidebar"
            >
              <IconMessageSquare size={13} />
              <span>{sidebarOpen ? "Hide" : "Chats"}</span>
            </button>

            <div className="header-session-info">
              {isEditingTitle ? (
                <div className="header-rename-box">
                  <input
                    type="text"
                    className="header-rename-input"
                    value={editTitleValue}
                    onChange={(e) => setEditTitleValue(e.target.value)}
                    onBlur={() => {
                      handleRenameSession(activeSessionId, editTitleValue);
                      setIsEditingTitle(false);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        handleRenameSession(activeSessionId, editTitleValue);
                        setIsEditingTitle(false);
                      } else if (e.key === "Escape") {
                        setIsEditingTitle(false);
                      }
                    }}
                    autoFocus
                    maxLength={60}
                  />
                  <button
                    type="button"
                    className="header-rename-save-btn"
                    onClick={() => {
                      handleRenameSession(activeSessionId, editTitleValue);
                      setIsEditingTitle(false);
                    }}
                  >
                    <IconCheck size={13} />
                  </button>
                </div>
              ) : (
                <div
                  className="header-title-display"
                  onClick={() => {
                    setEditTitleValue(activeSessionTitle);
                    setIsEditingTitle(true);
                  }}
                  title="Click to rename this conversation"
                >
                  <span className="header-chat-title">{activeSessionTitle || "New chat"}</span>
                  <button
                    type="button"
                    className="header-title-edit-icon"
                    title="Rename conversation"
                    onClick={(e) => {
                      e.stopPropagation();
                      setEditTitleValue(activeSessionTitle);
                      setIsEditingTitle(true);
                    }}
                  >
                    <IconPencil size={11} />
                  </button>
                </div>
              )}
            </div>
          </div>

          {/* Clean 2-Mode Segmented Control */}
          <div className="mode-segmented-control" role="group" aria-label="Engine Mode">
            <button
              type="button"
              className={`mode-seg-btn ${persona?.id === "general" ? "active" : ""}`}
              onClick={() => handleToggleMode("general")}
              title="General Assistant model"
            >
              <IconZap size={13} />
              <span>General</span>
            </button>
            <button
              type="button"
              className={`mode-seg-btn ${persona?.id !== "general" ? "active" : ""}`}
              onClick={() => handleToggleMode(specialistPersona?.id || "developer")}
              title={`Specialist: ${specialistPersona?.name || "Developer"}`}
            >
              <span className="mode-spec-icon">{specialistPersona?.icon || "💻"}</span>
              <span>{specialistPersona?.name || "Developer"}</span>
            </button>
          </div>

          <div className="header-actions">
            <button
              type="button"
              className="btn-quick-new-chat"
              onClick={handleCreateSession}
              title="New conversation (Ctrl+N)"
            >
              <IconPlus size={13} />
              <span>New Chat</span>
            </button>

            {/* Clean 3-Dot More Actions Menu */}
            <div className="header-more-menu-wrap" ref={moreMenuRef}>
              <button
                type="button"
                className={`btn-header-more ${showMoreMenu ? "active" : ""}`}
                onClick={() => setShowMoreMenu((prev) => !prev)}
                title="Tools, Workspaces & Settings"
                aria-label="More options"
                aria-expanded={showMoreMenu}
              >
                <IconMoreVertical size={16} />
              </button>

              {showMoreMenu && (
                <div className="header-dropdown-menu" role="menu">
                  <div className="dropdown-section-title">Workspaces &amp; Agents</div>
                  <button
                    type="button"
                    className="dropdown-item"
                    role="menuitem"
                    onClick={() => {
                      setShowMoreMenu(false);
                      setShowDesktopStudio(true);
                    }}
                  >
                    <span className="dropdown-item-icon text-cyan"><IconMonitor size={14} /></span>
                    <div className="dropdown-item-text">
                      <div className="dropdown-item-title">Desktop Agent</div>
                      <div className="dropdown-item-desc">OS UI Automation &amp; Controls</div>
                    </div>
                  </button>

                  <button
                    type="button"
                    className="dropdown-item"
                    role="menuitem"
                    onClick={() => {
                      setShowMoreMenu(false);
                      setShowBrowserStudio(true);
                    }}
                  >
                    <span className="dropdown-item-icon text-blue"><IconGlobe size={14} /></span>
                    <div className="dropdown-item-text">
                      <div className="dropdown-item-title">Browser Sandbox</div>
                      <div className="dropdown-item-desc">Two-domain web exploration</div>
                    </div>
                  </button>

                  <button
                    type="button"
                    className="dropdown-item"
                    role="menuitem"
                    onClick={() => {
                      setShowMoreMenu(false);
                      setShowEmailStudio(true);
                    }}
                  >
                    <span className="dropdown-item-icon text-purple"><IconMail size={14} /></span>
                    <div className="dropdown-item-text">
                      <div className="dropdown-item-title">Sovereign Email</div>
                      <div className="dropdown-item-desc">Private inbox &amp; AI triage</div>
                    </div>
                  </button>

                  <div className="dropdown-divider" />
                  <div className="dropdown-section-title">System &amp; Security</div>

                  <button
                    type="button"
                    className="dropdown-item"
                    role="menuitem"
                    onClick={() => {
                      setShowMoreMenu(false);
                      setShowSystem(true);
                    }}
                  >
                    <span className="dropdown-item-icon text-amber"><IconSettings size={14} /></span>
                    <div className="dropdown-item-text">
                      <div className="dropdown-item-title">System &amp; Hardware</div>
                      <div className="dropdown-item-desc">Hardware specs &amp; persona config</div>
                    </div>
                  </button>

                  <button
                    type="button"
                    className="dropdown-item"
                    role="menuitem"
                    onClick={() => {
                      setShowMoreMenu(false);
                      setShowLockSettings(true);
                    }}
                  >
                    <span className="dropdown-item-icon text-emerald"><IconShield size={14} /></span>
                    <div className="dropdown-item-text">
                      <div className="dropdown-item-title">Master Passcode</div>
                      <div className="dropdown-item-desc">8-minute PIN screen lock</div>
                    </div>
                  </button>

                  {lockStatus?.enabled && (
                    <button
                      type="button"
                      className="dropdown-item dropdown-item-danger"
                      role="menuitem"
                      onClick={() => {
                        setShowMoreMenu(false);
                        handleLockNow();
                      }}
                    >
                      <span className="dropdown-item-icon text-rose"><IconLock size={14} /></span>
                      <div className="dropdown-item-text">
                        <div className="dropdown-item-title">Lock App Now</div>
                        <div className="dropdown-item-desc">Immediate screen lock</div>
                      </div>
                    </button>
                  )}
                </div>
              )}
            </div>
          </div>
        </header>

        <main className="chat" ref={chatRef}>
          {messages.length === 0 ? (
            <div className="hero-landing">
              <div className="hero-orb-wrap">
                <AiOrb
                  state={
                    speaking
                      ? "speaking"
                      : streaming || webSearchingQuery
                      ? "thinking"
                      : "idle"
                  }
                  size={120}
                  onClick={() => taRef.current?.focus()}
                />
              </div>

              <h1 className="hero-greeting">How can I help today?</h1>
              <p className="hero-subtext">
                Live Web Intelligence • Sovereign Email • Native Documents • Voice Assistant
              </p>

              {/* Quick Pills above Input */}
              <div className="hero-quick-row">
                <button
                  type="button"
                  className={`hero-pill ${webSearchEnabled ? "active-pill" : ""}`}
                  onClick={() => setWebSearchEnabled((prev) => !prev)}
                >
                  <IconGlobe size={13} />
                  <span>{webSearchEnabled ? "Live Web Search: Active" : "Web Search"}</span>
                </button>

                <button
                  type="button"
                  className="hero-pill"
                  onClick={() => setShowEmailStudio(true)}
                >
                  <IconMail size={13} />
                  <span>Check Inbox</span>
                </button>

                <button
                  type="button"
                  className="hero-pill"
                  onClick={() => setShowBrowserStudio(true)}
                >
                  <IconGlobe size={13} />
                  <span>Browser Sandbox</span>
                </button>

                <button
                  type="button"
                  className="hero-pill"
                  onClick={() => setShowDesktopStudio(true)}
                >
                  <IconMonitor size={13} />
                  <span>Desktop Agent</span>
                </button>

                <button
                  type="button"
                  className="hero-pill"
                  onClick={() => {
                    setInput("Create a complete quarterly financial forecast model in an Excel spreadsheet (.xlsx) with P&L formulas, revenue growth projections, and executive formatting.");
                    taRef.current?.focus();
                  }}
                >
                  <IconFileSpreadsheet size={13} />
                  <span>Excel Model</span>
                </button>
              </div>

              {/* 3 Sleek Capability Glass Cards matching Zyricon and LIX */}
              <div className="hero-card-grid">
                <div
                  className="hero-glass-card"
                  onClick={() => {
                    setWebSearchEnabled(true);
                    setInput("What are the latest technology and AI breakthroughs this week?");
                    taRef.current?.focus();
                  }}
                >
                  <div className="card-top-icon icon-cyan">
                    <IconGlobe size={18} />
                  </div>
                  <div className="card-title">Live Web Search</div>
                  <div className="card-desc">Access real-time internet data, current events &amp; factual research</div>
                </div>

                <div
                  className="hero-glass-card"
                  onClick={() => setShowEmailStudio(true)}
                >
                  <div className="card-top-icon icon-purple">
                    <IconMail size={18} />
                  </div>
                  <div className="card-title">Sovereign Email</div>
                  <div className="card-desc">Private offline inbox, clean message reader &amp; instant AI reply assistant</div>
                </div>

                <div
                  className="hero-glass-card"
                  onClick={() => {
                    setInput("Draft a comprehensive project architecture proposal in a Word document (.docx) with executive summary and structured comparison tables.");
                    taRef.current?.focus();
                  }}
                >
                  <div className="card-top-icon icon-blue">
                    <IconFileText size={18} />
                  </div>
                  <div className="card-title">Document Studio</div>
                  <div className="card-desc">Compile native binary Excel (.xlsx), Word (.docx) &amp; styled PDFs</div>
                </div>
              </div>

              {/* Suggestions on new chats only */}
              <div className="hero-starter-chips">
                {(FOLLOWUP_CHIPS[persona?.id] || FOLLOWUP_CHIPS.general).map((chip, idx) => (
                  <button
                    key={idx}
                    type="button"
                    className="hero-starter-chip"
                    onClick={() => sendMessage(chip, false)}
                  >
                    <span className="chip-spark">✦</span> {chip}
                  </button>
                ))}
              </div>
            </div>
          ) : (
            <div className="thread">
              {messages.map((m, i) => {
                const isLastAssistant =
                  m.role === "assistant" && i === messages.length - 1;
                return (
                  <div key={i} className={`msg ${m.role}`}>
                    <div className="msg-role">
                      {m.role === "user" ? (
                        <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
                          <span className="msg-user-title">You</span>
                          {m.isWebSearch && (
                            <span className="msg-web-badge" title="Grounded with live web search">
                              <IconGlobe size={11} />
                              <span>Live Web Search</span>
                            </span>
                          )}
                        </div>
                      ) : (
                        <div className="msg-orion-meta">
                          <span className="orion-brand-name">Orion</span>
                          {m.isSpecialized && (
                            <span className="msg-specialist-indicator" title="Specialist Model Active">
                              {m.persona?.icon || "💻"} {m.persona?.name || "Specialist"}
                            </span>
                          )}
                        </div>
                      )}
                      {m.role === "assistant" && m.content && (
                        <div className="msg-actions">
                          <button
                            type="button"
                            className="btn-msg-action"
                            onClick={() => copyMessage(m.content, i)}
                            title="Copy response"
                            aria-label="Copy response"
                          >
                            {copiedIndex === i ? (
                              <>
                                <IconCheck size={12} />
                                <span>Copied</span>
                              </>
                            ) : (
                              <>
                                <IconCopy size={12} />
                                <span>Copy</span>
                              </>
                            )}
                          </button>
                          <button
                            type="button"
                            className={`btn-msg-action btn-msg-speak ${isLastAssistant && speaking ? "speaking" : ""}`}
                            onClick={() => {
                              if (isLastAssistant && speaking) {
                                stopSpeaking();
                              } else {
                                speakText(m.content);
                              }
                            }}
                            title={
                              isLastAssistant && speaking
                                ? "Stop speaking"
                                : "Read aloud"
                            }
                            aria-label="Read aloud"
                          >
                            {isLastAssistant && speaking ? (
                              <>
                                <IconSquare size={11} />
                                <span>Stop</span>
                              </>
                            ) : (
                              <>
                                <IconVolume2 size={12} />
                                <span>Speak</span>
                              </>
                            )}
                          </button>
                          {isLastAssistant && !streaming && (
                            <button
                              type="button"
                              className="btn-msg-action btn-msg-retry"
                              onClick={regenerateLast}
                              title="Regenerate this response"
                              aria-label="Regenerate response"
                            >
                              <IconRotateCw size={12} />
                              <span>Retry</span>
                            </button>
                          )}

                          {!m.document && !streaming && m.content && (
                            <>
                              {m.content.includes("|") && m.content.includes("---") && (
                                <button
                                  type="button"
                                  className="btn-msg-action btn-msg-export"
                                  onClick={() => handleExportFromMessage(i, "xlsx")}
                                  title="Export markdown table to Microsoft Excel (.xlsx)"
                                  aria-label="Export to Excel"
                                >
                                  <IconFileSpreadsheet size={12} />
                                  <span>Excel</span>
                                </button>
                              )}
                              {m.content.length > 100 && (
                                <>
                                  <button
                                    type="button"
                                    className="btn-msg-action btn-msg-export"
                                    onClick={() => handleExportFromMessage(i, "pdf")}
                                    title="Export into formatted Executive PDF (.pdf)"
                                    aria-label="Export to PDF"
                                  >
                                    <IconFilePdf size={12} />
                                    <span>PDF</span>
                                  </button>
                                  <button
                                    type="button"
                                    className="btn-msg-action btn-msg-export"
                                    onClick={() => handleExportFromMessage(i, "docx")}
                                    title="Export into formatted Word Document (.docx)"
                                    aria-label="Export to Word"
                                  >
                                    <IconFileText size={12} />
                                    <span>Word</span>
                                  </button>
                                </>
                              )}
                            </>
                          )}
                        </div>
                      )}
                    </div>
                    <div className="bubble">
                      {m.role === "assistant" ? (
                        <>
                          <ChatContentRenderer content={m.content} />
                          {streaming && isLastAssistant && <span className="streaming-cursor" />}
                          {m.document && <DocumentCard doc={m.document} />}
                        </>
                      ) : (
                        <>
                          {m.content}
                          {m.document && <DocumentCard doc={m.document} />}
                        </>
                      )}
                    </div>
                  </div>
                );
              })}

              {swapping && (
                <div className="swapping-pill">
                  <span className="swap-spinner"><IconRotateCw size={13} className="spin" /></span>
                  <span>Sequential Memory Handoff: Swapping to <strong>{swapping.to}</strong> model in RAM…</span>
                </div>
              )}

              {stepdown && (
                <div className="stepdown-pill">
                  <strong>Automatic step-down:</strong> {stepdown.from} → {stepdown.to}.
                  <span> {stepdown.reason}</span>
                </div>
              )}

              {stepdownOffer && (
                <div className="stepdown-pill offer">
                  <span>
                    <strong>This model is too slow for this machine</strong> — measured{" "}
                    {Number(stepdownOffer.tokens_per_second || 0).toFixed(1)} tok/s.
                    Step down from {stepdownOffer.from} to {stepdownOffer.to}?
                  </span>
                  <span className="stepdown-actions">
                    <button type="button" onClick={() => answerStepdownOffer(true)}>
                      Step down
                    </button>
                    <button
                      type="button"
                      className="ghost"
                      onClick={() => answerStepdownOffer(false)}
                    >
                      Keep it
                    </button>
                  </span>
                </div>
              )}

              {streaming && (
                <div className="thinking">
                  <span className="dot-pulse" />
                  <span className="dot-pulse" />
                  <span className="dot-pulse" />
                  {/* A cold start blocks for ~9 s while the model is mapped
                      into memory. Saying nothing during that looks like a
                      hang, which is exactly the complaint this release is
                      fixing elsewhere. */}
                  {(engine.state === "loading" || engine.state === "starting") && (
                    <span className="thinking-note">
                      Loading the model — first message only
                    </span>
                  )}
                </div>
              )}

              {citations.length > 0 && (
                <div className="citations">
                  <div className="citations-head">
                    Answered from{" "}
                    {new Set(citations.map((c) => c.document_name)).size}{" "}
                    document
                    {new Set(citations.map((c) => c.document_name)).size === 1
                      ? ""
                      : "s"}
                  </div>
                  <ol>
                    {citations.map((c) => (
                      <li key={c.marker}>
                        <span className="cite-doc">{c.document_name}</span>
                        {c.page ? `, p. ${c.page}` : ""}
                        {c.breadcrumb ? ` — ${c.breadcrumb}` : ""}
                      </li>
                    ))}
                  </ol>
                </div>
              )}

              {webResults && webResults.results?.length > 0 && (
                <div className="web-results-chips">
                  <div className="web-results-head">
                    <IconGlobe size={13} />
                    <span>Live Web Sources ({webResults.query})</span>
                  </div>
                  <div className="web-source-list">
                    {webResults.results.map((res, i) => (
                      <a
                        key={i}
                        href={res.url}
                        target="_blank"
                        rel="noreferrer"
                        className="web-source-pill"
                        onClick={(e) => {
                          e.preventDefault();
                          invoke("open_document", { path: res.url }).catch(console.error);
                        }}
                        title={res.snippet}
                      >
                        <span className="source-index">{i + 1}</span>
                        <span className="source-title">{res.title || res.url}</span>
                      </a>
                    ))}
                  </div>
                </div>
              )}
            </div>
          )}
        </main>

        <footer className="composer-capsule-wrap">
          {webSearchingQuery && (
            <div className="web-search-live-banner">
              <IconGlobe size={13} className="spin text-cyan" />
              <span>Accessing live internet data for: <strong>{webSearchingQuery}</strong>…</span>
            </div>
          )}

          <div className="composer-capsule">
            <div className="composer-input-row">
              <textarea
                ref={taRef}
                rows={1}
                value={input}
                onChange={onInput}
                onKeyDown={onKeyDown}
                disabled={engine.state === "error"}
                placeholder={
                  webSearchEnabled
                    ? "Ask Orion with live web search enabled..."
                    : engine.state === "error"
                    ? "Engine unavailable — see System"
                    : engine.state === "loading"
                    ? "Loading the model…"
                    : engine.state === "starting"
                    ? "Starting the engine…"
                    : "Ask anything, search web, or draft documents..."
                }
              />
            </div>

            <div className="composer-toolbar-row">
              <div className="capsule-tools-left">
                {/* Web Search Toggle Button */}
                <button
                  type="button"
                  className={`capsule-tool-btn ${webSearchEnabled ? "active-web" : ""}`}
                  onClick={() => setWebSearchEnabled((v) => !v)}
                  title={webSearchEnabled ? "Live Web Search is Active (click to disable)" : "Enable Live Web Search"}
                >
                  <IconGlobe size={13} />
                  <span>{webSearchEnabled ? "Web: Active" : "Web Search"}</span>
                </button>

                {/* Attach / RAG Library Button */}
                <button
                  type="button"
                  className="capsule-tool-btn"
                  onClick={() => setSidebarTab("library")}
                  title="Document Library & Knowledge"
                >
                  <IconPaperclip size={13} />
                  <span>Attach</span>
                </button>

                {/* Auto-Speak Toggle */}
                <button
                  type="button"
                  className={`capsule-tool-btn ${autoSpeak ? "active-speak" : ""}`}
                  onClick={() => setAutoSpeak((v) => !v)}
                  title={autoSpeak ? "Spoken replies: ON (click to mute)" : "Spoken replies: OFF (click to unmute)"}
                >
                  {autoSpeak ? <IconVolume2 size={13} /> : <IconVolumeX size={13} />}
                </button>
              </div>

              <div className="capsule-tools-right">
                <VoiceButton
                  onTranscript={onTranscript}
                  speaking={speaking}
                  onStopSpeaking={stopSpeaking}
                />

                {streaming ? (
                  <button
                    type="button"
                    className="capsule-send-btn stop"
                    onClick={stop}
                    title="Stop generation (Esc)"
                    aria-label="Stop generation"
                  >
                    <IconSquare size={12} />
                  </button>
                ) : (
                  <button
                    type="button"
                    className="capsule-send-btn"
                    onClick={send}
                    disabled={!input.trim() || engine.state === "error"}
                    title="Send message (Enter)"
                    aria-label="Send message"
                  >
                    <IconSend size={13} />
                  </button>
                )}
              </div>
            </div>
          </div>

          <div className="footnote">
            {docCount > 0
              ? `${docCount} document${docCount === 1 ? "" : "s"} indexed · answers cited`
              : "Orion Sovereign Workspace · 100% Private"}
            {hotkey && <> · press <kbd>{hotkey}</kbd> from anywhere</>}
          </div>
        </footer>
      </div>

      {showSystem && (
        <SystemPanel
          onClose={() => setShowSystem(false)}
          onPersonaChanged={(newP) => {
            setPersona(newP);
            if (newP && newP.id !== "general") {
              setSpecialistPersona(newP);
            }
          }}
        />
      )}

      {showEmailStudio && (
        <EmailStudio
          isOpen={showEmailStudio}
          onClose={() => setShowEmailStudio(false)}
        />
      )}

      {showBrowserStudio && (
        <BrowserStudio
          isOpen={showBrowserStudio}
          onClose={() => setShowBrowserStudio(false)}
          onInjectContextToChat={(promptText) => {
            setInput(promptText);
          }}
        />
      )}

      {showDesktopStudio && (
        <DesktopAutomationStudio
          isOpen={showDesktopStudio}
          onClose={() => setShowDesktopStudio(false)}
          onInjectContextToChat={(promptText) => {
            setInput(promptText);
            taRef.current?.focus();
          }}
        />
      )}

      {/* A spoken request that changes the computer waits for permission
          here. Nothing on the computer changes until the user allows it. */}
      <ActionConfirmation
        confirmation={chatConfirmation}
        onResolved={({ approved, result }) => {
          const pendingConfirmation = chatConfirmation;
          setChatConfirmation(null);
          if (!approved) {
            const text =
              pendingConfirmation?.failure_message ||
              "I did not do that. Nothing was changed.";
            setMessages((prev) => [...prev, { role: "assistant", content: text }]);
            return;
          }
          // The friendly message wins over the executor's summary: the
          // user asked a question, and "I have opened Calculator on your
          // screen" is the answer to it.
          const text =
            pendingConfirmation?.success_message ||
            result ||
            "Done.";
          setMessages((prev) => [...prev, { role: "assistant", content: text }]);
          if (autoSpeakRef.current) {
            speakTextRef.current?.(cleanForSpeech(text));
          }
        }}
        onDismiss={() => {
          const pendingConfirmation = chatConfirmation;
          setChatConfirmation(null);
          const text =
            pendingConfirmation?.failure_message ||
            "I did not do that. Nothing was changed.";
          setMessages((prev) => [...prev, { role: "assistant", content: text }]);
        }}
      />

      {showOnboarding && (
        <OnboardingWizard
          onComplete={() => {
            setShowOnboarding(false);
            invoke("get_active_persona").then(setPersona).catch(() => {});
          }}
        />
      )}

      {/* The action opt-in warning screen. It renders above everything
          else, because until the user has answered it, actions are off
          and Orion cannot do anything to their machine. */}
      {actionOptIn && !actionOptIn.acknowledged && (
        <ActionOptInScreen
          onDecided={(state) => setActionOptIn(state)}
        />
      )}

      {lockStatus?.locked && (
        <LockScreen
          lockStatus={lockStatus}
          onUnlocked={refreshLockStatus}
        />
      )}

      {showLockSettings && (
        <LockSettingsModal
          lockStatus={lockStatus}
          onClose={() => setShowLockSettings(false)}
          onStatusChanged={refreshLockStatus}
        />
      )}
    </div>
  );
}
