//! The documentation names the checks that `main` really requires (#75).
//!
//! `.github-guard` declares what must pass before `main` takes a merge, and
//! branch protection is set from it. AGENTS.md and the comment on `ci.yml`'s
//! `ci-ok` job called `ci-ok` the one required check while `.github-guard`
//! required three others, so a reader trusted a gate that was not there. The
//! list in AGENTS.md is held to `.github-guard`, and the comment has to say
//! of `ci-ok` what `.github-guard` says of it. Which checks are required is
//! decided there; this only keeps the prose telling the truth about it.
//!
//! The files are read as text, so this runs on any host.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// The `required` values of `.github-guard`'s `[checks]` section.
fn declared() -> BTreeSet<String> {
    let checks: BTreeSet<String> = read(".github-guard")
        .lines()
        .map(str::trim)
        .skip_while(|l| *l != "[checks]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .filter(|(key, _)| key.trim() == "required")
        .map(|(_, value)| value.trim().trim_matches('"').to_string())
        .collect();
    assert!(
        !checks.is_empty(),
        ".github-guard declares no required check"
    );
    checks
}

#[test]
fn the_agent_guide_lists_the_checks_github_guard_requires() {
    let guide = read("AGENTS.md");
    let (_, section) = guide
        .split_once("\n## This repository\n")
        .expect("AGENTS.md has no \"This repository\" section");
    // The list is the "- `name`" lines under the line that introduces it.
    let documented: BTreeSet<String> = section
        .lines()
        .skip_while(|l| !l.ends_with("required checks:"))
        .skip(1)
        .skip_while(|l| l.is_empty())
        .map_while(|l| l.strip_prefix("- `")?.strip_suffix('`'))
        .map(str::to_string)
        .collect();
    assert_eq!(
        documented,
        declared(),
        "the list under \"required checks:\" in AGENTS.md's \"This repository\" (left) \
         is not what .github-guard requires (right)"
    );
}

#[test]
fn ci_ok_is_a_required_check_on_main() {
    assert!(
        declared().contains("ci-ok"),
        ".github-guard does not require ci-ok; the owner's ruling on #82 requires \
         every pipeline that runs to gate through ci-ok"
    );
}

#[test]
fn the_ci_ok_comment_says_whether_ci_ok_is_required() {
    let ci = read(".github/workflows/ci.yml");
    let (before, _) = ci
        .split_once("\n  ci-ok:\n")
        .expect("ci.yml has no ci-ok job");
    let mut comment: Vec<&str> = before
        .lines()
        .rev()
        .map_while(|l| l.trim().strip_prefix('#'))
        .map(str::trim)
        .collect();
    comment.reverse();
    let comment = comment.join(" ").to_lowercase();
    assert!(
        comment.contains("required check"),
        "the comment on ci-ok does not say whether it is a required check:\n{comment}"
    );
    assert_eq!(
        !comment.contains("not a required check"),
        declared().contains("ci-ok"),
        "the comment on ci-ok (left: it calls ci-ok required) disagrees with \
         .github-guard (right: it requires ci-ok):\n{comment}"
    );
}
