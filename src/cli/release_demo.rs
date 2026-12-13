use summonr_core::core;
use crate::grammar::Op;
use crate::rpc::RpcErr;
use crate::util::{self, Paths};
use crate::{finish, s};
use summonr_reagents::git_reagent;
use serde_json::{json, Value};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

const DRAFT: &str = "RELEASE-NOTES.draft.md";
const ALLOWED: &str =
    "Allowed: read the git log of this repo; write one file (held). Nothing else.";
const NEXT: &str = "Next: have your agent write a ritual for you → https://github.com/cold-iced-tea/summonr/blob/master/book/src/tutorial/03-your-agent-writes-one.md";

struct Workspace(PathBuf);

impl Workspace {
    fn new(checkout: Option<&Path>) -> Result<Self, RpcErr> {
        let temp = std::fs::canonicalize(std::env::temp_dir()).map_err(storage)?;
        if checkout.is_some_and(|repo| temp.starts_with(repo)) {
            return Err(RpcErr::invalid(
                "demo needs a temporary directory outside the Git checkout",
            ));
        }
        let path = temp.join(util::new_id("summonr-demo"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(storage)?;
        Ok(Self(path))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn storage(error: io::Error) -> RpcErr {
    RpcErr::new("storage_failed", 11, error.to_string())
}

fn failed(message: impl Into<String>) -> RpcErr {
    RpcErr::new("demo_failed", 11, message)
}

fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output, RpcErr> {
    git_reagent::command("git", true, None)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|error| failed(format!("could not run git: {error}")))
}

fn repo_root(dir: &Path, explicit: bool) -> Result<Option<PathBuf>, RpcErr> {
    let out = git(dir, &["rev-parse", "--show-toplevel"])?;
    if out.status.success() {
        let path = String::from_utf8(out.stdout)
            .map_err(|_| RpcErr::invalid("demo requires a UTF-8 Git checkout path"))?;
        return Ok(Some(PathBuf::from(
            path.strip_suffix('\n').unwrap_or(&path),
        )));
    }
    let error = String::from_utf8_lossy(&out.stderr);
    if !explicit && error.contains("not a git repository") {
        return Ok(None);
    }
    Err(RpcErr::invalid(format!(
        "demo needs a Git checkout: {}",
        error.trim()
    )))
}

fn seed_playground(dir: &Path) -> Result<(), RpcErr> {
    let run = |args: &[&str]| {
        let out = git(dir, args)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(failed(format!(
                "could not seed demo history: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    };
    std::fs::create_dir(dir).map_err(storage)?;
    run(&["init", "--template=", "-b", "main"])?;
    for (path, content, message) in [
        (
            "README.md",
            "# Field Notes\n\nKeep a local journal.\n",
            "feat: create a local journal",
        ),
        (
            "search.md",
            "Find an entry by title or tag.\n",
            "feat(search): find entries by title or tag",
        ),
        (
            "README.md",
            "# Field Notes\n\nKeep a local journal. Blank entries can be saved.\n",
            "fix: preserve blank journal entries when saving",
        ),
    ] {
        std::fs::write(dir.join(path), content).map_err(storage)?;
        run(&["add", "--", path])?;
        run(&[
            "-c",
            "user.name=Summonr Demo",
            "-c",
            "user.email=demo@summonr.local",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            message,
        ])?;
    }
    Ok(())
}

pub(super) fn command(op: &Op, configured_paths: &Paths) -> i32 {
    if op.model.is_none() && op.demo_repo.is_none() && op.since.is_none() {
        if let Ok(config) = util::load_config(configured_paths) {
            if super::work::demo_model(None, &config).is_err() {
                return super::tatqa_demo::command(op, configured_paths, false);
            }
        }
    }
    let result = run(op, configured_paths);
    finish(result, op.json, |data| {
        let status = if data["after_permit"]["status"] == "applied" {
            if data["playground"] == true {
                "Draft written in the temporary playground and removed during cleanup.".to_owned()
            } else {
                format!("Wrote {DRAFT}.")
            }
        } else {
            "Draft declined. No file written.".to_owned()
        };
        println!("{status}\n{ALLOWED}");
        println!(
            "Spent: {} of {}, {}.",
            data["usage"]["requests"],
            super::output::count(data["usage"]["request_limit"].as_u64().unwrap_or(0), "model request", "model requests"),
            super::output::count(data["usage"]["tokens"].as_u64().unwrap_or(0), "token", "tokens")
        );
        println!("Receipt: verified.\n{NEXT}");
    })
}

fn run(op: &Op, configured_paths: &Paths) -> Result<Value, RpcErr> {
    let config =
        util::load_config(configured_paths).map_err(|e| RpcErr::new("invalid_config", 2, e))?;
    let model = super::work::demo_model(op.model.as_deref(), &config)?;
    let (provider, _) = summonr_backend::backend::split_model(&model).map_err(RpcErr::invalid)?;
    let dir = match &op.demo_repo {
        Some(path) => PathBuf::from(path),
        None => std::env::current_dir().map_err(storage)?,
    };
    let checkout = repo_root(&dir, op.demo_repo.is_some())?;
    let workspace = Workspace::new(checkout.as_deref())?;
    let root = workspace.0.clone();
    let playground = checkout.is_none();
    let repo = match checkout {
        Some(path) => path,
        None => {
            let repo = root.join("playground");
            seed_playground(&repo)?;
            repo
        }
    };

    let home = root.join("home");
    let paths = Paths {
        runtime: home.join("run"),
        state: home.join("state"),
        config: home.join("config"),
    };
    for path in [&paths.runtime, &paths.state, &paths.config] {
        crate::util::ensure_private_dir(path).map_err(|e| RpcErr::new("storage_failed", 11, e))?;
    }
    let providers = config
        .providers
        .get_key_value(provider)
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    let temporary_config = json!({
        "ollama_url":config.ollama_url, "openai_url":config.openai_url,
        "anthropic_url":config.anthropic_url, "providers":providers,
        "repos":{"demo":{"path":repo}},
    });
    std::fs::write(
        paths.config.join("config.yaml"),
        temporary_config.to_string(),
    )
    .map_err(storage)?;
    let core = core::Core::open(paths).map_err(|e| RpcErr::new("storage_failed", 11, e))?;
    let _principal =
        core::principal::PrincipalGuard::enter(core::principal::PrincipalId::Owner);

    let mut ritual: serde_yaml::Value = serde_yaml::from_str(include_str!("release-notes.yaml"))
        .map_err(|e| failed(e.to_string()))?;
    ritual["model"] = serde_yaml::Value::String(model.clone());
    let mut inputs = json!({"root":repo});
    if let Some(since) = &op.since {
        ritual["inputs"]["since"] = serde_yaml::Value::String("string".into());
        ritual["steps"][0]["arguments"]["since"] =
            serde_yaml::Value::String("${inputs.since}".into());
        inputs["since"] = json!(since);
    }
    let ritual_path = root.join("release-notes.yaml");
    std::fs::write(
        &ritual_path,
        serde_yaml::to_string(&ritual).map_err(|e| failed(e.to_string()))?,
    )
    .map_err(storage)?;
    core.dispatch("inscribe", json!({"path":ritual_path}))?;
    for (reagent, action, on) in [
        ("git", "log", json!({"repo":"demo"})),
        ("file", "write_text", json!({"root":repo})),
    ] {
        core.dispatch("grant", json!({
            "ritual":"demo-release-notes", "scopes":[{"reagent":reagent,"select":[action]}], "on":on,
        }))?;
    }

    let started = core.dispatch(
        "invoke",
        json!({"target":"demo-release-notes","args":inputs}),
    )?;
    let id = s(&started, "summon");
    let ended = core.dispatch("wait", json!({"summon":id,"brief":true}))?;
    // The notes are held for approval, so a good run ends `held`.
    if !matches!(ended["outcome"].as_str(), Some("returned" | "held")) {
        return Err(failed(format!(
            "release notes run {}: {}",
            ended["outcome"],
            s(&ended, "error")
        )));
    }
    let petitions = core.dispatch("petitions", json!({"status":"pending","summon":id}))?;
    let petition = petitions
        .as_array()
        .and_then(|items| {
            let [single] = items.as_slice() else {
                return None;
            };
            let args = &single["arguments"];
            (single["operation"] == "file.write_text"
                && single["unbound"] == false
                && args["root"] == json!(repo)
                && args["path"] == DRAFT)
                .then_some(single)
        })
        .ok_or_else(|| failed("demo did not produce exactly one bound draft write"))?;
    let text = petition["arguments"]["text"]
        .as_str()
        .ok_or_else(|| failed("the draft is missing"))?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(failed("the model draft contains control characters"));
    }

    let history = &ended["result"]["history"];
    if !op.json || !op.yes {
        let mut output: Box<dyn Write> = if op.json {
            Box::new(io::stderr().lock())
        } else {
            Box::new(io::stdout().lock())
        };
        if playground {
            writeln!(output, "SUMMONR DEMO · temporary Git playground\nRun this inside one of your own repos to get real notes.").map_err(storage)?;
        } else {
            writeln!(
                output,
                "SUMMONR DEMO · release notes for {}",
                repo.display().to_string().escape_debug()
            )
            .map_err(storage)?;
        }
        let count = |key: &str, singular: &str| {
            let number = &history[key];
            let suffix = if number == 1 { "" } else { "s" };
            format!("{number} {singular}{suffix}")
        };
        writeln!(
            output,
            "{}, {}, {} (counted in code)",
            count("commits", "commit"),
            count("authors", "author"),
            count("files", "file"),
        )
        .map_err(storage)?;
        let groups: Vec<_> = history["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|group| format!("{} {}", group["count"], s(group, "kind")))
            .collect();
        if !groups.is_empty() {
            writeln!(output, "Commit types: {}", groups.join(", ")).map_err(storage)?;
        }
        writeln!(
            output,
            "\nModel ({model}) drafted a held write to {DRAFT}:\n\n{text}"
        )
        .map_err(storage)?;
        if !op.yes {
            writeln!(output, "Write this draft? [y/N]").map_err(storage)?;
        }
        output.flush().map_err(storage)?;
    }
    let approved = if op.yes {
        true
    } else {
        let mut answer = String::new();
        io::stdin().read_line(&mut answer).map_err(storage)?;
        answer.trim().eq_ignore_ascii_case("y")
    };
    let decided = core.dispatch(
        "petition_decide",
        json!({"ids":[petition["id"]],"permit":approved}),
    )?;
    let decision = &decided["decided"][0];
    if decision["status"] != if approved { "applied" } else { "denied" } {
        return Err(failed(format!("draft write decision: {decision}")));
    }
    if core.dispatch("chain_verify", json!({}))?["ok"] != true {
        return Err(failed("the demo receipt did not verify"));
    }
    drop(core);
    drop(workspace);
    if root.try_exists().map_err(storage)? {
        return Err(failed("could not remove the demo's temporary directory"));
    }
    Ok(json!({
        "history":history, "model":model, "model_response":ended["result"]["draft"],
        "held_petition":petition, "after_permit":decision,
        "usage":{"requests":ended["requests"],"request_limit":ended["mana"]["requests"],"tokens":ended["tokens"]},
        "summon":id, "chain_verified":true, "ephemeral_root":root, "cleaned_up":true,
        "repo":repo, "playground":playground, "next":NEXT,
    }))
}
