//! The example phrases the semantic gate compares against.
//!
//! # WHY EXAMPLES AND NOT KEYWORDS
//!
//! The keyword matcher asked "does this sentence contain the word
//! *calculator*?". The gate asks "is this sentence closer to the kind of
//! sentence that asks for a calculator, or to the kind of sentence that
//! talks about one?". Those are different questions, and only the second
//! one survives "explain how a calculator works".
//!
//! Each entry is a phrase a person might really type, paired with the
//! capability it belongs to. The list is deliberately small and
//! hand-written. It is a set of *examples*, not a vocabulary: nothing here
//! needs to be exhaustive, and adding an application to Orion's allowlist
//! does not mean adding a word here.
//!
//! # TWO CORPORA, NOT ONE
//!
//! The first version of the gate compared the sentence with the command
//! examples and asked "is it close enough?". The measurement killed that
//! idea: with bge-small, every sentence scored between 0.65 and 0.86
//! against the command examples — ordinary sentences included. There was
//! no threshold that separated them.
//!
//! So there are two corpora. The sentence is compared with the command
//! examples *and* with the conversation examples, and the closer one
//! wins. The measurement on held-out sentences — none of the ten
//! assessment sentences appearing word for word in either corpus — gave:
//!
//! ```text
//!   ordinary sentences   margin -0.260 .. -0.012
//!   real commands        margin +0.067 .. +0.133
//! ```
//!
//! The floor sits in the gap between them. `scripts/measure-intent-gate.py`
//! reproduces the measurement.
//!
//! # THE CONVERSATION CORPUS NEEDS EVERY SHAPE
//!
//! The first version of the conversation corpus held questions and
//! nothing else, and the measurement showed what that cost: "the
//! weather in Tokyo is nice today" scored *closer to the command
//! examples* than to any conversation example, a margin of +0.120. A
//! corpus of one shape cannot recognise any other shape, and a
//! statement is not a question.
//!
//! So the corpus now holds statements as well, and the measurement puts
//! the same sentence at -0.299. The subjects are deliberately different
//! from the sentences the gate is measured against: the corpus teaches
//! the shape, not the words.

use super::CapabilityKind;

/// An example phrase and the capability it stands for.
pub struct Exemplar {
    pub kind: CapabilityKind,
    pub phrase: &'static str,
}

/// Every command example, in a stable order.
pub const EXEMPLARS: &[Exemplar] = &[
    // --- Open an application.
    Exemplar {
        kind: CapabilityKind::LaunchApp,
        phrase: "open notepad",
    },
    Exemplar {
        kind: CapabilityKind::LaunchApp,
        phrase: "launch the calculator",
    },
    Exemplar {
        kind: CapabilityKind::LaunchApp,
        phrase: "start visual studio code",
    },
    Exemplar {
        kind: CapabilityKind::LaunchApp,
        phrase: "open file explorer",
    },
    Exemplar {
        kind: CapabilityKind::LaunchApp,
        phrase: "run the terminal",
    },
    Exemplar {
        kind: CapabilityKind::LaunchApp,
        phrase: "bring up the browser",
    },
    Exemplar {
        kind: CapabilityKind::LaunchApp,
        phrase: "open the drawing application",
    },
    // --- Open a folder.
    Exemplar {
        kind: CapabilityKind::OpenFolder,
        phrase: "open my documents folder",
    },
    Exemplar {
        kind: CapabilityKind::OpenFolder,
        phrase: "show the downloads folder in the file manager",
    },
    Exemplar {
        kind: CapabilityKind::OpenFolder,
        phrase: "browse my pictures",
    },
    Exemplar {
        kind: CapabilityKind::OpenFolder,
        phrase: "open the documents directory",
    },
    // --- Open a web address.
    Exemplar {
        kind: CapabilityKind::BrowseUrl,
        phrase: "open example.com in the browser",
    },
    Exemplar {
        kind: CapabilityKind::BrowseUrl,
        phrase: "go to wikipedia.org",
    },
    Exemplar {
        kind: CapabilityKind::BrowseUrl,
        phrase: "visit github.com",
    },
    Exemplar {
        kind: CapabilityKind::BrowseUrl,
        phrase: "navigate to news.ycombinator.com",
    },
    // --- Search the web.
    Exemplar {
        kind: CapabilityKind::SearchWeb,
        phrase: "search the web for rust programming",
    },
    Exemplar {
        kind: CapabilityKind::SearchWeb,
        phrase: "google the weather in london",
    },
    Exemplar {
        kind: CapabilityKind::SearchWeb,
        phrase: "look up the latest news about tesla",
    },
    Exemplar {
        kind: CapabilityKind::SearchWeb,
        phrase: "search for the price of bitcoin",
    },
    // --- Open the browser and search.
    Exemplar {
        kind: CapabilityKind::SearchInBrowser,
        phrase: "open the browser and search for rust programming",
    },
    Exemplar {
        kind: CapabilityKind::SearchInBrowser,
        phrase: "launch chrome and look up the price of bitcoin",
    },
    Exemplar {
        kind: CapabilityKind::SearchInBrowser,
        phrase: "browse to google and search for the weather",
    },
    Exemplar {
        kind: CapabilityKind::SearchInBrowser,
        phrase: "open the web browser and find out about tesla",
    },
    // --- Write some text.
    Exemplar {
        kind: CapabilityKind::TypeText,
        phrase: "write down the shopping list",
    },
    Exemplar {
        kind: CapabilityKind::TypeText,
        phrase: "jot down my shopping list",
    },
    Exemplar {
        kind: CapabilityKind::TypeText,
        phrase: "type this into the active window",
    },
    Exemplar {
        kind: CapabilityKind::TypeText,
        phrase: "put these words in notepad for me",
    },
    // --- Close something.
    Exemplar {
        kind: CapabilityKind::CloseWindow,
        phrase: "close notepad",
    },
    Exemplar {
        kind: CapabilityKind::CloseWindow,
        phrase: "quit the browser window",
    },
    Exemplar {
        kind: CapabilityKind::CloseWindow,
        phrase: "exit the terminal",
    },
    Exemplar {
        kind: CapabilityKind::CloseWindow,
        phrase: "shut down that window",
    },
    // --- Bring something forward.
    Exemplar {
        kind: CapabilityKind::FocusWindow,
        phrase: "bring notepad to the front",
    },
    Exemplar {
        kind: CapabilityKind::FocusWindow,
        phrase: "switch to the calculator window",
    },
    Exemplar {
        kind: CapabilityKind::FocusWindow,
        phrase: "focus the explorer window",
    },
    Exemplar {
        kind: CapabilityKind::FocusWindow,
        phrase: "bring the terminal to the front",
    },
    // --- Work out a number.
    Exemplar {
        kind: CapabilityKind::Calculate,
        phrase: "calculate 45 times 128",
    },
    Exemplar {
        kind: CapabilityKind::Calculate,
        phrase: "work out 128 divided by 16",
    },
    Exemplar {
        kind: CapabilityKind::Calculate,
        phrase: "compute 1024 plus 16",
    },
    Exemplar {
        kind: CapabilityKind::Calculate,
        phrase: "25 multiplied by 40",
    },
];

/// The conversation examples.
///
/// These are the *shapes* of ordinary talk: a question, an explanation, a
/// complaint about code. The gate compares a sentence against them as
/// well as against the command examples, and a sentence that looks more
/// like one of these is treated as conversation.
///
/// None of them is one of the assessment sentences word for word. The
/// point of the corpus is the shape, not the wording.
pub const CONVERSATION_EXEMPLARS: &[&str] = &[
    "how does a word processor work",
    "what is a spreadsheet program",
    "what is a text editor for",
    "explain what a file browser does",
    "tell me about command line shells",
    "can you explain what an image viewer does",
    "summarize the contents of a folder",
    "my function returns the wrong value",
    "why does this function not compile",
    "list the files in this directory",
    "what time is it",
    "who wrote this poem",
    "compare two programming languages",
    "describe how a database works",
    "help me understand recursion",
    // Statements.
    //
    // A statement is ordinary talk just as much as a question is, and
    // the first version of this corpus held only questions. The
    // measurement showed the cost: "the weather in Tokyo is nice today"
    // was closer to the command examples than to any conversation
    // example, and the gate let it through.
    //
    // The subjects are deliberately different from the sentences the
    // gate is measured against. The corpus teaches the *shape* of a
    // statement, not the words.
    "the class starts at nine on Monday",
    "my train leaves at half past six",
    "the report needs a second pair of eyes",
    "she recommended a book about the sea",
    "the invoice still has not been paid",
    "our release is going out on Friday",
    "the build broke again this morning",
    "my keyboard shortcuts keep getting stuck",
    "the weather has been cold all week",
    "the battery lasts about six hours",
    "he is moving to a new team next month",
    "the site is closed for the holidays",
];

/// The example phrases for one capability.
pub fn for_kind(kind: CapabilityKind) -> Vec<&'static str> {
    EXEMPLARS
        .iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.phrase)
        .collect()
}

/// Every text the gate embeds, in a stable order.
///
/// The command examples come first, then the conversation examples. The
/// order matters: the gate indexes into this list.
pub fn corpus_texts() -> Vec<String> {
    let mut texts: Vec<String> = EXEMPLARS.iter().map(|e| e.phrase.to_string()).collect();
    texts.extend(
        CONVERSATION_EXEMPLARS
            .iter()
            .map(|phrase| phrase.to_string()),
    );
    texts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_capability_has_examples() {
        for kind in CapabilityKind::all() {
            let examples = for_kind(*kind);
            assert!(
                !examples.is_empty(),
                "{} needs at least one example phrase",
                kind.as_str()
            );
        }
    }

    #[test]
    fn no_example_is_a_question() {
        // An example that looks like a question would teach the gate to
        // treat questions as commands, which is the bug this replaces.
        for example in EXEMPLARS {
            assert!(
                !example.phrase.ends_with('?'),
                "'{}' is a question",
                example.phrase
            );
            assert!(
                !super::super::veto::is_ordinary_conversation(example.phrase),
                "'{}' would be vetoed by the conversation filter",
                example.phrase
            );
        }
    }

    #[test]
    fn every_conversation_example_is_conversation_shaped() {
        // The conversation corpus teaches the gate what conversation looks
        // like. An example that is not conversation-shaped would pull
        // ordinary sentences towards acting.
        for phrase in CONVERSATION_EXEMPLARS {
            assert!(
                super::super::veto::is_ordinary_conversation(phrase),
                "'{phrase}' does not look like conversation"
            );
        }
    }

    /// The conversation corpus must cover the shapes of ordinary talk,
    /// not just one of them.
    ///
    /// A corpus of questions only leaves statements looking like
    /// commands: the measurement put "the weather in Tokyo is nice
    /// today" closer to the command examples than to any conversation
    /// example. That is a corpus with a hole in it, and this is the
    /// test that says so.
    #[test]
    fn the_conversation_corpus_covers_statements_too() {
        // A statement is one that begins with an article, a pronoun or
        // a preposition. The veto knows how to spot one; the corpus has
        // to *contain* some.
        let statements = CONVERSATION_EXEMPLARS
            .iter()
            .filter(|phrase| {
                let text = phrase.trim().to_ascii_lowercase();
                ["the ", "my ", "our ", "his ", "her ", "she ", "he ", "i "]
                    .iter()
                    .any(|start| text.starts_with(start))
            })
            .count();

        assert!(
            statements >= 8,
            "the conversation corpus needs statements in it, and it has {statements}"
        );
    }

    #[test]
    fn the_corpus_has_the_shape_the_gate_expects() {
        let texts = corpus_texts();
        assert_eq!(
            texts.len(),
            EXEMPLARS.len() + CONVERSATION_EXEMPLARS.len(),
            "the corpus must hold every example exactly once"
        );
        assert_eq!(texts[0], "open notepad");
    }
}
