//! CI's release downloads survive GitHub's release storage being down (#71).
//!
//! Every release asset is served by one host, which has answered HTTP 504 for
//! longer than any retry spans. So a toolchain archive that passed its pinned
//! SHA-256 is kept in `actions/cache`, and used once it passes that checksum
//! again. chore comes from rust-fs-core's install-chore action, which keeps its
//! own verified copy and is tested there; what is held here is that nothing
//! goes around it. These checks run the download scripts with a stand-in `curl`
//! and release API, and read the workflows as text; they need bash and jq, but
//! no network and no Windows.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const DOWNLOAD: &str = "scripts/kept-download.sh";
const FETCH: &str = "scripts/fetch-llvm.sh";
const KEPT: &str = "tmp/kept-downloads";
const LLVM_ACTION: &str = "KyleMayes/install-llvm-action";

const CHORE_ACTION: &str = "antimatter-studios/rust-fs-core/.github/actions/install-chore@latest";

const URL: &str = "https://github.com/o/r/releases/download/v1/tool.zip";
const PUBLISHED: &str = "the published bytes\n";
const SHA256: &str = "0b61bacf1b9e06b3c5239fc37519c10ba314e426c59a3f441ebd875cecd44baf";

/// Defines `curl` and `gh` for the script under test, read through `BASH_ENV`.
/// `curl` answers 504, or writes `$SERVED` to the `-o` file. `gh api` puts
/// `releases.json` through the caller's own filter, and `gh` does nothing else.
const STAND_INS: &str = r#"gh() {
    if [ "$1" != api ] || [ "$3" != --jq ]; then
        echo "stand-in gh: $*" >&2
        return 2
    fi
    jq -r "$4" releases.json
}
curl() {
    local out=
    while [ $# -gt 0 ]; do
        if [ "$1" = -o ]; then out="$2"; shift; fi
        shift
    done
    if [ -z "${SERVED:-}" ]; then
        echo "curl: (22) The requested URL returned error: 504" >&2
        return 22
    fi
    printf '%s' "$SERVED" > "$out"
}
"#;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// An empty directory of this test's own. `KEPT_SANDBOX` keeps the run inside
/// `no_test_here_reaches_the_real_release_api` out of this one's directories.
fn sandbox(name: &str) -> PathBuf {
    let run = std::env::var("KEPT_SANDBOX").unwrap_or_default();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("kept-{run}{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the sandbox");
    fs::write(dir.join("stand-ins.sh"), STAND_INS).expect("write the stand-ins");
    dir
}

/// Runs a script in `dir`; `served` is what the host sends, `None` a 504.
fn run(dir: &Path, script: &str, args: &[&str], served: Option<&str>) -> Output {
    Command::new("bash")
        .arg(root().join(script))
        .args(args)
        .current_dir(dir)
        .env("BASH_ENV", dir.join("stand-ins.sh"))
        .env("SERVED", served.unwrap_or(""))
        .output()
        .expect("run bash")
}

fn download(dir: &Path, served: Option<&str>) -> Output {
    run(dir, DOWNLOAD, &[URL, SHA256, "kept"], served)
}

fn kept(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join("kept/tool.zip")).ok()
}

#[test]
fn a_verified_copy_is_used_when_the_host_answers_504() {
    let dir = sandbox("outage");
    let first = download(&dir, Some(PUBLISHED));
    assert!(first.status.success(), "a healthy download: {first:?}");
    assert_eq!(kept(&dir).as_deref(), Some(PUBLISHED));
    let outage = download(&dir, None);
    assert!(outage.status.success(), "the copy is kept: {outage:?}");
    assert_eq!(kept(&dir).as_deref(), Some(PUBLISHED));
}

#[test]
fn a_tampered_download_is_refused_and_not_kept() {
    let dir = sandbox("tampered-download");
    let out = download(&dir, Some("the tampered bytes!\n"));
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("does not match"),
        "it must fail on the checksum: {out:?}"
    );
    assert_eq!(kept(&dir), None);
}

#[test]
fn a_tampered_kept_copy_is_refused() {
    let dir = sandbox("tampered-copy");
    let tamper = || {
        fs::create_dir_all(dir.join("kept")).expect("create kept/");
        fs::write(dir.join("kept/tool.zip"), "the tampered bytes!\n").expect("tamper");
    };
    tamper();
    let outage = download(&dir, None);
    assert!(!outage.status.success(), "{outage:?}");
    assert!(
        String::from_utf8_lossy(&outage.stderr).contains("does not match"),
        "it must refuse the copy by its checksum: {outage:?}"
    );
    assert_eq!(kept(&dir), None, "a refused copy is not left to be used");
    tamper();
    let healthy = download(&dir, Some(PUBLISHED));
    assert!(healthy.status.success(), "{healthy:?}");
    assert_eq!(kept(&dir).as_deref(), Some(PUBLISHED));
}

#[test]
fn an_outage_with_no_copy_still_fails() {
    let dir = sandbox("no-copy");
    let out = download(&dir, None);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no copy is kept"),
        "{out:?}"
    );
}

/// One release holding both archives for `arch`, each published with `SHA256`.
fn publish_llvm(dir: &Path, arch: &str) {
    let assets = [
        format!("llvm-mingw-20990102-ucrt-{arch}.zip"),
        format!("clang+llvm-99.1.7-{arch}-pc-windows-msvc.tar.zst"),
    ]
    .map(|name| {
        format!(
            r#"{{"name":"{name}","digest":"sha256:{SHA256}","browser_download_url":"https://github.com/o/r/releases/download/v1/{name}"}}"#
        )
    })
    .join(",");
    let releases = format!(r#"[{{"draft":false,"prerelease":false,"assets":[{assets}]}}]"#);
    fs::write(dir.join("releases.json"), releases).expect("write the releases");
}

#[test]
fn both_llvm_archives_are_checked_on_both_architectures() {
    for arch in ["x86_64", "aarch64"] {
        let dir = sandbox(arch);
        publish_llvm(&dir, arch);
        let out = run(&dir, FETCH, &[arch], Some("not an archive"));
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success(), "{arch}: {out:?}");
        for archive in ["llvm-mingw-", "LLVM-"] {
            assert!(
                said.lines()
                    .any(|l| l.contains(archive) && l.contains("does not match")),
                "{arch}: {archive} was not refused by its checksum: {said}"
            );
        }
    }
}

/// Runs every other test in this file with a `gh` and a `curl` on `PATH` that
/// record the call and fail. A stand-in is a shell function, which bash finds
/// before `PATH`, so only a call that would leave the machine is recorded.
#[test]
fn no_test_here_reaches_the_real_release_api() {
    const THIS: &str = "no_test_here_reaches_the_real_release_api";
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kept-tripwire");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the tripwire directory");
    let tripwire = r#"for tool in gh curl; do
    printf '#!/bin/sh\necho "%s $*" >>"%s/reached"\nexit 1\n' "$tool" "$PWD" >"$tool"
    chmod +x "$tool"
done
PATH="$PWD:$PATH"
gh tripwire-check
[ -s reached ] || { echo "the tripwire records nothing" >&2; exit 1; }
rm reached
"$@""#;
    let out = Command::new("bash")
        .args(["-c", tripwire, "tripwire"])
        .arg(std::env::current_exe().expect("this test binary"))
        .args(["--skip", THIS])
        .env("KEPT_SANDBOX", "tripwire-")
        .current_dir(&dir)
        .output()
        .expect("run bash");
    let reached = fs::read_to_string(dir.join("reached")).unwrap_or_default();
    assert!(
        reached.is_empty(),
        "these calls went to the real release host or API:\n{reached}"
    );
    assert!(out.status.success(), "{out:?}");
}

/// The lines that give a token to the job in `ci` that runs the test tier:
/// its own, and those that every job inherits.
fn tokens_for_the_test_tier(ci: &str) -> Vec<String> {
    let (shared, jobs) = ci.split_once("\njobs:\n").expect("ci.yml has jobs");
    let mut job = Vec::new();
    let mut found = None;
    for line in jobs.lines().chain(["  end:"]) {
        if line.starts_with("  ") && !line.starts_with("   ") {
            if job
                .iter()
                .any(|l: &&str| l.contains("tier.sh --refuse-skips test "))
            {
                found = Some(std::mem::take(&mut job));
            }
            job.clear();
        }
        job.push(line);
    }
    shared
        .lines()
        .chain(found.expect("a job in ci.yml runs the test tier"))
        .filter(|l| {
            ["GH_TOKEN", "GITHUB_TOKEN", "github.token"]
                .iter()
                .any(|t| l.contains(t))
        })
        .map(|l| l.trim().to_string())
        .collect()
}

#[test]
fn the_test_tier_is_given_no_token() {
    let files = workflow_files();
    let (_, ci) = files
        .iter()
        .find(|(path, _)| path.ends_with("ci.yml"))
        .expect("ci.yml");
    assert_eq!(
        tokens_for_the_test_tier(ci),
        Vec::<String>::new(),
        "a test that needs a token needs the real release API"
    );
}

/// Every workflow and composite action, comments dropped, as (path, text).
fn workflow_files() -> Vec<(String, String)> {
    let mut files = Vec::new();
    let mut dirs = vec![root().join(".github")];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "yml" || e == "yaml") {
                let text = fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                let code: Vec<&str> = text
                    .lines()
                    .filter(|line| !line.trim_start().starts_with('#'))
                    .collect();
                files.push((path.display().to_string(), code.join("\n")));
            }
        }
    }
    files
}

/// What a workflow does to get a toolchain past the kept copies.
fn ways_around(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in text.lines() {
        // This repository's own release is what release.yml publishes.
        if line.contains("/releases/download/") && !line.contains("${{ github.repository }}") {
            found.push(line.trim().to_string());
        }
        // gh downloads with no checksum, no retry and no kept copy (#84).
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.windows(3).any(|w| w == ["gh", "release", "download"]) {
            found.push(line.trim().to_string());
        }
    }
    // The LLVM action downloads with no checksum and no fallback unless it is
    // told the files are already there.
    for step in text.split("- name:").filter(|s| s.contains(LLVM_ACTION)) {
        if !step.lines().any(|l| l.trim() == "cached: 'true'") {
            found.push(format!("{LLVM_ACTION} downloads LLVM itself"));
        }
    }
    found
}

#[test]
fn a_way_around_the_kept_copies_is_recognised() {
    let raw = "$url = \"https://github.com/mstorsjo/llvm-mingw/releases/download/1/a.zip\"";
    let own = "$base = \"https://github.com/${{ github.repository }}/releases/download/v1\"";
    let action = format!("- name: x\n  uses: {LLVM_ACTION}@v2\n  with:\n    version: '18.1'");
    let cached = format!("{action}\n    cached: 'true'");
    let gh = "gh release download $tag --repo $repo --pattern '*-x64-Setup.exe' --dir sibling";
    assert_eq!(ways_around(raw).len(), 1);
    assert_eq!(ways_around(gh).len(), 1);
    assert_eq!(ways_around(own).len(), 0);
    assert_eq!(ways_around(&action).len(), 1);
    assert_eq!(ways_around(&cached).len(), 0);
}

#[test]
fn no_workflow_goes_around_the_kept_copies() {
    let mut around = Vec::new();
    let mut fetches = 0;
    for (path, text) in workflow_files() {
        around.extend(ways_around(&text).iter().map(|w| format!("{path}: {w}")));
        for (at, _) in text.match_indices(FETCH) {
            if text[at + FETCH.len()..].starts_with("')") {
                continue; // the cache key's hashFiles, not a run
            }
            fetches += 1;
            let before = &text[..at];
            if !(before.contains("uses: actions/cache@")
                && before.contains(&format!("path: {KEPT}")))
            {
                around.push(format!("{path}: runs {FETCH} with no cache of {KEPT}"));
            }
        }
    }
    assert!(
        around.is_empty(),
        "these fail the job when the release host is down; get LLVM through \
         {FETCH}:\n{}",
        around.join("\n")
    );
    assert!(fetches > 0, "no workflow runs {FETCH}");
}

const MATRIX: &str = ".github/workflows/matrix.yml";
const SIBLING: &str = "erofs-win-driver";

/// matrix.yml's steps, comments dropped.
fn matrix_steps() -> Vec<String> {
    let (_, text) = workflow_files()
        .into_iter()
        .find(|(path, _)| path.ends_with("matrix.yml"))
        .expect("matrix.yml");
    text.split("\n      - ").map(str::to_string).collect()
}

/// Where among `steps` the sibling's installer is fetched, and the script and
/// arguments that fetch it, as the workflow writes them.
fn sibling_fetch(steps: &[String]) -> (usize, Vec<String>) {
    steps
        .iter()
        .enumerate()
        .find_map(|(at, step)| {
            let line = step
                .lines()
                .find(|l| l.contains("bash scripts/fetch-") && l.contains(SIBLING))?;
            let (_, command) = line.split_once("bash ")?;
            Some((at, command.split_whitespace().map(str::to_string).collect()))
        })
        .unwrap_or_else(|| {
            panic!("{MATRIX} does not fetch {SIBLING}'s installer through a scripts/fetch- script")
        })
}

/// The sibling's releases: prereleases, as every one it has published is.
fn publish_sibling(dir: &Path, versions: &[&str]) {
    let releases = versions
        .iter()
        .map(|v| {
            let assets = ["arm64-Setup.exe", "x64.msi", "x64-Setup.exe"]
                .map(|end| {
                    format!(
                        r#"{{"name":"{SIBLING}-{v}-{end}","digest":"sha256:{SHA256}","browser_download_url":"https://github.com/o/r/releases/download/v{v}/{SIBLING}-{v}-{end}"}}"#
                    )
                })
                .join(",");
            format!(r#"{{"draft":false,"prerelease":true,"assets":[{assets}]}}"#)
        })
        .collect::<Vec<_>>()
        .join(",");
    fs::write(dir.join("releases.json"), format!("[{releases}]")).expect("write the releases");
}

/// Runs the command matrix.yml runs, so the step's own download is tested.
#[test]
fn the_siblings_installer_survives_a_504_once_a_copy_is_kept() {
    let (_, command) = sibling_fetch(&matrix_steps());
    let args: Vec<&str> = command[1..].iter().map(String::as_str).collect();
    let dir = sandbox("sibling");
    let fetch = |served| run(&dir, &command[0], &args, served);
    let copy = dir
        .join(&args[0])
        .join(format!("{SIBLING}-0.9.0-x64-Setup.exe"));
    publish_sibling(&dir, &["0.9.0"]);

    let nothing_kept = fetch(None);
    assert!(!nothing_kept.status.success(), "{nothing_kept:?}");
    let tampered = fetch(Some("the tampered bytes!\n"));
    assert!(!tampered.status.success(), "{tampered:?}");
    assert!(!copy.exists(), "a refused installer is left to be run");

    let healthy = fetch(Some(PUBLISHED));
    assert!(healthy.status.success(), "a healthy download: {healthy:?}");
    let log = String::from_utf8_lossy(&healthy.stdout).into_owned();
    assert!(
        log.lines()
            .any(|l| l.contains("0.9.0") && l.contains(SHA256)),
        "the log does not name the version and its SHA-256: {log}"
    );

    // The host answers 504: for the version kept, then for a newer one.
    for versions in [&["0.9.0"][..], &["0.9.0", "0.10.0"]] {
        publish_sibling(&dir, versions);
        let outage = fetch(None);
        assert!(outage.status.success(), "{versions:?}: {outage:?}");
        assert_eq!(
            fs::read_to_string(&copy).ok().as_deref(),
            Some(PUBLISHED),
            "{versions:?}"
        );
    }

    fs::write(&copy, "tampered").expect("tamper with the kept copy");
    let refused = fetch(None);
    assert!(!refused.status.success(), "a tampered copy: {refused:?}");
}

/// A cache saved by a tag's run is read by that tag alone, and one saved on
/// main by every run. Only a release runs the installer, so the copy has to be
/// kept on main or no release would ever find one.
#[test]
fn the_siblings_installer_is_kept_where_a_release_finds_it() {
    let steps = matrix_steps();
    let (at, command) = sibling_fetch(&steps);
    let path = format!("path: {}", command[1]);
    let cache = steps[..at]
        .iter()
        .find(|s| s.contains("uses: actions/cache@") && s.lines().any(|l| l.trim() == path))
        .unwrap_or_else(|| panic!("{MATRIX}: no cache of {} before the fetch", command[1]));
    assert!(cache.contains(".outputs.key }}"), "{cache}");
    assert!(cache.contains("restore-keys:"), "{cache}");
    for step in [cache, &steps[at]] {
        let when = step
            .lines()
            .find_map(|l| l.trim().strip_prefix("if: "))
            .unwrap_or("true");
        assert!(
            when == "true"
                || when.contains("inputs.installer != ''")
                    && when.contains("|| github.ref == 'refs/heads/main'"),
            "{MATRIX}: this runs only when `{when}`, so no release finds a copy"
        );
    }
}

/// What a workflow does to get chore some other way, comments ignored.
fn ways_around_the_installer(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut installed = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') {
            continue;
        }
        let command = line.trim_start_matches("- ").trim_start_matches("run: ");
        if line.contains("install-chore") {
            installed = true;
            if !line.ends_with(&format!("uses: {CHORE_ACTION}")) {
                found.push(format!("not {CHORE_ACTION}: {line}"));
            }
        } else if line.contains("antimatter-studios/chore") {
            found.push(format!("downloads chore itself: {line}"));
        } else if command.starts_with("chore ") && !installed {
            found.push(format!("runs chore before installing it: {line}"));
        }
    }
    found
}

#[test]
fn each_way_around_the_action_is_recognised() {
    let good = format!("# antimatter-studios/chore\n- uses: {CHORE_ACTION}\n- run: chore siblings");
    assert_eq!(ways_around_the_installer(&good), Vec::<String>::new());
    for bad in [
        "curl --retry 5 https://github.com/antimatter-studios/chore/releases/download/v1/a",
        "gh release download -R antimatter-studios/chore",
        "- uses: ./.github/actions/install-chore",
        "- uses: antimatter-studios/rust-fs-core/.github/actions/install-chore@v0.7.1",
        "- run: chore siblings",
    ] {
        assert_eq!(ways_around_the_installer(bad).len(), 1, "{bad}");
    }
}

#[test]
fn every_job_gets_chore_from_the_family_installer() {
    let files = workflow_files();
    let around: Vec<String> = files
        .iter()
        .flat_map(|(path, text)| {
            ways_around_the_installer(text)
                .into_iter()
                .map(move |w| format!("{path}: {w}"))
        })
        .collect();
    assert!(
        around.is_empty(),
        "use {CHORE_ACTION}:\n{}",
        around.join("\n")
    );
    assert!(
        files.iter().any(|(_, text)| text.contains(CHORE_ACTION)),
        "no workflow installs chore; the guard is looking in the wrong place"
    );
}
