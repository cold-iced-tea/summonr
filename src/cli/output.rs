use serde_json::Value;

pub(crate) fn grant_scope(grant: &Value) -> String {
    let mut scope = String::new();
    for clause in ["on", "into"] {
        for (key, value) in grant[clause].as_object().into_iter().flatten() {
            let literal = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
            scope.push_str(&format!(" {clause} {key}={}", shell_word(&literal)));
        }
    }
    scope
}

fn shell_word(value: &str) -> String {
    if !value.is_empty() && value.bytes().all(|c| c.is_ascii_alphanumeric() || b"_./:@+-".contains(&c)) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''").replace('\n', "\\n").replace('\r', "\\r"))
    }
}

pub(crate) fn fit_column(value: &str, width: usize) -> String {
    use ratatui::text::Span;
    let display_width = |text: &str| Span::raw(text).width();
    let actual = display_width(value);
    if actual <= width {
        return format!("{value}{}", " ".repeat(width - actual));
    }
    if width == 0 {
        return String::new();
    }
    let (end, used) = value.char_indices()
        .map(|(end, _)| (end, display_width(&value[..end])))
        .take_while(|&(_, used)| used < width)
        .last().unwrap_or((0, 0));
    format!("{}…{}", &value[..end], " ".repeat(width - used - 1))
}

pub(crate) fn count(n: u64, singular: &str, plural: &str) -> String {
    format!("{} {}", crate::util::thousands(n), if n == 1 { singular } else { plural })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn counts_use_singular_only_for_one() {
        assert_eq!(count(0, "request", "requests"), "0 requests");
        assert_eq!(count(1, "request", "requests"), "1 request");
        assert_eq!(count(1_000, "entry", "entries"), "1,000 entries");
    }

    #[test]
    fn scopes_use_assignment_syntax_and_omit_empty_clauses() {
        assert_eq!(grant_scope(&json!({"on": {}, "into": {}})), "");
        assert_eq!(grant_scope(&json!({"on":{"folder":"Inbox"}, "into":{}})), " on folder=Inbox");
        assert_eq!(
            grant_scope(&json!({"on":{"root":"/tmp/alice's files"}, "into":{"folder":"Done"}})),
            " on root='/tmp/alice'\\''s files' into folder=Done"
        );
    }
}
