//! A request path's one normal form: what the gateway reads, and what it forwards.

fn unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

/// `path` with every percent-escape of an unreserved character decoded, until none is left:
/// decoding can spell a new escape (`%%34%31` is `%41`, then `A`), and an upstream that decodes
/// twice must find nothing the gateway didn't read.
fn decoded(path: &str) -> String {
    let hex = |byte: u8| char::from(byte).to_digit(16);
    let mut out: Vec<u8> = Vec::with_capacity(path.len());
    for &byte in path.as_bytes() {
        out.push(byte);
        while let [.., b'%', high, low] = out[..] {
            let escaped = hex(high).zip(hex(low)).and_then(|(high, low)| u8::try_from(high * 16 + low).ok()).filter(|byte| unreserved(*byte));
            let Some(byte) = escaped else { break };
            out.truncate(out.len() - 3);
            out.push(byte);
        }
    }
    // Only ASCII was taken out and put in, so the text is still the UTF-8 it was.
    String::from_utf8_lossy(&out).into_owned()
}

/// `path` (a request's, without its query) resolved as the forwarding client's URL parser would,
/// then as far as an RFC 3986 upstream could go on its own. Escapes of reserved characters, letter
/// case and `;` parameters stay as written. Every decision made from a path reads this form, and
/// forwarding sends it.
pub fn normal(path: &str) -> String {
    let slashed: String = path.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).map(|c| if c == '\\' { '/' } else { c }).collect();
    let decoded = decoded(&slashed);
    let mut segments: Vec<&str> = Vec::new();
    for segment in decoded.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    format!("/{}", segments.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_spelling_of_a_path_reads_as_the_path() {
        for spelling in [
            "/openai/v1/alpha/search",
            "/openai/v1/x/../alpha/search",
            "/openai/v1/./alpha/search",
            "/openai/v1/alpha/./search",
            "/openai/v1/%2e/alpha/search",
            "/openai/v1/x/%2E%2e/alpha/search",
            "/openai/v1/x/.%2e/alpha/search",
            "/openai/v1/alpha/search/.",
            "/openai/v1/alpha/search/x/..",
            "/openai/v1//alpha/search",
            "//openai/v1/alpha//search",
            "/openai/v1/alpha/search/",
            "/openai/v1/alpha/search//",
            "/openai/v1/alph%61/search",
            "/%6Fpenai/v1/alpha/%73earch",
            "/openai/v1/alph%%36%31/search",
            "/openai/v1\\alpha/search",
            "/openai/v1/alpha\\search",
            "\\openai\\v1\\x\\..\\alpha\\search",
            "/openai/v1/x\\..\\alpha/search",
            "/openai/v1/al\tpha/sea\r\nrch",
            "/../../openai/v1/alpha/search",
            "openai/v1/alpha/search",
        ] {
            assert_eq!(normal(spelling), "/openai/v1/alpha/search", "{spelling}");
        }
        assert_eq!(normal("/c/desk/v1/x/../messages"), "/c/desk/v1/messages");
        assert_eq!(normal("/c/desk/../other/v1/messages"), "/c/other/v1/messages");
        for root in ["", "/", "//", "/.", "/..", "/x/..", "\\"] {
            assert_eq!(normal(root), "/", "{root:?}");
        }
    }

    #[test]
    fn what_rfc_3986_says_names_something_else_stays_as_written() {
        for path in [
            "/openai/v1/alpha%2Fsearch",
            "/openai/v1/alpha%5Csearch",
            "/openai/V1/ALPHA/search",
            "/openai/v1/alpha/search;x=1",
            "/v1/models/a%20b",
            "/v1/100%",
            "/v1/%zz/%4",
            "/v1/%C3%A9",
            "/v1/...",
            "/v1/.x/x.",
        ] {
            assert_eq!(normal(path), path);
        }
    }

    fn spellings() -> Vec<String> {
        const PIECES: [&str; 14] = ["/", "\\", ".", "..", "%2e", "%2E", "a", "%61", "%", "%2", "%2f", "%5c", "25", ";"];
        let mut all = vec![String::new()];
        let mut last = all.clone();
        for _ in 0..4 {
            last = last.iter().flat_map(|path| PIECES.iter().map(move |piece| format!("{path}{piece}"))).collect();
            all.extend(last.iter().cloned());
        }
        all
    }

    #[test]
    fn escapes_that_spell_escapes_are_decoded_in_one_pass() {
        assert_eq!(normal("/%%34%31/%%%33%334%31/%2%65"), "/A/41", "an escape spelled by escapes, to any depth, a `.` among them");
        assert_eq!(normal("/x/%%32%65%%32%65/alpha"), "/alpha", "a `..` spelled by escapes of escapes is resolved");
        assert_eq!(normal("/%%3G/%zz/%2/%"), "/%%3G/%zz/%2/%", "what is no escape stays");
        assert_eq!(normal("/caf%C3%A9/é"), "/caf%C3%A9/é", "other escapes and other letters stay as written");
        // Each escape here spells the next once decoded: 30,000 of them, read in one pass.
        assert_eq!(normal(&format!("/{}1", "%3".repeat(30_000))), "/1");
    }

    #[test]
    fn the_normal_form_has_nothing_left_to_normalise() {
        for spelling in spellings() {
            let path = normal(&spelling);
            assert_eq!(normal(&path), path, "{spelling:?}: normalising again changes it");
            assert!(path.starts_with('/') && !path.contains('\\') && (path == "/" || !path.ends_with('/')), "{spelling:?} -> {path:?}");
            assert!(path == "/" || path[1..].split('/').all(|segment| !matches!(segment, "" | "." | "..")), "{spelling:?} -> {path:?}");
        }
    }

    #[test]
    fn the_forwarding_client_sends_the_normal_form_as_it_is() {
        for spelling in spellings() {
            let path = normal(&spelling);
            for base in ["http://127.0.0.1:9", "http://127.0.0.1:9/v1", "https://chatgpt.com/backend-api/codex"] {
                let base_path = base.splitn(4, '/').nth(3).map(|rest| format!("/{rest}")).unwrap_or_default();
                let sent = reqwest::Url::parse(&format!("{base}{path}?q=%2e%2e/..")).unwrap();
                assert_eq!((sent.path(), sent.query()), (format!("{base_path}{path}").as_str(), Some("q=%2e%2e/..")), "{spelling:?}");
            }
        }
    }
}
