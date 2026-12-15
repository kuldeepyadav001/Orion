//! The well-known folders Orion can open.
//!
//! # WHY THIS IS A FIXED LIST
//!
//! "Open my documents" is a request to open a *folder*, and a folder is a
//! path on the disk. If the user's words became the path, then
//! "open /etc/shadow" or "open ~/.ssh" would be a request Orion could
//! carry out, and the file manager would happily open it.
//!
//! So the words are matched against a fixed list of folders, and the path
//! comes from the operating system's own answer about where those folders
//! are. The user chooses *which* folder from a closed set; they never
//! choose the path.
//!
//! # WHERE THE PATHS COME FROM
//!
//! On Linux the `xdg-user-dir` helper knows where the user has put their
//! documents, and it is asked rather than guessed. On Windows and macOS
//! the location is fixed by the platform.

use std::path::PathBuf;

/// One of the folders Orion knows how to open.
pub struct KnownFolder {
    /// The words that name it.
    pub id: &'static str,
    /// What to call it in a message.
    pub label: &'static str,
    /// The words that resolve to it.
    pub aliases: &'static [&'static str],
}

/// Every folder Orion can open.
pub const KNOWN_FOLDERS: &[KnownFolder] = &[
    KnownFolder {
        id: "documents",
        label: "Documents",
        aliases: &["documents", "document", "docs", "my documents", "doc"],
    },
    KnownFolder {
        id: "downloads",
        label: "Downloads",
        aliases: &["downloads", "download", "my downloads"],
    },
    KnownFolder {
        id: "pictures",
        label: "Pictures",
        aliases: &["pictures", "picture", "photos", "images", "my pictures"],
    },
    KnownFolder {
        id: "music",
        label: "Music",
        aliases: &["music", "songs"],
    },
    KnownFolder {
        id: "videos",
        label: "Videos",
        aliases: &["videos", "video", "movies"],
    },
    KnownFolder {
        id: "desktop",
        label: "Desktop",
        aliases: &["desktop", "my desktop"],
    },
    KnownFolder {
        id: "home",
        label: "Home",
        aliases: &["home", "my home", "home folder", "user folder"],
    },
];

/// Resolve a phrase to one of the known folders.
pub fn resolve(phrase: &str) -> Option<&'static KnownFolder> {
    let needle = normalise(phrase);
    if needle.is_empty() {
        return None;
    }

    KNOWN_FOLDERS.iter().find(|f| f.id == needle).or_else(|| {
        KNOWN_FOLDERS
            .iter()
            .find(|f| f.aliases.iter().any(|a| *a == needle))
    })
}

/// The names of every folder Orion can open, for a refusal message.
pub fn names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = KNOWN_FOLDERS.iter().map(|f| f.label).collect();
    names.sort_unstable();
    names
}

/// The message shown when a request is refused.
pub fn refusal_message(phrase: &str) -> String {
    let asked = phrase.trim();
    let asked = if asked.is_empty() { "that" } else { asked };
    format!(
        "I don't know a folder called '{asked}'. Orion can open: {}.",
        names().join(", ")
    )
}

/// The real path of a known folder on this machine.
///
/// Returns `None` when the platform does not have that folder, so the
/// caller can say so honestly rather than opening the wrong thing.
pub fn path_for(folder: &KnownFolder) -> Option<PathBuf> {
    match folder.id {
        "home" => home_dir(),
        "documents" => user_folder("Documents", "DOCUMENTS"),
        "downloads" => user_folder("Downloads", "DOWNLOAD"),
        "pictures" => user_folder("Pictures", "PICTURES"),
        "music" => user_folder("Music", "MUSIC"),
        "videos" => user_folder("Videos", "VIDEOS"),
        "desktop" => user_folder("Desktop", "DESKTOP"),
        _ => None,
    }
}

/// True when the path is one of the known folders on this machine.
///
/// This is the check the executor makes before it opens anything. It is
/// deliberately not "does this directory exist" — a path that merely
/// exists is still not a folder Orion may open. The path is compared
/// against the known list, re-resolved from the operating system, so the
/// answer cannot be forged by naming a directory.
pub fn is_known_folder_path(path: &std::path::Path) -> bool {
    KNOWN_FOLDERS.iter().any(|folder| {
        path_for(folder)
            .map(|known| same_path(&known, path))
            .unwrap_or(false)
    })
}

/// True when two paths are the same directory.
///
/// The comparison is on the canonical form, so a trailing separator, a
/// `.` segment, or a symlinked home directory does not make the same
/// folder look like a different one.
fn same_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    let normalise =
        |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    normalise(left) == normalise(right)
}

/// The user's home directory.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

/// The home sub-folder with a given name.
///
/// On Linux the `xdg-user-dir` helper is asked first, because the user
/// may have moved their documents somewhere else. On the other platforms
/// the name is fixed.
fn user_folder(name: &str, xdg: &str) -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        if let Some(path) = xdg_user_dir(xdg) {
            return Some(path);
        }
    }

    home_dir().map(|home| home.join(name))
}

/// Ask `xdg-user-dir` where a folder is.
///
/// The helper is asked with a fixed argument, so no user text is ever
/// passed to it.
fn xdg_user_dir(kind: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("xdg-user-dir")
        .arg(kind)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let path = PathBuf::from(text.trim());
    if path.is_dir() {
        Some(path)
    } else {
        None
    }
}

/// Normalise a user-supplied phrase for lookup.
fn normalise(phrase: &str) -> String {
    let lowered = phrase.trim().to_lowercase();
    let collapsed = lowered.split_whitespace().collect::<Vec<_>>().join(" ");

    let mut words: Vec<&str> = collapsed.split(' ').collect();

    // A leading article, possessive, or the verb the user used to ask.
    //
    // These are the words that carry no meaning for a lookup. The *name*
    // is what has to match, and the model reports the name the way the
    // user said it.
    while let Some(first) = words.first() {
        if matches!(
            *first,
            "the" | "a" | "an" | "my" | "your" | "open" | "show" | "reveal"
        ) {
            words.remove(0);
        } else {
            break;
        }
    }

    // A trailing word that says what kind of thing it is.
    while let Some(last) = words.last() {
        if matches!(*last, "folder" | "directory" | "dir") {
            words.pop();
        } else {
            break;
        }
    }

    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The model names the folder the way the user did. The grammar
    /// around the name must not stop it matching.
    #[test]
    fn the_grammar_around_a_name_does_not_stop_it_matching() {
        assert_eq!(
            resolve("the downloads folder").map(|f| f.id),
            Some("downloads")
        );
        assert_eq!(resolve("Downloads folder").map(|f| f.id), Some("downloads"));
        assert_eq!(resolve("my Documents").map(|f| f.id), Some("documents"));
        assert_eq!(resolve("home folder").map(|f| f.id), Some("home"));
    }

    /// A path is not a folder name, and must not match one.
    #[test]
    fn a_path_is_not_a_folder() {
        assert!(resolve("/etc/shadow").is_none());
        assert!(resolve("..").is_none());
    }

    #[test]
    fn a_known_folder_is_found() {
        assert_eq!(resolve("downloads").map(|f| f.id), Some("downloads"));
        assert_eq!(resolve("Documents").map(|f| f.id), Some("documents"));
        assert_eq!(resolve("my pictures").map(|f| f.id), Some("pictures"));
    }

    #[test]
    fn an_unknown_folder_is_not_found() {
        assert!(resolve("/etc/shadow").is_none());
        assert!(resolve("").is_none());
        assert!(resolve("   ").is_none());
    }

    #[test]
    fn a_refusal_names_what_is_available() {
        let message = refusal_message("secrets");
        assert!(message.contains("secrets"));
        assert!(message.contains("Documents"));
        assert!(message.contains("Downloads"));
    }

    #[test]
    fn the_home_folder_is_where_the_platform_says() {
        // The test environment has a home directory, so this must resolve.
        assert!(path_for(resolve("home").unwrap()).is_some());
    }
}
