use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "summonr-cli-errors-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn error(&self, args: &[&str]) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &self.0)
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let body: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("{err}: {output:?}"));
        assert_eq!(body["ok"], false, "{body}");
        body["error"].clone()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn invalid_syntax_identifies_the_offending_argument() {
    let home = Home::new();
    for (args, index) in [
        (&["run", "r", "--unknown", "--json"][..], 2),
        (&["run", "r", "--json", "--json"][..], 3),
        (&["run", "r", "--json", "returning", "json"][..], 4),
        (&["run", "r", "extra", "--json"][..], 2),
        (&["run", "--json"][..], 1),
        (&["run", "r", "--url", "http://127.0.0.1", "--json"][..], 2),
        (&["run", "r", "--timeout", "3s", "--json"][..], 2),
        (
            &["--home", "another-home", "run", "r", "--unknown", "--json"][..],
            4,
        ),
        (&["run", "r", "--home", "--json"][..], 2),
    ] {
        let err = home.error(args);
        assert_eq!(err["code"], "invalid_syntax", "{args:?}: {err}");
        assert_eq!(err["arg_index"], json!(index), "{args:?}: {err}");
    }
}

#[test]
fn absent_input_file_has_no_syntax_index() {
    let home = Home::new();
    let err = home.error(&["run", "r", "--arg-file", "form=./form.txt", "--json"]);
    assert_eq!(err["code"], "invalid_input", "{err}");
    assert!(err.get("arg_index").is_none(), "{err}");
    assert!(
        err["message"].as_str().unwrap().contains("./form.txt"),
        "{err}"
    );
}
