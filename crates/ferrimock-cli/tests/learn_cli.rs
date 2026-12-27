//! `ferrimock learn`, and `ferrimock proxy --learn` in front of a running server.

#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ferrimock"))
        .args(arguments)
        .output()
        .unwrap()
}

fn said(done: &Output) -> String {
    String::from_utf8_lossy(&done.stderr).into_owned() + &String::from_utf8_lossy(&done.stdout)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn what_it_writes_passes_the_check_and_is_answered_as_recorded() {
    for recording in ["small_api.har", "paged_api.har"] {
        let folder = tempfile::tempdir().unwrap();
        let out = folder.path().to_str().unwrap();
        let recording = fixture(recording);
        let done = run(&[
            "learn",
            recording.to_str().unwrap(),
            "-o",
            out,
            "--fail-under",
            "1",
        ]);
        assert!(done.status.success(), "{}", said(&done));
        let done = run(&["check", out]);
        assert!(done.status.success(), "{}", said(&done));
    }
}

#[test]
fn it_does_not_write_over_changes() {
    let folder = tempfile::tempdir().unwrap();
    let out = folder.path().to_str().unwrap();
    let recording = fixture("small_api.har");
    let learn = |more: &[&str]| {
        let mut arguments = vec!["learn", recording.to_str().unwrap(), "-o", out];
        arguments.extend(more);
        run(&arguments)
    };
    assert!(learn(&["--dry-run"]).status.success());
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    assert!(learn(&[]).status.success());
    assert!(learn(&[]).status.success(), "nobody changed anything");

    let records = folder.path().join("example.records.yaml");
    let mine = std::fs::read_to_string(&records)
        .unwrap()
        .replace("Ada", "Ida");
    std::fs::write(&records, &mine).unwrap();
    let done = learn(&[]);
    assert!(!done.status.success());
    let said = said(&done);
    assert!(
        said.contains("example.records.yaml") && said.contains("--force"),
        "{said}"
    );
    assert_eq!(std::fs::read_to_string(&records).unwrap(), mine);
    assert!(learn(&["--force"]).status.success());
    assert_ne!(std::fs::read_to_string(&records).unwrap(), mine);
}

#[test]
fn the_report_is_for_programs_too() {
    let recording = fixture("small_api.har");
    let done = run(&[
        "learn",
        recording.to_str().unwrap(),
        "--dry-run",
        "-f",
        "json",
    ]);
    let report: Value = serde_json::from_slice(&done.stdout).unwrap();
    let entities = report["apis"][0]["entities"].as_array().unwrap();
    assert!(
        entities.iter().any(|entity| entity["name"] == "User"),
        "{report}"
    );
}

#[cfg(unix)]
mod proxy {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::{Child, Stdio};
    use std::time::{Duration, Instant};

    struct Running(Child, u16);

    impl Running {
        fn start(arguments: &[&str]) -> Self {
            let port = TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let child = Command::new(env!("CARGO_BIN_EXE_ferrimock"))
                .args(arguments)
                .args(["--port", &port.to_string()])
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let end = Instant::now() + Duration::from_secs(60);
            while TcpStream::connect(("127.0.0.1", port)).is_err() {
                assert!(Instant::now() < end, "{arguments:?} does not listen");
                std::thread::sleep(Duration::from_millis(20));
            }
            Self(child, port)
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}", self.1)
        }

        fn ask(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
            let mut stream = TcpStream::connect(("127.0.0.1", self.1)).unwrap();
            write!(
                stream,
                "{method} {path} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).unwrap();
            let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
            // The body is one piece of JSON, whatever it was cut into.
            let (_, body) = answer.split_once("\r\n\r\n").unwrap();
            let json = body.find(['{', '[']).map(|at| {
                let body = body.get(at..).unwrap();
                let mut read = serde_json::Deserializer::from_str(body).into_iter();
                read.next().unwrap().unwrap()
            });
            (status, json.unwrap_or(Value::Null))
        }

        /// As Ctrl-C and a supervisor do, and not as a crash.
        fn stop(mut self) {
            let id = self.0.id().to_string();
            assert!(
                Command::new("kill")
                    .args(["-TERM", &id])
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(self.0.wait().unwrap().success());
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            drop(self.0.kill());
            drop(self.0.wait());
        }
    }

    #[test]
    fn it_learns_the_server_behind_it_and_more_each_time() {
        let folder = tempfile::tempdir().unwrap();
        let (real, learned) = (folder.path().join("real"), folder.path().join("learned"));
        std::fs::create_dir(&real).unwrap();
        std::fs::write(
            real.join("notes.yaml"),
            "world: { types: { Note: { id: integer, text: string } }, records: { Note: [{ id: 1, text: one }, { id: 2, text: two }] } }\nmocks: [{ id: notes, match: { url: / }, serve: rest }]\n",
        )
        .unwrap();
        let server = Running::start(&["serve", real.to_str().unwrap()]);
        let url = server.url();

        let proxy = Running::start(&["proxy", &url, "--learn", learned.to_str().unwrap()]);
        assert_eq!(
            proxy.ask("GET", "/notes", "").1.as_array().unwrap().len(),
            2
        );
        assert_eq!(proxy.ask("GET", "/notes/1", "").0, 200);
        proxy.stop();
        assert!(learned.join("api.openapi.yaml").is_file());

        let proxy = Running::start(&["proxy", &url, "--learn", learned.to_str().unwrap()]);
        let (status, made) = proxy.ask("POST", "/notes", r#"{"text":"three"}"#);
        assert_eq!(status, 201, "{made}");
        proxy.stop();
        drop(server);

        let mock = Running::start(&["serve", learned.to_str().unwrap()]);
        assert_eq!(mock.ask("GET", "/notes/2", "").1["text"], "two");
        let (status, made) = mock.ask("POST", "/notes", r#"{"text":"mine"}"#);
        assert_eq!((status, &made["text"]), (201, &"mine".into()));
        let path = format!("/notes/{}", made["id"]);
        assert_eq!(mock.ask("GET", &path, "").1["text"], "mine");
        assert_eq!(mock.ask("GET", "/notes", "").1.as_array().unwrap().len(), 3);
    }
}
