//! The `gh` reagent: find or open a pull request with the user's own `gh`
//! login. Summonr stores no GitHub token.

use crate::git_reagent::{config, repo, valid_ref_name};
use crate::reagent::{self, Authority, Fail, Reagent, ScopeKind, ToolSpec};
use crate::reagents::proc::{
    allowlisted_env, last_error_line, run_bounded_launch, sleep_until_or_cancel, Launch,
};
use crate::ritual::{closed_obj, nullable, Ty};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};
use crate::util::{is_commit_sha, truncate_chars as cap_text, Config};

pub struct Gh;

const DEFAULT_CHECKS_INTERVAL_MS: u64 = 30_000;
const MAX_CHECKS_INTERVAL_MS: u64 = 300_000;
const DEFAULT_CHECKS_TIMEOUT_MS: u64 = 2_700_000;
const MAX_CHECKS_TIMEOUT_MS: u64 = 7_200_000;

const TOOLS: &[ToolSpec] = &[
    ToolSpec::read("gh", "pr_for", "The open pull request for a branch, if any"),
    ToolSpec::read("gh", "pr_checks", "CI checks for a pull request's head commit"),
    ToolSpec::read("gh", "pr_checks_wait", "Poll CI checks for a pull request until complete, head moves, or timeout"),
    ToolSpec::idempotent_write("gh", "pr_open", "Return the open pull request for a branch, or create one into the trunk and verify its URL by reading it back", &["repo", "branch"]),
    ToolSpec::write("gh", "pr_create", "Open a pull request from a branch into the trunk", &["repo", "branch"]),
    ToolSpec::write("gh", "pr_merge", "Merge an open pull request, matching its exact head commit", &["repo", "branch", "number"]).bindable(),
    ToolSpec::read("gh", "issue_list", "List issues in a configured repository"),
    ToolSpec::read("gh", "issue_read", "Read one issue and its comments from a configured repository"),
    ToolSpec::idempotent_write("gh", "issue_comment", "Post a comment on an issue once, keyed by content so retries do not double-post", &["repo", "number"]),
];

const MAX_ISSUE_BODY_CHARS: usize = 65_536;
const MAX_ISSUE_LIST_LIMIT: u64 = 100;

fn gh(auth: &Authority, cwd: &Path, args: &[&str]) -> Result<String, Fail> {
    gh_command(config(auth)?, cwd, args, auth.deadline)
}

fn gh_command(cfg: &Config, cwd: &Path, args: &[&str], deadline: Option<Instant>) -> Result<String, Fail> {
    let prog = cfg.gh.clone().unwrap_or_else(|| "gh".into());
    let launch = if cfg.gh_env.is_empty() {
        Launch::default()
    } else {
        Launch { env: Some(allowlisted_env(&cfg.gh_env, cfg)?), stdin: None }
    };
    let (code, out, err) = run_bounded_launch(&prog, args, cwd, deadline, 1 << 20, Some(cfg), &launch)?;
    if code != 0 {
        let last = last_error_line(&err);
        return Err(Fail::Failed(format!("gh {}: {last}", args.first().unwrap_or(&""))));
    }
    Ok(out)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest {
    number: u64,
    url: String,
    state: String,
    is_cross_repository: bool,
    head_ref_oid: String,
    base_ref_name: String,
    base_ref_oid: Option<String>,
}

impl PullRequest {
    fn digest(&self) -> String {
        json!({
            "url": self.url,
            "head": self.head_ref_oid,
            "base": self.base_ref_name,
            "base_sha": self.base_ref_oid,
        }).to_string()
    }

    fn is_bound(&self) -> bool {
        !self.is_cross_repository && self.state == "OPEN"
            && is_commit_sha(&self.head_ref_oid)
            && !self.base_ref_name.is_empty()
            && self.base_ref_oid.as_deref().is_none_or(is_commit_sha)
            && url::Url::parse(&self.url).is_ok_and(|url| {
                url.scheme() == "https" && url.host().is_some()
                    && url.username().is_empty() && url.password().is_none()
                    && url.query().is_none() && url.fragment().is_none()
                    && url.path().ends_with(&format!("/pull/{}", self.number))
            })
    }
}

fn merge_target(cfg: &Config, main: &Path, args: &Value, deadline: Option<Instant>) -> Result<PullRequest, Fail> {
    const FIELDS: &str = "--json=number,url,state,isCrossRepository,headRefOid,baseRefName,baseRefOid";
    let parse_error = |_| Fail::Failed("gh returned an invalid pull request description".into());
    if let Some(number) = args["number"].as_u64() {
        let raw = gh_command(cfg, main, &["pr", "view", &number.to_string(), FIELDS], deadline)?;
        let pr: PullRequest = serde_json::from_str(&raw).map_err(parse_error)?;
        if pr.number == number && pr.is_bound() {
            return Ok(pr);
        }
    } else {
        let head = format!("--head={}", args["branch"].as_str().unwrap_or(""));
        let raw = gh_command(cfg, main, &["pr", "list", &head, "--state=open", FIELDS, "--limit=20"], deadline)?;
        let prs: Vec<PullRequest> = serde_json::from_str(&raw).map_err(parse_error)?;
        let mut own = prs.into_iter().filter(PullRequest::is_bound);
        if let Some(pr) = own.next() {
            if own.next().is_none() {
                return Ok(pr);
            }
            return Err(Fail::Invalid("multiple open pull requests match the branch. Use its PR number.".into()));
        }
    }
    Err(Fail::Failed("no open pull request with a known head and base in this repository".into()))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrWithChecks {
    number: u64,
    is_cross_repository: bool,
    head_ref_oid: String,
    state: String,
    #[serde(default)]
    status_check_rollup: Vec<Value>,
}

fn pr_checks(auth: &Authority, main: &Path, args: &Value) -> Result<Value, Fail> {
    const FIELDS: &str = "--json=number,url,state,isCrossRepository,headRefOid,statusCheckRollup";
    let parse_error = |_| Fail::Failed("gh returned an invalid pull request checks description".into());
    let pr = if let Some(number) = args["number"].as_u64() {
        let raw = gh(auth, main, &["pr", "view", &number.to_string(), FIELDS])?;
        let pr: PrWithChecks = serde_json::from_str(&raw).map_err(parse_error)?;
        if pr.number != number || pr.is_cross_repository || !is_commit_sha(&pr.head_ref_oid) {
            return Err(Fail::Failed("no pull request with a known head in this repository".into()));
        }
        pr
    } else {
        let head = format!("--head={}", args["branch"].as_str().unwrap_or(""));
        let raw = gh(auth, main, &["pr", "list", &head, "--state=all", FIELDS, "--limit=20"])?;
        let prs: Vec<PrWithChecks> = serde_json::from_str(&raw).map_err(parse_error)?;
        let own: Vec<PrWithChecks> = prs
            .into_iter()
            .filter(|p| !p.is_cross_repository && is_commit_sha(&p.head_ref_oid))
            .collect();
        let open: Vec<&PrWithChecks> = own.iter().filter(|p| p.state == "OPEN").collect();
        if open.len() > 1 {
            return Err(Fail::Invalid("multiple open pull requests match the branch. Use its PR number.".into()));
        }
        if let Some(pos) = own.iter().position(|p| p.state == "OPEN") {
            own.into_iter().nth(pos).unwrap()
        } else if own.len() == 1 {
            own.into_iter().next().unwrap()
        } else if own.is_empty() {
            return Err(Fail::Failed("no pull request with a known head in this repository".into()));
        } else {
            return Err(Fail::Invalid("multiple pull requests match the branch. Use its PR number.".into()));
        }
    };

    let mut checks = Vec::with_capacity(pr.status_check_rollup.len());
    let mut all_complete = !pr.status_check_rollup.is_empty();
    let mut all_passed = !pr.status_check_rollup.is_empty();

    for item in &pr.status_check_rollup {
        let is_status_ctx = item["__typename"].as_str() == Some("StatusContext")
            || (item.get("context").is_some() && item.get("name").is_none());
        let (name, status, conclusion): (String, String, Option<String>) = if is_status_ctx {
            let name = item["context"].as_str().unwrap_or("").to_string();
            let state = item["state"].as_str().unwrap_or("");
            if state.is_empty()
                || state.eq_ignore_ascii_case("PENDING")
                || state.eq_ignore_ascii_case("EXPECTED")
            {
                (name, "PENDING".to_string(), None)
            } else {
                (name, "COMPLETED".to_string(), Some(state.to_string()))
            }
        } else {
            let name = item["name"].as_str().unwrap_or("").to_string();
            let status = item["status"].as_str().unwrap_or("").to_string();
            let conclusion = item["conclusion"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(String::from);
            (name, status, conclusion)
        };

        let is_done = status.eq_ignore_ascii_case("COMPLETED");
        let is_ok = is_done
            && conclusion.as_deref().is_some_and(|c| {
                c.eq_ignore_ascii_case("SUCCESS")
                    || c.eq_ignore_ascii_case("NEUTRAL")
                    || c.eq_ignore_ascii_case("SKIPPED")
            });
        if !is_done {
            all_complete = false;
        }
        if !is_ok {
            all_passed = false;
        }
        checks.push(json!({
            "name": name,
            "status": status,
            "conclusion": conclusion,
        }));
    }

    Ok(json!({
        "head": pr.head_ref_oid,
        "checks": checks,
        "complete": all_complete,
        "passed": all_complete && all_passed,
    }))
}

fn pr_checks_wait(auth: &Authority, main: &Path, args: &Value) -> Result<Value, Fail> {
    let expect_head = args["expect_head"].as_str();
    let interval_ms = args["interval_ms"].as_u64().unwrap_or(DEFAULT_CHECKS_INTERVAL_MS);
    let timeout_ms = args["timeout_ms"].as_u64().unwrap_or(DEFAULT_CHECKS_TIMEOUT_MS);
    let wait_deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let effective_deadline = match auth.deadline {
        Some(d) if d < wait_deadline => d,
        _ => wait_deadline,
    };
    let scoped_auth = Authority {
        grants: auth.grants,
        deadline: Some(effective_deadline),
        on_item: auth.on_item,
        selected: auth.selected,
        expected_digest: auth.expected_digest,
        config: auth.config,
        summon_id: auth.summon_id,
        floor: auth.floor,
    };
    let mut last_head = String::new();
    let mut last_checks = json!([]);

    loop {
        if crate::cancel::requested() {
            return Err(Fail::Cancelled);
        }
        let snap = match pr_checks(&scoped_auth, main, args) {
            Ok(s) => s,
            Err(Fail::Exhausted(msg)) => {
                if auth.deadline.is_some_and(|d| Instant::now() >= d) {
                    return Err(Fail::Exhausted(msg));
                }
                return Ok(json!({
                    "state": "timed_out",
                    "head": last_head,
                    "complete": false,
                    "passed": false,
                    "checks": last_checks,
                }));
            }
            Err(e) => return Err(e),
        };
        let head = snap["head"].as_str().unwrap_or("").to_string();
        let complete = snap["complete"].as_bool().unwrap_or(false);
        let passed = snap["passed"].as_bool().unwrap_or(false);
        let checks = snap["checks"].clone();
        last_head = head.clone();
        last_checks = checks.clone();

        if let Some(want) = expect_head {
            if head != want {
                return Ok(json!({
                    "state": "head_moved",
                    "head": head,
                    "complete": complete,
                    "passed": false,
                    "checks": checks,
                }));
            }
        }
        if complete {
            let state = if passed { "passed" } else { "ci_failed" };
            return Ok(json!({
                "state": state,
                "head": head,
                "complete": true,
                "passed": passed,
                "checks": checks,
            }));
        }
        let now = Instant::now();
        if now >= effective_deadline {
            return Ok(json!({
                "state": "timed_out",
                "head": head,
                "complete": false,
                "passed": false,
                "checks": checks,
            }));
        }
        let sleep_until = (now + Duration::from_millis(interval_ms)).min(effective_deadline);
        sleep_until_or_cancel(sleep_until)?;
        if Instant::now() >= effective_deadline {
            return Ok(json!({
                "state": "timed_out",
                "head": head,
                "complete": false,
                "passed": false,
                "checks": checks,
            }));
        }
    }
}

fn label_names(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str().or_else(|| l.as_str()).map(String::from))
        .collect()
}

fn author_login(v: &Value) -> String {
    v["login"]
        .as_str()
        .or_else(|| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// Strictly validate `since` as an ISO-8601 date (`YYYY-MM-DD`) or RFC-3339
/// timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|[+-]HH:MM)`) so raw GitHub search
/// qualifiers (such as `2026-01-01..*`) cannot be injected into `--search`.
fn is_valid_iso8601_since(s: &str) -> bool {
    let b = s.as_bytes();
    let parse_2 = |slice: &[u8]| -> Option<u32> {
        if slice.len() == 2 && slice[0].is_ascii_digit() && slice[1].is_ascii_digit() {
            Some(((slice[0] - b'0') as u32) * 10 + (slice[1] - b'0') as u32)
        } else {
            None
        }
    };
    if b.len() < 10 {
        return false;
    }
    if !b[0..4].iter().all(u8::is_ascii_digit) || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let Some(month) = parse_2(&b[5..7]) else {
        return false;
    };
    let Some(day) = parse_2(&b[8..10]) else {
        return false;
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return false;
    }
    if b.len() == 10 {
        return true;
    }
    // RFC-3339 time component: T HH:MM:SS [.frac] (Z | [+-]HH:MM)
    if b.len() < 20 || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return false;
    }
    let (Some(hour), Some(min), Some(sec)) = (
        parse_2(&b[11..13]),
        parse_2(&b[14..16]),
        parse_2(&b[17..19]),
    ) else {
        return false;
    };
    if hour > 23 || min > 59 || sec > 60 {
        return false;
    }
    let mut rest = &b[19..];
    if rest.first() == Some(&b'.') {
        rest = &rest[1..];
        let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || digits > 9 {
            return false;
        }
        rest = &rest[digits..];
    }
    match rest {
        [b'Z'] => true,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let _ = sign;
            let (Some(th), Some(tm)) = (parse_2(&[*h1, *h2]), parse_2(&[*m1, *m2])) else {
                return false;
            };
            th <= 23 && tm <= 59
        }
        _ => false,
    }
}

fn authenticated_login(auth: &Authority, main: &Path) -> Result<String, Fail> {
    let raw = gh(auth, main, &["api", "user", "--jq=.login"])?;
    let login = raw.trim();
    if login.is_empty() || login.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(Fail::Failed(
            "gh api user: could not determine authenticated GitHub login".into(),
        ));
    }
    Ok(login.to_string())
}

fn issue_list(auth: &Authority, main: &Path, args: &Value) -> Result<Value, Fail> {
    let state = args["state"].as_str().unwrap_or("open");
    if !matches!(state, "open" | "closed" | "all") {
        return Err(Fail::Invalid(format!(
            "gh.issue_list: invalid state `{state}`; use open, closed, or all"
        )));
    }
    let limit = args["limit"].as_u64().unwrap_or(30);
    if limit == 0 || limit > MAX_ISSUE_LIST_LIMIT {
        return Err(Fail::Invalid(format!(
            "gh.issue_list: limit must be between 1 and {MAX_ISSUE_LIST_LIMIT}"
        )));
    }
    let state_arg = format!("--state={state}");
    let limit_arg = format!("--limit={limit}");
    let mut owned_args: Vec<String> = vec![
        "issue".into(),
        "list".into(),
        state_arg,
        limit_arg,
        "--json=number,title,labels,author,updatedAt".into(),
    ];
    if let Some(labels) = args["labels"].as_array() {
        for l in labels {
            let s = l
                .as_str()
                .filter(|s| !s.is_empty() && !s.contains('\0') && !s.contains('\n'))
                .ok_or_else(|| Fail::Invalid("gh.issue_list: each label must be a non-empty single-line string".into()))?;
            owned_args.push(format!("--label={s}"));
        }
    }
    let since = args["since"].as_str().filter(|s| !s.is_empty());
    if let Some(s) = since {
        if !is_valid_iso8601_since(s) {
            return Err(Fail::Invalid(
                "gh.issue_list: `since` must be an ISO-8601 date (YYYY-MM-DD) or RFC-3339 timestamp"
                    .into(),
            ));
        }
        owned_args.push(format!("--search=updated:>={s}"));
    }
    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let raw = gh(auth, main, &arg_refs)?;
    let list: Vec<Value> = serde_json::from_str(raw.trim())
        .map_err(|_| Fail::Failed("gh issue list: unexpected output".into()))?;
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let updated = item["updatedAt"].as_str().unwrap_or("").to_string();
        if let Some(s) = since {
            if !updated.is_empty() && updated.as_str() < s {
                continue;
            }
        }
        out.push(json!({
            "number": item["number"].as_u64().unwrap_or(0),
            "title": cap_text(item["title"].as_str().unwrap_or(""), 1024),
            "labels": label_names(&item["labels"]),
            "author": author_login(&item["author"]),
            "updated": updated,
        }));
    }
    Ok(Value::Array(out))
}

fn issue_read(auth: &Authority, main: &Path, args: &Value) -> Result<Value, Fail> {
    let number = args["number"]
        .as_u64()
        .filter(|&n| n > 0)
        .ok_or_else(|| Fail::Invalid("gh.issue_read requires a positive issue `number`".into()))?;
    let num_s = number.to_string();
    let raw = gh(
        auth,
        main,
        &[
            "issue",
            "view",
            &num_s,
            "--json=number,title,labels,author,updatedAt,body,comments",
        ],
    )?;
    let item: Value = serde_json::from_str(raw.trim())
        .map_err(|_| Fail::Failed("gh issue view: unexpected output".into()))?;
    let comments: Vec<Value> = item["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            json!({
                "author": author_login(&c["author"]),
                "body": cap_text(c["body"].as_str().unwrap_or(""), MAX_ISSUE_BODY_CHARS),
                "created": c["createdAt"].as_str().unwrap_or(""),
            })
        })
        .collect();
    Ok(json!({
        "number": item["number"].as_u64().unwrap_or(number),
        "title": cap_text(item["title"].as_str().unwrap_or(""), 1024),
        "labels": label_names(&item["labels"]),
        "author": author_login(&item["author"]),
        "updated": item["updatedAt"].as_str().unwrap_or(""),
        "body": cap_text(item["body"].as_str().unwrap_or(""), MAX_ISSUE_BODY_CHARS),
        "comments": comments,
    }))
}

fn issue_comment(auth: &Authority, main: &Path, args: &Value) -> Result<Value, Fail> {
    let number = args["number"]
        .as_u64()
        .filter(|&n| n > 0)
        .ok_or_else(|| Fail::Invalid("gh.issue_comment requires a positive issue `number`".into()))?;
    let body = args["body"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Fail::Invalid("gh.issue_comment requires a non-empty `body`".into()))?;
    let num_s = number.to_string();
    let digest = crate::util::sha256_hex(body.as_bytes());
    let key = crate::util::short_hash(&digest, 16);
    let marker = format!("<!-- summonr-key:{key} -->");

    let actor = authenticated_login(auth, main)?;
    let raw = gh(auth, main, &["issue", "view", &num_s, "--json=comments"])?;
    let view: Value = serde_json::from_str(raw.trim())
        .map_err(|_| Fail::Failed("gh issue view: unexpected output".into()))?;
    if let Some(existing) = view["comments"].as_array().into_iter().flatten().find(|c| {
        let author = author_login(&c["author"]);
        if !author.eq_ignore_ascii_case(&actor) {
            return false;
        }
        let cb = c["body"].as_str().unwrap_or("");
        cb.contains(&marker) || cb.trim() == body
    }) {
        return Ok(json!({
            "number": number,
            "url": existing["url"].as_str(),
            "key": key,
            "existing": true,
        }));
    }

    let full_body = if body.contains(&marker) {
        body.to_string()
    } else {
        format!("{body}\n\n{marker}")
    };
    let body_arg = format!("--body={full_body}");
    let out = gh(auth, main, &["issue", "comment", &num_s, &body_arg])?;
    let url = out
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with("https://"))
        .map(String::from);
    Ok(json!({
        "number": number,
        "url": url,
        "key": key,
        "existing": false,
    }))
}

pub(crate) fn target_digest(
    cfg: Option<&Config>, args: &Value, deadline: Option<Instant>,
) -> Result<String, Fail> {
    let cfg = cfg.ok_or_else(|| Fail::Denied("no repositories are configured".into()))?;
    let r = args["repo"].as_str().and_then(|name| cfg.repos.get(name))
        .ok_or_else(|| Fail::Denied("no such configured repository".into()))?;
    Ok(merge_target(cfg, Path::new(&r.path), args, deadline)?.digest())
}

fn open_pr(auth: &Authority, main: &Path, branch: &str) -> Result<Option<String>, Fail> {
    // Only this repository's own branch: a fork's pull request with the same
    // branch name is someone else's.
    let head = format!("--head={branch}");
    let out = gh(auth, main, &["pr", "list", &head, "--state=open", "--json=url,state,isCrossRepository", "--limit=20"])?;
    let list: Value = serde_json::from_str(out.trim()).map_err(|_| Fail::Failed("gh pr list: unexpected output".into()))?;
    Ok(list
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["state"] == "OPEN" && p["isCrossRepository"] == false)
        .and_then(|p| p["url"].as_str())
        .map(String::from))
}

fn create_pr(auth: &Authority, main: &Path, trunk: &str, branch: &str, title: &str, body: &str) -> Result<String, Fail> {
    // `--flag=value`, so a value beginning with `-` can never be read as a flag.
    let (b, hd, t, bo) = (format!("--base={trunk}"), format!("--head={branch}"), format!("--title={title}"), format!("--body={body}"));
    let out = gh(auth, main, &["pr", "create", &b, &hd, &t, &bo])?;
    out.lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with("https://"))
        .map(String::from)
        .ok_or_else(|| Fail::Failed("gh pr create: no pull request URL in its output".into()))
}

impl Reagent for Gh {
    fn name(&self) -> &'static str {
        "gh"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        TOOLS
    }
    fn scope_kind(&self) -> ScopeKind {
        ScopeKind::Named("repo")
    }
    fn target_digest(
        &self,
        _: Option<&str>,
        cfg: Option<&Config>,
        tool: &str,
        args: &Value,
        deadline: Option<Instant>,
    ) -> Result<Option<String>, Fail> {
        if tool == "pr_merge" {
            target_digest(cfg, args, deadline).map(Some)
        } else {
            Ok(None)
        }
    }
    fn output_type(
        &self,
        tool: &str,
        _: Option<&BTreeMap<String, Value>>,
        _: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        Some(match tool {
            "pr_for" | "pr_create" => closed_obj([("url", nullable(Ty::Str))]),
            "pr_checks" => closed_obj([
                ("head", Ty::Str),
                (
                    "checks",
                    Ty::List(Box::new(closed_obj([
                        ("name", Ty::Str),
                        ("status", Ty::Str),
                        ("conclusion", nullable(Ty::Str)),
                    ]))),
                ),
                ("complete", Ty::Bool),
                ("passed", Ty::Bool),
            ]),
            "pr_checks_wait" => closed_obj([
                ("state", Ty::Str),
                ("head", Ty::Str),
                (
                    "checks",
                    Ty::List(Box::new(closed_obj([
                        ("name", Ty::Str),
                        ("status", Ty::Str),
                        ("conclusion", nullable(Ty::Str)),
                    ]))),
                ),
                ("complete", Ty::Bool),
                ("passed", Ty::Bool),
            ]),
            "pr_open" => closed_obj([("url", Ty::Str), ("existing", Ty::Bool)]),
            "pr_merge" => closed_obj([("url", Ty::Str), ("number", Ty::Int), ("head", Ty::Str)]),
            "issue_list" => Ty::List(Box::new(closed_obj([
                ("number", Ty::Int),
                ("title", Ty::Str),
                ("labels", Ty::List(Box::new(Ty::Str))),
                ("author", Ty::Str),
                ("updated", Ty::Str),
            ]))),
            "issue_read" => closed_obj([
                ("number", Ty::Int),
                ("title", Ty::Str),
                ("labels", Ty::List(Box::new(Ty::Str))),
                ("author", Ty::Str),
                ("updated", Ty::Str),
                ("body", Ty::Str),
                (
                    "comments",
                    Ty::List(Box::new(closed_obj([
                        ("author", Ty::Str),
                        ("body", Ty::Str),
                        ("created", Ty::Str),
                    ]))),
                ),
            ]),
            "issue_comment" => closed_obj([
                ("number", Ty::Int),
                ("url", nullable(Ty::Str)),
                ("key", Ty::Str),
                ("existing", Ty::Bool),
                ("held", nullable(Ty::Bool)),
                ("petition", nullable(Ty::Str)),
            ]),
            _ => return None,
        })
    }
    fn schema(&self, name: &str) -> Option<Value> {
        let repo = json!({"type": "string", "minLength": 1, "maxLength": 32});
        let branch = json!({"type": "string", "minLength": 1, "maxLength": 200});
        let num = json!({"type": "integer", "minimum": 1});
        let sha = json!({"type": "string", "minLength": 40, "maxLength": 64});
        let body = json!({"type": "string", "maxLength": 65536});
        Some(match name {
            "pr_open" => reagent::object_schema(
                &[("repo", repo), ("branch", branch), ("title", json!({"type": "string", "maxLength": 256})), ("body", body)],
                &["repo", "branch"],
            ),
            "pr_for" => reagent::object_schema(&[("repo", repo), ("branch", branch)], &["repo", "branch"]),
            "pr_checks" => reagent::object_schema(&[("repo", repo), ("branch", branch), ("number", num)], &["repo"]),
            "pr_checks_wait" => reagent::object_schema(
                &[
                    ("repo", repo),
                    ("branch", branch),
                    ("number", num),
                    ("expect_head", sha),
                    ("interval_ms", json!({"type": "integer", "minimum": 1, "maximum": MAX_CHECKS_INTERVAL_MS})),
                    ("timeout_ms", json!({"type": "integer", "minimum": 1, "maximum": MAX_CHECKS_TIMEOUT_MS})),
                ],
                &["repo"],
            ),
            "pr_create" => reagent::object_schema(
                &[("repo", repo), ("branch", branch), ("title", json!({"type": "string", "minLength": 1, "maxLength": 256})), ("body", body)],
                &["repo", "branch", "title", "body"],
            ),
            "pr_merge" => reagent::object_schema(
                &[("repo", repo), ("branch", branch), ("number", num), ("expect_head", sha)],
                &["repo"],
            ),
            "issue_list" => reagent::object_schema(
                &[
                    ("repo", repo),
                    ("state", json!({"type": "string", "enum": ["open", "closed", "all"]})),
                    ("labels", json!({"type": "array", "items": {"type": "string", "minLength": 1, "maxLength": 100}, "maxItems": 20})),
                    ("since", json!({"type": "string", "minLength": 1, "maxLength": 64})),
                    ("limit", json!({"type": "integer", "minimum": 1, "maximum": MAX_ISSUE_LIST_LIMIT})),
                ],
                &["repo"],
            ),
            "issue_read" => reagent::object_schema(&[("repo", repo), ("number", num)], &["repo", "number"]),
            "issue_comment" => reagent::object_schema(
                &[("repo", repo), ("number", num), ("body", json!({"type": "string", "minLength": 1, "maxLength": 65536}))],
                &["repo", "number", "body"],
            ),
            _ => return None,
        })
    }
    fn authorize(&self, _: Option<&str>, name: &str, args: &Value, auth: &Authority) -> Result<(), Fail> {
        let repo_name = args["repo"].as_str().ok_or_else(|| Fail::Invalid("`repo` is required".into()))?;
        repo(auth, repo_name)?;
        match (name, args["branch"].as_str(), args["number"].as_u64()) {
            ("pr_merge" | "pr_checks" | "pr_checks_wait", None, Some(n)) if n > 0 => (),
            ("pr_merge" | "pr_checks" | "pr_checks_wait", Some(branch), None) => valid_ref_name(branch)?,
            ("pr_merge" | "pr_checks" | "pr_checks_wait", _, _) => {
                return Err(Fail::Invalid(format!("gh.{name} requires either branch or number")));
            }
            ("issue_list", _, _) => (),
            ("issue_read" | "issue_comment", _, Some(n)) if n > 0 => (),
            ("issue_read" | "issue_comment", _, _) => {
                return Err(Fail::Invalid(format!("gh.{name} requires a positive issue `number`")));
            }
            (_, branch, _) => valid_ref_name(branch.unwrap_or(""))?,
        }
        if matches!(name, "pr_merge" | "pr_checks_wait") {
            if let Some(expect) = args.get("expect_head").and_then(Value::as_str) {
                if !is_commit_sha(expect) {
                    return Err(Fail::Invalid(format!("gh.{name}: `expect_head` must be a commit SHA")));
                }
            }
        }
        if name == "pr_checks_wait" {
            if let Some(ms) = args.get("interval_ms").and_then(Value::as_u64) {
                if ms == 0 || ms > MAX_CHECKS_INTERVAL_MS {
                    return Err(Fail::Invalid(format!(
                        "gh.pr_checks_wait: `interval_ms` must be between 1 and {MAX_CHECKS_INTERVAL_MS}"
                    )));
                }
            }
            if let Some(ms) = args.get("timeout_ms").and_then(Value::as_u64) {
                if ms == 0 || ms > MAX_CHECKS_TIMEOUT_MS {
                    return Err(Fail::Invalid(format!(
                        "gh.pr_checks_wait: `timeout_ms` must be between 1 and {MAX_CHECKS_TIMEOUT_MS}"
                    )));
                }
            }
        }
        reagent::require(auth, reagent::need("gh", name, &[("repo", repo_name)], &[]))
    }
    fn call(&self, root: Option<&str>, name: &str, args: &Value, auth: &Authority) -> Result<Value, Fail> {
        self.authorize(root, name, args, auth)?;
        let r = repo(auth, args["repo"].as_str().unwrap_or(""))?;
        let main = Path::new(&r.path);
        let branch = args["branch"].as_str().unwrap_or("");
        match name {
            "pr_for" => Ok(json!({"url": open_pr(auth, main, branch)?})),
            "pr_checks" => pr_checks(auth, main, args),
            "pr_checks_wait" => pr_checks_wait(auth, main, args),
            // One grant, one write: the open pull request, or a new one.
            "pr_open" => {
                if let Some(url) = open_pr(auth, main, branch)? {
                    return Ok(json!({"url": url, "existing": true}));
                }
                let title = args["title"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(branch);
                let url = create_pr(auth, main, &r.trunk, branch, title, args["body"].as_str().unwrap_or(""))?;
                // Read from the same open, non-fork branch lookup as gh.pr_for.
                let observed = open_pr(auth, main, branch)?;
                if observed.as_deref() != Some(url.as_str()) {
                    return Err(Fail::Failed(format!(
                        "gh.pr_open: create reported {url}, but no matching open pull request was observed for branch {branch}"
                    )));
                }
                Ok(json!({"url": url, "existing": false}))
            }
            "pr_create" => {
                let url = create_pr(auth, main, &r.trunk, branch, args["title"].as_str().unwrap_or(""), args["body"].as_str().unwrap_or(""))?;
                Ok(json!({"url": url}))
            }
            "pr_merge" => {
                let target = merge_target(config(auth)?, main, args, auth.deadline);
                let target = if let Some(expected) = auth.expected_digest {
                    reagent::verify_binding(
                        expected, target, |pr| Some(pr.digest()),
                        "the pull request or its head or base changed after its petition was filed",
                    )?
                } else {
                    target?
                };
                if let Some(want) = args["expect_head"].as_str() {
                    if target.head_ref_oid != want {
                        return Err(Fail::Invalid(format!(
                            "pull request head moved (expected {want}, now {})",
                            target.head_ref_oid
                        )));
                    }
                }
                let result = gh(auth, main, &[
                    "pr", "merge", &target.url, "--merge", "--match-head-commit", &target.head_ref_oid,
                ]);
                if let Err(Fail::Failed(message)) = &result {
                    let lower = message.to_ascii_lowercase();
                    if auth.expected_digest.is_some() && (lower.contains("head sha")
                        || lower.contains("head branch was modified"))
                    {
                        return Err(Fail::Stale { current: None, message: message.clone() });
                    }
                }
                result?;
                Ok(json!({"url":target.url,"number":target.number,"head":target.head_ref_oid}))
            }
            "issue_list" => issue_list(auth, main, args),
            "issue_read" => issue_read(auth, main, args),
            "issue_comment" => issue_comment(auth, main, args),
            other => Err(Fail::Failed(format!("reagent `gh` has no tool `{other}`"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_fixture::{fixture, Fixture};
    use serde_json::json;
    use std::collections::HashSet;
    use std::sync::Mutex;

    /// A stand-in `gh` that logs its arguments and prints `reply`, exiting `code`.
    fn stub(f: &Fixture, reply: &str, code: i32) -> (crate::util::Config, std::path::PathBuf) {
        let log = f.root.join("gh.log");
        let script = f.root.join("gh");
        crate::util::write_executable(
            &script,
            &format!("#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done >> '{}'\nprintf '%s' '{reply}'\nexit {code}\n", log.display()),
        );
        let mut cfg = f.cfg.clone();
        cfg.gh = Some(script.to_string_lossy().into_owned());
        (cfg, log)
    }

    fn call(cfg: &crate::util::Config, tool: &str, args: Value) -> Result<Value, Fail> {
        let grants: Vec<_> = TOOLS.iter().map(|t| reagent::need("gh", t.name, &[], &[])).collect();
        let selected = Mutex::new(HashSet::new());
        let auth = Authority { grants: &grants, deadline: None, on_item: None, selected: &selected, expected_digest: None, config: Some(cfg) , summon_id: None, floor: None };
        Gh.call(None, tool, &args, &auth)
    }

    #[test]
    fn pr_for_parses_url() {
        let f = fixture();
        let (cfg, _) = stub(&f, r#"[{"url":"https://github.com/o/r/pull/7","state":"OPEN","isCrossRepository":false}]"#, 0);
        assert_eq!(call(&cfg, "pr_for", json!({"repo": "demo", "branch": "feature"})).unwrap()["url"], "https://github.com/o/r/pull/7");
        let (cfg, _) = stub(&f, "[]", 0);
        assert_eq!(call(&cfg, "pr_for", json!({"repo": "demo", "branch": "feature"})).unwrap()["url"], Value::Null);
    }

    #[test]
    fn pr_open_refuses_when_a_fresh_lookup_cannot_confirm_the_new_url() {
        let f = fixture();
        let (cfg, _) = stub(&f, "", 0);
        let marker = f.root.join("created");
        let url = "https://github.com/o/r/pull/8";
        for observed in [
            "[]",
            r#"[{"url":"https://github.com/o/r/pull/8","state":"CLOSED","isCrossRepository":false}]"#,
            r#"[{"url":"https://github.com/o/r/pull/9","state":"OPEN","isCrossRepository":false}]"#,
        ] {
            crate::util::write_executable(&f.root.join("gh"), &format!(r#"#!/bin/sh
case "$2" in
    list)
        [ "$3" = --head=feature ] && [ "$4" = --state=open ] || exit 2
        if [ -f '{marker}' ]; then printf '%s' '{observed}'; else printf '[]'; fi ;;
    create) touch '{marker}'; printf '%s\n' '{url}' ;;
    *) exit 2 ;;
esac
"#, marker = marker.display()));
            let error = call(&cfg, "pr_open", json!({"repo": "demo", "branch": "feature"})).unwrap_err();
            assert!(error.message().contains("no matching open pull request"), "{error:?}");
            assert!(error.message().contains(url), "{error:?}");
            std::fs::remove_file(&marker).unwrap();
        }
    }

    #[test]
    fn pr_create_passes_exact_args() {
        let f = fixture();
        let (cfg, log) = stub(&f, "https://github.com/o/r/pull/8\n", 0);
        let out = call(&cfg, "pr_create", json!({"repo": "demo", "branch": "feature", "title": "Add b; rm -rf /", "body": "line one"})).unwrap();
        assert_eq!(out["url"], "https://github.com/o/r/pull/8");
        let args: Vec<String> = std::fs::read_to_string(log).unwrap().lines().map(String::from).collect();
        assert_eq!(args, ["pr", "create", "--base=master", "--head=feature", "--title=Add b; rm -rf /", "--body=line one"]);
    }

    #[test]
    fn gh_failure_is_clear() {
        let f = fixture();
        let (cfg, _) = stub(&f, "", 4);
        crate::util::write_executable(&f.root.join("gh"), "#!/bin/sh\necho 'You are not logged in to any GitHub hosts' >&2\nexit 4\n");
        let e = call(&cfg, "pr_for", json!({"repo": "demo", "branch": "feature"})).unwrap_err();
        assert!(e.message().contains("not logged in"), "{}", e.message());
    }

    #[test]
    fn missing_gh_is_clear() {
        let f = fixture();
        let mut cfg = f.cfg.clone();
        cfg.gh = Some("/nonexistent/gh".into());
        let e = call(&cfg, "pr_for", json!({"repo": "demo", "branch": "feature"})).unwrap_err();
        assert!(e.message().contains("cannot run /nonexistent/gh"), "{}", e.message());
    }

    #[test]
    fn pr_for_ignores_pull_requests_from_forks() {
        let f = fixture();
        let (cfg, _) = stub(&f, r#"[{"url":"https://github.com/fork/r/pull/3","state":"OPEN","isCrossRepository":true}]"#, 0);
        assert_eq!(call(&cfg, "pr_for", json!({"repo": "demo", "branch": "feature"})).unwrap()["url"], Value::Null);
    }

    #[test]
    fn pr_checks_zero_checks_is_incomplete_and_not_passed() {
        let f = fixture();
        let sha = "a".repeat(40);
        let reply = json!({
            "number": 21,
            "url": "https://github.com/o/r/pull/21",
            "state": "OPEN",
            "isCrossRepository": false,
            "headRefOid": sha,
            "statusCheckRollup": []
        })
        .to_string();
        let (cfg, _) = stub(&f, &reply, 0);
        let out = call(&cfg, "pr_checks", json!({"repo": "demo", "number": 21})).unwrap();
        assert_eq!(out["head"], sha);
        assert_eq!(out["checks"], json!([]));
        assert_eq!(out["complete"], false);
        assert_eq!(out["passed"], false);
    }

    #[test]
    fn pr_checks_handles_passing_pending_and_failing_checks() {
        let f = fixture();
        let sha = "b".repeat(40);
        let passing = json!({
            "number": 21,
            "url": "https://github.com/o/r/pull/21",
            "state": "MERGED",
            "isCrossRepository": false,
            "headRefOid": sha,
            "statusCheckRollup": [
                {"__typename": "CheckRun", "name": "check", "status": "COMPLETED", "conclusion": "SUCCESS"},
                {"__typename": "StatusContext", "context": "lint", "state": "SUCCESS"}
            ]
        })
        .to_string();
        let (cfg, _) = stub(&f, &passing, 0);
        let out = call(&cfg, "pr_checks", json!({"repo": "demo", "number": 21})).unwrap();
        assert_eq!(out["head"], sha);
        assert_eq!(out["complete"], true);
        assert_eq!(out["passed"], true);
        assert_eq!(out["checks"].as_array().unwrap().len(), 2);

        // Pending check -> complete: false, passed: false.
        let pending = json!([{
            "number": 22,
            "url": "https://github.com/o/r/pull/22",
            "state": "OPEN",
            "isCrossRepository": false,
            "headRefOid": sha,
            "statusCheckRollup": [
                {"__typename": "CheckRun", "name": "check", "status": "COMPLETED", "conclusion": "SUCCESS"},
                {"__typename": "CheckRun", "name": "build", "status": "IN_PROGRESS", "conclusion": ""}
            ]
        }])
        .to_string();
        let (cfg, _) = stub(&f, &pending, 0);
        let out2 = call(&cfg, "pr_checks", json!({"repo": "demo", "branch": "feat/x"})).unwrap();
        assert_eq!(out2["complete"], false);
        assert_eq!(out2["passed"], false);

        // Failed check -> complete: true, passed: false.
        let failed = json!({
            "number": 23,
            "url": "https://github.com/o/r/pull/23",
            "state": "OPEN",
            "isCrossRepository": false,
            "headRefOid": sha,
            "statusCheckRollup": [
                {"__typename": "CheckRun", "name": "check", "status": "COMPLETED", "conclusion": "FAILURE"}
            ]
        })
        .to_string();
        let (cfg, _) = stub(&f, &failed, 0);
        let out3 = call(&cfg, "pr_checks", json!({"repo": "demo", "number": 23})).unwrap();
        assert_eq!(out3["complete"], true);
        assert_eq!(out3["passed"], false);
    }

    #[test]
    fn pr_checks_requires_either_branch_or_number() {
        let f = fixture();
        let (cfg, _) = stub(&f, "{}", 0);
        assert!(call(&cfg, "pr_checks", json!({"repo": "demo"})).is_err());
        assert!(call(&cfg, "pr_checks", json!({"repo": "demo", "branch": "a", "number": 1})).is_err());
    }

    #[test]
    fn issue_list_passes_filters_and_enforces_limit() {
        let f = fixture();
        let reply = json!([
            {
                "number": 12,
                "title": "Fix timeout",
                "labels": [{"name": "bug"}, {"name": "team"}],
                "author": {"login": "alice"},
                "updatedAt": "2026-12-05T10:00:00Z"
            },
            {
                "number": 10,
                "title": "Old issue",
                "labels": [],
                "author": {"login": "bob"},
                "updatedAt": "2026-11-01T00:00:00Z"
            }
        ])
        .to_string();
        let (cfg, log) = stub(&f, &reply, 0);
        let out = call(
            &cfg,
            "issue_list",
            json!({"repo": "demo", "state": "open", "labels": ["bug"], "since": "2026-12-01", "limit": 50}),
        )
        .unwrap();
        let arr = out.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["number"], 12);
        assert_eq!(arr[0]["title"], "Fix timeout");
        assert_eq!(arr[0]["labels"], json!(["bug", "team"]));
        assert_eq!(arr[0]["author"], "alice");
        assert_eq!(arr[0]["updated"], "2026-12-05T10:00:00Z");

        let logged: Vec<String> = std::fs::read_to_string(log).unwrap().lines().map(String::from).collect();
        assert!(logged.contains(&"--state=open".to_string()), "{logged:?}");
        assert!(logged.contains(&"--limit=50".to_string()), "{logged:?}");
        assert!(logged.contains(&"--label=bug".to_string()), "{logged:?}");
        assert!(logged.contains(&"--search=updated:>=2026-12-01".to_string()), "{logged:?}");

        assert!(call(&cfg, "issue_list", json!({"repo": "demo", "limit": 101})).is_err());
        assert!(call(&cfg, "issue_list", json!({"repo": "unknown"})).is_err());
    }

    #[test]
    fn issue_read_returns_comments_and_caps_long_bodies() {
        let f = fixture();
        let huge = "x".repeat(MAX_ISSUE_BODY_CHARS + 500);
        let reply = json!({
            "number": 42,
            "title": "Big report",
            "labels": [{"name": "triage"}],
            "author": {"login": "alice"},
            "updatedAt": "2026-12-05T12:00:00Z",
            "body": huge,
            "comments": [
                {"author": {"login": "bob"}, "body": "first comment", "createdAt": "2026-12-05T12:05:00Z"}
            ]
        })
        .to_string();
        let (cfg, _) = stub(&f, &reply, 0);
        let out = call(&cfg, "issue_read", json!({"repo": "demo", "number": 42})).unwrap();
        assert_eq!(out["number"], 42);
        assert_eq!(out["body"].as_str().unwrap().chars().count(), MAX_ISSUE_BODY_CHARS);
        assert_eq!(out["comments"].as_array().unwrap().len(), 1);
        assert_eq!(out["comments"][0]["author"], "bob");
        assert_eq!(out["comments"][0]["body"], "first comment");
        assert_eq!(out["comments"][0]["created"], "2026-12-05T12:05:00Z");
    }

    #[test]
    fn issue_comment_is_idempotent_by_content_key() {
        let f = fixture();
        let log = f.root.join("gh-comment.log");
        let state_file = f.root.join("gh-comments.json");
        std::fs::write(&state_file, r#"{"comments":[]}"#).unwrap();
        let script = f.root.join("gh-idemp");
        crate::util::write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 printf '%s %s\\n' \"$1\" \"$2\" >> '{}'\n\
                 if [ \"$1\" = \"api\" ] && [ \"$2\" = \"user\" ]; then\n\
                   echo 'alice'\n\
                   exit 0\n\
                 fi\n\
                 if [ \"$1\" = \"issue\" ] && [ \"$2\" = \"view\" ]; then\n\
                   cat '{}'\n\
                   exit 0\n\
                 fi\n\
                 if [ \"$1\" = \"issue\" ] && [ \"$2\" = \"comment\" ]; then\n\
                   body=\"${{4#--body=}}\"\n\
                   python3 -c 'import json,sys; p=sys.argv[1]; b=sys.argv[2]; d=json.load(open(p)); d[\"comments\"].append({{\"author\":{{\"login\":\"alice\"}},\"url\":\"https://github.com/o/r/issues/7#issuecomment-1\",\"body\":b}}); json.dump(d, open(p,\"w\"))' '{}' \"$body\"\n\
                   echo 'https://github.com/o/r/issues/7#issuecomment-1'\n\
                   exit 0\n\
                 fi\n\
                 exit 1\n",
                log.display(),
                state_file.display(),
                state_file.display(),
            ),
        );
        let mut cfg = f.cfg.clone();
        cfg.gh = Some(script.to_string_lossy().into_owned());

        let first = call(&cfg, "issue_comment", json!({"repo": "demo", "number": 7, "body": "Triaged."})).unwrap();
        assert_eq!(first["existing"], false);
        assert_eq!(first["url"], "https://github.com/o/r/issues/7#issuecomment-1");

        let second = call(&cfg, "issue_comment", json!({"repo": "demo", "number": 7, "body": "Triaged."})).unwrap();
        assert_eq!(second["existing"], true);
        assert_eq!(second["url"], "https://github.com/o/r/issues/7#issuecomment-1");
        assert_eq!(second["key"], first["key"]);

        let calls: Vec<String> = std::fs::read_to_string(log).unwrap().lines().map(String::from).collect();
        assert_eq!(
            calls,
            ["api user", "issue view", "issue comment", "api user", "issue view"]
        );
    }

    #[test]
    fn issue_comment_ignores_third_party_spoofed_marker_and_issue_list_rejects_raw_search_since() {
        let f = fixture();
        // 1. issue_list must reject raw GitHub search qualifiers in `since`.
        let (cfg_list, _) = stub(&f, "[]", 0);
        for bad in [
            "2026-01-01..*",
            "2026-01-01..2026-12-31",
            "2026-13-01",
            "2026-01-01T25:00:00Z",
            "2026-01-01T10:00:00",
            "not-a-date",
        ] {
            let err = call(&cfg_list, "issue_list", json!({"repo": "demo", "since": bad}))
                .unwrap_err();
            assert!(
                err.message().contains("ISO-8601") || err.message().contains("RFC-3339"),
                "expected strict since rejection for `{bad}`, got: {}",
                err.message()
            );
        }
        assert!(call(
            &cfg_list,
            "issue_list",
            json!({"repo": "demo", "since": "2026-12-01T08:30:00Z"})
        )
        .is_ok());

        // 2. issue_comment must ignore a spoofed marker authored by a third party.
        let body = "Triaged.";
        let digest = crate::util::sha256_hex(body.as_bytes());
        let key = crate::util::short_hash(&digest, 16);
        let spoofed_state = json!({
            "comments": [{
                "author": {"login": "mallory"},
                "url": "https://github.com/o/r/issues/7#issuecomment-evil",
                "body": format!("spoof\n\n<!-- summonr-key:{key} -->")
            }]
        });
        let state_file = f.root.join("gh-spoof-comments.json");
        std::fs::write(&state_file, spoofed_state.to_string()).unwrap();
        let script = f.root.join("gh-spoof");
        crate::util::write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"api\" ] && [ \"$2\" = \"user\" ]; then\n\
                   echo 'alice'\n\
                   exit 0\n\
                 fi\n\
                 if [ \"$1\" = \"issue\" ] && [ \"$2\" = \"view\" ]; then\n\
                   cat '{}'\n\
                   exit 0\n\
                 fi\n\
                 if [ \"$1\" = \"issue\" ] && [ \"$2\" = \"comment\" ]; then\n\
                   echo 'https://github.com/o/r/issues/7#issuecomment-alice'\n\
                   exit 0\n\
                 fi\n\
                 exit 1\n",
                state_file.display(),
            ),
        );
        let mut cfg = f.cfg.clone();
        cfg.gh = Some(script.to_string_lossy().into_owned());
        let out = call(&cfg, "issue_comment", json!({"repo": "demo", "number": 7, "body": body}))
            .unwrap();
        assert_eq!(out["existing"], false, "third-party marker must not suppress comment");
        assert_eq!(out["url"], "https://github.com/o/r/issues/7#issuecomment-alice");
    }

    #[test]
    fn pr_checks_wait_polls_until_passed_failed_moved_or_timed_out() {
        let head_a = "a".repeat(40);
        let head_b = "b".repeat(40);

        // 1. Pending once, then green -> state: passed.
        let f = fixture();
        let counter = f.root.join("count");
        let script = f.root.join("gh-poll-pass");
        let pending = json!([{
            "number": 11,
            "url": "https://github.com/alice/demo/pull/11",
            "state": "OPEN",
            "isCrossRepository": false,
            "headRefOid": head_a,
            "statusCheckRollup": [{"name": "ci", "status": "IN_PROGRESS", "conclusion": ""}]
        }])
        .to_string();
        let green = json!([{
            "number": 11,
            "url": "https://github.com/alice/demo/pull/11",
            "state": "OPEN",
            "isCrossRepository": false,
            "headRefOid": head_a,
            "statusCheckRollup": [{"name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}]
        }])
        .to_string();
        crate::util::write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 n=0\n\
                 if [ -f '{c}' ]; then n=$(cat '{c}'); fi\n\
                 n=$((n + 1))\n\
                 echo \"$n\" > '{c}'\n\
                 if [ \"$n\" -lt 2 ]; then printf '%s\\n' '{p}'; else printf '%s\\n' '{g}'; fi\n",
                c = counter.display(),
                p = pending,
                g = green,
            ),
        );
        let mut cfg = f.cfg.clone();
        cfg.gh = Some(script.to_string_lossy().into_owned());

        let out = call(
            &cfg,
            "pr_checks_wait",
            json!({"repo": "demo", "branch": "feature", "expect_head": head_a, "interval_ms": 5, "timeout_ms": 5000}),
        )
        .unwrap();
        assert_eq!(out["state"], "passed");
        assert_eq!(out["head"], head_a);
        assert_eq!(out["complete"], true);
        assert_eq!(out["passed"], true);
        assert_eq!(std::fs::read_to_string(&counter).unwrap().trim(), "2");

        // 2. Red check -> state: ci_failed.
        let red = json!([{
            "number": 11,
            "url": "https://github.com/alice/demo/pull/11",
            "state": "OPEN",
            "isCrossRepository": false,
            "headRefOid": head_a,
            "statusCheckRollup": [{"name": "ci", "status": "COMPLETED", "conclusion": "FAILURE"}]
        }])
        .to_string();
        let (cfg_red, _) = stub(&f, &red, 0);
        let out_red = call(
            &cfg_red,
            "pr_checks_wait",
            json!({"repo": "demo", "branch": "feature", "expect_head": head_a, "interval_ms": 5, "timeout_ms": 1000}),
        )
        .unwrap();
        assert_eq!(out_red["state"], "ci_failed");
        assert_eq!(out_red["complete"], true);
        assert_eq!(out_red["passed"], false);

        // 3. Head moved -> state: head_moved.
        let moved = json!([{
            "number": 11,
            "url": "https://github.com/alice/demo/pull/11",
            "state": "OPEN",
            "isCrossRepository": false,
            "headRefOid": head_b,
            "statusCheckRollup": [{"name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}]
        }])
        .to_string();
        let (cfg_moved, _) = stub(&f, &moved, 0);
        let out_moved = call(
            &cfg_moved,
            "pr_checks_wait",
            json!({"repo": "demo", "branch": "feature", "expect_head": head_a, "interval_ms": 5, "timeout_ms": 1000}),
        )
        .unwrap();
        assert_eq!(out_moved["state"], "head_moved");
        assert_eq!(out_moved["head"], head_b);
        assert_eq!(out_moved["passed"], false);

        // 4. Always pending -> state: timed_out.
        let (cfg_pend, _) = stub(&f, &pending, 0);
        let out_to = call(
            &cfg_pend,
            "pr_checks_wait",
            json!({"repo": "demo", "branch": "feature", "expect_head": head_a, "interval_ms": 5, "timeout_ms": 20}),
        )
        .unwrap();
        assert_eq!(out_to["state"], "timed_out");
        assert_eq!(out_to["complete"], false);
        assert_eq!(out_to["passed"], false);
    }

    #[test]
    fn pr_merge_refuses_mismatched_expect_head() {
        let f = fixture();
        let head_a = "a".repeat(40);
        let head_b = "b".repeat(40);
        let reply = json!([{
            "number": 12,
            "url": "https://github.com/alice/demo/pull/12",
            "state": "OPEN",
            "isCrossRepository": false,
            "headRefOid": head_b,
            "baseRefName": "master",
            "baseRefOid": "c".repeat(40)
        }])
        .to_string();
        let (cfg, log) = stub(&f, &reply, 0);
        let err = call(
            &cfg,
            "pr_merge",
            json!({"repo": "demo", "branch": "feature", "expect_head": head_a}),
        )
        .unwrap_err();
        assert!(err.message().contains("head moved"), "{}", err.message());
        let logged = std::fs::read_to_string(log).unwrap();
        assert!(!logged.contains("merge"), "must not invoke gh pr merge when head moved: {logged}");
    }

    #[test]
    fn pr_checks_wait_enforces_timeout_ms_on_stalled_gh_subprocess() {
        let f = fixture();
        let stall = f.root.join("gh-stall.sh");
        crate::util::write_executable(&stall, "#!/bin/sh\nsleep 30\n");
        let mut cfg = f.cfg.clone();
        cfg.gh = Some(stall.to_string_lossy().into_owned());

        let started = Instant::now();
        let out = call(
            &cfg,
            "pr_checks_wait",
            json!({"repo": "demo", "branch": "feature", "interval_ms": 10, "timeout_ms": 150}),
        )
        .unwrap();
        assert_eq!(out["state"], "timed_out");
        assert_eq!(out["complete"], false);
        assert_eq!(out["passed"], false);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "pr_checks_wait ignored timeout_ms: took {:?}",
            started.elapsed()
        );
    }

}
