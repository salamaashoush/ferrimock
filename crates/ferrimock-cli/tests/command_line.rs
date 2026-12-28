//! Keeps the command line consistent: one meaning per flag, the same words for
//! the same things, and an overview that names everything there is.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command as Process, Output, Stdio};

use clap::{Command, CommandFactory};
use ferrimock_cli::cli::{Cli, duration};

/// Every command below `command`, by the words that call it.
fn below(command: &Command, words: &str, out: &mut Vec<(String, Command)>) {
    for sub in command.get_subcommands() {
        let words = format!("{words} {}", sub.get_name());
        out.push((words.clone(), sub.clone()));
        below(sub, &words, out);
    }
}

fn commands() -> Vec<(String, Command)> {
    let mut out = Vec::new();
    below(&Cli::command(), "ferrimock", &mut out);
    out
}

fn ferrimock(args: &[&str], directory: &Path) -> Output {
    Process::new(env!("CARGO_BIN_EXE_ferrimock"))
        .args(args)
        .current_dir(directory)
        .env_remove("MOCKS_DIR")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn clap_accepts_the_definition() {
    Cli::command().debug_assert();
}

#[test]
fn the_overview_names_every_command() {
    let output = ferrimock(&["--help"], Path::new("."));
    let overview = String::from_utf8(output.stdout).unwrap();
    for command in Cli::command().get_subcommands() {
        let line = format!("  {} ", command.get_name());
        assert!(
            overview.contains(&line),
            "`{}` is missing",
            command.get_name()
        );
        assert!(
            command.get_about().is_some(),
            "`{}` says nothing",
            command.get_name()
        );
    }
    assert!(!overview.contains('\u{1b}'), "no colors into a pipe");
}

#[test]
fn a_short_flag_means_one_thing() {
    let mut meanings: BTreeMap<char, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for (words, command) in commands() {
        for flag in command.get_arguments().filter(|a| !a.is_positional()) {
            if let (Some(short), Some(long)) = (flag.get_short(), flag.get_long()) {
                meanings
                    .entry(short)
                    .or_default()
                    .entry(long.to_string())
                    .or_default()
                    .push(words.clone());
            }
        }
    }
    let torn: Vec<_> = meanings
        .iter()
        .filter(|(_, longs)| longs.len() > 1)
        .collect();
    assert!(torn.is_empty(), "{torn:#?}");
}

#[test]
fn every_flag_says_what_it_does_and_none_has_a_second_name() {
    for (words, command) in commands() {
        assert_eq!(command.get_all_aliases().count(), 0, "{words}");
        for argument in command.get_arguments() {
            let name = argument.get_id();
            assert!(argument.get_help().is_some(), "{words} {name}");
            assert!(
                argument.get_all_aliases().is_none_or(|a| a.is_empty()),
                "{words} {name}"
            );
            assert!(!argument.is_hide_set(), "{words} {name}");
        }
    }
}

/// clap panics when a command reuses the name of a global option.
#[test]
fn global_options_keep_their_names() {
    let cli = Cli::command();
    let global: Vec<&str> = cli.get_arguments().map(|a| a.get_id().as_str()).collect();
    for (words, command) in commands() {
        for argument in command.get_arguments() {
            let name = argument.get_id().as_str();
            assert!(!global.contains(&name), "{words} --{name}");
        }
    }
}

/// `mocks:` paths are positional wherever they are the subject.
#[test]
fn mocks_are_named_the_same_way_everywhere() {
    for (words, command) in commands() {
        for argument in command.get_arguments() {
            let long = argument.get_long().unwrap_or("");
            assert!(
                !["dir", "mock-file", "mocks-dir", "file", "json", "debug"].contains(&long),
                "{words} --{long}"
            );
        }
    }
}

#[test]
fn a_duration_needs_a_unit() {
    assert_eq!(duration("500ms").unwrap().as_millis(), 500);
    assert_eq!(duration("5s").unwrap().as_secs(), 5);
    assert_eq!(duration("2m").unwrap().as_secs(), 120);
    for wrong in ["5", "", "s", "5h", "-1s", "1.5s"] {
        assert!(duration(wrong).is_err(), "{wrong}");
    }
}

/// The path of a mock from nothing to a check, with the defaults.
#[test]
fn the_everyday_commands_work_on_one_directory() {
    let directory = tempfile::tempdir().unwrap();
    let here = directory.path();
    let run = |args: &[&str]| {
        let output = ferrimock(args, here);
        assert!(output.status.success(), "{args:?}\n{}", text(&output));
        text(&output)
    };
    let missing = ferrimock(&["check"], here);
    assert!(!missing.status.success());
    assert!(
        text(&missing).contains("there is no `mocks` here"),
        "{}",
        text(&missing)
    );

    run(&[
        "new",
        "/api/users/:id",
        "--id",
        "get-user",
        "-d",
        "{\"a\": 1}",
    ]);
    assert!(here.join("mocks/get-user.yaml").is_file());
    assert!(run(&["list"]).contains("get-user"));
    assert!(run(&["show", "get-user"]).contains("get-user"));
    assert!(run(&["test", "/api/users/7?x=1"]).contains("get-user"));
    run(&["format"]);
    run(&["format", "--check"]);
    assert!(run(&["check"]).contains("PASS"));
    run(&["check", "mocks/get-user.yaml"]);
    run(&["export", "-o", "all.har"]);
    run(&["import", "all.har", "-o", "mocks/again.yaml"]);
    assert!(run(&["list", "mocks/again.yaml"]).contains("/api/users"));
    run(&["fake", "image", "avatar", "--size", "32", "-o", "a.png"]);
    run(&["fake", "render", "{{ fake_name() }}"]);

    let explained = ferrimock(&["test", "/nope", "--explain"], here);
    assert!(
        text(&explained).contains("url expected /api/users/:id"),
        "{}",
        text(&explained)
    );
}

/// Mocks used to live one level deeper by default, and may still.
#[test]
fn a_collections_directory_is_found() {
    let directory = tempfile::tempdir().unwrap();
    let nested = directory.path().join("mocks/collections");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(
        nested.join("a.yaml"),
        "mocks:\n  - { id: deep, match: 'GET /a', response: { text: x } }\n",
    )
    .unwrap();
    assert!(text(&ferrimock(&["list"], directory.path())).contains("deep"));
}

/// A command that runs until it is told to stop.
struct Running {
    child: std::process::Child,
    log: std::path::PathBuf,
}

impl Running {
    fn start(args: &[&str], directory: &Path, log: &str) -> Self {
        let log = directory.join(log);
        let out = std::fs::File::create(&log).unwrap();
        let child = Process::new(env!("CARGO_BIN_EXE_ferrimock"))
            .args(args)
            .current_dir(directory)
            .env_remove("MOCKS_DIR")
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .unwrap();
        Self { child, log }
    }

    fn output(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap()
    }

    /// The port that it found free, which it says when it listens.
    async fn port(&mut self) -> u16 {
        let address = regex::Regex::new(r"http://127\.0\.0\.1:(\d+)").unwrap();
        for _ in 0..100 {
            if let Some(found) = address.captures(&self.output()) {
                return found[1].parse().unwrap();
            }
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("the server ended with {status}: {}", self.output());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("it never said where it listens: {}", self.output());
    }

    /// Waits until the server answers `path` with `wanted` in the body.
    async fn until(&mut self, port: u16, path: &str, wanted: &str) {
        let mut last = String::new();
        for _ in 0..100 {
            if let Ok(response) = reqwest::get(format!("http://127.0.0.1:{port}{path}")).await {
                last = response.text().await.unwrap_or_default();
                if last.contains(wanted) {
                    return;
                }
            }
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("the server ended with {status}: {}", self.output());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!(
            "{path} never answered {wanted:?}, but {last:?}: {}",
            self.output()
        );
    }

    /// As a supervisor would.
    fn terminate(mut self) -> String {
        let status = Process::new("kill")
            .arg(self.child.id().to_string())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(self.child.wait().unwrap().success(), "{}", self.output());
        self.output()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_mock(directory: &Path, body: &str) {
    std::fs::create_dir_all(directory.join("mocks")).unwrap();
    std::fs::write(
        directory.join("mocks/a.yaml"),
        format!(
            "mocks:\n  - id: greeting\n    match: 'GET /a/:x'\n    response:\n      text: {body}\n"
        ),
    )
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn servers_log_reload_and_stop_cleanly() {
    let directory = tempfile::tempdir().unwrap();
    let here = directory.path();
    write_mock(here, "first");
    // The port of the configuration file counts when no flag names one.
    std::fs::write(here.join("ferrimock.toml"), "port = 0\n").unwrap();

    let mut server = Running::start(&["serve", "--watch", "--log"], here, "serve.log");
    let port = server.port().await;
    assert_ne!(port, 3006, "the default");
    server.until(port, "/a/1", "first").await;
    let upstream = format!("http://127.0.0.1:{port}");
    let mut proxy = Running::start(
        &["proxy", &upstream, "--port", "0", "--watch", "--log"],
        here,
        "proxy.log",
    );
    let proxy_port = proxy.port().await;
    proxy.until(proxy_port, "/a/1", "first").await;
    let mut recorder = Running::start(
        &[
            "proxy",
            &upstream,
            "--port",
            "0",
            "--no-mocks",
            "--record",
            "rec",
            "--record-format",
            "har",
        ],
        here,
        "recorder.log",
    );
    let recorder_port = recorder.port().await;
    recorder.until(recorder_port, "/a/2", "first").await;

    write_mock(here, "second");
    server.until(port, "/a/1", "second").await;
    proxy.until(proxy_port, "/a/1", "second").await;

    recorder.terminate();
    let log = proxy.terminate();
    assert!(log.contains("mocked"), "{log}");
    let log = server.terminate();
    assert!(log.contains("GET /a/1 200 greeting"), "{log}");
    assert!(!log.contains('\u{1b}'), "no colors into a file: {log}");

    let recording = std::fs::read_dir(here.join("rec"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let recording = recording.to_str().unwrap();
    let imported = ferrimock(&["import", recording, "-o", "again.yaml"], here);
    assert!(imported.status.success(), "{}", text(&imported));
    assert!(
        here.join("again.yaml").exists(),
        "{}\n{}",
        text(&imported),
        std::fs::read_to_string(recording).unwrap()
    );
    assert!(
        std::fs::read_to_string(here.join("again.yaml"))
            .unwrap()
            .contains("/a/2")
    );
}

#[test]
fn mocks_are_shown_the_way_they_are_written() {
    let directory = tempfile::tempdir().unwrap();
    write_mock(directory.path(), "x   # kept");
    let listed = text(&ferrimock(&["list"], directory.path()));
    assert!(
        listed.contains("/a/:x") && !listed.contains("Regex"),
        "{listed}"
    );
    let shown = ferrimock(&["show", "greeting"], directory.path());
    assert!(
        String::from_utf8_lossy(&shown.stdout)
            .ends_with("- id: greeting\n  match: 'GET /a/:x'\n  response:\n    text: x   # kept\n"),
        "{}",
        text(&shown)
    );
    let tested = text(&ferrimock(&["test", "/a/b%20c"], directory.path()));
    assert!(tested.contains("b c"), "{tested}");
    assert!(text(&ferrimock(&["list", "--id", "nope"], directory.path())).contains('0'));
}

#[test]
fn format_reads_stdin_and_fails_on_what_it_cannot_read() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("mocks")).unwrap();
    std::fs::write(directory.path().join("mocks/bad.yaml"), "mocks: [\n").unwrap();
    assert!(!ferrimock(&["format"], directory.path()).status.success());

    let mut child = Process::new(env!("CARGO_BIN_EXE_ferrimock"))
        .args(["format", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        &mut child.stdin.take().unwrap(),
        b"mocks:\n    - {id: a, match: 'GET /a', response: {text: x}}\n",
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("mocks:\n"));
}

/// An API description is enough: no mock file has to be written first.
#[cfg(unix)]
#[tokio::test]
async fn an_openapi_document_is_served_as_it_is() {
    let directory = tempfile::tempdir().unwrap();
    let here = directory.path();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/docs/orders.openapi.yaml"),
        here.join("shop.yaml"),
    )
    .unwrap();
    let listed = text(&ferrimock(&["list", "shop.yaml"], here));
    assert!(listed.contains("POST"), "{listed}");
    let checked = ferrimock(&["check", "shop.yaml"], here);
    assert!(checked.status.success(), "{}", text(&checked));

    let mut server = Running::start(&["serve", "shop.yaml", "--port", "0"], here, "s.log");
    let port = server.port().await;
    server.until(port, "/__mock/coverage", "api#").await;
    let refused = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/orders"))
        .json(&serde_json::json!({ "total": "many" }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 400, "{}", refused.text().await.unwrap());
    server.terminate();
}

/// The npm package has the same file, for projects without the command.
#[test]
fn init_writes_the_worker_script() {
    let directory = tempfile::tempdir().unwrap();
    let output = ferrimock(&["init", "."], directory.path());
    assert!(output.status.success(), "{}", text(&output));
    let written = directory.path().join("ferrimockServiceWorker.js");
    let published = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/core/ferrimockServiceWorker.js"
    );
    assert_eq!(
        std::fs::read_to_string(written).unwrap(),
        std::fs::read_to_string(published).unwrap(),
        "copy packages/core/ferrimockServiceWorker.js to crates/ferrimock-cli/assets"
    );
    assert!(
        !ferrimock(&["init", "nowhere"], directory.path())
            .status
            .success()
    );
}

/// People copy these files, so they have to pass what we tell people to run.
#[test]
fn the_example_mocks_pass_the_check() {
    let examples = concat!(env!("CARGO_MANIFEST_DIR"), "/../../mocks/examples");
    let directory = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(examples).unwrap() {
        let file = entry.unwrap().path();
        if !file.is_file() {
            continue;
        }
        let name = file.to_str().unwrap();
        let output = ferrimock(&["check", name, "--lenient"], directory.path());
        assert!(output.status.success(), "{name}: {}", text(&output));
    }
}

/// What a pull request shows beside the line that is wrong.
#[test]
fn a_finding_is_annotated_at_its_line() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("a.yaml"),
        "mocks:\n  - id: first\n    match: GET /a\n    delai: 2s\n    response: { text: x }\n  - id: second\n    match: GET /a\n    response: { text: y }\n",
    )
    .unwrap();
    let output = ferrimock(&["check", "a.yaml", "-f", "github"], directory.path());
    assert!(!output.status.success());
    let said = String::from_utf8(output.stdout).unwrap();
    let annotations: Vec<&str> = said.lines().filter(|l| l.starts_with("::")).collect();
    assert!(
        annotations
            .iter()
            .any(|l| l.starts_with("::error file=a.yaml,line=4,title=V007 unknown-key::")),
        "{said}"
    );
    assert!(
        annotations
            .iter()
            .any(|l| l.contains("file=a.yaml,line=6,") && l.contains("second")),
        "{said}"
    );
}

#[test]
fn conform_without_a_workflow_says_what_to_do() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("api.yaml"),
        "openapi: 3.1.0\ninfo: { title: a, version: '1' }\npaths: {}\n",
    )
    .unwrap();
    let args = ["check", "conform", "http://127.0.0.1:9", "api.yaml"];
    let output = ferrimock(&args, directory.path());
    let said = text(&output);
    assert!(!output.status.success(), "{said}");
    assert!(
        said.contains("no state machine") && said.contains("check live URL api.yaml"),
        "{said}"
    );
}

#[test]
fn a_misspelled_key_fails_the_check() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("a.yaml"),
        "mocks:\n  - id: other\n    match: GET /b\n    response: { text: delai }\n  - id: slow\n    match: GET /a\n    delai: 2s\n    response: { text: x }\n",
    )
    .unwrap();
    let output = ferrimock(&["check", "a.yaml"], directory.path());
    let said = text(&output);
    assert!(!output.status.success(), "{said}");
    assert!(
        said.contains("a.yaml:7") && said.contains("Did you mean `delay`?"),
        "{said}"
    );
}

/// Every answer to the questions of `ferrimock new` is in what it writes.
#[test]
fn a_mock_made_step_by_step_has_all_that_was_said() {
    use std::io::Write as _;

    let directory = tempfile::tempdir().unwrap();
    let answers = [
        "http",        // kind
        "/api/orders", // URL
        "POST",        // methods
        "y",           // headers
        "authorization",
        "~^Bearer ",
        "",
        "y", // query
        "dry_run",
        "!",
        "",
        "y", // body
        "$.total",
        "12",
        "201", // status
        "",    // content type
        "2",   // a static body
        "{\"made\": true}",
        "",
        "y", // delay
        "150",
        "make-order", // id
        "",           // priority
        "",           // collection
        "a.yaml",     // file
        "",
        "",
        "",
    ];
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ferrimock"))
        .arg("new")
        .current_dir(directory.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(answers.join("\n").as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let said = text(&output);
    let written = std::fs::read_to_string(directory.path().join("a.yaml")).expect(&said);
    for part in [
        "authorization: ~^Bearer",
        "dry_run:",
        "$.total",
        "delay: 150ms",
        "status: 201",
        "made: true",
    ] {
        assert!(written.contains(part), "no `{part}` in\n{written}");
    }
    let output = ferrimock(&["check", "a.yaml"], directory.path());
    assert!(output.status.success(), "{}", text(&output));
}

/// Every recording has a first entry, and each keeps the file of its body.
#[test]
fn recordings_imported_into_one_folder_keep_their_bodies() {
    let folder = tempfile::tempdir().unwrap();
    let recording = |body: &str| {
        serde_json::json!({ "log": {
            "version": "1.2",
            "creator": { "name": "test", "version": "1" },
            "entries": [{
                "startedDateTime": "2026-01-01T00:00:00.000Z",
                "time": 1,
                "request": {
                    "method": "GET", "url": "https://api.example.com/report",
                    "httpVersion": "HTTP/1.1", "headers": [], "queryString": [], "cookies": [],
                    "headersSize": -1, "bodySize": 0
                },
                "response": {
                    "status": 200, "statusText": "OK", "httpVersion": "HTTP/1.1",
                    "headers": [], "cookies": [],
                    "content": { "size": body.len(), "mimeType": "text/plain", "text": body },
                    "redirectURL": "", "headersSize": -1, "bodySize": body.len()
                },
                "cache": {},
                "timings": { "send": 0, "wait": 1, "receive": 0 }
            }]
        } })
        .to_string()
    };
    for (name, letter) in [("a", "a"), ("b", "b"), ("a", "a")] {
        let body = letter.repeat(4000);
        std::fs::write(folder.path().join("in.har"), recording(&body)).unwrap();
        let into = format!("new/mocks/{name}.yaml");
        let done = ferrimock(
            &["import", "in.har", "-o", &into, "--extract-bodies", "1"],
            folder.path(),
        );
        assert!(done.status.success(), "{}", text(&done));
    }
    for letter in ["a", "b"] {
        let mocks = folder.path().join("new/mocks");
        let written = std::fs::read_to_string(mocks.join(format!("{letter}.yaml"))).unwrap();
        let file = written
            .lines()
            .find_map(|line| line.trim().strip_prefix("file: "))
            .unwrap();
        let body = std::fs::read_to_string(mocks.join(file)).unwrap();
        assert_eq!(body, letter.repeat(4000));
    }

    // Packed, as browsers and Playwright write them.
    let file = std::fs::File::create(folder.path().join("in.har.gz")).unwrap();
    let mut packed = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    packed.write_all(recording("packed").as_bytes()).unwrap();
    packed.finish().unwrap();
    let done = ferrimock(&["import", "in.har.gz", "-o", "packed.yaml"], folder.path());
    assert!(done.status.success(), "{}", text(&done));
}
