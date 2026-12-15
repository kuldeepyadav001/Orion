//! The first layer: is this sentence ordinary conversation?
//!
//! # WHY THIS IS DETERMINISTIC
//!
//! The keyword matcher that this replaces fired on the word "calculator"
//! anywhere in a sentence. That is the wrong shape entirely: the problem
//! was never "which words appear", it was "is this a request to do
//! something".
//!
//! So this layer looks only at the *shape* of the sentence — is it a
//! question, is it a statement about code, is it a request for an
//! explanation — and it can only ever answer "this is conversation".
//! It never decides that something should happen. That is the model's
//! job, and the model's job is a guess.
//!
//! A question that also wants an action ("can you open notepad and tell
//! me the time") is treated as conversation. That is the safe reading, and
//! the user can always ask again in a plainer form.

/// Prefixes that mean the user is asking a question or asking for an
/// explanation, not asking Orion to do something.
const CONVERSATION_PREFIXES: &[&str] = &[
    "explain",
    "what",
    "why",
    "how",
    "who",
    "when",
    "where",
    "which",
    "whose",
    "can you",
    "could you",
    "would you",
    "will you",
    "do you",
    "does",
    "did",
    "is ",
    "are ",
    "was ",
    "were ",
    "should i",
    "shall i",
    "tell me about",
    "tell me what",
    "describe",
    "summarize",
    "summarise",
    "show me",
    "give me",
    "list ",
    "define",
    "compare",
    "difference between",
    "help me understand",
    "i have a question",
    "i wonder",
    "i wanted to know",
];

/// The words a *statement* can begin with.
///
/// # WHY THIS EXISTS
///
/// A sentence that begins with an article, a pronoun or a preposition is
/// saying something, not asking Orion to do something. "The weather in
/// Tokyo is nice today" and "I keep forgetting my password" are both
/// statements, and the model — a small one — reads both of them as
/// requests and hands back an action with high confidence.
///
/// The rule is grammatical, not topical. It does not know what a
/// calculator or a file manager is; it knows that a sentence cannot be
/// an instruction if it begins with "the". A command begins with a verb
/// — "open", "close", "write", "bring", "look" — and those are left
/// alone.
///
/// # WHAT IT IS NOT
///
/// This is not the keyword matcher this phase replaced. That one chose
/// *what to do* from the words in the sentence, and it opened things.
/// This one can only ever answer "this is conversation", so a sentence
/// it gets wrong costs the user an action and nothing else. And the
/// rule is about the shape of the sentence, not about what it is about:
/// there is no application or folder in this list.
const STATEMENT_STARTS: &[&str] = &[
    // Articles and pronouns.
    "a ",
    "an ",
    "the ",
    "my ",
    "your ",
    "our ",
    "their ",
    "his ",
    "her ",
    "its ",
    "this ",
    "that ",
    "these ",
    "those ",
    "i ",
    "we ",
    "they ",
    "he ",
    "she ",
    "it ",
    "you ",
    "there ",
    "someone ",
    "somebody ",
    "everyone ",
    "everything ",
    "something ",
    "nothing ",
    "anyone ",
    // Prepositions.
    "in ",
    "on ",
    "at ",
    "for ",
    "with ",
    "from ",
    "to ",
    "by ",
    "of ",
    "about ",
    "after ",
    "before ",
    "during ",
    "since ",
    "until ",
    "over ",
    "under ",
    "into ",
    "onto ",
    "near ",
    "between ",
    "through ",
    "across ",
    // Time and place words.
    "today ",
    "yesterday ",
    "tomorrow ",
    "tonight ",
    "morning ",
    "afternoon ",
    "evening ",
    "last ",
    "next ",
    "every ",
    "sometimes ",
    "always ",
    "never ",
    "often ",
];

/// Fragments that mean the sentence is about code, not about the desktop.
const CODE_MARKERS: &[&str] = &[
    " in my code",
    " in this code",
    " in the code",
    "my function",
    "my method",
    "my script",
    "my class",
    "the bug in",
    "compile error",
    "stack trace",
    " in rust",
    " in python",
    " in javascript",
    " in typescript",
    " in c++",
    " in java",
    " in sql",
];

/// True when the sentence is ordinary conversation.
///
/// This is a veto, not a decision. It answers "should we definitely not
/// act on this?" — and when it says no, the message goes to the model as
/// a normal turn.
pub fn is_ordinary_conversation(message: &str) -> bool {
    let text = message.trim().to_ascii_lowercase();
    if text.is_empty() {
        return true;
    }

    // A question is a question, whatever else it contains.
    if text.ends_with('?') {
        return true;
    }

    // A sentence that starts by asking for something is asking for
    // information, not for an action.
    if CONVERSATION_PREFIXES
        .iter()
        .any(|prefix| text.starts_with(prefix))
    {
        return true;
    }

    // A sentence about code is not a request to change the computer.
    if CODE_MARKERS.iter().any(|marker| text.contains(marker)) {
        return true;
    }

    // A sentence that begins with an article, a pronoun or a preposition
    // is a statement. It is saying something, not asking for something
    // to be done, and a small model reads it as a request.
    if STATEMENT_STARTS.iter().any(|start| text.starts_with(start)) {
        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seven ordinary sentences from the assessment. None of them may
    /// be treated as a command.
    #[test]
    fn ordinary_sentences_are_ordinary_conversation() {
        for sentence in [
            "explain how a calculator works",
            "the calc function in my code is wrong",
            "show me the documents",
            "what is a file manager used for",
            "tell me about the terminal in Linux",
            "can you explain what a file explorer does",
            "summarize the downloads folder contents",
        ] {
            assert!(
                is_ordinary_conversation(sentence),
                "'{sentence}' must be treated as conversation"
            );
        }
    }

    /// The three real commands from the same list. None of them may be
    /// vetoed, or the intent step could never act.
    #[test]
    fn real_commands_are_not_vetoed() {
        for sentence in [
            "open the file manager",
            "write down the meeting notes",
            "open downloads",
        ] {
            assert!(
                !is_ordinary_conversation(sentence),
                "'{sentence}' must not be vetoed"
            );
        }
    }

    #[test]
    fn a_question_is_always_conversation() {
        for sentence in [
            "can you open notepad?",
            "what time is it?",
            "open the file manager?",
        ] {
            assert!(is_ordinary_conversation(sentence));
        }
    }

    #[test]
    fn a_sentence_about_code_is_conversation() {
        assert!(is_ordinary_conversation(
            "the calc function in my code is wrong"
        ));
        assert!(is_ordinary_conversation(
            "why does this rust function not compile"
        ));
    }

    #[test]
    fn an_empty_message_is_conversation() {
        assert!(is_ordinary_conversation(""));
        assert!(is_ordinary_conversation("   "));
    }

    /// A statement is not a request, whatever it is about.
    ///
    /// These are the sentences a small model reads as a request: it
    /// hands back an action with high confidence for every one of them.
    #[test]
    fn a_statement_is_not_a_request() {
        for sentence in [
            "the build is failing on the main branch",
            "the weather in Tokyo is nice today",
            "my keyboard shortcuts keep getting stuck",
            "the meeting was moved to Thursday",
            "the invoice needs approving before Friday",
            "our team is short staffed this sprint",
            "I keep forgetting my password",
            "she recommended a book about the sea",
            "the train arrives at half past six",
            "I think the new laptop has a faster processor",
            "in the office the wifi keeps dropping",
            "it turns out the deadline is next week",
        ] {
            assert!(
                is_ordinary_conversation(sentence),
                "'{sentence}' must be treated as conversation"
            );
        }
    }

    /// The rule is grammatical. A sentence that begins with a verb is
    /// not a statement, and a command must still get through.
    #[test]
    fn a_command_that_begins_with_a_verb_is_not_vetoed() {
        for sentence in [
            "open the file manager",
            "write down the meeting notes",
            "open downloads",
            "close notepad",
            "bring notepad to the front",
            "look up the latest news about tesla",
            "jot down my shopping list",
            "quit the browser window",
            "switch to the calculator window",
            "focus the explorer window",
            "browse my pictures",
            "go to wikipedia.org",
        ] {
            assert!(
                !is_ordinary_conversation(sentence),
                "'{sentence}' must not be vetoed"
            );
        }
    }
}
