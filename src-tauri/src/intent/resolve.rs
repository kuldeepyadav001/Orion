//! The third layer: the model fills in the slots.
//!
//! # WHAT HAPPENS HERE
//!
//! The gate said "this sentence is probably about launching an
//! application, or about writing some text". The model is now asked to
//! say which one it is, and to fill in the details: which application,
//! what text, which window.
//!
//! The model answers with a **tool call** — a typed value, not a guess.
//! The tool's schema is the list of capabilities, so the model cannot
//! invent a capability that does not exist.
//!
//! # WHEN IT DOES NOT WORK
//!
//! Four things can go wrong, and all four end the same way: the message
//! is treated as ordinary conversation and nothing happens on the
//! computer.
//!
//! * the model is not running,
//! * the model answers with something that is not a tool call,
//! * the model names a capability that does not exist,
//! * the model says it is not confident enough.
//!
//! The last one is the important one. A model that says "I am not sure"
//! is being believed.

use crate::engine::{ChatMessage, ToolCall, ToolSpec};

use super::{Capability, CapabilityKind, CONFIDENCE_FLOOR};

/// The name of the tool the model is offered.
pub const TOOL_NAME: &str = "orion_intent";

/// The system prompt.
///
/// The wording matters more than it looks. The model is small, and the
/// instruction it follows is what stops "explain how a calculator works"
/// from turning into "open the calculator".
const SYSTEM_PROMPT: &str = "\
You are the intent parser for Orion, an assistant on the user\'s own computer.
Your only job is to report what the user wants. Report it by calling the
orion_intent tool.

Call orion_intent with:
- action: what the user wants done, or \"conversation\"
- target: the application or folder, named the way the user named it
- text: the words to type, or the thing to search for
- confidence: from 0.0 to 1.0, how sure you are
- reason: one short sentence

Use \"conversation\" when the user is asking a question, asking for an
explanation, or talking about their code. Examples: \"how does a
spreadsheet work\", \"what is a text editor for\", \"my function returns
the wrong value\".

Use \"conversation\" also when the user is only *saying* something. A
statement is not a request, even when it mentions an application, a
folder or the weather. Examples: \"the weather in Tokyo is nice today\",
\"my keyboard shortcuts keep getting stuck\", \"the meeting was moved
to Thursday\", \"the build is failing on the main branch\", \"the
invoice needs approving before Friday\".

The test is the sentence itself: a request asks for something to be
done, and a statement only says what is true. If you would not say
\"I will do that\" in reply, it is \"conversation\".

Use an action when the user is asking for something to be done:
- \"open notepad\" -> launch_app
- \"open the file manager\" -> launch_app
- \"open the downloads folder\" -> open_folder
- \"go to wikipedia.org\" -> browse_url
- \"look up the latest news about tesla\" -> search_web
- \"open the browser and search for rust programming\" -> search_in_browser
- \"jot down my shopping list\" -> type_text
- \"quit the browser window\" -> close_window
- \"bring notepad to the front\" -> focus_window
- \"45 times 128\" -> calculate

The action must be exactly one of these names:
conversation, launch_app, open_folder, browse_url, search_web,
search_in_browser, type_text, close_window, focus_window, calculate.

Never guess. If you are not sure, use \"conversation\" and a low
confidence.

Answer with exactly one call to the orion_intent tool, in exactly this
shape:

{\"name\": \"orion_intent\", \"arguments\": {\"action\": \"launch_app\", \"confidence\": 0.9, \"reason\": \"the user asked to open the file manager\", \"target\": \"file manager\", \"text\": \"\"}}

The tool name is always orion_intent. The action goes in the \"action\"
argument. Put the application or folder the user named in \"target\", and
the words to type or search for in \"text\". Leave the other one empty.";

/// The tool the model is offered.
///
/// The schema is generated from the capability list, so the model cannot
/// name a capability that Orion does not have.
pub fn tool_spec() -> ToolSpec {
    // "conversation" is not a capability — it is the answer that means
    // "this is ordinary talk, do nothing". It has to be in the schema,
    // because a model asked for a closed set will pick one of its
    // members, and "conversation" has to be one of them.
    let mut actions: Vec<serde_json::Value> = vec![serde_json::json!(CONVERSATION)];
    actions.extend(
        CapabilityKind::all()
            .iter()
            .map(|k| serde_json::json!(k.as_str())),
    );

    ToolSpec {
        name: TOOL_NAME.to_string(),
        description: "Report what the user wants Orion to do, and fill in the details.".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": actions,
                    "description": "What the user wants done. Use 'conversation' when the user is talking, asking a question, or talking about code."
                },
                "target": {
                    "type": "string",
                    "description": "Which application, window or folder, exactly as the user said it. Empty when the user did not say."
                },
                "text": {
                    "type": "string",
                    "description": "The words to type, or the thing to search for. Empty when the user did not say."
                },
                "confidence": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1,
                    "description": "How sure you are that this is what the user asked for. Use a low number when guessing."
                },
                "reason": {
                    "type": "string",
                    "description": "One short sentence saying why."
                }
            },
            "required": ["action", "confidence"]
        }),
    }
}

/// The action name that means "this is ordinary conversation".
pub const CONVERSATION: &str = "conversation";

/// Read the model's answer.
///
/// Returns `None` for ordinary conversation, and for any answer that
/// cannot be trusted: an unknown capability, a missing confidence, or a
/// confidence below the floor.
pub fn read_answer(call: &ToolCall) -> Option<Capability> {
    read_answer_detailed(call).ok().flatten()
}

/// Read a tool call, and say what was wrong with it if it could not be
/// read.
pub fn read_answer_detailed(call: &ToolCall) -> Result<Option<Capability>, &'static str> {
    let kind = match named_action(call) {
        // The model said "this is ordinary conversation". That is an
        // answer, and it is believed.
        Named::Conversation => return Ok(None),
        Named::Capability(kind) => kind,
        // The model named the capability in the *tool name* slot and left
        // the action field empty. It is saying the same thing a
        // different way.
        Named::Missing => match from_name(call) {
            Some(kind) => kind,
            None => return Err("the answer did not name an action"),
        },
        // The name named a real capability and the arguments named
        // something Orion does not have. The name is trusted: it is the
        // model's own word for the capability it means.
        Named::Unknown => match from_name(call) {
            Some(kind) => kind,
            None => return Err("the answer named a capability Orion does not have"),
        },
        // The name named a real capability and the arguments said
        // "conversation". The two halves disagree, and the answer cannot
        // be read. It is not treated as conversation, because the model
        // has said what it wants in one half and contradicted itself in
        // the other; it is treated as unreadable, and the repair pass
        // asks the model to say it again.
        Named::Contradicts => {
            return Err("the answer named a capability and also said conversation")
        }
    };

    read_capability(call, kind)
}

/// What the model said the action was.
enum Named {
    /// A capability Orion has.
    Capability(CapabilityKind),
    /// "conversation" — nothing should happen.
    Conversation,
    /// No action at all.
    Missing,
    /// An action Orion does not have.
    Unknown,
    /// The name and the arguments disagree.
    Contradicts,
}

/// The capability the model named, if it named one in the tool-name slot.
///
/// The tool is called `orion_intent`. A model that puts a *capability*
/// there — `{"name": "open_folder", ...}` — is saying the same thing a
/// different way, and the name is accepted as the action.
fn from_name(call: &ToolCall) -> Option<CapabilityKind> {
    CapabilityKind::parse(call.name.trim().to_ascii_lowercase().as_str())
}

/// Read the action out of the model's answer.
fn named_action(call: &ToolCall) -> Named {
    // A tool call for some other tool entirely is not an answer about
    // Orion's capabilities.
    if call.name != TOOL_NAME && from_name(call).is_none() {
        return Named::Unknown;
    }

    let action = call
        .arguments
        .get("action")
        .and_then(|a| a.as_str())
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| !a.is_empty());

    let Some(action) = action else {
        return Named::Missing;
    };

    if action == CONVERSATION {
        return match from_name(call) {
            // The model named a capability and also said "conversation".
            Some(_) => Named::Contradicts,
            None => Named::Conversation,
        };
    }

    match CapabilityKind::parse(&action) {
        Some(kind) => Named::Capability(kind),
        None => Named::Unknown,
    }
}

/// Read the slots of a capability whose action is already known.
fn read_capability(
    call: &ToolCall,
    kind: CapabilityKind,
) -> Result<Option<Capability>, &'static str> {
    let confidence = match call.arguments.get("confidence") {
        Some(serde_json::Value::Number(n)) => match n.as_f64() {
            Some(value) => value as f32,
            None => return Err("the confidence was not a number"),
        },
        Some(serde_json::Value::String(s)) => match s.trim().parse::<f32>() {
            Ok(value) => value,
            Err(_) => return Err("the confidence was not a number"),
        },
        // A missing confidence is malformed output, and malformed output
        // is ordinary conversation. The repair pass is what gives the
        // model another chance to say it properly.
        None => return Err("the answer did not say how confident it was"),
        // A confidence that is not a number at all is no confidence.
        Some(_) => return Err("the confidence was not a number"),
    };

    if !confidence.is_finite() {
        return Err("the confidence was not a number");
    }
    if confidence < CONFIDENCE_FLOOR {
        // A model that says it is unsure is believed. That is not
        // malformed output — it is an answer — so it is not repaired.
        return Ok(None);
    }

    let mut target = slot(&call.arguments, "target");
    let mut text = slot(&call.arguments, "text");
    let reason = slot(&call.arguments, "reason").unwrap_or_default();

    // A small model puts the name in the wrong slot more often than it
    // gets the shape wrong: "open the file manager" arrives with the
    // application in `text` and nothing in `target`.
    //
    // The slot that matters for the capability is filled from the other
    // one when it is empty. This is a repair of the *shape*, not of the
    // meaning: the name still has to pass the allowlist or the
    // known-folder list before anything happens.
    if needs_target(kind) && target.is_none() {
        target = text.clone();
    } else if (kind == CapabilityKind::Calculate || kind == CapabilityKind::SearchWeb)
        && text.is_none()
    {
        text = target.clone();
    }

    Ok(Some(Capability {
        kind,
        target,
        text,
        confidence,
        reason,
    }))
}

/// True when the capability cannot be carried out without a target.
fn needs_target(kind: CapabilityKind) -> bool {
    matches!(
        kind,
        CapabilityKind::LaunchApp
            | CapabilityKind::OpenFolder
            | CapabilityKind::BrowseUrl
            | CapabilityKind::CloseWindow
            | CapabilityKind::FocusWindow
    )
}

/// Read a string slot, treating a blank value as absent.
fn slot(arguments: &serde_json::Value, name: &str) -> Option<String> {
    let value = arguments.get(name)?.as_str()?.trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// The message sent when the model's answer could not be read.
///
/// # WHY THIS EXISTS
///
/// A small model gets the shape wrong in predictable ways: it writes
/// `"open_app"` instead of `"launch_app"`, or it leaves the confidence
/// out. Both are *fixable* — the model clearly knew what the user
/// wanted, it just did not write it in the form the schema asks for.
///
/// So the model is asked again, once, and told exactly what was wrong.
/// This is not a fallback to a keyword matcher: the second answer is
/// still the model's own, and if it is still unreadable the message
/// stays ordinary conversation.
pub fn repair_message(problem: &str) -> String {
    format!(
        "Your last answer could not be read: {problem}.\n\
         Answer again by calling the orion_intent tool.\n\
         The action must be exactly one of: {}.\n\
         The confidence must be a number between 0 and 1.",
        ACTION_NAMES
    )
}

/// Every action name the model may use, comma separated.
pub fn action_names() -> String {
    ACTION_NAMES.to_string()
}

/// The action names, in a stable order.
const ACTION_NAMES: &str = "conversation, launch_app, open_folder, browse_url, \
                            search_web, search_in_browser, type_text, close_window, \
                            focus_window, calculate";

/// Build the messages for the intent call.
///
/// # WHY THE GATE'S RANKING IS NOT HERE
///
/// An earlier version passed the gate's ranking to the model as a hint,
/// and it made the model *worse*. The ranking has nine capabilities in
/// it, so as a hint it says nothing, and the model latched onto
/// whichever it saw last. Measured against the real 1.5B model, with
/// the ranking in the prompt the model read "the weather in Tokyo is
/// nice today" as a request one time out of six; without it, two times
/// out of six. Both are wrong, and both are caught by the veto before
/// the model is asked — but the prompt should not be making the model's
/// job harder when the gate has already done its part.
///
/// The gate's job is the decision: "is this anywhere near a command, and
/// is it more like a command than like ordinary talk". The model's job
/// is the meaning. The mapping's job is the target. Keeping the three
/// apart is what made the model reliable.
pub fn messages(user_message: &str) -> Vec<ChatMessage> {
    let mut prompt = SYSTEM_PROMPT.to_string();

    // The model is told what it is allowed to name.
    //
    // Without this it has to guess which words are applications and which
    // are folders, and it guesses badly: "open the file manager" came back
    // as a request to open a *folder*. The vocabulary is generated from the
    // real allowlist and the real known-folder list, so it cannot drift
    // from what Orion can actually do.
    prompt.push_str("\n\nOrion can open these applications:");
    for name in crate::automation::apps::names() {
        prompt.push_str("\n- ");
        prompt.push_str(name);
    }
    prompt.push_str("\n\nOrion can open these folders:");
    for name in crate::automation::folders::names() {
        prompt.push_str("\n- ");
        prompt.push_str(name);
    }
    prompt.push_str(
        "\n\nTo open an application, use launch_app and name the application in \
         target. To open a folder, use open_folder and name the folder in \
         target.\nUse the closest name from the lists above in target. If the \
         name is in the applications list, or is an alias of one, use \
         launch_app. If it is in the folders list, use open_folder.",
    );

    vec![ChatMessage::system(prompt), ChatMessage::user(user_message)]
}

/// Read a structured answer out of plain text.
///
/// # WHY THIS EXISTS
///
/// The bundled `llama-server` renders the tool schema into the prompt but
/// does not parse the model's reply back into a `tool_calls` field — its
/// own log says *"tools param is not fully supported yet"*. The model
/// still makes the call; it just makes it as text:
///
/// ```text
/// <tool_call>
/// {"name": "orion_intent", "arguments": {"action": "launch_app", ...}}
/// </tool_call>
/// ```
///
/// A newer server would return that as a structured call, and
/// `read_answer` is tried first when it does. This is the fallback.
///
/// # WHY IT IS SAFE
///
/// It is deliberately strict. The text has to contain a JSON object that
/// names `orion_intent`, the arguments have to name a capability Orion
/// has, and the confidence has to clear the floor. Anything else — prose,
/// a half-written object, an unknown capability — is not an answer, and
/// the message stays ordinary conversation.
///
/// A malformed answer therefore costs a message its action. It can never
/// cause one.
pub fn read_text_answer(text: &str) -> Option<Capability> {
    read_text_answer_detailed(text).ok().flatten()
}

/// Read an answer out of plain text, and say what was wrong if it could
/// not be read.
///
/// The reason matters: it goes into the repair message, so the model is
/// told what to fix rather than being asked to try again in general.
pub fn read_text_answer_detailed(text: &str) -> Result<Option<Capability>, &'static str> {
    let cleaned = strip_invisible(text);
    if cleaned.trim().is_empty() {
        return Err("the answer was empty");
    }

    // The tool-call block, if the model wrapped the answer in one.
    let body = match between_tags(&cleaned, "tool_call") {
        Some(inner) => inner,
        None => cleaned.clone(),
    };

    // A code fence is another way models wrap JSON.
    let body = body
        .trim()
        .strip_prefix("```json")
        .or_else(|| body.trim().strip_prefix("```"))
        .map(|s| s.trim_end_matches("```").trim())
        .unwrap_or(body.trim());

    let value = match parse_json_object(body) {
        Some(value) => value,
        // The call written as a function call with named arguments:
        // `orion_intent(action="type_text", confidence=0.8)`.
        None => match parse_call_arguments(body) {
            Some(value) => value,
            None => return Err("the answer was not a readable tool call"),
        },
    };
    let call = match value.get("arguments") {
        // The tool-call shape: the arguments are nested.
        Some(serde_json::Value::Object(arguments)) => {
            let name = value
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or(TOOL_NAME)
                .to_string();

            // A model that puts the *capability* where the tool name goes
            // — `{"name": "open_folder", "arguments": {...}}` — is saying
            // the same thing a different way.
            //
            // The name is trusted over the arguments when the arguments
            // name a capability Orion does not have: a model that writes
            // `"name": "launch_app"` with `"action": "open_app"` has said
            // what it means in the name, and "open_app" is not a word
            // Orion uses.
            //
            // A `"conversation"` in the arguments is left alone. The
            // reader decides what a disagreement between the two halves
            // means, and it needs to see the disagreement.
            let mut arguments = arguments.clone();
            let named = CapabilityKind::parse(&name);
            let argued = arguments
                .get("action")
                .and_then(|a| a.as_str())
                .and_then(CapabilityKind::parse);
            let says_conversation = arguments
                .get("action")
                .and_then(|a| a.as_str())
                .map(|a| a.trim().eq_ignore_ascii_case(CONVERSATION))
                .unwrap_or(false);
            if let Some(named) = named.filter(|_| argued.is_none() && !says_conversation) {
                arguments.insert("action".to_string(), serde_json::json!(named.as_str()));
            }

            ToolCall {
                name,
                arguments: serde_json::Value::Object(arguments),
            }
        }
        // The plain shape: the arguments are the object itself.
        _ => ToolCall {
            name: TOOL_NAME.to_string(),
            arguments: value,
        },
    };
    read_answer_detailed(&call)
}

/// Remove the characters that are invisible but not empty.
///
/// The Qwen tool-call marker contains a zero-width space, and a model
/// that copies the marker copies it.
fn strip_invisible(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}'))
        .collect()
}

/// The text between `<tool_call>` and `</tool_call>`.
fn between_tags(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let lowered = text.to_ascii_lowercase();
    let start = lowered.find(&open)? + open.len();
    let end = lowered[start..].find(&close)? + start;
    Some(text[start..end].to_string())
}

/// Parse a tool call written as a function call with named arguments.
///
/// ```text
/// orion_intent(action="type_text", confidence=0.8, target="", text="hello")
/// ```
///
/// The arguments are turned into the same JSON object the other shapes
/// produce, so there is one place that decides what a valid answer is.
fn parse_call_arguments(text: &str) -> Option<serde_json::Value> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let inside = &text[open + 1..close];

    let mut fields = serde_json::Map::new();
    let mut rest = inside.trim();
    while !rest.is_empty() {
        let equals = rest.find('=')?;
        let key = rest[..equals].trim().trim_matches('"').to_string();
        let after = rest[equals + 1..].trim_start();

        let (value, consumed) = if let Some(stripped) = after.strip_prefix('"') {
            // A quoted string. An escaped quote inside it ends the string.
            let mut value = String::new();
            let mut escaped = false;
            let mut end = None;
            for (index, ch) in stripped.char_indices() {
                if escaped {
                    value.push(ch);
                    escaped = false;
                    continue;
                }
                match ch {
                    '\\' => escaped = true,
                    '"' => {
                        end = Some(index);
                        break;
                    }
                    _ => value.push(ch),
                }
            }
            let end = end?;
            (value, end + 2)
        } else {
            // A bare word or number, up to the next comma.
            let end = after.find(',').unwrap_or(after.len());
            (after[..end].trim().to_string(), end)
        };

        let parsed = match value.parse::<f64>() {
            Ok(number) => serde_json::Value::from(number),
            Err(_) => serde_json::Value::String(value),
        };
        fields.insert(key, parsed);

        rest = after[consumed..].trim_start();
        if let Some(stripped) = rest.strip_prefix(',') {
            rest = stripped.trim_start();
        }
    }

    if fields.is_empty() {
        None
    } else {
        Some(serde_json::Value::Object(fields))
    }
}

/// Parse the first complete JSON object in the text.
///
/// The braces are counted rather than searched for, so a brace inside a
/// string does not end the object early. A model that wraps the object in
/// an extra pair of braces — which happens when it copies a template that
/// escaped them — is handled too: the extra layer is peeled off.
fn parse_json_object(text: &str) -> Option<serde_json::Value> {
    let start = text.find('{')?;
    let body = &text[start..];

    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut end = None;

    for (index, ch) in body.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(index + 1);
                    break;
                }
            }
            _ => {}
        }
    }

    let mut candidate = body[..end?].to_string();

    // Peel off a redundant outer layer, at most twice.
    for _ in 0..2 {
        if serde_json::from_str::<serde_json::Value>(&candidate).is_ok() {
            break;
        }
        let trimmed = candidate.trim();
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            candidate = trimmed[1..trimmed.len() - 1].trim().to_string();
        } else {
            break;
        }
    }

    serde_json::from_str::<serde_json::Value>(&candidate).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            name: TOOL_NAME.to_string(),
            arguments,
        }
    }

    #[test]
    fn a_clear_request_is_read() {
        let capability = read_answer(&call(serde_json::json!({
            "action": "launch_app",
            "target": "file manager",
            "confidence": 0.95,
        })))
        .expect("a clear request must be read");

        assert_eq!(capability.kind, CapabilityKind::LaunchApp);
        assert_eq!(capability.target.as_deref(), Some("file manager"));
        assert!(capability.confidence > 0.9);
    }

    #[test]
    fn conversation_is_not_a_capability() {
        assert!(read_answer(&call(serde_json::json!({
            "action": "conversation",
            "confidence": 0.99,
        })))
        .is_none());
    }

    #[test]
    fn an_unknown_capability_is_refused() {
        assert!(read_answer(&call(serde_json::json!({
            "action": "launch_missiles",
            "confidence": 0.99,
        })))
        .is_none());
    }

    #[test]
    fn a_low_confidence_is_refused() {
        assert!(read_answer(&call(serde_json::json!({
            "action": "launch_app",
            "target": "calculator",
            "confidence": 0.4,
        })))
        .is_none());
        // Exactly on the floor is allowed; just below it is not.
        assert!(read_answer(&call(serde_json::json!({
            "action": "launch_app",
            "confidence": CONFIDENCE_FLOOR,
        })))
        .is_some());
        assert!(read_answer(&call(serde_json::json!({
            "action": "launch_app",
            "confidence": CONFIDENCE_FLOOR - 0.01,
        })))
        .is_none());
    }

    #[test]
    fn a_missing_confidence_is_refused() {
        assert!(read_answer(&call(serde_json::json!({
            "action": "launch_app",
        })))
        .is_none());
    }

    #[test]
    fn a_call_to_a_different_tool_is_refused() {
        let wrong = ToolCall {
            name: "something_else".to_string(),
            arguments: serde_json::json!({"action": "launch_app", "confidence": 0.99}),
        };
        assert!(read_answer(&wrong).is_none());
    }

    #[test]
    fn a_blank_slot_is_treated_as_absent() {
        let capability = read_answer(&call(serde_json::json!({
            "action": "launch_app",
            "target": "   ",
            "confidence": 0.9,
        })))
        .unwrap();
        assert_eq!(capability.target, None);
    }

    #[test]
    fn a_json_answer_in_plain_text_is_read() {
        let text = r#"```json
{"action": "search_web", "text": "rust programming", "confidence": 0.88}
```"#;
        let capability = read_text_answer(text).expect("the JSON answer must be read");
        assert_eq!(capability.kind, CapabilityKind::SearchWeb);
        assert_eq!(capability.text.as_deref(), Some("rust programming"));
    }

    #[test]
    fn prose_is_not_read_as_an_answer() {
        assert!(read_text_answer("Sure! I will open the calculator for you.").is_none());
        assert!(read_text_answer("").is_none());
        assert!(read_text_answer("not json at all").is_none());
    }

    /// The shape the bundled `llama-server` produces: a tool call as text,
    /// with the invisible character the Qwen marker carries.
    #[test]
    fn a_tool_call_written_as_text_is_read() {
        let text = "<\u{200b}tool_call>\n{\"name\": \"orion_intent\", \"arguments\": {\"action\": \"launch_app\", \"target\": \"file manager\", \"confidence\": 1.0}}\n</\u{200b}tool_call>";
        let capability = read_text_answer(text).expect("the tool call must be read");
        assert_eq!(capability.kind, CapabilityKind::LaunchApp);
        assert_eq!(capability.target.as_deref(), Some("file manager"));
    }

    /// A model that copies an escaped template wraps the object in an
    /// extra pair of braces. The extra layer is peeled off.
    #[test]
    fn a_doubled_object_is_read() {
        let text = "<tool_call>\n{{\"name\": \"orion_intent\", \"arguments\": {\"action\": \"open_folder\", \"target\": \"downloads\", \"confidence\": 0.9}}}}\n</tool_call>";
        let capability = read_text_answer(text).expect("the tool call must be read");
        assert_eq!(capability.kind, CapabilityKind::OpenFolder);
        assert_eq!(capability.target.as_deref(), Some("downloads"));
    }

    /// The plain shape — the arguments with no wrapper — is read too.
    #[test]
    fn a_plain_argument_object_is_read() {
        let text = "{\"action\": \"type_text\", \"text\": \"hello\", \"confidence\": 0.8}";
        let capability = read_text_answer(text).expect("the answer must be read");
        assert_eq!(capability.kind, CapabilityKind::TypeText);
        assert_eq!(capability.text.as_deref(), Some("hello"));
    }

    /// A tool call for a capability Orion does not have is still refused.
    #[test]
    fn an_unknown_capability_in_text_is_refused() {
        let text = "<tool_call>{\"name\": \"orion_intent\", \"arguments\": {\"action\": \"launch_missiles\", \"confidence\": 1.0}}</tool_call>";
        assert!(read_text_answer(text).is_none());
    }

    /// A tool call that is cut off is not an answer.
    #[test]
    fn a_truncated_tool_call_is_refused() {
        let text =
            "<tool_call>{\"name\": \"orion_intent\", \"arguments\": {\"action\": \"launch_app\"";
        assert!(read_text_answer(text).is_none());
    }

    /// The shape a small model writes when it imitates a function call
    /// rather than a JSON object.
    #[test]
    fn a_call_with_named_arguments_is_read() {
        let text = "orion_intent(action=\"type_text\", confidence=0.8, reason=\"wants notes\", target=\"\", text=\"Write down the meeting notes\")";
        let capability = read_text_answer(text).expect("the call must be read");
        assert_eq!(capability.kind, CapabilityKind::TypeText);
        assert_eq!(
            capability.text.as_deref(),
            Some("Write down the meeting notes")
        );
        assert!(capability.confidence > 0.7);
    }

    /// The same call with the JSON body in the parentheses.
    #[test]
    fn a_call_with_a_json_body_is_read() {
        let text = "orion_intent({\"action\": \"launch_app\", \"target\": \"notepad\", \"confidence\": 1.0})";
        let capability = read_text_answer(text).expect("the call must be read");
        assert_eq!(capability.kind, CapabilityKind::LaunchApp);
        assert_eq!(capability.target.as_deref(), Some("notepad"));
    }

    /// A conversation answer in the named-argument shape is still chat.
    #[test]
    fn a_conversation_call_is_not_a_capability() {
        let text =
            "orion_intent(action=\"conversation\", confidence=0.5, reason=\"asking a question\")";
        assert!(read_text_answer(text).is_none());
    }

    // --- The shapes a small model actually writes.

    /// A model that puts the capability where the tool name goes.
    ///
    /// This is what the 1.5B model does most of the time, and it is
    /// saying the same thing a different way.
    #[test]
    fn a_capability_in_the_name_slot_is_read() {
        let text = "<\u{200b}tool_call>{\"name\": \"launch_app\", \"arguments\": {\"action\": \"launch_app\", \"target\": \"file manager\", \"confidence\": 0.9}}</\u{200b}tool_call>";
        let capability = read_text_answer(text).expect("the tool call must be read");
        assert_eq!(capability.kind, CapabilityKind::LaunchApp);
        assert_eq!(capability.target.as_deref(), Some("file manager"));
    }

    /// The same model writes the capability in the name slot and leaves
    /// the action field out entirely. The action comes from the name.
    ///
    /// The confidence is still required. A model that says what it wants
    /// but not how sure it is has not answered, and the repair pass asks
    /// it again.
    #[test]
    fn a_capability_in_the_name_slot_with_no_action_is_read() {
        let text = "<\u{200b}tool_call>{\"name\": \"open_folder\", \"arguments\": {\"target\": \"Downloads\", \"confidence\": 0.9}}</\u{200b}tool_call>";
        let capability = read_text_answer(text).expect("the tool call must be read");
        assert_eq!(capability.kind, CapabilityKind::OpenFolder);
        assert_eq!(capability.target.as_deref(), Some("Downloads"));
    }

    /// The same answer without the confidence is not an answer.
    #[test]
    fn a_capability_in_the_name_slot_without_a_confidence_is_refused() {
        let text = "<\u{200b}tool_call>{\"name\": \"open_folder\", \"arguments\": {\"target\": \"Downloads\"}}</\u{200b}tool_call>";
        assert!(read_text_answer(text).is_none());
    }

    /// The model wrote a near-synonym for the capability. It means the
    /// capability it clearly means.
    #[test]
    fn a_near_synonym_for_a_capability_is_read() {
        for (said, meant) in [
            ("open_app", CapabilityKind::LaunchApp),
            ("open_dir", CapabilityKind::OpenFolder),
            ("write_text", CapabilityKind::TypeText),
            ("close_app", CapabilityKind::CloseWindow),
            ("bring_to_front", CapabilityKind::FocusWindow),
            ("calc", CapabilityKind::Calculate),
        ] {
            let capability = read_answer(&call(serde_json::json!({
                "action": said,
                "target": "notepad",
                "text": "hello",
                "confidence": 0.9,
            })))
            .unwrap_or_else(|| panic!("'{said}' must be read"));
            assert_eq!(
                capability.kind, meant,
                "'{said}' was read as the wrong capability"
            );
        }
    }

    /// A word that is not a near-synonym of any capability is refused.
    #[test]
    fn a_word_that_is_not_a_capability_is_refused() {
        for said in [
            "launch_missiles",
            "open_website",
            "send_email",
            "delete_everything",
        ] {
            assert!(
                read_answer(&call(serde_json::json!({
                    "action": said,
                    "target": "notepad",
                    "confidence": 0.9,
                })))
                .is_none(),
                "'{said}' must not be read as a capability"
            );
        }
    }

    /// The model put the application in the wrong slot.
    ///
    /// "open the file manager" arrives with the name in `text` and
    /// nothing in `target`. The slot that matters for the capability is
    /// filled from the other one. This is a repair of the *shape*, not of
    /// the meaning: the name still has to pass the allowlist before
    /// anything happens.
    #[test]
    fn a_target_in_the_text_slot_is_moved() {
        let capability = read_answer(&call(serde_json::json!({
            "action": "launch_app",
            "target": "",
            "text": "file manager",
            "confidence": 0.9,
        })))
        .expect("the answer must be read");
        assert_eq!(capability.kind, CapabilityKind::LaunchApp);
        assert_eq!(capability.target.as_deref(), Some("file manager"));
    }

    /// The same repair, the other way round: the expression arrived in
    /// the target slot.
    #[test]
    fn an_expression_in_the_target_slot_is_moved() {
        let capability = read_answer(&call(serde_json::json!({
            "action": "calculate",
            "target": "10 + 5 * 2",
            "text": "",
            "confidence": 0.9,
        })))
        .expect("the answer must be read");
        assert_eq!(capability.kind, CapabilityKind::Calculate);
        assert_eq!(capability.text.as_deref(), Some("10 + 5 * 2"));
    }

    /// A missing confidence is a malformed answer, and it is said so.
    #[test]
    fn a_missing_confidence_says_what_was_wrong() {
        let error = read_answer_detailed(&call(serde_json::json!({
            "action": "launch_app",
            "target": "notepad",
        })))
        .expect_err("the answer must not be readable");
        assert!(error.contains("confident"), "the reason was: {error}");
    }

    /// An unknown capability is a malformed answer, and it is said so.
    #[test]
    fn an_unknown_capability_says_what_was_wrong() {
        let error = read_answer_detailed(&call(serde_json::json!({
            "action": "launch_missiles",
            "confidence": 0.9,
        })))
        .expect_err("the answer must not be readable");
        assert!(error.contains("capability"), "the reason was: {error}");
    }

    /// The model named a capability and also said "conversation".
    ///
    /// The two halves of the answer disagree. It is not read as chat —
    /// the model has said what it wants in one half — and it is not read
    /// as the capability either. It is unreadable, and the repair pass
    /// asks the model to say it again.
    #[test]
    fn an_answer_that_contradicts_itself_is_unreadable() {
        let text = "<\u{200b}tool_call>{\"name\": \"launch_app\", \"arguments\": {\"action\": \"conversation\", \"confidence\": 0.0}}</\u{200b}tool_call>";
        let error = read_text_answer_detailed(text).expect_err("the answer must not be readable");
        assert!(error.contains("capability"), "the reason was: {error}");
    }

    /// Prose is never an answer, and it says so.
    #[test]
    fn prose_says_what_was_wrong() {
        let error = read_text_answer_detailed("Sure! I will open the calculator for you.")
            .expect_err("the answer must not be readable");
        assert!(!error.is_empty());
    }

    /// An empty answer says so.
    #[test]
    fn an_empty_answer_says_what_was_wrong() {
        let error = read_text_answer_detailed("   ").expect_err("the answer must not be readable");
        assert!(error.contains("empty"), "the reason was: {error}");
    }
}
