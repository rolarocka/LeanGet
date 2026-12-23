/// Two-pass redaction: the first pass masks everything recognizable in the
/// raw text (percent-encoded names included, encoded separators inside
/// values stay part of the masked value). Separators are then decoded and
/// the second pass catches parameters hidden behind %26/%3D encodings.
pub fn redact_log_text(input: &str) -> String {
    let once = redact_pass(input);
    // Decode separators to a fixpoint (bounded): triple-encoded forms need
    // more than one round, and each round can expose a new parameter split.
    let mut decoded = once;
    for _ in 0..6 {
        let next = decoded
            .replace("%25", "%")
            .replace("%26", "&")
            .replace("%3D", "=")
            .replace("%3d", "=")
            .replace("%2E", ".")
            .replace("%2e", ".")
            .replace("%20", " ")
            .replace("%09", "\t")
            .replace("%3B", ";")
            .replace("%3b", ";")
            .replace("%3F", "?")
            .replace("%3f", "?")
            .replace("%23", "#")
            .replace("%3A", ":")
            .replace("%3a", ":")
            // LG-007: %40 (@) must decode too, or encoded userinfo
            // (`alice%3As3cret%40host`) survives the second pass.
            .replace("%40", "@");
        if next == decoded {
            break;
        }
        decoded = next;
    }
    redact_pass(&decoded)
}

/// Masks sensitive query parameter values (signed URLs, SAS tokens, auth keys), URL userinfo, and
/// control characters before text is written to stderr or logs.
fn redact_pass(input: &str) -> String {
    // Normalized parameter names: lowercase, with '-' and '_' removed, so access_token,
    // access-token and AccessToken spellings all match one entry. The extra names beyond the
    // original list (authtoken, apikey, sessionid, jwt) cover common CDN signed-URL variants.
    const SENSITIVE_PARAMS: [&str; 30] = [
        "token",
        "accesstoken",
        "refreshtoken",
        "idtoken",
        "sig",
        "signature",
        "xamzsignature",
        "xamzcredential",
        "xamzsecuritytoken",
        "xgoogsignature",
        "xgoogcredential",
        "clientsecret",
        "password",
        // LG-008: short spellings seen in the wild (`?pwd=`, `?pass=`).
        "pwd",
        "pass",
        "code",
        "sv",
        "se",
        "sp",
        "sr",
        "st",
        "auth",
        "key",
        "hdnea",
        "session",
        "ticket",
        "authtoken",
        "apikey",
        "sessionid",
        "jwt",
    ];
    // Exact names miss common spellings (sessiontoken, csrftoken, secret,
    // passwd, accesskey, …), so a normalized name that merely contains a
    // sensitive segment is masked too. Over-redaction in logs is harmless.
    let is_sensitive_param = |normalized: &str| {
        SENSITIVE_PARAMS.contains(&normalized)
            || [
                "token",
                "secret",
                "session",
                "auth",
                "key",
                "sig",
                "passwd",
                "password",
                "credential",
                "jwt",
                "bearer",
                "sid",
                "hmac",
            ]
            .iter()
            .any(|marker| normalized.contains(marker))
    };

    fn normalized_param_name(name: &str) -> String {
        // Cut at '=': an encoded separator inside the scanned name
        // (`token%3d…`) decodes to one, and the part before it is the name.
        name.split('=')
            .next()
            .unwrap_or(name)
            .chars()
            .filter(|c| *c != '-' && *c != '_' && *c != '+' && *c != '[' && *c != ']')
            .map(|c| c.to_ascii_lowercase())
            .collect()
    }

    // CR/LF/NUL and other control characters could forge extra log lines, and URL userinfo
    // (`https://user:pass@host/`) is a credential leak, so clean both before token masking.
    let cleaned = strip_control_chars(input);
    let cleaned = redact_url_userinfo(&cleaned);
    let cleaned = mask_header_literals(&cleaned);
    let cleaned = mask_bare_assignments(&cleaned);

    let mut out = String::with_capacity(cleaned.len());
    let mut rest = cleaned.as_str();
    while !rest.is_empty() {
        // A parameter starts after '?'/'&'/'#'; its name runs until '=' or another delimiter.
        let bytes = rest.as_bytes();
        if matches!(bytes[0], b'?' | b'&' | b'#' | b';') {
            // Name scan also consumes %XX pairs so percent-encoded names
            // (%74oken=…) are decoded and recognized below.
            let name_len = {
                let name_bytes = &bytes[1..];
                let mut i = 0;
                while i < name_bytes.len() {
                    let b = name_bytes[i];
                    if b.is_ascii_alphanumeric()
                        || b == b'-'
                        || b == b'_'
                        || b == b'.'
                        || b == b'+'
                        || b == b'['
                        || b == b']'
                    {
                        i += 1;
                    } else if b == b'%'
                        && i + 2 < name_bytes.len()
                        && name_bytes[i + 1].is_ascii_hexdigit()
                        && name_bytes[i + 2].is_ascii_hexdigit()
                    {
                        i += 3;
                    } else if b == b'\\'
                        // LG-008: JSON `\uXXXX` escapes in names are decoded by
                        // `decode_percent_name`; the scan must consume them or
                        // the name stops at the backslash (`tok\u0065n`).
                        && i + 5 < name_bytes.len()
                        && name_bytes[i + 1] == b'u'
                        && name_bytes[i + 2].is_ascii_hexdigit()
                        && name_bytes[i + 3].is_ascii_hexdigit()
                        && name_bytes[i + 4].is_ascii_hexdigit()
                        && name_bytes[i + 5].is_ascii_hexdigit()
                    {
                        i += 6;
                    } else {
                        break;
                    }
                }
                i
            };
            let name_end = 1 + name_len;
            if name_len > 0
                && name_end < rest.len()
                && bytes[name_end] == b'='
                && is_sensitive_param(&normalized_param_name(&decode_percent_name(
                    &rest[1..name_end],
                )))
            {
                out.push_str(&rest[..=name_end]);
                out.push_str("***");
                rest = &rest[name_end + 1..];
                let end = rest
                    .find(['&', ';', '#', ' ', '\t', '\r', '\n', '"', '\'', ')'])
                    .unwrap_or(rest.len());
                rest = &rest[end..];
                continue;
            }
            if name_len > 0
                && is_sensitive_param(&normalized_param_name(&decode_percent_name(
                    &rest[1..name_end],
                )))
            {
                // Valueless sensitive parameter (?token&next=…): mask the whole
                // parameter — echoing the raw name would leak an encoded
                // `%3Dvalue` tail as if it were part of the name.
                out.push(bytes[0] as char);
                out.push_str("***");
                rest = &rest[name_end..];
                continue;
            }
        }

        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }
    out
}

/// Percent-decodes a parameter name (`%74oken` → `token`) for the sensitive
/// check; malformed escapes pass through unchanged.
fn decode_percent_name(name: &str) -> String {
    fn hex_val(b: u8) -> Option<u32> {
        match b {
            b'0'..=b'9' => Some((b - b'0') as u32),
            b'a'..=b'f' => Some((b - b'a' + 10) as u32),
            b'A'..=b'F' => Some((b - b'A' + 10) as u32),
            _ => None,
        }
    }
    // Fixpoint (bounded): multi-encoded names (%252574oken) decode level by level.
    let mut current = name.to_string();
    for _ in 0..6 {
        let bytes = current.as_bytes();
        let mut out = String::with_capacity(current.len());
        let mut i = 0;
        while i < bytes.len() {
            // JSON `\uXXXX` escapes in names (`tok\u0065n`): decode too.
            if bytes[i] == b'\\'
                && i + 5 < bytes.len()
                && bytes[i + 1] == b'u'
                && let (Some(a), Some(b), Some(c), Some(d)) = (
                    hex_val(bytes[i + 2]),
                    hex_val(bytes[i + 3]),
                    hex_val(bytes[i + 4]),
                    hex_val(bytes[i + 5]),
                )
                && let Some(ch) = char::from_u32((a << 12) | (b << 8) | (c << 4) | d)
            {
                out.push(ch);
                i += 6;
            } else if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
            {
                out.push(((hi << 4) | lo) as u8 as char);
                i += 3;
            } else {
                out.push(bytes[i] as char);
                i += 1;
            }
        }
        if out == current {
            break;
        }
        current = out;
    }
    current
}

/// Masks sensitive `key=value` / `"key":"value"` assignments outside URL query
/// strings (JSON error bodies, bare header text). Conservative: word-boundary
/// starts only, known-sensitive decoded names only.
fn mask_bare_assignments(text: &str) -> String {
    fn name_is_sensitive(normalized: &str) -> bool {
        [
            "token",
            "secret",
            "session",
            "auth",
            "key",
            "sig",
            "passwd",
            "password",
            // LG-008: `pwd`/`pass` assignments (`pwd=…`, `"pass":"…"`).
            "pwd",
            "pass",
            "credential",
            "jwt",
            "bearer",
            "sid",
            "apikey",
            "accesstoken",
            "cookie",
            "hmac",
        ]
        .iter()
        .any(|marker| normalized.contains(marker))
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut emit = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let boundary = i == 0
            || matches!(
                bytes[i - 1],
                b' ' | b'\t' | b'"' | b'\'' | b'{' | b',' | b'.' | b';' | b'(' | b'[' | b':' | b'='
            );
        if boundary {
            let mut j = i;
            if bytes[j] == b'"' {
                j += 1;
            }
            let name_start = j;
            while j < bytes.len() {
                let b = bytes[j];
                if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'+' {
                    j += 1;
                } else if b == b'%'
                    && j + 2 < bytes.len()
                    && bytes[j + 1].is_ascii_hexdigit()
                    && bytes[j + 2].is_ascii_hexdigit()
                {
                    j += 3;
                } else if b == b'\\'
                    // LG-008: consume JSON `\uXXXX` escapes so the decoded
                    // name (`tok\u0065n` -> `token`) reaches the check.
                    && j + 5 < bytes.len()
                    && bytes[j + 1] == b'u'
                    && bytes[j + 2].is_ascii_hexdigit()
                    && bytes[j + 3].is_ascii_hexdigit()
                    && bytes[j + 4].is_ascii_hexdigit()
                    && bytes[j + 5].is_ascii_hexdigit()
                {
                    j += 6;
                } else {
                    break;
                }
            }
            if j > name_start {
                let mut k = j;
                while k < bytes.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                    k += 1;
                }
                if k < bytes.len() && bytes[k] == b'"' {
                    k += 1;
                }
                while k < bytes.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                    k += 1;
                }
                if k < bytes.len() && (bytes[k] == b'=' || bytes[k] == b':') {
                    k += 1;
                    while k < bytes.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                        k += 1;
                    }
                    if k < bytes.len() && bytes[k] == b'"' {
                        k += 1;
                    }
                    let value_start = k;
                    while k < bytes.len() {
                        // JSON-escaped quote inside the value (`"a\"b"`):
                        // skip the pair instead of ending the mask early
                        // and leaking the tail.
                        if bytes[k] == b'\\' && k + 1 < bytes.len() && bytes[k + 1] == b'"' {
                            k += 2;
                            continue;
                        }
                        if matches!(
                            bytes[k],
                            b' ' | b'\t' | b'"' | b'\'' | b',' | b'}' | b'&' | b';' | b'<' | b')'
                        ) {
                            break;
                        }
                        k += 1;
                    }
                    // `Authorization = Bearer SECRET`: a scheme word as the
                    // whole value means the real credential is the *next*
                    // token — masking only the scheme would leak it.
                    let first_token = &text[value_start..k];
                    if first_token.eq_ignore_ascii_case("bearer")
                        || first_token.eq_ignore_ascii_case("basic")
                    {
                        let mut m = k;
                        while m < bytes.len() && (bytes[m] == b' ' || bytes[m] == b'\t') {
                            m += 1;
                        }
                        while m < bytes.len()
                            && !matches!(
                                bytes[m],
                                b' ' | b'\t'
                                    | b'"'
                                    | b'\''
                                    | b','
                                    | b'}'
                                    | b'&'
                                    | b';'
                                    | b'<'
                                    | b')'
                            )
                        {
                            m += 1;
                        }
                        k = m;
                    }
                    let normalized = decode_percent_name(&text[name_start..j])
                        .chars()
                        .filter(|c| *c != '-' && *c != '_' && *c != '+')
                        .map(|c| c.to_ascii_lowercase())
                        .collect::<String>();
                    if name_is_sensitive(&normalized) {
                        out.push_str(&text[emit..value_start]);
                        out.push_str("***");
                        i = k;
                        emit = k;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out.push_str(&text[emit..]);
    out
}

/// Masks the values of `Authorization:` and `Cookie:` header literals that
/// appear in dumped header/error text; the parameter masking in the main
/// pass cannot see those shapes.
fn mask_header_literals(text: &str) -> String {
    let mut out = text.to_string();
    for header in [
        "authorization",
        "cookie",
        "proxy-authorization",
        "set-cookie",
    ] {
        let mut search_from = 0;
        loop {
            let lower = out.to_ascii_lowercase();
            let Some(rel) = lower[search_from..].find(header) else {
                break;
            };
            let name_start = search_from + rel;
            // Word boundary before the name (avoid `xauthorization:`).
            if name_start > 0
                && (out.as_bytes()[name_start - 1].is_ascii_alphanumeric()
                    || out.as_bytes()[name_start - 1] == b'-')
            {
                search_from = name_start + header.len();
                continue;
            }
            // Spaces/tabs may surround the colon (`Authorization = Bearer …`).
            let mut after_name = name_start + header.len();
            while after_name < out.len() && matches!(out.as_bytes()[after_name], b' ' | b'\t') {
                after_name += 1;
            }
            if after_name >= out.len() || out.as_bytes()[after_name] != b':' {
                search_from = name_start + header.len();
                continue;
            }
            let mut value_start = after_name + 1;
            while value_start < out.len() && matches!(out.as_bytes()[value_start], b' ' | b'\t') {
                value_start += 1;
            }
            let mut quote: Option<u8> = None;
            if value_start < out.len() && out.as_bytes()[value_start] == b'"' {
                value_start += 1;
                quote = Some(b'"');
            }
            // LG-008: mask past quoted segments (`Digest response="…"`,
            // quoted multi-cookie values) instead of stopping at the first
            // quote and leaking the tail. The value runs to the next header
            // literal on the same line (masked on the next iteration), an
            // unquoted newline, or the end of the text.
            let value_end = {
                let bytes = out.as_bytes();
                let mut idx = value_start;
                let mut found = out.len();
                while idx < bytes.len() {
                    let b = bytes[idx];
                    if let Some(q) = quote {
                        if b == b'\\' && idx + 1 < bytes.len() {
                            idx += 2;
                            continue;
                        }
                        if b == q {
                            quote = None;
                        }
                    } else if b == b'"' || b == b'\'' {
                        quote = Some(b);
                    } else if b == b'\n' || b == b'\r' {
                        found = idx;
                        break;
                    } else if idx > value_start && (b == b' ' || b == b'\t') {
                        let rest = &out[idx + 1..];
                        let following_is_header = [
                            "authorization",
                            "cookie",
                            "proxy-authorization",
                            "set-cookie",
                        ]
                        .iter()
                        .any(|next| {
                            let lower = rest.to_ascii_lowercase();
                            lower.starts_with(next)
                                && lower[next.len()..]
                                    .trim_start_matches([' ', '\t'])
                                    .starts_with(':')
                        });
                        if following_is_header {
                            found = idx;
                            break;
                        }
                    }
                    idx += 1;
                }
                found
            };
            let value = &out[value_start..value_end];
            let leading = value.len() - value.trim_start().len();
            let masked = format!("{}***", &value[..leading]);
            out.replace_range(value_start..value_end, &masked);
            search_from = value_start + masked.len();
        }
    }
    // Bare Bearer/Basic credentials: mask the token after the scheme word
    // (skipping any run of spaces/tabs between scheme and token). A tab —
    // or an underscore a control-strip pass may have produced from one —
    // counts as the separator.
    for scheme in ["bearer", "basic"] {
        let mut search_from = 0;
        loop {
            let lower = out.to_ascii_lowercase();
            let Some(rel) = lower[search_from..].find(scheme) else {
                break;
            };
            let after = search_from + rel + scheme.len();
            if after >= out.len() || !matches!(out.as_bytes()[after], b' ' | b'\t' | b'_') {
                search_from = after;
                continue;
            }
            let mut value_start = after;
            while value_start < out.len()
                && matches!(out.as_bytes()[value_start], b' ' | b'\t' | b'_')
            {
                value_start += 1;
            }
            let value_end = out[value_start..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .map(|i| value_start + i)
                .unwrap_or(out.len());
            out.replace_range(value_start..value_end, "***");
            search_from = value_start + 3;
        }
    }
    // Bare JWTs (three base64url segments): mask the whole token.
    let mut search_from = 0;
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(rel) = lower[search_from..].find("eyj") else {
            break;
        };
        let start = search_from + rel;
        let (end, dots) = {
            let bytes = out.as_bytes();
            let mut end = start;
            let mut dots = 0u32;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b'.'))
            {
                if bytes[end] == b'.' {
                    dots += 1;
                }
                end += 1;
            }
            (end, dots)
        };
        if dots >= 2 && end - start >= 20 {
            out.replace_range(start..end, "***");
        }
        search_from = start + 3;
    }
    out
}

/// Removes C0/C1 control characters (including CR, LF, tab, and NUL) from log text.
fn strip_control_chars(input: &str) -> String {
    // Replace (don't drop) controls with a space: dropping merges words,
    // which would hide `Bearer<TAB>token` from the masking below, while a
    // space keeps both the one-line invariant and the word boundary.
    input
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Replaces the `user:pass@` userinfo of every `scheme://` URL with `***`, leaving the host, path,
/// query, and non-URL text untouched.
fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        // Candidate authority starts: scheme://, protocol-relative // at a
        // boundary, or a bare user:pass@ segment at a word boundary.
        let scheme_at = rest.find("://").map(|i| (i, i + 3));
        let slashes_at = rest.find("//").and_then(|i| {
            let boundary = i == 0
                || matches!(
                    rest.as_bytes()[i - 1],
                    b' ' | b'\t' | b'"' | b'\'' | b'(' | b'='
                );
            boundary.then_some((i, i + 2))
        });
        let bare_at = rest.find('@').and_then(|at| {
            let start = rest[..at]
                .rfind(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '(' || c == '=')
                .map(|i| i + 1)
                .unwrap_or(0);
            let segment = &rest[start..at];
            (!segment.contains('/') && segment.contains(':')).then_some((start, start))
        });
        let Some((_at, after)) = [scheme_at, slashes_at, bare_at]
            .into_iter()
            .flatten()
            .min_by_key(|(i, _)| *i)
        else {
            break;
        };
        out.push_str(&rest[..after]);
        let remainder = &rest[after..];
        let authority_end = remainder
            .find(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace())
            .unwrap_or(remainder.len());
        if authority_end == 0 {
            // The candidate marker is followed directly by a delimiter/whitespace
            // (e.g. "https://?x@" or "// "), so there is no authority to scan. Consume
            // one character, otherwise the same marker is found again forever (RB-38).
            if let Some(ch) = remainder.chars().next() {
                out.push(ch);
                rest = &remainder[ch.len_utf8()..];
            } else {
                rest = "";
            }
            if rest.is_empty() {
                break;
            }
            continue;
        }
        let authority = &remainder[..authority_end];
        match authority.rfind('@') {
            Some(at) => {
                out.push_str("***");
                out.push_str(&authority[at..]);
            }
            None => out.push_str(authority),
        }
        rest = &remainder[authority_end..];
        if rest.is_empty() {
            break;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_signed_query_tokens_and_preserves_host_and_path() {
        let raw = "failed GET https://cdn.example.com/file.zip?X-Amz-Signature=deadbeef&foo=bar&token=secret123: timeout";
        let redacted = redact_log_text(raw);
        assert!(!redacted.contains("deadbeef"), "{redacted}");
        assert!(!redacted.contains("secret123"), "{redacted}");
        assert!(redacted.contains("https://cdn.example.com/file.zip"));
        assert!(redacted.contains("foo=bar"));
        assert!(redacted.contains("X-Amz-Signature=***"));
        assert!(redacted.contains("token=***"));
    }

    #[test]
    fn masks_token_name_variants_with_dash_underscore_and_case() {
        let raw = "https://cdn.example.com/f.zip?auth_token=SECRET-A&api_key=SECRET-B&session_id=SECRET-C&jwt=SECRET-D&access-token=SECRET-E&ApiKey=SECRET-F&sessionid=SECRET-G&x=keepme";
        let redacted = redact_log_text(raw);
        for secret in [
            "SECRET-A", "SECRET-B", "SECRET-C", "SECRET-D", "SECRET-E", "SECRET-F", "SECRET-G",
        ] {
            assert!(!redacted.contains(secret), "{redacted}");
        }
        assert!(redacted.contains("auth_token=***"), "{redacted}");
        assert!(redacted.contains("api_key=***"), "{redacted}");
        assert!(redacted.contains("session_id=***"), "{redacted}");
        assert!(redacted.contains("jwt=***"), "{redacted}");
        assert!(redacted.contains("access-token=***"), "{redacted}");
        assert!(redacted.contains("ApiKey=***"), "{redacted}");
        assert!(redacted.contains("x=keepme"), "{redacted}");
    }

    #[test]
    fn masks_sensitive_segment_names() {
        let raw = "https://example.com/a.zip?session_token=stok&secret=shh&passwd=pw&ok=1";
        let redacted = redact_log_text(raw);
        assert!(redacted.contains("session_token=***"), "{redacted}");
        assert!(redacted.contains("secret=***"), "{redacted}");
        assert!(redacted.contains("passwd=***"), "{redacted}");
        assert!(redacted.contains("&ok=1"), "{redacted}");
        // Valueless names and percent-encoded separators must not slip through.
        let raw = "https://example.com/a.zip?token&bearer=abc%26token%3Denc";
        let redacted = redact_log_text(raw);
        assert!(redacted.contains("?***"), "{redacted}");
        assert!(redacted.contains("bearer=***"), "{redacted}");
        assert!(!redacted.contains("enc"), "{redacted}");
        // Semicolon separators, percent-encoded names, and header literals.
        let raw = "https://example.com/a.zip?ok=1;%74oken=pctsecret;second=keep";
        let redacted = redact_log_text(raw);
        assert!(!redacted.contains("pctsecret"), "{redacted}");
        assert!(redacted.contains("second=keep"), "{redacted}");
        let raw = "Authorization: Bearer abc123 Cookie: session=xyz789";
        let redacted = redact_log_text(raw);
        assert!(!redacted.contains("abc123"), "{redacted}");
        assert!(!redacted.contains("xyz789"), "{redacted}");
        // Dotted names, double-space Bearer, bare Basic, and raw JWTs.
        let raw = "https://example.com/a.zip?access.token=abc123&ok=1";
        let redacted = redact_log_text(raw);
        assert!(!redacted.contains("abc123"), "{redacted}");
        assert!(redacted.contains("&ok=1"), "{redacted}");
        let raw = "Bearer  abc123token Basic dXNlcjpwYXNz";
        let redacted = redact_log_text(raw);
        assert!(!redacted.contains("abc123token"), "{redacted}");
        assert!(!redacted.contains("dXNlcjpwYXNz"), "{redacted}");
        let raw = "jwt eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3AAAA end";
        let redacted = redact_log_text(raw);
        assert!(!redacted.contains("eyJhbGci"), "{redacted}");
        // Bare assignments, JSON shapes, and double-encoded separators.
        let raw = "error token=abc123 and \"secret\":\"shh\" done";
        let redacted = redact_log_text(raw);
        assert!(!redacted.contains("abc123"), "{redacted}");
        assert!(!redacted.contains("shh"), "{redacted}");
        let raw = "https://example.com/a.zip?token%253Ddblsecret&ok=1";
        let redacted = redact_log_text(raw);
        assert!(!redacted.contains("dblsecret"), "{redacted}");
        assert!(redacted.contains("&ok=1"), "{redacted}");
    }

    // RB-38: crafted delimiter placement must never make the userinfo scanner spin.
    #[test]
    fn malformed_url_markers_terminate() {
        for raw in [
            "https://?x=@y",
            "https://",
            "https:// ",
            "http:///foo",
            "///",
            "// ",
            "?user:pass@host",
            "scheme://#frag@x",
            "a://?@b",
        ] {
            let redacted = redact_log_text(raw);
            assert!(!redacted.contains("pass@"), "{raw:?} -> {redacted:?}");
        }
    }

    #[test]
    fn masks_oauth_parameters_and_fragments() {
        let raw = "https://example.com/cb?access_token=A&refresh_token=R&client_secret=S&password=P&code=C#token=F";
        let redacted = redact_log_text(raw);
        for secret in ["A", "R", "S", "P", "C", "F"] {
            assert!(!redacted.contains(&format!("={secret}")), "{redacted}");
        }
        assert!(redacted.contains("access_token=***"));
        assert!(redacted.contains("#token=***"));
    }

    #[test]
    fn redacts_userinfo_queries_control_chars_and_plain_text() {
        let cases: &[(&str, &[&str], &[&str])] = &[
            (
                "GET https://alice:s3cret@example.com/file.zip failed",
                &["alice", "s3cret"],
                &["https://***@example.com/file.zip"],
            ),
            (
                "https://cdn.example.com/a.zip?X-Amz-Signature=deadbeef&foo=bar",
                &["deadbeef"],
                &[
                    "X-Amz-Signature=***",
                    "foo=bar",
                    "https://cdn.example.com/a.zip",
                ],
            ),
            (
                "line1\r\nline2\n\0end",
                &["\r", "\n", "\0"],
                &["line1  line2  end"],
            ),
            (
                "https://user:pw@host.example/p?token=SECRET\r\n",
                &["pw", "SECRET", "\r", "\n"],
                &["https://***@host.example/p?token=***"],
            ),
            (
                "plain message without any url",
                &[],
                &["plain message without any url"],
            ),
        ];

        for (input, forbidden, required) in cases {
            let out = redact_log_text(input);
            for needle in *forbidden {
                assert!(
                    !out.contains(needle),
                    "input {input:?} leaked {needle:?}: {out}"
                );
            }
            for needle in *required {
                assert!(
                    out.contains(needle),
                    "input {input:?} missing {needle:?}: {out}"
                );
            }
        }
    }

    // LG-007/LG-008 (2026-12-23 review): %40-encoded userinfo, \uXXXX JSON
    // keys, quoted Digest/Cookie header tails, and pwd/pass spellings must
    // not leak secrets.
    #[test]
    fn masks_encoded_userinfo_unicode_keys_quoted_headers_and_pwd_pass() {
        let redacted = redact_log_text("https://alice%3As3cret%40example.com/f.zip?x=1");
        assert!(!redacted.contains("alice"), "{redacted}");
        assert!(!redacted.contains("s3cret"), "{redacted}");

        let redacted = redact_log_text(r#"{"tok\u0065n":"SECRET1","ok":1}"#);
        assert!(!redacted.contains("SECRET1"), "{redacted}");

        let redacted = redact_log_text("https://example.com/a?tok\\u0065n=SECRET2&ok=1");
        assert!(!redacted.contains("SECRET2"), "{redacted}");
        assert!(redacted.contains("ok=1"), "{redacted}");

        let redacted =
            redact_log_text(r#"Authorization: Digest username="u", response="SECRET3", nonce="n""#);
        assert!(!redacted.contains("SECRET3"), "{redacted}");
        assert!(!redacted.contains("response="), "{redacted}");

        let redacted = redact_log_text(r#"Cookie: "a=1; session=SECRET4; b=2" trailing"#);
        assert!(!redacted.contains("SECRET4"), "{redacted}");

        for raw in [
            "https://example.com/a?pwd=SECRET5&x=1",
            "https://example.com/a?pass=SECRET6&x=1",
            "error pwd=SECRET7 done",
            "error pass=SECRET8 done",
        ] {
            let redacted = redact_log_text(raw);
            assert!(!redacted.contains("SECRET"), "{raw} -> {redacted}");
        }
    }
}
