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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
