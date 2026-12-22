//! The Windows toolchain and the bundled WinFsp are the newest releases (#71).
//!
//! LLVM-MinGW, LLVM and the WinFsp MSI are resolved when a job runs, checked
//! against what their publisher says about them, and named in the log. A
//! version written into this repository goes stale without anybody noticing,
//! and one that cannot be checked must stop the job. These checks run the
//! fetch scripts with a stand-in release API and host, and read the workflows
//! as text; they need bash and jq, but no network and no Windows.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FETCH_LLVM: &str = "scripts/fetch-llvm.sh";
const FETCH_WINFSP: &str = "scripts/fetch-winfsp-msi.sh";
const NEWEST: &str = "scripts/newest-release.sh";
const KEY: &str = "scripts/newest-key.sh";
const BUILD: &str = "installer/build.ps1";
const LLVM_KEPT: &str = "tmp/kept-downloads";
const WINFSP_KEPT: &str = "installer/redist";
/// Everything that sets the toolchain up or bundles WinFsp.
const WORKFLOWS: [&str; 4] = [
    ".github/actions/windows-toolchain/action.yml",
    ".github/workflows/build-installers.yml",
    ".github/workflows/ci.yml",
    ".github/workflows/matrix.yml",
];

/// What the stand-in release host sends for every file.
const PUBLISHED: &str = "the published bytes\n";
const SHA256: &str = "0b61bacf1b9e06b3c5239fc37519c10ba314e426c59a3f441ebd875cecd44baf";

/// Stand-ins, read through `BASH_ENV`. `gh api` answers from
/// `$API/<owner>-<repo>.json` through the caller's own filter, or fails when
/// `$API` is empty; `gh attestation verify` does as `$ATTESTED` says; `curl`
/// sends `$SERVED`, or a 504 when it is empty.
const STAND_INS: &str = r#"gh() {
    local filter=. repo= arg
    if [ "$1" = attestation ]; then
        echo "attestation asked for: $*"
        [ "${ATTESTED:-yes}" = yes ]
        return
    fi
    [ "$1" = api ] || { echo "stand-in gh: $*" >&2; return 2; }
    [ -n "${API:-}" ] || { echo "gh: HTTP 503" >&2; return 1; }
    shift
    while [ $# -gt 0 ]; do
        case "$1" in
            --jq|-q) filter="$2"; shift ;;
            repos/*|/repos/*) arg="${1#/}"; repo="$(printf '%s' "$arg" | cut -d / -f 2,3 | tr / -)" ;;
        esac
        shift
    done
    jq -r "$filter" "$API/$repo.json"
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
cygpath() { printf '%s\n' "$2"; }
7z() {
    local arg
    for arg in "$@"; do
        case "$arg" in -o*) mkdir -p "${arg#-o}/bin" && : > "${arg#-o}/bin/libclang.dll" ;; esac
    done
}
"#;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

/// A release as the API lists it; `digest` as it publishes it, or null.
fn release(repo: &str, tag: &str, pre: bool, files: &[&str], digest: Option<&str>) -> String {
    let digest = digest.map_or("null".to_string(), |d| format!("\"sha256:{d}\""));
    let assets: Vec<String> = files
        .iter()
        .map(|name| {
            format!(
                r#"{{"name":"{name}","digest":{digest},"browser_download_url":"https://github.com/{repo}/releases/download/{tag}/{name}"}}"#
            )
        })
        .collect();
    format!(
        r#"{{"tag_name":"{tag}","draft":false,"prerelease":{pre},"assets":[{}]}}"#,
        assets.join(",")
    )
}

/// The three projects' releases, listed oldest first so that taking the first
/// is wrong, with `llvm` the digest of LLVM's newest files.
///
/// LLVM 99.1.8 has no x86_64 archive, as 23.1.8 had none a week after it was
/// published: the newest a job can use is the newest that has its file.
fn publish(api: &Path, llvm: Option<&str>) {
    fs::create_dir_all(api).expect("create the API directory");
    let ok = Some(SHA256);
    let mingw = |tag: &str, pre| {
        let x64 = format!("llvm-mingw-{tag}-ucrt-x86_64.zip");
        let arm = format!("llvm-mingw-{tag}-ucrt-aarch64.zip");
        release("mstorsjo/llvm-mingw", tag, pre, &[&x64, &arm], ok)
    };
    let clang = |version: &str, pre, arches: &[&str], digest| {
        let mut files = Vec::new();
        for arch in arches {
            for end in ["tar.zst", "tar.zst.jsonl", "tar.xz", "tar.xz.jsonl"] {
                files.push(format!("clang+llvm-{version}-{arch}-pc-windows-msvc.{end}"));
            }
            let short = if *arch == "x86_64" { "win64" } else { "woa64" };
            files.push(format!("LLVM-{version}-{short}.msi"));
            files.push(format!("LLVM-{version}-{short}.exe"));
        }
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        let tag = format!("llvmorg-{version}");
        release("llvm/llvm-project", &tag, pre, &files, digest)
    };
    let winfsp = |tag: &str, version: &str, pre| {
        let msi = format!("winfsp-{version}.msi");
        let tests = format!("winfsp-tests-{version}.zip");
        release("winfsp/winfsp", tag, pre, &[&tests, &msi], ok)
    };
    let both = ["x86_64", "aarch64"];
    for (name, releases) in [
        (
            "mstorsjo-llvm-mingw",
            vec![
                mingw("20260421", false),
                mingw("20991231", true),
                mingw("20990102", false),
            ],
        ),
        (
            "llvm-llvm-project",
            vec![
                clang("18.1.8", false, &both, ok),
                clang("99.1.7", false, &both, llvm),
                clang("99.1.8", false, &["aarch64"], llvm),
                clang("99.1.10-rc1", true, &both, ok),
                clang("98.1.9", false, &both, ok),
            ],
        ),
        (
            "winfsp-winfsp",
            vec![
                winfsp("v2.1", "2.1.25156", false),
                winfsp("v99.10", "99.10.1", false),
                winfsp("v99.9", "99.9.1", false),
                winfsp("v99.11B1", "99.11.1", true),
            ],
        ),
    ] {
        let text = format!("[{}]", releases.join(","));
        fs::write(api.join(format!("{name}.json")), text).expect("write a listing");
    }
}

struct Host<'a> {
    api: bool,
    served: Option<&'a str>,
    attested: bool,
}

const UP: Host = Host {
    api: true,
    served: Some(PUBLISHED),
    attested: true,
};

fn sandbox(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("newest-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the sandbox");
    fs::write(dir.join("env.sh"), STAND_INS).expect("write the stand-ins");
    publish(&dir.join("api"), Some(SHA256));
    dir
}

fn run(dir: &Path, script: &str, args: &[&str], host: &Host) -> Output {
    let _ = fs::remove_file(dir.join("output"));
    let _ = fs::remove_dir_all(dir.join("runner"));
    let api = if host.api {
        dir.join("api")
    } else {
        PathBuf::new()
    };
    Command::new("bash")
        .arg(root().join(script))
        .args(args)
        .current_dir(dir)
        .env("BASH_ENV", dir.join("env.sh"))
        .env("API", api)
        .env("SERVED", host.served.unwrap_or(""))
        .env("ATTESTED", if host.attested { "yes" } else { "no" })
        .env("RUNNER_TEMP", dir.join("runner"))
        .env("GITHUB_PATH", dir.join("path"))
        .env("GITHUB_ENV", dir.join("env"))
        .env("GITHUB_OUTPUT", dir.join("output"))
        .env("GITHUB_STEP_SUMMARY", dir.join("summary"))
        .env("GITHUB_RUN_ID", "4242")
        .output()
        .expect("run bash")
}

/// Everything a script printed.
fn said(out: &Output) -> String {
    let text = [out.stdout.as_slice(), out.stderr.as_slice()].concat();
    String::from_utf8_lossy(&text).into_owned()
}

/// Each fetch: its script and arguments, where it keeps files, and the
/// versions the stand-in API makes newest.
struct Fetch {
    script: &'static str,
    args: &'static [&'static str],
    kept: &'static str,
    newest: &'static [(&'static str, &'static str)],
}

const FETCHES: [Fetch; 3] = [
    Fetch {
        script: FETCH_LLVM,
        args: &["x86_64"],
        kept: LLVM_KEPT,
        newest: &[
            ("20990102", "llvm-mingw-20990102-ucrt-x86_64.zip"),
            ("99.1.7", "99.1.7-x86_64-pc-windows-msvc"),
        ],
    },
    Fetch {
        script: FETCH_LLVM,
        args: &["aarch64"],
        kept: LLVM_KEPT,
        newest: &[
            ("20990102", "llvm-mingw-20990102-ucrt-aarch64.zip"),
            ("99.1.8", "99.1.8-aarch64-pc-windows-msvc"),
        ],
    },
    Fetch {
        script: FETCH_WINFSP,
        args: &[],
        kept: WINFSP_KEPT,
        newest: &[("99.10.1", "winfsp-99.10.1.msi")],
    },
];

/// The kept files whose content is the published one.
fn kept(dir: &Path, fetch: &Fetch) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir.join(fetch.kept)) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| fs::read_to_string(path).is_ok_and(|text| text == PUBLISHED))
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn label(fetch: &Fetch) -> String {
    let name = fetch.script.rsplit('/').next().expect("a file name");
    format!("{name}{}", fetch.args.concat())
}

#[test]
fn each_tool_is_the_newest_release_that_has_its_file_and_is_recorded() {
    for fetch in &FETCHES {
        let name = label(fetch);
        let dir = sandbox(&format!("newest-{name}"));
        let out = run(&dir, fetch.script, fetch.args, &UP);
        assert!(out.status.success(), "{name}: {}", said(&out));
        let files = kept(&dir, fetch);
        for (version, file) in fetch.newest {
            assert!(
                files.iter().any(|f| f.contains(file)),
                "{name}: {file} is not fetched, but {files:?}"
            );
            assert!(
                said(&out)
                    .lines()
                    .any(|l| l.contains(version) && l.contains(SHA256)),
                "{name}: the log does not record {version} with its SHA-256: {}",
                said(&out)
            );
            let summary = fs::read_to_string(dir.join("summary")).unwrap_or_default();
            assert!(
                summary.contains(version),
                "{name}: the run's summary does not record {version}: {summary}"
            );
        }
        assert_eq!(files.len(), fetch.newest.len(), "{name}: {files:?}");
    }
}

#[test]
fn a_newest_file_with_no_digest_stops_the_job() {
    let dir = sandbox("no-digest");
    publish(&dir.join("api"), None);
    let out = run(&dir, FETCH_LLVM, &["x86_64"], &UP);
    assert!(!out.status.success(), "{}", said(&out));
    assert!(said(&out).contains("no SHA-256"), "{}", said(&out));
}

#[test]
fn a_download_that_fails_its_digest_stops_the_job_whatever_is_kept() {
    for fetch in &FETCHES {
        let name = label(fetch);
        let dir = sandbox(&format!("tampered-{name}"));
        let tampered = Host {
            served: Some("the tampered bytes!\n"),
            ..UP
        };
        let out = run(&dir, fetch.script, fetch.args, &tampered);
        assert!(!out.status.success(), "{name}: {}", said(&out));
        assert!(
            said(&out).contains("does not match its checksum"),
            "{name}: {}",
            said(&out)
        );
        assert_eq!(kept(&dir, fetch), Vec::<String>::new(), "{name}");
    }
}

/// LLVM signs a build attestation for each package and asks for it to be
/// checked. LLVM-MinGW and WinFsp publish none.
#[test]
fn an_llvm_that_fails_its_attestation_is_refused_and_not_kept() {
    let fetch = &FETCHES[0];
    let dir = sandbox("attestation");
    let refused = Host {
        attested: false,
        ..UP
    };
    let out = run(&dir, fetch.script, fetch.args, &refused);
    assert!(!out.status.success(), "{}", said(&out));
    assert!(said(&out).contains("attestation"), "{}", said(&out));
    let files = kept(&dir, fetch);
    assert!(
        !files.iter().any(|f| f.contains("99.1.7")),
        "a refused LLVM is left to be used: {files:?}"
    );
}

#[test]
fn an_outage_uses_the_verified_copy_and_says_so() {
    for fetch in &FETCHES {
        let name = label(fetch);
        let dir = sandbox(&format!("outage-{name}"));
        let healthy = run(&dir, fetch.script, fetch.args, &UP);
        assert!(healthy.status.success(), "{name}: {}", said(&healthy));

        // The host is down, then the API is down with it.
        let host_down = Host { served: None, ..UP };
        let out = run(&dir, fetch.script, fetch.args, &host_down);
        assert!(out.status.success(), "{name}, host down: {}", said(&out));
        let both_down = Host {
            api: false,
            served: None,
            attested: false,
        };
        let out = run(&dir, fetch.script, fetch.args, &both_down);
        assert!(out.status.success(), "{name}, API down: {}", said(&out));
        for (version, _) in fetch.newest {
            assert!(
                said(&out)
                    .lines()
                    .any(|l| l.starts_with("::warning::") && l.contains(version)),
                "{name}: nothing warns that {version} is a kept copy: {}",
                said(&out)
            );
        }

        // A newer release whose file cannot be downloaded: the kept one.
        for listing in fs::read_dir(dir.join("api")).expect("read the listings") {
            let path = listing.expect("a listing").path();
            let text = fs::read_to_string(&path).expect("read a listing");
            let newer = text
                .replace("20990102", "20990202")
                .replace("99.1.7", "99.2.7")
                .replace("99.1.8", "99.2.8")
                .replace("99.10", "99.20");
            fs::write(&path, newer).expect("publish a newer release");
        }
        let out = run(&dir, fetch.script, fetch.args, &host_down);
        assert!(out.status.success(), "{name}, newer: {}", said(&out));
        assert!(said(&out).contains("::warning::"), "{name}: {}", said(&out));

        // A kept copy that no longer matches is never used.
        for file in kept(&dir, fetch) {
            fs::write(dir.join(fetch.kept).join(file), "tampered").expect("tamper");
        }
        let out = run(&dir, fetch.script, fetch.args, &both_down);
        assert!(!out.status.success(), "{name}, tampered: {}", said(&out));
    }
}

#[test]
fn an_outage_with_nothing_kept_stops_the_job() {
    for fetch in &FETCHES {
        let name = label(fetch);
        let dir = sandbox(&format!("nothing-{name}"));
        let down = Host {
            api: false,
            served: None,
            attested: true,
        };
        let out = run(&dir, fetch.script, fetch.args, &down);
        assert!(!out.status.success(), "{name}: {}", said(&out));
        assert!(said(&out).contains("::error::"), "{name}: {}", said(&out));
    }
}

/// The cache entry is named for the versions it holds, so a new release is
/// saved; during an outage the name is one no entry has, and the cache falls
/// back to the newest kept.
#[test]
fn the_cache_key_follows_the_newest_versions() {
    let dir = sandbox("key");
    let key = |args: &[&str], host: &Host| {
        let out = run(&dir, KEY, args, host);
        assert!(out.status.success(), "{args:?}: {}", said(&out));
        fs::read_to_string(dir.join("output")).expect("the key is a step output")
    };
    let x64 = key(&["llvm", "x86_64"], &UP);
    assert!(x64.starts_with("key="), "{x64}");
    assert!(x64.contains("20990102") && x64.contains("99.1.7"), "{x64}");
    let arm = key(&["llvm", "aarch64"], &UP);
    assert!(arm.contains("99.1.8"), "{arm}");
    let winfsp = key(&["winfsp"], &UP);
    assert!(winfsp.contains("99.10.1"), "{winfsp}");
    let down = Host { api: false, ..UP };
    let unresolved = key(&["winfsp"], &down);
    assert!(unresolved.contains("4242"), "{unresolved}");
}

/// Dotted or dated versions and SHA-256s written into a line, comments and
/// this repository's own values aside.
fn fixed_versions(text: &str) -> Vec<String> {
    // The leading numbers of a word, so `2.1.25156.msi` is a version too.
    let is_version = |word: &str| {
        let numbers = word
            .split('.')
            .take_while(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            .count();
        let dated = numbers == 1 && word.len() == 8 && word.starts_with("20");
        numbers >= 2 || dated
    };
    let is_sha256 = |word: &str| word.len() == 64 && word.bytes().all(|b| b.is_ascii_hexdigit());
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter(|line| {
            line.split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
                .map(|word| word.trim_matches('.'))
                .any(|word| is_version(word) || is_sha256(word))
        })
        .map(|line| line.trim().to_string())
        .collect()
}

#[test]
fn a_fixed_version_is_recognised() {
    for fixed in [
        "mingw_version=20260421",
        "llvm_version=18.1.8",
        "$WinFspVersion = '2.1.25156'",
        "$WinFspMsiName = 'winfsp-2.1.25156.msi'",
        "version: '18.1'",
        &format!("sha256={SHA256}"),
    ] {
        assert_eq!(fixed_versions(fixed).len(), 1, "{fixed}");
    }
    for free in [
        "# LLVM 18.1.8 in a comment",
        "uses: actions/cache@v4",
        "version=\"$1\"",
    ] {
        assert_eq!(fixed_versions(free), Vec::<String>::new(), "{free}");
    }
}

#[test]
fn no_tool_version_is_written_down() {
    let mut fixed = Vec::new();
    for script in [FETCH_LLVM, FETCH_WINFSP, NEWEST, KEY] {
        let found = fixed_versions(&read(script));
        fixed.extend(found.iter().map(|l| format!("{script}: {l}")));
    }
    // build.ps1 has a usage text of its own, so only its WinFsp values.
    for line in read(BUILD).lines() {
        if line.trim_start().starts_with("$WinFsp") {
            let found = fixed_versions(line);
            fixed.extend(found.iter().map(|l| format!("{BUILD}: {l}")));
        }
    }
    for path in WORKFLOWS {
        for step in read(path).split("- name:") {
            if step.contains("LLVM") || step.contains("llvm") || step.contains("WinFsp MSI") {
                let found = fixed_versions(step);
                fixed.extend(found.iter().map(|l| format!("{path}: {l}")));
            }
        }
    }
    assert!(
        fixed.is_empty(),
        "these are fixed rather than resolved when the job runs:\n{}",
        fixed.join("\n")
    );
}

/// The installer refuses a WinFsp that Windows does not accept as signed by
/// its publisher, and one with no recorded checksum.
#[test]
fn the_installer_checks_the_winfsp_it_bundles() {
    let build = read(BUILD);
    for needed in [
        "Get-FileHash -Algorithm SHA256",
        "Get-AuthenticodeSignature",
        "Navimatics",
        "winfsp.record",
    ] {
        assert!(build.contains(needed), "{BUILD} has no {needed}");
    }
    assert!(
        !build.contains("without integrity check"),
        "{BUILD} still bundles a WinFsp it has not checked"
    );
}

#[test]
fn every_kept_copy_is_keyed_by_the_resolved_version() {
    let mut caches = 0;
    for path in WORKFLOWS {
        for step in read(path).split("- name:") {
            if ![LLVM_KEPT, WINFSP_KEPT]
                .iter()
                .any(|kept| step.contains(&format!("path: {kept}\n")))
            {
                continue;
            }
            caches += 1;
            let key = step
                .lines()
                .find_map(|line| line.trim().strip_prefix("key: "))
                .unwrap_or_default();
            assert!(
                key.contains(".outputs.key }}"),
                "{path}: the kept copy is keyed `{key}`, so a new release is never saved"
            );
            assert!(
                step.contains("restore-keys:"),
                "{path}: with the API down no kept copy is found"
            );
        }
    }
    assert!(caches >= 3, "only {caches} steps keep a download");
}
