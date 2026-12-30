use anyhow::Result;

const REDACTED: &str = "[REDACTED]";
const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "device_code",
];

pub fn redact_sensitive_text(input: &str) -> String {
    let mut output = input.to_string();
    output = redact_bearer_token(&output);
    output = redact_json_value(&output, "authorization");
    output = redact_authorization_value(&output);

    for key in SENSITIVE_KEYS {
        output = redact_json_value(&output, key);
        output = redact_assignment_value(&output, key, '=');
        output = redact_assignment_value(&output, key, ':');
    }

    output
}

fn redact_authorization_value(input: &str) -> String {
    let mut output = input.to_string();
    output = redact_assignment_value(&output, "authorization", '=');
    output = redact_assignment_value(&output, "authorization", ':');
    output
}

fn redact_bearer_token(input: &str) -> String {
    let mut output = input.to_string();
    let mut search_start = 0usize;

    loop {
        let lower = output.to_ascii_lowercase();
        let Some(relative_start) = lower[search_start..].find("bearer ") else {
            break;
        };
        let token_start = search_start + relative_start + "bearer ".len();
        let token_end = find_token_end(&output, token_start);
        if token_end == token_start {
            break;
        }

        output.replace_range(token_start..token_end, REDACTED);
        search_start = token_start + REDACTED.len();
    }

    output
}

fn redact_json_value(input: &str, key: &str) -> String {
    let mut output = input.to_string();
    let mut search_start = 0usize;
    let needle = format!("\"{key}\":");

    loop {
        let lower = output.to_ascii_lowercase();
        let Some(relative_start) = lower[search_start..].find(&needle) else {
            break;
        };
        let after_key = search_start + relative_start + needle.len();
        let value_start = output.len() - output[after_key..].trim_start().len();
        if !output[value_start..].starts_with('"') {
            search_start = after_key;
            continue;
        }
        let value_start = value_start + 1;
        let mut escaped = false;
        let value_end = output[value_start..]
            .bytes()
            .enumerate()
            .find_map(|(offset, byte)| {
                if escaped {
                    escaped = false;
                    None
                } else if byte == b'\\' {
                    escaped = true;
                    None
                } else if byte == b'"' {
                    Some(value_start + offset)
                } else {
                    None
                }
            });
        let Some(value_end) = value_end else {
            search_start = after_key;
            continue;
        };
        output.replace_range(value_start..value_end, REDACTED);
        search_start = value_start + REDACTED.len();
    }

    output
}

fn redact_assignment_value(input: &str, key: &str, separator: char) -> String {
    let mut output = input.to_string();
    let mut search_start = 0usize;
    let needle = format!("{key}{separator}");

    loop {
        let lower = output.to_ascii_lowercase();
        let Some(relative_start) = lower[search_start..].find(&needle) else {
            break;
        };

        let mut value_start = search_start + relative_start + needle.len();
        while let Some(next) = output[value_start..].chars().next() {
            if next == ' ' || next == '\t' {
                value_start += next.len_utf8();
                continue;
            }
            break;
        }

        let Some(first_char) = output[value_start..].chars().next() else {
            break;
        };

        let (replace_start, replace_end) = if first_char == '"' || first_char == '\'' {
            let quote = first_char;
            let quoted_value_start = value_start + quote.len_utf8();
            let Some(relative_end) = output[quoted_value_start..].find(quote) else {
                break;
            };
            let quoted_value_end = quoted_value_start + relative_end;
            (quoted_value_start, quoted_value_end)
        } else if key.eq_ignore_ascii_case("authorization")
            && output[value_start..]
                .to_ascii_lowercase()
                .starts_with("bearer ")
        {
            let bearer_token_start = value_start + "bearer ".len();
            let bearer_token_end = find_token_end(&output, bearer_token_start);
            (bearer_token_start, bearer_token_end)
        } else {
            let plain_value_end = find_token_end(&output, value_start);
            (value_start, plain_value_end)
        };

        if replace_end == replace_start {
            break;
        }

        output.replace_range(replace_start..replace_end, REDACTED);
        search_start = replace_start + REDACTED.len();
    }

    output
}

fn find_token_end(input: &str, start: usize) -> usize {
    for (offset, ch) in input[start..].char_indices() {
        if ch.is_whitespace() || matches!(ch, ',' | ';' | ')' | '"' | '\\') {
            return start + offset;
        }
    }

    input.len()
}

pub fn ensure_directory_is_writable(path: &std::path::Path, context: &str) -> Result<()> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        anyhow::anyhow!(
            "Failed to inspect {} '{}': {}",
            context,
            path.display(),
            error
        )
    })?;

    if !metadata.is_dir() {
        anyhow::bail!("{} '{}' is not a directory", context, path.display());
    }

    let probe_name = format!(
        ".sce-write-probe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| anyhow::anyhow!("System clock is before UNIX_EPOCH: {error}"))?
            .as_nanos()
    );

    let probe_path = path.join(probe_name);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
        .map_err(|error| {
            anyhow::anyhow!(
                "Failed to verify write permissions for {} '{}': {}. Try: grant write access and retry.",
                context,
                path.display(),
                error
            )
        })?;

    if let Err(e) = std::fs::remove_file(&probe_path) {
        eprintln!(
            "Warning: Failed to clean up write-probe file '{}': {}",
            probe_path.display(),
            e
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use hegel::{generators as gs, TestCase};
    use serde_json::json;

    use super::redact_sensitive_text;

    #[hegel::test(test_cases = 64, derandomize = true, database = None)]
    fn unicode_before_assignment_does_not_shift_redaction(tc: TestCase) {
        let prefix = tc.draw(gs::text().alphabet("abé012").max_size(8));
        let suffix = tc.draw(gs::text().alphabet("abé012").max_size(8));
        let secret = tc.draw(gs::text().alphabet("abc012").min_size(1).max_size(12));
        let input = format!("{prefix}İ{suffix} token={secret}");

        assert_eq!(
            redact_sensitive_text(&input),
            format!("{prefix}İ{suffix} token=[REDACTED]")
        );
    }

    #[test]
    fn redacts_supported_formats_without_changing_other_text() {
        for (input, expected) in [
            (
                "message=ok password=hunter2 end",
                "message=ok password=[REDACTED] end",
            ),
            (
                "API_KEY: private; status=ok",
                "API_KEY: [REDACTED]; status=ok",
            ),
            ("Bearer private end", "Bearer [REDACTED] end"),
            (
                "Authorization: Bearer private",
                "Authorization: Bearer [REDACTED]",
            ),
            (
                r#"{"token":"private","status":"ok"}"#,
                r#"{"token":"[REDACTED]","status":"ok"}"#,
            ),
            (
                "secret=one token=two end",
                "secret=[REDACTED] token=[REDACTED] end",
            ),
            ("message=ok status=ready", "message=ok status=ready"),
            ("İ bearer private end", "İ bearer [REDACTED] end"),
            ("İ{\"token\":\"private\"}", "İ{\"token\":\"[REDACTED]\"}"),
        ] {
            assert_eq!(redact_sensitive_text(input), expected, "{input:?}");
        }
    }

    #[test]
    fn redacts_auth_credentials_without_changing_other_json_fields() {
        let input = json!({
            "access_token": "access-private",
            "refresh_token": "refresh-private",
            "device_code": "device-private",
            "token_type": "opaque"
        })
        .to_string();

        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&redact_sensitive_text(&input)).unwrap(),
            json!({
                "access_token": "[REDACTED]",
                "refresh_token": "[REDACTED]",
                "device_code": "[REDACTED]",
                "token_type": "opaque"
            })
        );
        assert_eq!(
            redact_sensitive_text("device_code=device-private status=ok"),
            "device_code=[REDACTED] status=ok"
        );
    }

    #[test]
    fn redacts_json_values_with_escaped_quotes() {
        let input = json!({"token": "before\"private-tail"}).to_string();
        let redacted = redact_sensitive_text(&input);

        assert!(!redacted.contains("private-tail"), "{redacted}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&redacted).unwrap()["token"],
            "[REDACTED]"
        );
    }

    #[test]
    fn redacts_pretty_printed_json_values() {
        let input = serde_json::to_string_pretty(&json!({"token": "private-tail"})).unwrap();
        let redacted = redact_sensitive_text(&input);

        assert!(!redacted.contains("private-tail"), "{redacted}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&redacted).unwrap()["token"],
            "[REDACTED]"
        );
    }

    #[test]
    fn redacts_bearer_tokens_in_json_strings_without_changing_other_content() {
        for (input, expected) in [
            (
                r#"{"message":"Bearer first-private","status":"ok"}"#,
                r#"{"message":"Bearer [REDACTED]","status":"ok"}"#,
            ),
            (
                r#"{"message":"before Bearer first-private, after Bearer second-private; done"}"#,
                r#"{"message":"before Bearer [REDACTED], after Bearer [REDACTED]; done"}"#,
            ),
            (
                r#"{"message":"Bearer first-private\" quoted and Bearer second-private\\ tail"}"#,
                r#"{"message":"Bearer [REDACTED]\" quoted and Bearer [REDACTED]\\ tail"}"#,
            ),
            (
                r#"{"message":"Bearer first-private","token":"Bearer second-private"}"#,
                r#"{"message":"Bearer [REDACTED]","token":"[REDACTED]"}"#,
            ),
        ] {
            let redacted = redact_sensitive_text(input);
            assert_eq!(redacted, expected, "{input}");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&redacted).unwrap(),
                serde_json::from_str::<serde_json::Value>(expected).unwrap()
            );
            assert!(!redacted.contains("first-private"));
            assert!(!redacted.contains("second-private"));
        }
    }
}
