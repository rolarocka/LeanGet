/// Two-pass redaction: the first pass masks everything recognizable in the
/// raw text (percent-encoded names included, encoded separators inside
/// values stay part of the masked value). Separators are then decoded and
/// the second pass catches parameters hidden behind %26/%3D encodings.
pub fn redact_log_text(input: &str) -> String {
    let once = redact_pass(input);
    // Decode separators to a fixpoint (bounded): triple-encoded forms need
    // more than one round, and each round can expose a new parameter split.
    let mut decoded = once.clone();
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
    // LG-R22: decoding separators is a detection aid, not a rewrite. When
    // the decoded text needs no masking beyond what the first pass already
    // did, return the first pass verbatim so legitimate percent-encoded
    // URLs (`my%20file.zip`, `discount=50%25`, `q=a%26b`) survive intact
    // instead of being silently decoded into a different URL.
    let masked = redact_pass(&decoded);
    let baseline = strip_control_chars(&decoded);
    let result = if masked == baseline { once } else { masked };
    result.replace(LINE_BREAK, " ")
}

/// Sentinel standing in for CR/LF while masking runs: header values end at
/// the original line break even though the output is single-line. Replaced
/// by a space before `redact_pass` returns.
const LINE_BREAK: char = '\u{E001}';

/// Long sensitive name markers shared by the query, bare-assignment and
/// URL-path checks. Matching is segment-aware (LG-R22): a marker must be a
/// whole name segment (`access_token`, `api-key`, `accessToken`), end a
/// compound segment (`sessiontoken`, `csrftoken`), or start one with a
/// credential-shaped remainder (`token_value`, `sessionid`). Plain
/// substring matching masked ordinary words that merely contain a marker
/// (`author`, `design`, `side`, `keyboard`, `monkey`, `passage`,
/// `signal`, `accessibility`, `hashtag`, `secretary`), eating legitimate
/// log values and the path segment after such names.
const LONG_SENSITIVE_MARKERS: [&str; 15] = [
    "token",
    "secret",
    "session",
    "password",
    "passwd",
    "credential",
    "bearer",
    "cookie",
    "nonce",
    "hmac",
    "signature",
    "passphrase",
    "passcode",
    "apikey",
    // A proxy value routinely embeds credentials (scheme://user:pass@,
    // bare user:pass, or a proxy-auth token); mask the whole value.
    "proxy",
];

/// Short markers are only sensitive as a whole segment or in known
/// compounds (`accesskey`, `filehash`, `otp_code`, `authentication`):
/// as substrings they hit `author`/`keyboard`/`design`/`side`/`passage`.
const SHORT_SENSITIVE_MARKERS: [&str; 10] = [
    "auth", "key", "sig", "sid", "pass", "pwd", "hash", "access", "otp", "jwt",
];

/// Splits a parameter/path name into lowercase segments on
/// non-alphanumerics and camelCase transitions (`accessToken` ->
/// `access`, `token`; `APIKey` -> `api`, `key`).
fn name_segments(name: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut prev: Option<char> = None;
    let chars: Vec<char> = name.chars().collect();
    for (idx, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if !current.is_empty() {
                segments.push(std::mem::take(&mut current));
            }
            prev = None;
            continue;
        }
        let camel_boundary = matches!(prev, Some(p) if p.is_ascii_lowercase() || p.is_ascii_digit())
            && c.is_ascii_uppercase()
            || matches!(prev, Some(p) if p.is_ascii_uppercase())
                && c.is_ascii_uppercase()
                && chars
                    .get(idx + 1)
                    .is_some_and(|next| next.is_ascii_lowercase());
        if camel_boundary && !current.is_empty() {
            segments.push(std::mem::take(&mut current));
        }
        current.push(c.to_ascii_lowercase());
        prev = Some(c);
    }
    if !current.is_empty() {
        segments.push(current);
    }
    segments
}

fn segment_is_sensitive(segment: &str) -> bool {
    if SHORT_SENSITIVE_MARKERS.contains(&segment) {
        return true;
    }
    for marker in LONG_SENSITIVE_MARKERS {
        if segment == marker {
            return true;
        }
        // Compound ending in the marker: `sessiontoken`, `csrftoken`.
        if segment.len() > marker.len() + 1 && segment.ends_with(marker) {
            return true;
        }
        // Compound starting with the marker plus a credential-shaped
        // remainder: `token_value`, `sessionid`, `credentials`. Ordinary
        // words (`secretary`, `tokenizer` is the accepted exception via
        // the ending rule only when it ends in a marker) do not match.
        if let Some(rest) = segment.strip_prefix(marker)
            && matches!(
                rest,
                "id" | "ids"
                    | "value"
                    | "values"
                    | "code"
                    | "key"
                    | "token"
                    | "secret"
                    | "header"
                    | "data"
                    | "info"
                    | "type"
                    | "name"
                    | "s"
            )
        {
            return true;
        }
    }
    // Known short-marker compounds.
    if let Some(prefix) = segment.strip_suffix("key")
        && matches!(
            prefix,
            "access"
                | "api"
                | "auth"
                | "private"
                | "public"
                | "secret"
                | "signing"
                | "encryption"
                | "session"
                | "ssh"
                | "gpg"
                | "pgp"
                | "master"
                | "pass"
        )
    {
        return true;
    }
    if let Some(prefix) = segment.strip_suffix("hash")
        && matches!(
            prefix,
            "file" | "content" | "password" | "checksum" | "data" | "sha" | "md5"
        )
    {
        return true;
    }
    if segment.starts_with("otp") && segment.len() > 3 {
        return true;
    }
    for (marker, remainders) in [
        (
            "auth",
            &[
                "entication",
                "orization",
                "key",
                "token",
                "code",
                "header",
                "session",
            ][..],
        ),
        ("key", &["file", "store", "pair", "ring"][..]),
        ("hash", &["value", "code", "sum"][..]),
        ("access", &["key", "token", "code"][..]),
        ("sig", &["value", "nature"][..]),
        ("jwt", &["token", "value"][..]),
        ("pass", &["key"][..]),
    ] {
        if let Some(rest) = segment.strip_prefix(marker)
            && remainders.contains(&rest)
        {
            return true;
        }
    }
    false
}

fn has_sensitive_marker(name: &str) -> bool {
    name_segments(name)
        .iter()
        .any(|segment| segment_is_sensitive(segment))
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
    // passwd, accesskey, …), so the segment-aware marker check on the
    // decoded (un-normalized) name runs alongside the exact list.
    let is_sensitive_param = |normalized: &str, decoded: &str| {
        SENSITIVE_PARAMS.contains(&normalized) || has_sensitive_marker(decoded)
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
    let cleaned = mask_url_paths(&cleaned);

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
            let decoded_name = decode_percent_name(&rest[1..name_end]);
            let sensitive_name = name_len > 0
                && is_sensitive_param(&normalized_param_name(&decoded_name), &decoded_name);
            // '=' is the usual separator, but `?token:value` and the
            // path-like `?token/value` shapes leak just the same.
            if sensitive_name
                && name_end < rest.len()
                && matches!(bytes[name_end], b'=' | b':' | b'/')
            {
                let separator = bytes[name_end];
                out.push_str(&rest[..=name_end]);
                out.push_str("***");
                rest = &rest[name_end + 1..];
                let end = if matches!(rest.as_bytes().first(), Some(b'"' | b'\'' | b'`')) {
                    // Quoted value (`?token='…'`): mask through the closing
                    // quote instead of stopping at the opening one.
                    let quote = rest.as_bytes()[0] as char;
                    rest[1..].find(quote).map(|i| i + 1).unwrap_or(rest.len())
                } else if separator == b'/' {
                    // Only the next segment is the value; keep the rest.
                    rest.find(['/', '&', ';', '#', ' ', '\t', '"', '\'', ')', LINE_BREAK])
                        .unwrap_or(rest.len())
                } else {
                    rest.find([
                        '&', ';', '#', ' ', '\t', '\r', '\n', '"', '\'', ')', LINE_BREAK,
                    ])
                    .unwrap_or(rest.len())
                };
                rest = &rest[end..];
                continue;
            }
            if sensitive_name {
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
    // The LINE_BREAK sentinel stays in place here: `redact_log_text`
    // runs a second pass over this output and the header mask needs the
    // original line breaks in both passes. It is replaced by a space
    // only in the final result there.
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
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut emit = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        // '/' and the query introducers count as boundaries too:
        // `…/path/token=…` and `?token:…` must not slip past just because
        // the name does not follow whitespace.
        let boundary = i == 0
            || matches!(
                bytes[i - 1],
                b' ' | b'\t'
                    | b'"'
                    | b'\''
                    | b'`'
                    | b'{'
                    | b','
                    | b'.'
                    | b';'
                    | b'('
                    | b'['
                    | b':'
                    | b'='
                    | b'/'
                    | b'?'
                    | b'&'
                    | b'#'
            );
        if boundary {
            let mut j = i;
            // Single-quoted and backtick-quoted keys (`'token':'…'`) are as
            // common in dumped JS/Python objects as double-quoted JSON keys.
            let key_quote = if matches!(bytes[j], b'"' | b'\'' | b'`') {
                let quote = bytes[j];
                j += 1;
                Some(quote)
            } else {
                None
            };
            let name_start = j;
            while j < bytes.len() {
                let b = bytes[j];
                // Brackets belong to the name (`token[]`, `token[0]`,
                // `"token[]":…`); normalization strips them below.
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'[' | b']')
                {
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
                if let Some(quote) = key_quote
                    && k < bytes.len()
                    && bytes[k] == quote
                {
                    k += 1;
                }
                while k < bytes.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                    k += 1;
                }
                if k < bytes.len() && (bytes[k] == b'=' || bytes[k] == b':') {
                    let separator = bytes[k];
                    k += 1;
                    while k < bytes.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                        k += 1;
                    }
                    let value_quote = if k < bytes.len() && matches!(bytes[k], b'"' | b'\'' | b'`')
                    {
                        let quote = bytes[k];
                        k += 1;
                        Some(quote)
                    } else {
                        None
                    };
                    let value_start = k;
                    // LG-R22: `.../token=VALUE/file.zip` — in path context
                    // the value is one segment; eating `/file.zip` too
                    // destroyed the legitimate neighbour name.
                    let path_context = i > 0 && bytes[i - 1] == b'/';
                    while k < bytes.len() {
                        if bytes[k] == 0xEE && text[k..].starts_with(LINE_BREAK) {
                            break;
                        }
                        if let Some(quote) = value_quote {
                            // Quoted value: only the matching quote ends it
                            // (spaces, '/' and '&' inside stay masked); an
                            // escaped quote (`"a\"b"`, `'a\'b'`) is skipped
                            // instead of ending the mask early.
                            if bytes[k] == b'\\' && k + 1 < bytes.len() && bytes[k + 1] == quote {
                                k += 2;
                                continue;
                            }
                            if bytes[k] == quote {
                                break;
                            }
                        } else if matches!(
                            bytes[k],
                            b' ' | b'\t'
                                | b'"'
                                | b'\''
                                | b'`'
                                | b','
                                | b'}'
                                | b'&'
                                | b';'
                                | b'<'
                                | b')'
                                | b'#'
                        ) || (path_context && bytes[k] == b'/')
                        {
                            break;
                        }
                        k += 1;
                    }
                    // `Authorization = Bearer SECRET` (also `Basic: SECRET`):
                    // a scheme word as the whole value means the real
                    // credential is the *next* token — masking only the
                    // scheme would leak it.
                    let first_token = &text[value_start..k];
                    if value_quote.is_none()
                        && (first_token
                            .trim_end_matches(':')
                            .eq_ignore_ascii_case("bearer")
                            || first_token
                                .trim_end_matches(':')
                                .eq_ignore_ascii_case("basic"))
                    {
                        let mut m = k;
                        while m < bytes.len() && matches!(bytes[m], b' ' | b'\t' | b':') {
                            m += 1;
                        }
                        if m < bytes.len() && matches!(bytes[m], b'"' | b'\'' | b'`') {
                            m += 1;
                        }
                        while m < bytes.len()
                            && !matches!(
                                bytes[m],
                                b' ' | b'\t'
                                    | b'"'
                                    | b'\''
                                    | b'`'
                                    | b','
                                    | b'}'
                                    | b'&'
                                    | b';'
                                    | b'<'
                                    | b')'
                                    | b'#'
                            )
                        {
                            m += 1;
                        }
                        k = m;
                    }
                    let decoded_name = decode_percent_name(&text[name_start..j]);
                    let normalized = decoded_name
                        .chars()
                        .filter(|c| !matches!(c, '-' | '_' | '+' | '[' | ']'))
                        .map(|c| c.to_ascii_lowercase())
                        .collect::<String>();
                    // A bare Digest challenge (`Digest …, response="…"`)
                    // carries its credential in `response=`; outside a
                    // Digest context `response=` is ordinary diagnostics
                    // and stays visible.
                    let digest_response = normalized == "response" && {
                        // Bounded lookback: the Digest scheme word sits
                        // shortly before its parameters; scanning and
                        // lowercasing the whole preceding line per
                        // `response=` was quadratic on long lines.
                        let line_start = text[..name_start]
                            .rfind(['\n', '\r', LINE_BREAK])
                            .map_or(0, |idx| idx + 1);
                        let mut window_start = line_start.max(name_start.saturating_sub(512));
                        while window_start < name_start && !text.is_char_boundary(window_start) {
                            window_start += 1;
                        }
                        let window = &text[window_start..name_start];
                        find_ascii_ci(window, "digest", 0).is_some()
                    };
                    // `https://auth.example.com:8080/file.zip`: a dotted
                    // name after '/' followed by `:port/` is a host, not an
                    // assignment — masking would eat the port and path.
                    let host_port = separator == b':'
                        && i > 0
                        && bytes[i - 1] == b'/'
                        && text[name_start..j].contains('.')
                        && !text[value_start..k].is_empty()
                        && text[value_start..k]
                            .split('/')
                            .next()
                            .unwrap_or("")
                            .bytes()
                            .all(|b| b.is_ascii_digit());
                    if !host_port && (has_sensitive_marker(&decoded_name) || digest_response) {
                        out.push_str(&text[emit..value_start]);
                        out.push_str("***");
                        i = k;
                        emit = k;
                        continue;
                    }
                }
                // Linear time: a name token with no assignment separator
                // cannot hide one inside itself (the scan would have
                // stopped there), so jump past it instead of rescanning
                // from every '.'/'-' boundary inside a long dotted token.
                i = j.max(i + 1);
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[emit..]);
    out
}

/// ASCII case-insensitive substring search from `from`, without
/// lowercasing the haystack: O(n * needle) with a tiny constant needle,
/// so repeated searches stay linear instead of re-lowercasing the whole
/// (possibly megabyte) log line per match.
fn find_ascii_ci(haystack: &str, needle: &str, from: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || from > bytes.len() || bytes.len() - from < needle.len() {
        return None;
    }
    bytes[from..]
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
        .map(|rel| from + rel)
}

fn starts_with_ascii_ci(text: &str, needle: &str) -> bool {
    text.as_bytes()
        .get(..needle.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(needle.as_bytes()))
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
            let Some(name_start) = find_ascii_ci(&out, header, search_from) else {
                break;
            };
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
            if value_start < out.len() && matches!(out.as_bytes()[value_start], b'"' | b'\'') {
                quote = Some(out.as_bytes()[value_start]);
                value_start += 1;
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
                    // LG-R22: the original line break ends the header
                    // value even inside an unbalanced quote; without this
                    // the mask ate the rest of the message (newlines had
                    // already been stripped to spaces).
                    if bytes[idx] == 0xEE && out[idx..].starts_with(LINE_BREAK) {
                        found = idx;
                        break;
                    }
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
                            starts_with_ascii_ci(rest, next)
                                && rest[next.len()..]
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
    // Bare Bearer/Basic credentials: mask the token after the scheme word.
    // The separator may be spaces/tabs (control stripping turns tabs into
    // spaces), a colon (`Basic: …`, `Basic:…`), or both; the value may be
    // quoted. An underscore is NOT a separator (LG-R22): `basic_setup.exe`
    // and `basic_info` are ordinary identifiers, not credentials.
    for scheme in ["bearer", "basic"] {
        let mut search_from = 0;
        loop {
            let Some(scheme_start) = find_ascii_ci(&out, scheme, search_from) else {
                break;
            };
            let after = scheme_start + scheme.len();
            // Word boundary before the scheme (`notbasic: x` is prose).
            if scheme_start > 0
                && (out.as_bytes()[scheme_start - 1].is_ascii_alphanumeric()
                    || matches!(out.as_bytes()[scheme_start - 1], b'-' | b'_'))
            {
                search_from = after;
                continue;
            }
            let mut value_start = after;
            let mut saw_separator = false;
            while value_start < out.len() && matches!(out.as_bytes()[value_start], b' ' | b'\t') {
                value_start += 1;
                saw_separator = true;
            }
            if value_start < out.len() && out.as_bytes()[value_start] == b':' {
                value_start += 1;
                saw_separator = true;
                while value_start < out.len() && matches!(out.as_bytes()[value_start], b' ' | b'\t')
                {
                    value_start += 1;
                }
            }
            if !saw_separator || value_start >= out.len() {
                search_from = after;
                continue;
            }
            if matches!(out.as_bytes()[value_start], b'"' | b'\'' | b'`') {
                value_start += 1;
            }
            let value_end = out[value_start..]
                .find(|c: char| {
                    c.is_whitespace()
                        || c == LINE_BREAK
                        || matches!(c, '"' | '\'' | '`' | ',' | ';' | ')')
                })
                .map(|i| value_start + i)
                .unwrap_or(out.len());
            if value_end == value_start {
                search_from = after;
                continue;
            }
            out.replace_range(value_start..value_end, "***");
            search_from = value_start + 3;
        }
    }
    // Bare JWTs (three base64url segments): mask the whole token.
    let mut search_from = 0;
    loop {
        let Some(start) = find_ascii_ci(&out, "eyj", search_from) else {
            break;
        };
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

/// Masks credentials carried as URL path segments: the segment after a
/// sensitive name (`/token/…`, `/auth/…`, `/session/…`) and long opaque
/// token segments (`/d/<32-hex>/file.zip`, base64url blobs). Ordinary file
/// names and word slugs must survive: a segment only counts as opaque when
/// it is long, separator-free, digit-bearing and not word-like (see
/// `is_opaque_path_segment`).
fn mask_url_paths(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut emit = 0usize;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        // Authority starts after `scheme://` or a boundary `//`.
        if bytes[i] == b'/' && bytes[i + 1] == b'/' {
            let boundary = i == 0
                || matches!(
                    bytes[i - 1],
                    b' ' | b'\t' | b'"' | b'\'' | b'`' | b'(' | b'=' | b':'
                );
            if boundary {
                let authority_start = i + 2;
                let authority_end = text[authority_start..]
                    .find(|c: char| {
                        matches!(c, '/' | '?' | '#') || c == LINE_BREAK || c.is_whitespace()
                    })
                    .map(|rel| authority_start + rel)
                    .unwrap_or(text.len());
                if authority_end < text.len() && bytes[authority_end] == b'/' {
                    let path_start = authority_end;
                    let path_end = text[path_start..]
                        .find(|c: char| {
                            matches!(c, '?' | '#' | '"' | '\'' | '`' | '<' | '>' | ')')
                                || c == LINE_BREAK
                                || c.is_whitespace()
                        })
                        .map(|rel| path_start + rel)
                        .unwrap_or(text.len());
                    out.push_str(&text[emit..path_start]);
                    out.push_str(&mask_path_segments(&text[path_start..path_end]));
                    i = path_end;
                    emit = path_end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&text[emit..]);
    out
}

fn mask_path_segments(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').collect();
    let mut out = String::with_capacity(path.len());
    for (idx, segment) in segments.iter().enumerate() {
        if idx > 0 {
            out.push('/');
        }
        let after_sensitive_name = idx > 0 && is_sensitive_path_name(segments[idx - 1]);
        if after_sensitive_name && !segment.is_empty() {
            out.push_str("***");
        } else if let Some(masked) = mask_opaque_segment(segment) {
            out.push_str(&masked);
        } else {
            out.push_str(segment);
        }
    }
    out
}

/// True for a path segment that names a credential (`token`, `auth`,
/// `session`, `api-key`, `access_token`, …), so the following segment is
/// its value. `code` counts here (OAuth codes travel in paths) even though
/// bare `code=` assignments stay visible.
fn is_sensitive_path_name(segment: &str) -> bool {
    // `token=***` is an assignment whose value was already masked by the
    // bare-assignment pass; the next segment is a neighbour, not a value.
    if segment.contains('=') {
        return false;
    }
    let decoded = decode_percent_name(segment);
    let normalized = decoded
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | '+' | '[' | ']'))
        .map(|c| c.to_ascii_lowercase())
        .collect::<String>();
    normalized == "code" || has_sensitive_marker(&decoded)
}

/// Returns the masked form of a long opaque token segment, keeping a short
/// file extension (`<token>.zip` -> `***.zip`), or `None` for ordinary
/// names. Cautious by design: word slugs, dated file names and CamelCase
/// words are not opaque.
fn mask_opaque_segment(segment: &str) -> Option<String> {
    if is_opaque_path_segment(segment) {
        return Some("***".to_string());
    }
    let (stem, ext) = segment.rsplit_once('.')?;
    if (1..=10).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && is_opaque_path_segment(stem)
    {
        return Some(format!("***.{ext}"));
    }
    None
}

fn is_opaque_path_segment(segment: &str) -> bool {
    let core = segment.trim_end_matches('=');
    if core.len() < 24
        || !core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return false;
    }
    let digits = core.bytes().filter(|b| b.is_ascii_digit()).count();
    let letters = core.bytes().filter(|b| b.is_ascii_alphabetic()).count();
    if digits == 0 || letters == 0 {
        return false;
    }
    // UUID shape (8-4-4-4-12 hex): an identifier, mask it.
    if core.len() == 36
        && core.bytes().enumerate().all(|(idx, b)| {
            if matches!(idx, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return true;
    }
    // Long hex blob (MD5/SHA-1/SHA-256 style signed-path tokens).
    if core.len() >= 32 && core.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    // Base64url-style blob: mixed case, digits, few vowels and frequent
    // case flips. CamelCase file names flip case too, but their vowel
    // share is word-like (~35%), so the vowel test keeps them visible;
    // lowercase slugs with a year have no uppercase at all.
    let upper = core.bytes().filter(|b| b.is_ascii_uppercase()).count();
    let lower = core.bytes().filter(|b| b.is_ascii_lowercase()).count();
    let vowels = core
        .bytes()
        .filter(|b| matches!(b.to_ascii_lowercase(), b'a' | b'e' | b'i' | b'o' | b'u'))
        .count();
    let case_flips = core
        .as_bytes()
        .windows(2)
        .filter(|pair| {
            (pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
                || (pair[0].is_ascii_uppercase() && pair[1].is_ascii_lowercase())
        })
        .count();
    let distinct = {
        let mut seen = [false; 128];
        core.bytes().for_each(|b| seen[b as usize] = true);
        seen.iter().filter(|&&hit| hit).count()
    };
    upper > 0 && lower > 0 && vowels * 100 <= letters * 30 && case_flips >= 3 && distinct >= 10
}

/// Removes C0/C1 control characters (including CR, LF, tab, and NUL) from log text.
fn strip_control_chars(input: &str) -> String {
    // Replace (don't drop) controls with a space: dropping merges words,
    // which would hide `Bearer<TAB>token` from the masking below, while a
    // space keeps both the one-line invariant and the word boundary.
    input
        .chars()
        .map(|c| match c {
            '\r' | '\n' => LINE_BREAK,
            c if c.is_control() => ' ',
            // Bidi / zero-width spoofing controls: a log line must not be
            // able to visually reorder or hide text in the viewer.
            '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}' => ' ',
            c => c,
        })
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
            .find(|c: char| matches!(c, '/' | '?' | '#') || c == LINE_BREAK || c.is_whitespace())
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

    #[test]
    fn strips_bidi_and_zero_width_spoofing_controls() {
        let raw = "ok \u{202E}gpj.exe\u{2066} hidden\u{200B}text\u{061C}\u{FEFF} end";
        let redacted = redact_log_text(raw);
        for spoof in ['\u{202E}', '\u{2066}', '\u{200B}', '\u{061C}', '\u{FEFF}'] {
            assert!(!redacted.contains(spoof), "{redacted:?}");
        }
        assert!(redacted.contains("ok"), "{redacted}");
        assert!(redacted.contains("end"), "{redacted}");
    }

    #[test]
    fn masks_proxy_scheme_credentials() {
        for raw in [
            "proxy=socks5://alice:s3cret@proxy.example:1080 failed",
            "proxy=http://alice:s3cret@proxy.example:8080 failed",
            "proxy=alice:s3cret failed",
            "https_proxy=socks5h://alice:s3cret@proxy.example failed",
            "Proxy-Authorization: Basic YWxpY2U6czNjcmV0 failed",
        ] {
            let redacted = redact_log_text(raw);
            assert!(!redacted.contains("s3cret"), "{raw} -> {redacted}");
            assert!(
                !redacted.contains("YWxpY2U6czNjcmV0"),
                "{raw} -> {redacted}"
            );
        }
    }

    #[test]
    fn long_dotted_and_header_lines_stay_linear_enough() {
        // Regression shape for the old quadratic scans: a long dotted
        // token (boundary at every dot) plus many header literals.
        // Correctness here; the linear scans are what keep this fast.
        let dotted = "a.".repeat(20_000);
        let headers = "Authorization: Bearer abc123 ".repeat(2_000);
        let redacted = redact_log_text(&format!("{dotted} {headers} token=shh"));
        assert!(!redacted.contains("abc123"), "header tokens masked");
        assert!(!redacted.contains("shh"), "bare token masked");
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

    // Runde 2 / Slice 3: single-quoted keys/values, bracketed names,
    // slash/query boundaries, `Basic:` colon form, bare Digest
    // `response=`, colon query separators, hash/access/otp/nonce markers
    // and token path segments. All values are synthetic.
    #[test]
    fn masks_single_quoted_bracketed_and_boundary_assignments() {
        for raw in [
            "'token':'SYNTH1'",
            "{'token': 'SYNTH2', 'ok': 1}",
            "token='SYNTH3' done",
            "\"token\":'SYNTH4'",
            "'token'='SYNTH5'",
            "https://example.com/a.zip?token='SYNTH6'&x=1",
            "token[]=SYNTH7 done",
            "token[0]=SYNTH8 done",
            "\"token[]\":\"SYNTH9\"",
            "https://example.com/a.zip?token[]=SYNTH10&x=1",
            "https://example.com/path/token=SYNTH11/file.zip",
            "https://example.com/a.zip?token:SYNTH12&x=1",
            "https://example.com/a.zip#token:SYNTH13",
            "https://example.com/a.zip?token:'SYNTH14'&x=1",
        ] {
            let redacted = redact_log_text(raw);
            assert!(!redacted.contains("SYNTH"), "{raw} -> {redacted}");
        }
        // Non-sensitive neighbours survive.
        let redacted = redact_log_text("{'token': 'SYNTH2', 'ok': 1}");
        assert!(redacted.contains("'ok': 1"), "{redacted}");
        let redacted = redact_log_text("https://example.com/a.zip?token:SYNTH12&x=1");
        assert!(redacted.contains("&x=1"), "{redacted}");
    }

    #[test]
    fn masks_basic_colon_and_bare_digest_response() {
        for raw in [
            "Basic: SYNTH1",
            "Basic:SYNTH2",
            "Basic: 'SYNTH3'",
            "Bearer: SYNTH4",
            "Authorization = Basic: SYNTH5",
            "Digest username=\"u\", response=\"SYNTH6\", nonce=\"n\"",
            "Digest response=SYNTH7, qop=auth",
            "Digest response='SYNTH8'",
        ] {
            let redacted = redact_log_text(raw);
            assert!(!redacted.contains("SYNTH"), "{raw} -> {redacted}");
        }
        // `response=` without a Digest context is ordinary diagnostics.
        let redacted = redact_log_text("response=ok status=200");
        assert!(redacted.contains("response=ok"), "{redacted}");
    }

    #[test]
    fn masks_hash_access_otp_nonce_markers() {
        for raw in [
            "https://example.com/a.zip?hash=SYNTH1&x=1",
            "https://example.com/a.zip?access=SYNTH2&x=1",
            "https://example.com/a.zip?otp=SYNTH3&x=1",
            "https://example.com/a.zip?nonce=SYNTH4&x=1",
            "https://example.com/a.zip?access_code=SYNTH5&x=1",
            "https://example.com/a.zip?filehash=SYNTH6&x=1",
            "https://example.com/a.zip?otp_code=SYNTH7&x=1",
            "error hash=SYNTH8 done",
            "error access=SYNTH9 done",
            "error otp=SYNTH10 done",
            "error nonce=SYNTH11 done",
        ] {
            let redacted = redact_log_text(raw);
            assert!(!redacted.contains("SYNTH"), "{raw} -> {redacted}");
        }
    }

    #[test]
    fn masks_token_path_segments_and_preserves_file_names() {
        for raw in [
            "https://example.com/token/SYNTH1/file.zip",
            "https://example.com/auth/SYNTH2/file.zip",
            "https://example.com/session/SYNTH3/download",
            "https://example.com/key/SYNTH4/file.zip",
            "https://cdn.example.com/d/0123456789abcdef0123456789abcdef/file.zip",
            "https://cdn.example.com/d/aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC2dF4/file.zip",
        ] {
            let redacted = redact_log_text(raw);
            assert!(!redacted.contains("SYNTH"), "{raw} -> {redacted}");
            assert!(
                redacted.contains("file.zip") || redacted.contains("download"),
                "{redacted}"
            );
        }
        let redacted =
            redact_log_text("https://cdn.example.com/d/0123456789abcdef0123456789abcdef.zip");
        assert_eq!(redacted, "https://cdn.example.com/d/***.zip");
        // Ordinary names, slugs, versions and host:port stay readable.
        for raw in [
            "https://cdn.example.com/releases/my-vacation-photo-2026-final.zip?x=1",
            "https://cdn.example.com/the-quick-brown-fox-jumps-over-2026/file.zip",
            "https://cdn.example.com/MyVacationPhoto2026FinalVersion.zip",
            "https://cdn.example.com/releases/v1.2.3/LeanGet-Setup-x64.exe",
            "https://auth.example.com:8080/releases/file.zip?x=keep",
        ] {
            assert_eq!(redact_log_text(raw), raw, "{raw}");
        }
    }

    // LG-R22 (Runde 3): over-masking must not break legitimate logs/URLs.
    #[test]
    fn preserves_legitimate_encoded_urls_and_ordinary_words() {
        // Percent-encoded legitimate URLs survive verbatim when nothing
        // sensitive is hidden behind the encoding.
        for raw in [
            "GET https://example.com/my%20file%20name.zip?x=1 failed",
            "https://example.com/a.zip?discount=50%25&q=hello%20world",
            "https://example.com/a.zip?q=a%26b&name=a%40b",
            "progress 100%25complete at 12%3A30",
        ] {
            assert_eq!(redact_log_text(raw), raw, "{raw}");
        }
        // ...while a token hidden behind the same encodings still masks.
        let redacted = redact_log_text("https://example.com/a.zip?x=1%26token%3DSYNTH&ok=1");
        assert!(!redacted.contains("SYNTH"), "{redacted}");
        assert!(redacted.contains("ok=1"), "{redacted}");

        // Ordinary words containing a marker substring keep their values,
        // in query, bare-assignment and path-segment shapes.
        for raw in [
            "https://example.com/a.zip?author=jane&design=dark&side=left&keyboard=de",
            "https://example.com/author/jane-doe/file.zip",
            "https://example.com/design/v2/file.zip",
            "https://example.com/monkey/photos/file.zip",
            "Author: Jane Doe, signal: strong, compass: north",
            "accessibility=on hashtag=news passage=3 secretary=jane",
            "basic_setup.exe and basic_info finished",
        ] {
            assert_eq!(redact_log_text(raw), raw, "{raw}");
        }
        // Real credential shapes still mask.
        for raw in [
            "https://example.com/a.zip?sessiontoken=SYNTH&x=1",
            "https://example.com/a.zip?accesskey=SYNTH&x=1",
            "https://example.com/a.zip?filehash=SYNTH&x=1",
            "https://example.com/a.zip?authentication=SYNTH&x=1",
            "error accessToken=SYNTH done",
            "https://example.com/token/SYNTH/file.zip",
        ] {
            let redacted = redact_log_text(raw);
            assert!(!redacted.contains("SYNTH"), "{raw} -> {redacted}");
        }
    }

    #[test]
    fn header_mask_stops_at_original_line_break() {
        let redacted =
            redact_log_text("Authorization: Bearer SYNTH1\nDownload failed: timeout after 30s");
        assert!(!redacted.contains("SYNTH1"), "{redacted}");
        assert!(
            redacted.contains("Download failed: timeout after 30s"),
            "{redacted}"
        );
        // An unbalanced quote in the header value must not swallow the
        // following line either.
        let redacted = redact_log_text("Cookie: baker's SYNTH2\nRetry scheduled in 5s");
        assert!(!redacted.contains("SYNTH2"), "{redacted}");
        assert!(redacted.contains("Retry scheduled in 5s"), "{redacted}");
        // Path-context assignment keeps the neighbouring file name.
        let redacted = redact_log_text("https://example.com/path/token=SYNTH3/file.zip");
        assert!(!redacted.contains("SYNTH3"), "{redacted}");
        assert!(redacted.contains("/file.zip"), "{redacted}");
    }
}
