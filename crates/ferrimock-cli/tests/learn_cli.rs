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

/// The traffic of a list that has one more each time.
fn session(at: usize, records: &[Value]) -> Value {
    let entry = |n: usize, method: &str, path: &str, status: u16, answer: &Value| {
        serde_json::json!({
            "startedDateTime": format!("2026-12-0{at}T10:00:{n:02}.000Z"),
            "request": { "method": method, "url": format!("https://api.example.com{path}") },
            "response": { "status": status, "content": { "mimeType": "application/json", "text": answer.to_string() } },
        })
    };
    let mut entries = vec![entry(0, "GET", "/notes", 200, &records.into())];
    for (n, record) in records.iter().enumerate() {
        entries.push(entry(
            n + 1,
            "GET",
            &format!("/notes/{}", record["id"]),
            200,
            record,
        ));
    }
    serde_json::json!({ "log": { "entries": entries } })
}

#[test]
fn a_second_time_adds_what_is_new_and_keeps_what_you_changed() {
    let folder = tempfile::tempdir().unwrap();
    let out = folder.path().join("mocks");
    let note = |id: u64, text: &str| serde_json::json!({ "id": id, "text": text });
    let write = |name: &str, recording: &Value| {
        let path = folder.path().join(name);
        std::fs::write(&path, recording.to_string()).unwrap();
        path
    };
    let learn = |recording: &Path, more: &[&str]| {
        let mut arguments = vec![
            "learn",
            recording.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ];
        arguments.extend(more);
        run(&arguments)
    };
    let read = |name: &str| std::fs::read_to_string(out.join(name)).unwrap();

    let first = write("first.har", &session(1, &[note(1, "one"), note(2, "two")]));
    assert!(learn(&first, &["--dry-run"]).status.success());
    assert!(!out.exists());
    let done = learn(&first, &[]);
    assert!(done.status.success(), "{}", said(&done));
    let (seed, handlers) = (read("seed.json"), read("handlers.ts"));
    let done = learn(&first, &[]);
    assert!(done.status.success(), "{}", said(&done));
    assert_eq!(
        (&seed, &handlers),
        (&read("seed.json"), &read("handlers.ts"))
    );

    let mine = "  http.get(\"/mine\", () => HttpResponse.json({ mine: true })),\n];";
    let changed = handlers
        .replace("import { serve }", "import { http, HttpResponse, serve }")
        .replace("];", mine);
    std::fs::write(out.join("handlers.ts"), changed).unwrap();
    std::fs::write(out.join("seed.json"), seed.replace("two", "zwei")).unwrap();
    let mut more = session(2, &[note(2, "two"), note(3, "three")]);
    let tags = serde_json::json!([{ "name": "red" }]);
    let mut entry = more["log"]["entries"][0].clone();
    entry["request"]["url"] = "https://api.example.com/config".into();
    entry["response"]["content"]["text"] = serde_json::json!({ "tags": tags }).to_string().into();
    more["log"]["entries"].as_array_mut().unwrap().push(entry);
    let done = learn(&write("second.har", &more), &[]);
    assert!(done.status.success(), "{}", said(&done));

    let seed: Value = serde_json::from_str(&read("seed.json")).unwrap();
    let texts: Vec<&Value> = seed["Note"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| &note["text"])
        .collect();
    assert_eq!(texts, ["one", "zwei", "three"]);
    let handlers = read("handlers.ts");
    assert!(
        handlers.contains("\"/mine\"") && handlers.contains("\"/config\""),
        "{handlers}"
    );
    let done = run(&["check", out.to_str().unwrap()]);
    assert!(done.status.success(), "{}", said(&done));

    let done = learn(&first, &["--force"]);
    assert!(done.status.success(), "{}", said(&done));
    assert!(!read("handlers.ts").contains("/mine"));

    // A file of that name that nobody learned is not ours to change.
    let other = folder.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("handlers.ts"), "export const handlers = [];\n").unwrap();
    let done = run(&[
        "learn",
        first.to_str().unwrap(),
        "-o",
        other.to_str().unwrap(),
    ]);
    assert!(!done.status.success());
    assert!(
        said(&done).contains("handlers.ts is there and was not learned"),
        "{}",
        said(&done)
    );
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
            "world: { types: { Note: { id: integer, text: string } }, records: { Note: [{ id: 1, text: one }, { id: 2, text: two }] } }\nmocks: [{ id: notes, serve: rest, at: / }]\n",
        )
        .unwrap();
        let server = Running::start(&["serve", real.to_str().unwrap()]);
        let url = server.url();

        let proxy = Running::start(&["learn", &url, "-o", learned.to_str().unwrap()]);
        assert_eq!(
            proxy.ask("GET", "/notes", "").1.as_array().unwrap().len(),
            2
        );
        assert_eq!(proxy.ask("GET", "/notes/1", "").0, 200);
        proxy.stop();
        assert!(learned.join("handlers.ts").is_file());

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
