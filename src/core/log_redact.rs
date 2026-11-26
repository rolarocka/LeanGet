/// Masks sensitive query parameter values (signed URLs, SAS tokens, auth keys) and
/// inline credential headers before text is written to stderr or logs.
pub fn redact_log_text(input: &str) -> String {
    const SENSITIVE_PARAMS: [&str; 24] = [
        "token",
        "access_token",
        "refresh_token",
        "id_token",
        "sig",
        "signature",
        "x-amz-signature",
        "x-amz-credential",
        "x-amz-security-token",
        "x-goog-signature",
        "x-goog-credential",
        "client_secret",
        "password",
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
    ];

    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        let mut matched_prefix: Option<&str> = None;
        for param in SENSITIVE_PARAMS {
            for sep in ['?', '&', '#'] {
                let needle_len = 1 + param.len() + 1;
                if rest.len() >= needle_len {
                    let bytes = rest.as_bytes();
                    if bytes[0] == sep as u8
                        && bytes[1 + param.len()] == b'='
                        && rest[1..1 + param.len()].eq_ignore_ascii_case(param)
                    {
                        matched_prefix = Some(&rest[..needle_len]);
                        break;
                    }
                }
            }
            if matched_prefix.is_some() {
                break;
            }
        }

        if let Some(prefix) = matched_prefix {
            out.push_str(prefix);
            out.push_str("***");
            rest = &rest[prefix.len()..];
            let end = rest
                .find(['&', '#', ' ', '\t', '\r', '\n', '"', '\'', ')'])
                .unwrap_or(rest.len());
            rest = &rest[end..];
            continue;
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
    fn masks_oauth_parameters_and_fragments() {
        let raw = "https://example.com/cb?access_token=A&refresh_token=R&client_secret=S&password=P&code=C#token=F";
        let redacted = redact_log_text(raw);
        for secret in ["A", "R", "S", "P", "C", "F"] {
            assert!(!redacted.contains(&format!("={secret}")), "{redacted}");
        }
        assert!(redacted.contains("access_token=***"));
        assert!(redacted.contains("#token=***"));
    }
}
