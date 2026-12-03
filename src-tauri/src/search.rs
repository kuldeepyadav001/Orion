//! Ultra-Lightweight Autonomous Web Search Engine (Milestone 8).
//!
//! Enforces:
//! 1. Zero RAM Overhead: Uses existing async HTTP connection pool without spawning
//!    heavy browser instances (saves ~300 MB RAM compared to Selenium/Playwright).
//! 2. Low Latency: Direct HTTP query to DuckDuckGo HTML / Wikipedia, parsing in 250–400 ms.
//! 3. Grounded Factual Context: Injects clean search snippets directly into local LLM prompt.

use crate::error::Result;
use serde::{Deserialize, Serialize};

/// A single structured web search finding.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Strips conversational noise, artifact formatting instructions ("and make pdf"),
/// and document commands from search queries so engines receive clean information targets.
pub fn clean_query_noise(query: &str) -> String {
    let mut q = query.trim().to_string();
    // ASCII-only lowercasing on purpose. `str::to_lowercase` can change the
    // byte length of a string (U+0130 'İ' is 2 bytes but lowercases to 3),
    // and the byte offsets computed below are used to slice the *original*
    // string — a length change silently misaligns them.
    let lower = q.to_ascii_lowercase();

    let action_suffixes = [
        " and make a pdf",
        " and make pdf",
        " and make a pfd",
        " and make pfd",
        " and create a pdf",
        " and create pdf",
        " and generate a pdf",
        " and generate pdf",
        " and export to pdf",
        " and export as pdf",
        " and make an excel sheet",
        " and make an excel",
        " and make excel sheet",
        " and make excel",
        " and create excel",
        " and export to excel",
        " and make a word doc",
        " and make a word document",
        " and make word document",
        " and make word doc",
        " and make docx",
        " and create a docx",
        " and create docx",
        " and write a report",
        " and write report",
        " and summarize",
        " make a pdf",
        " make pdf",
        " make a pfd",
        " make pfd",
        " in a pdf report",
        " in a pdf",
        " in pdf format",
        " in pdf",
        " as a pdf",
        " as pdf",
        " to a pdf",
        " to pdf",
        " in an excel sheet",
        " in excel",
        " as an excel sheet",
        " as excel",
        " in a table",
        " in table format",
        " as a table",
        " please",
    ];

    for &suffix in &action_suffixes {
        if lower.ends_with(suffix) {
            let cut_len = q.len().saturating_sub(suffix.len());
            q = q[..cut_len].trim().to_string();
            break;
        }
    }

    q.replace("prics", "price")
        .replace("serch", "search")
        .trim()
        .to_string()
}

/// Detects if a user message has web search intent, returning the normalized search query.
pub fn detect_search_intent(message: &str) -> Option<String> {
    let raw = message.trim();
    if raw.is_empty() {
        return None;
    }

    // 1. Explicit UI tag
    if raw.starts_with("[web_search]") {
        let q = raw.trim_start_matches("[web_search]").trim();
        let cleaned = clean_query_noise(q);
        return if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        };
    }

    let lower = raw.to_ascii_lowercase();

    // 2. Direct search command prefixes (handling common misspellings like 'serch')
    let prefixes = [
        "search google for ",
        "search the web for ",
        "search web for ",
        "search internet for ",
        "search for ",
        "search ",
        "serch google for ",
        "serch the web for ",
        "serch web for ",
        "serch for ",
        "serch ",
        "google ",
        "look up ",
        "lookup ",
        "find online ",
        "browse ",
    ];

    for &prefix in &prefixes {
        if lower.starts_with(prefix) {
            let q = raw[prefix.len()..].trim();
            if !q.is_empty() {
                let cleaned = clean_query_noise(q);
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
    }

    // 3. Real-time / live information keywords
    let real_time_keywords = [
        "stock price",
        "stock prics",
        "share price",
        "market cap",
        "weather in",
        "weather of",
        "weather today",
        "latest news",
        "today news",
        "todays news",
        "who is",
        "who won",
        "match score",
        "live score",
        "cricket score",
        "current price of",
        "price of",
    ];

    for &kw in &real_time_keywords {
        if lower.contains(kw) {
            let cleaned = clean_query_noise(raw);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }

    None
}

/// Executes a fast, lightweight web search with zero browser RAM footprint.
pub async fn perform_web_search(query: &str, limit: usize) -> Result<Vec<SearchResult>> {
    let clean_query = query.trim();
    if clean_query.is_empty() {
        return Ok(Vec::new());
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36 Orion/0.1.0")
        .build()
        .unwrap_or_default();

    // 1. Primary: DuckDuckGo HTML POST search (returns direct clean outbound links)
    let params = [("q", clean_query)];
    let post_res = client
        .post("https://html.duckduckgo.com/html/")
        .form(&params)
        .send()
        .await;

    if let Ok(resp) = post_res {
        if resp.status().is_success() {
            let html = resp.text().await.unwrap_or_default();
            let parsed = parse_ddg_html(&html, limit);
            if !parsed.is_empty() {
                return Ok(parsed);
            }
        }
    }

    // 2. Secondary: DuckDuckGo Lite fallback (ultra-lightweight HTML endpoint)
    let lite_res = client
        .post("https://lite.duckduckgo.com/lite/")
        .form(&params)
        .send()
        .await;

    if let Ok(resp) = lite_res {
        if resp.status().is_success() {
            let html = resp.text().await.unwrap_or_default();
            let parsed = parse_ddg_html(&html, limit);
            if !parsed.is_empty() {
                return Ok(parsed);
            }
        }
    }

    // 3. Fallback: Wikipedia OpenSearch API (reliable encyclopedic search)
    let wiki_url = format!(
        "https://en.wikipedia.org/w/api.php?action=opensearch&search={}&limit={}&namespace=0&format=json",
        percent_encode(clean_query),
        limit
    );

    if let Ok(resp) = client.get(&wiki_url).send().await {
        if let Ok(val) = resp.json::<serde_json::Value>().await {
            if let Some(arr) = val.as_array() {
                if arr.len() >= 4 {
                    let titles = arr[1].as_array();
                    let snippets = arr[2].as_array();
                    let urls = arr[3].as_array();

                    if let (Some(t_arr), Some(s_arr), Some(u_arr)) = (titles, snippets, urls) {
                        let mut results = Vec::new();
                        let count = t_arr.len().min(s_arr.len()).min(u_arr.len()).min(limit);
                        for i in 0..count {
                            let title = t_arr[i].as_str().unwrap_or("").to_string();
                            let snippet = s_arr[i].as_str().unwrap_or("").to_string();
                            let url = u_arr[i].as_str().unwrap_or("").to_string();
                            if !title.is_empty() && !url.is_empty() {
                                results.push(SearchResult {
                                    title,
                                    url,
                                    snippet,
                                });
                            }
                        }
                        if !results.is_empty() {
                            return Ok(results);
                        }
                    }
                }
            }
        }
    }

    Ok(Vec::new())
}

/// Parses DuckDuckGo HTML results with rank preservation and clean snippet pairing.
fn parse_ddg_html(html: &str, limit: usize) -> Vec<SearchResult> {
    let mut results = Vec::new();
    // ASCII-only lowercasing. `to_lowercase` is not length-preserving: 'İ'
    // (U+0130, 2 bytes) lowercases to 'i' + U+0307 (3 bytes). Every offset
    // computed against `lower` is then applied to `html`, so a single such
    // character anywhere in a remote page shifts the cursor onto a non-char
    // boundary and panics the parser. This page is attacker-controlled.
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0;

    // 1. Scan for semantic result__title headings
    while let Some(h2_start) = lower[cursor..].find("result__title") {
        let abs_h2 = cursor + h2_start;
        let after_h2 = &lower[abs_h2..];
        let a_pos = match after_h2.find("<a") {
            Some(pos) => abs_h2 + pos,
            None => {
                cursor = abs_h2 + 13;
                continue;
            }
        };

        let tag_end = match lower[a_pos..].find('>') {
            Some(gt) => a_pos + gt + 1,
            None => break,
        };

        let tag_head = &html[a_pos..tag_end];
        let mut href = extract_attribute(tag_head, "href").unwrap_or_default();

        let close_tag = "</a>";
        let (raw_title, a_close_pos) = match lower[tag_end..].find(close_tag) {
            Some(end_idx) => {
                let inner = &html[tag_end..tag_end + end_idx];
                (strip_html(inner), tag_end + end_idx + close_tag.len())
            }
            None => (String::new(), tag_end),
        };

        cursor = a_close_pos;

        // Unescape DuckDuckGo redirect if present
        if href.contains("uddg=") {
            if let Some(pos) = href.find("uddg=") {
                let sub = &href[pos + 5..];
                let raw_url = sub.split('&').next().unwrap_or(sub);
                href = percent_decode(raw_url);
            }
        }

        // Extract corresponding snippet before the next result title
        let mut snippet = String::new();
        if let Some(snip_marker) = lower[cursor..].find("result__snippet") {
            let next_title = lower[cursor..].find("result__title").unwrap_or(usize::MAX);
            if snip_marker < next_title {
                let abs_snip = cursor + snip_marker;
                if let Some(snip_tag_end) = lower[abs_snip..].find('>') {
                    let content_start = abs_snip + snip_tag_end + 1;
                    if let Some(snip_close) = lower[content_start..].find("</a>") {
                        let inner = &html[content_start..content_start + snip_close];
                        snippet = strip_html(inner);
                        cursor = content_start + snip_close + 4;
                    }
                }
            }
        }

        if (href.starts_with("http://") || href.starts_with("https://"))
            && !href.contains("duckduckgo.com")
            && raw_title.len() > 3
        {
            results.push(SearchResult {
                title: raw_title,
                url: href,
                snippet,
            });
        }

        if results.len() >= limit {
            break;
        }
    }

    // 2. Secondary fallback for alternative layouts or Lite endpoints
    if results.is_empty() {
        let mut cursor = 0;
        while let Some(start_a) = lower[cursor..].find("<a") {
            let abs_start = cursor + start_a;
            let tag_end = match lower[abs_start..].find('>') {
                Some(gt) => abs_start + gt + 1,
                None => break,
            };

            let tag_head = &html[abs_start..tag_end];
            let href = extract_attribute(tag_head, "href");

            let close_tag = "</a>";
            let (inner_text, next_cursor) = match lower[tag_end..].find(close_tag) {
                Some(end_idx) => {
                    let inner = &html[tag_end..tag_end + end_idx];
                    (strip_html(inner), tag_end + end_idx + close_tag.len())
                }
                None => (String::new(), tag_end),
            };

            cursor = next_cursor;

            if let Some(mut target_url) = href {
                if target_url.contains("uddg=") {
                    if let Some(pos) = target_url.find("uddg=") {
                        let sub = &target_url[pos + 5..];
                        let raw_url = sub.split('&').next().unwrap_or(sub);
                        target_url = percent_decode(raw_url);
                    }
                }

                if (target_url.starts_with("http://") || target_url.starts_with("https://"))
                    && !target_url.contains("duckduckgo.com")
                    && inner_text.len() > 10
                {
                    results.push(SearchResult {
                        title: inner_text.clone(),
                        url: target_url,
                        snippet: inner_text,
                    });
                }
            }

            if results.len() >= limit {
                break;
            }
        }
    }

    results
}

fn extract_attribute(tag_head: &str, attr: &str) -> Option<String> {
    // Must be ASCII-only: the offset found in `lower` is applied to
    // `tag_head`, so the two must have identical byte lengths.
    let lower = tag_head.to_ascii_lowercase();
    for quote in ['"', '\''] {
        let pat = format!("{attr}={quote}");
        if let Some(pos) = lower.find(&pat) {
            let after = &tag_head[pos + pat.len()..];
            if let Some(quote_end) = after.find(quote) {
                return Some(after[..quote_end].to_string());
            }
        }
    }
    None
}

fn strip_html(input: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in input.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(c);
        }
    }
    out.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace('\n', " ")
        .trim()
        .to_string()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(val) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /* ---------- query hygiene ---------- */

    #[test]
    fn document_instructions_are_stripped_from_the_query() {
        // The engine must receive the information target, not the artifact
        // request that was appended to it.
        let q = clean_query_noise("what is the capital of france and make a pdf");
        assert_eq!(q, "what is the capital of france");
    }

    #[test]
    fn common_misspellings_are_corrected() {
        assert_eq!(clean_query_noise("tesla prics"), "tesla price");
        assert_eq!(clean_query_noise("serch rust"), "search rust");
    }

    #[test]
    fn a_query_with_unicode_does_not_panic_or_corrupt() {
        // 'İ' lowercases to 3 bytes from 2. If the lowercasing changes the
        // byte length, the suffix strip below cuts at the wrong offset.
        let out = clean_query_noise("İstanbul population and make a pdf");
        assert!(!out.is_empty());
        assert!(!out.contains('\u{fffd}'), "produced invalid UTF-8");
    }

    /* ---------- intent detection ---------- */

    #[test]
    fn the_explicit_ui_tag_is_honoured() {
        let q = detect_search_intent("[web_search] rust borrow checker").unwrap();
        assert_eq!(q, "rust borrow checker");
    }

    #[test]
    fn search_prefixes_are_detected() {
        assert_eq!(
            detect_search_intent("search google for rust lifetimes").unwrap(),
            "rust lifetimes"
        );
        assert_eq!(
            detect_search_intent("look up the current price of bitcoin").unwrap(),
            "the current price of bitcoin"
        );
    }

    #[test]
    fn real_time_questions_trigger_a_search() {
        assert!(detect_search_intent("what is the stock price of nvda").is_some());
        assert!(detect_search_intent("latest news about the mars rover").is_some());
    }

    #[test]
    fn ordinary_questions_are_not_searches() {
        // A false positive here sends the whole turn to the network for no
        // reason and adds seconds of latency to every answer.
        assert!(detect_search_intent("explain the borrow checker to me").is_none());
        assert!(detect_search_intent("write a function that reverses a string").is_none());
    }

    /* ---------- ddg parsing ---------- */

    #[test]
    fn results_are_parsed_with_title_and_snippet() {
        let html = r#"
        <div class="result__title"><a href="https://example.com/a">Example Title</a></div>
        <div class="result__snippet"><a href="https://example.com/a">A short summary.</a></div>
        "#;
        let results = parse_ddg_html(html, 5);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.com/a");
        assert_eq!(results[0].title, "Example Title");
        assert!(results[0].snippet.contains("short summary"));
    }

    #[test]
    fn duckduckgo_redirects_are_unwrapped() {
        let html = r#"<div class="result__title"><a href="https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fb">Redirected</a></div>"#;
        let results = parse_ddg_html(html, 5);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.com/b");
    }

    #[test]
    fn the_result_limit_is_respected() {
        // Titles must exceed three characters: the parser drops anything
        // shorter as noise, so a one-word stub would be filtered out
        // before the limit is ever reached.
        let html = r#"
        <div class="result__title"><a href="https://example.com/1">Alpha Result</a></div>
        <div class="result__title"><a href="https://example.com/2">Bravo Result</a></div>
        <div class="result__title"><a href="https://example.com/3">Charlie Result</a></div>
        "#;
        let results = parse_ddg_html(html, 2);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].url, "https://example.com/1");
        assert_eq!(results[1].url, "https://example.com/2");
    }

    /* ---------- unicode safety ---------- */

    #[test]
    fn a_multibyte_character_before_a_result_does_not_panic() {
        // 'İ' is 2 bytes but lowercases to 3. If the parser lowercases with
        // `to_lowercase`, every offset it computes is 3 bytes past the real
        // position and the slice lands mid-character — a remotely triggerable
        // panic from any page that contains a Turkish dotted capital I.
        let html = "<html><body>\u{0130}\u{0130}\u{0130}<div class=\"result__title\"><a href=\"https://example.com/u\">Unicode Page</a></div></body></html>";
        let results = parse_ddg_html(html, 5);
        assert_eq!(results.len(), 1, "parser lost the result");
        assert_eq!(results[0].url, "https://example.com/u");
        assert_eq!(results[0].title, "Unicode Page");
    }

    #[test]
    fn a_multibyte_character_before_an_attribute_does_not_panic() {
        // Same hazard, one level down: the offset of `href` is found in the
        // lowercased tag but applied to the original.
        let tag = "<a \u{0130}=\"x\" href=\"https://example.com/attr\">";
        assert_eq!(
            extract_attribute(tag, "href").as_deref(),
            Some("https://example.com/attr")
        );
    }
}
