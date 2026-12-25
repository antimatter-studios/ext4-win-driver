//! One `run-pipeline` job decides whether a run does the pipeline's work.
//!
//! The owner's decision of 2026-12-17 (go-networkfs#172, rust-fs-core#640)
//! and the ruling on #82: every pipeline that runs reports `ci-ok`, while a
//! draft pull request without the `run-pipeline:true` label runs no pipeline
//! work. It still reports `ci-ok` as failed, naming the label, because a
//! skipped required check reads to GitHub as passing.
//!
//! The workflow is read as text and its `decide` and `ci-ok` scripts are run
//! under bash, so these checks need no network and no GitHub runner. They do
//! need bash and jq, as the workflow itself does.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const PR_TYPES: &[&str] = &[
    "opened",
    "synchronize",
    "reopened",
    "ready_for_review",
    "converted_to_draft",
    "labeled",
    "unlabeled",
];

fn ci() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/ci.yml");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// A job's text: its key at two spaces up to the next job key.
fn job<'a>(workflow: &'a str, name: &str) -> &'a str {
    let marker = format!("\n  {name}:\n");
    let start = workflow
        .find(&marker)
        .unwrap_or_else(|| panic!("ci.yml has no {name} job"))
        + 1;
    let body = &workflow[start..];
    let mut offset = 0;
    for (i, line) in body.split_inclusive('\n').enumerate() {
        if i > 0 && is_job_key(line) {
            return &body[..offset];
        }
        offset += line.len();
    }
    body
}

fn is_job_key(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.len() < 4 || &bytes[..2] != b"  " || bytes[2] == b' ' {
        return false;
    }
    let trimmed = line.trim_end();
    trimmed.ends_with(':')
        && bytes[2].is_ascii_alphanumeric()
        && !line.starts_with("    ")
}

/// The script of the first `run: |` block in `text`, dedented.
fn run_script(text: &str, context: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim() == "run: |")
        .unwrap_or_else(|| panic!("{context} has no run: | block"));
    let run_indent = lines[start].len() - lines[start].trim_start().len();
    let content: Vec<&str> = lines[start + 1..]
        .iter()
        .take_while(|l| {
            l.trim().is_empty() || l.len() - l.trim_start().len() > run_indent
        })
        .copied()
        .collect();
    let script_indent = content
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(run_indent + 2);
    let mut out = String::new();
    for line in content {
        if line.trim().is_empty() {
            out.push('\n');
        } else {
            out.push_str(&line[script_indent..]);
            out.push('\n');
        }
    }
    out
}

fn scratch(label: &str) -> PathBuf {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "run-pipeline-gate-{}-{label}-{}",
        std::process::id(),
        CALLS.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn pull_requests_re_decide_on_every_draft_transition() {
    let text = ci();
    let start = text
        .find("\n  pull_request:")
        .expect("ci.yml has no pull_request trigger")
        + 1;
    let rest = &text[start..];
    let block: String = rest
        .lines()
        .skip(1)
        .take_while(|l| l.starts_with("    "))
        .collect::<Vec<_>>()
        .join("\n");
    let types_line = block
        .lines()
        .find(|l| l.trim_start().starts_with("types:"))
        .unwrap_or_else(|| panic!("ci.yml's pull_request trigger lists no types:\n{block}"));
    for ty in PR_TYPES {
        assert!(
            types_line.contains(ty),
            "ci.yml's pull_request types omit {ty}: {types_line}"
        );
    }
}

#[test]
fn one_run_pipeline_job_decides_once() {
    let text = ci();
    let rp = job(&text, "run-pipeline");
    assert!(
        !rp.lines().any(|l| l.trim_start().starts_with("needs:")),
        "run-pipeline must start on its own, with no needs:\n{rp}"
    );
    assert!(
        !rp.lines().any(|l| l.trim_start().starts_with("if:")),
        "run-pipeline must decide on every event, with no if:\n{rp}"
    );
    assert!(
        rp.contains("run: ${{ steps.decide.outputs.run }}"),
        "run-pipeline must expose decide's run output:\n{rp}"
    );
    let decide_at = rp.find("- id: decide").expect("run-pipeline has no decide step");
    let script = run_script(&rp[decide_at..], "run-pipeline decide step");
    assert!(script.contains("GITHUB_OUTPUT") || rp[decide_at..].contains("GITHUB_OUTPUT"));

    for (event, draft, labelled, want) in [
        ("pull_request", "true", "false", "false"),
        ("pull_request", "true", "true", "true"),
        ("pull_request", "false", "false", "true"),
        ("push", "", "false", "true"),
        ("merge_group", "", "false", "true"),
        ("workflow_dispatch", "", "false", "true"),
    ] {
        let dir = scratch("decide");
        let output = dir.join("output");
        let summary = dir.join("summary");
        fs::write(&output, "").unwrap();
        fs::write(&summary, "").unwrap();
        let status = Command::new("bash")
            .args(["-e", "-c", &script])
            .env("EVENT", event)
            .env("DRAFT", draft)
            .env("LABELLED", labelled)
            .env("GITHUB_OUTPUT", &output)
            .env("GITHUB_STEP_SUMMARY", &summary)
            .status()
            .expect("run decide under bash");
        let written = fs::read_to_string(&output).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(status.success(), "decide failed for {event}/{draft}/{labelled}");
        assert!(
            written.trim() == format!("run={want}"),
            "decide({event}, draft={draft}, labelled={labelled}) wrote {written:?}, want run={want}"
        );
    }
}

#[test]
fn every_pipeline_job_waits_for_run_pipeline() {
    let text = ci();
    for name in ["changes", "matrix-schema", "portable", "windows", "matrix"] {
        let body = job(&text, name);
        assert!(
            body.lines()
                .any(|l| l.trim_start().starts_with("needs:") && l.contains("run-pipeline")),
            "job {name} is not gated on run-pipeline's answer:\n{body}"
        );
        assert!(
            body.contains("needs.run-pipeline.outputs.run == 'true'"),
            "job {name} does not require run-pipeline's run answer to be true:\n{body}"
        );
    }
    let ci_ok = job(&text, "ci-ok");
    assert!(
        ci_ok
            .lines()
            .any(|l| l.trim_start().starts_with("needs:") && l.contains("run-pipeline")),
        "ci-ok must read run-pipeline's answer:\n{ci_ok}"
    );
    assert!(
        ci_ok.contains("if: always()"),
        "ci-ok must always report, never be skipped by a condition:\n{ci_ok}"
    );
    assert!(
        !ci_ok.contains("pull_request.draft"),
        "ci-ok must not be own-guarded against drafts; it reports the verdict:\n{ci_ok}"
    );
}

#[test]
fn ci_ok_fails_when_the_pipeline_did_not_run_and_when_a_leg_did_not_succeed() {
    let text = ci();
    let ci_ok = job(&text, "ci-ok");
    assert!(
        ci_ok.contains("RUN: ${{ needs.run-pipeline.outputs.run }}"),
        "ci-ok's step does not read run-pipeline's output:\n{ci_ok}"
    );
    let script = run_script(ci_ok, "ci-ok");

    let run = |needs: &str, code: &str, pipeline_run: &str| -> (bool, String) {
        let dir = scratch("ci-ok");
        let out = Command::new("bash")
            .args(["-e", "-c", &script])
            .env("NEEDS", needs)
            .env("CODE", code)
            .env("RUN", pipeline_run)
            .output()
            .expect("run ci-ok under bash");
        let _ = fs::remove_dir_all(&dir);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    };

    // A draft without the label: run-pipeline answered false, every other
    // job is skipped. ci-ok must fail and name the label, never pass.
    let (ok, said) = run(
        r#"{"run-pipeline":{"result":"success","outputs":{"run":"false"}},"changes":{"result":"skipped"},"matrix-schema":{"result":"skipped"},"portable":{"result":"skipped"},"windows":{"result":"skipped"},"matrix":{"result":"skipped"}}"#,
        "",
        "false",
    );
    assert!(!ok, "ci-ok passed on a draft run that did no work:\n{said}");
    assert!(
        said.contains("run-pipeline:true"),
        "ci-ok did not name the run-pipeline:true label:\n{said}"
    );

    // Every leg succeeded.
    let all_ok = r#"{"run-pipeline":{"result":"success","outputs":{"run":"true"}},"changes":{"result":"success"},"matrix-schema":{"result":"success"},"portable":{"result":"success"},"windows":{"result":"success"},"matrix":{"result":"success"}}"#;
    let (ok, said) = run(all_ok, "true", "true");
    assert!(ok, "ci-ok failed with every leg green:\n{said}");

    // A failed, cancelled or skipped leg on a code change fails ci-ok.
    for result in ["failure", "cancelled", "skipped"] {
        let needs = all_ok.replace(
            r#""portable":{"result":"success"}"#,
            &format!(r#""portable":{{"result":"{result}"}}"#),
        );
        let (ok, said) = run(&needs, "true", "true");
        assert!(
            !ok,
            "ci-ok passed with portable {result} on a code change:\n{said}"
        );
        assert!(
            said.contains("portable"),
            "ci-ok did not name the leg that was {result}:\n{said}"
        );
    }

    // Documentation alone: the code-only legs may be skipped, and only then.
    let docs = r#"{"run-pipeline":{"result":"success","outputs":{"run":"true"}},"changes":{"result":"success"},"matrix-schema":{"result":"success"},"portable":{"result":"success"},"windows":{"result":"skipped"},"matrix":{"result":"skipped"}}"#;
    let (ok, said) = run(docs, "false", "true");
    assert!(ok, "ci-ok failed on a documentation-only run:\n{said}");
}
