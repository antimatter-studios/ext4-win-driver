//! A release is tested as a user installs it, and only then published
//! (#39).
//!
//! The matrix used to run only against a development build of `ext4.exe`,
//! and the release only checked that `Setup.exe /quiet` exits. So a tag
//! could attach an installer whose installed driver had never mounted an
//! image. These checks read the workflows as text; they need no Windows.
//!
//! - The matrix is one reusable workflow, `matrix.yml`. CI calls it with
//!   a development build; given an installer, it installs it silently and
//!   runs the matrix against the `ext4.exe` the installer put in Program
//!   Files.
//! - The release calls it with the installer it just built, and attaches
//!   to the GitHub release only from a job that needs that run.
//! - Winget submission is deliberately local, after the owner decides (#93):
//!   the release has no winget job and never syncs or submits automatically;
//!   the local script and its docs are the trigger.

use std::fs;
use std::path::PathBuf;

fn read(rel: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// The text of the job `name` in a workflow: from its key to the next
/// job key at the same indent.
fn job<'a>(workflow: &'a str, name: &str) -> Option<&'a str> {
    let start = workflow.find(&format!("\n  {name}:\n"))? + 1;
    let rest = &workflow[start + 1..];
    let end = rest
        .match_indices("\n  ")
        .find(|(i, _)| {
            let line = &rest[i + 1..];
            let first = line.chars().nth(2);
            first.is_some_and(|c| c.is_ascii_alphanumeric())
                && line[2..]
                    .split('\n')
                    .next()
                    .is_some_and(|l| l.trim_end().ends_with(':'))
        })
        .map(|(i, _)| i)
        .unwrap_or(rest.len());
    Some(&workflow[start..start + 1 + end])
}

#[test]
fn the_matrix_is_one_reusable_workflow_that_can_test_an_installed_driver() {
    let matrix = read(".github/workflows/matrix.yml");
    assert!(
        matrix.contains("workflow_call:"),
        "matrix.yml is not a reusable workflow"
    );
    assert!(
        matrix.contains("installer:"),
        "matrix.yml takes no installer input"
    );
    assert!(
        matrix.contains("verify-silent.ps1"),
        "matrix.yml does not install the installer silently (installer/verify-silent.ps1)"
    );
    assert!(
        matrix.contains(r"ext4-win-driver\ext4.exe"),
        "matrix.yml does not run the ext4.exe the installer put in Program Files"
    );
}

#[test]
fn ci_runs_the_matrix_through_the_reusable_workflow() {
    let ci = read(".github/workflows/ci.yml");
    assert!(
        ci.contains("uses: ./.github/workflows/matrix.yml"),
        "ci.yml does not run the matrix through matrix.yml"
    );
}

#[test]
fn the_release_attaches_only_what_the_installed_matrix_passed() {
    let release = read(".github/workflows/release.yml");
    let build = job(&release, "build").expect("release.yml has a build job");
    assert!(
        !build.contains("gh release upload"),
        "the build job still attaches its installers before anything has tested them installed"
    );
    let installed =
        job(&release, "installed-matrix").expect("release.yml has no installed-matrix job");
    assert!(
        installed.contains("uses: ./.github/workflows/matrix.yml")
            && installed.contains("installer:"),
        "installed-matrix does not run matrix.yml with the built installer"
    );
    let attach = job(&release, "attach").expect("release.yml has no attach job");
    assert!(
        attach.contains("gh release upload"),
        "the attach job attaches nothing"
    );
    assert!(
        attach.contains("installed-matrix"),
        "the attach job does not wait for installed-matrix"
    );
}

/// The non-comment lines of a file, so a guard about what a workflow runs
/// does not trip over a comment explaining what it deliberately does not run.
fn code_lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .collect()
}

#[test]
fn the_release_does_not_submit_to_winget_automatically() {
    let release = read(".github/workflows/release.yml");
    assert!(
        job(&release, "winget").is_none(),
        "release.yml still has a winget job that submits automatically"
    );
    assert!(
        !code_lines(&release)
            .iter()
            .any(|l| l.contains("WINGET_TOKEN")),
        "release.yml still passes WINGET_TOKEN to an automatic winget step"
    );
    assert!(
        !code_lines(&release)
            .iter()
            .any(|l| l.contains("submit-winget.sh")),
        "release.yml still runs scripts/submit-winget.sh automatically"
    );
    assert!(
        !code_lines(&release).iter().any(|l| l.contains("gh repo sync")),
        "release.yml still syncs the winget-pkgs fork in the pipeline"
    );
    assert!(
        release.contains("scripts/submit-winget.sh"),
        "release.yml does not say how to submit locally after the owner decides"
    );

    let script = read("scripts/submit-winget.sh");
    assert!(
        script.contains("submit-winget.sh TAG"),
        "the local winget submission script is missing"
    );
    let docs = read("winget/README.md");
    assert!(
        docs.contains("scripts/submit-winget.sh"),
        "winget/README.md does not document the local submission command"
    );
}
