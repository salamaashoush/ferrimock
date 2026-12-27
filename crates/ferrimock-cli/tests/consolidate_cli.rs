//! `ferrimock consolidate` on the recording of a small API, whose mocks have to answer as
//! the API did and pass `ferrimock check`.

#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use ferrimock::config::MockCollectionConfig;
use ferrimock::types::RequestContext;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ferrimock"))
        .args(arguments)
        .output()
        .unwrap()
}

fn consolidated(folder: &Path) -> PathBuf {
    let recording = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/small_api.har");
    let out = folder.join("out.yaml");
    let path = out.to_str().unwrap();
    // Random answers, so that one good replay may be luck.
    for _ in 0..5 {
        let done = run(&[
            "consolidate",
            recording,
            "-o",
            path,
            "--verify",
            recording,
            "--fail-under",
            "1",
        ]);
        let said = String::from_utf8_lossy(&done.stderr).into_owned()
            + &String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success(), "{said}");
    }
    out
}

#[test]
fn what_it_writes_passes_the_check() {
    let folder = tempfile::tempdir().unwrap();
    let mocks = consolidated(folder.path());
    let done = run(&["check", mocks.to_str().unwrap()]);
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stdout)
    );
}

/// The template of the mock for a URL, filled in for a request.
struct Mocks(MockCollectionConfig);

impl Mocks {
    fn answer(
        &self,
        method: &str,
        url: &str,
        body: Option<Value>,
        captures: &[(&str, &str)],
    ) -> Value {
        let mock = self.0.mocks.iter().find(|mock| {
            let known = mock.match_config.as_ref().unwrap();
            known.urls.iter().any(|known| known == url) && known.methods.iter().any(|m| m == method)
        });
        let template = mock
            .unwrap()
            .response_config
            .as_ref()
            .unwrap()
            .template()
            .unwrap();
        let mut request = RequestContext::new();
        url.clone_into(&mut request.path);
        request.body_json = body;
        for (name, value) in captures {
            let place = if *name == "page" || *name == "limit" {
                &mut request.query
            } else {
                &mut request.captures
            };
            place.insert((*name).to_owned(), (*value).to_owned());
        }
        let text = ferrimock::template::render_template(template, &request).unwrap();
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{error}: {text}"))
    }
}

#[tokio::test]
async fn the_mocks_answer_what_was_never_recorded_as_the_api_would() {
    let folder = tempfile::tempdir().unwrap();
    let mocks = Mocks(
        MockCollectionConfig::from_file(consolidated(folder.path()))
            .await
            .unwrap(),
    );

    let mut had_a_manager = [false, false];
    for _ in 0..200 {
        let user = mocks.answer("GET", "/v1/users/{id}", None, &[("id", "42")]);
        assert_eq!(user["id"], 42);
        let first = user["name"]
            .as_str()
            .unwrap()
            .split(' ')
            .next()
            .unwrap()
            .to_lowercase();
        let first: String = first.chars().filter(char::is_ascii_alphanumeric).collect();
        assert!(
            user["email"].as_str().unwrap().starts_with(&first),
            "{user}"
        );
        assert!(
            (10.5..=52.5).contains(&user["balance"].as_f64().unwrap()),
            "{user}"
        );
        had_a_manager[usize::from(user["manager"].is_null())] = true;
    }
    assert_eq!(
        had_a_manager,
        [true, true],
        "it was null in one recording of five"
    );
    // An id that is none is not JSON by itself.
    let odd = mocks.answer("GET", "/v1/users/{id}", None, &[("id", "a\"b")]);
    assert_eq!(odd["id"], "a\"b");

    let created = mocks.answer(
        "POST",
        "/v1/users",
        Some(serde_json::json!({ "name": "Zo\"e" })),
        &[],
    );
    assert_eq!(created["name"], "Zo\"e");
    mocks.answer("POST", "/v1/users", Some(serde_json::json!({})), &[]);

    let mut ids = Vec::new();
    for page in ["1", "2", "3", "4"] {
        let answer = mocks.answer("GET", "/v1/items", None, &[("page", page), ("limit", "2")]);
        assert_eq!(answer["page"].to_string(), page);
        assert_eq!(answer["next"].is_null(), page >= "3", "{answer}");
        ids.extend(
            answer["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_i64()),
        );
    }
    assert_eq!(ids.len(), 6, "there were three pages of two");
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 6, "no two of them are the same");

    let posts = mocks.answer("GET", "/v1/users/{id}/posts", None, &[("id", "9")]);
    assert_eq!(posts.as_array().map(Vec::len), Some(1));
    assert_eq!(posts[0]["user_id"], 9);
}

/// `/users/me` was recorded next to `/users/1`, and is not one of them.
#[tokio::test]
async fn a_url_goes_before_the_pattern_that_takes_it_too() {
    let folder = tempfile::tempdir().unwrap();
    let collection = MockCollectionConfig::from_file(consolidated(folder.path()))
        .await
        .unwrap();
    let priority = |url: &str| {
        let is_it = |mock: &&ferrimock::config::MockConfig| {
            let known = mock.match_config.as_ref().unwrap();
            known.urls.iter().any(|known| known == url)
        };
        collection.mocks.iter().find(is_it).unwrap().priority
    };
    assert!(priority("exact:/v1/users/me") > priority("/v1/users/{id}"));
    assert!(priority("exact:/v1/users/999") > priority("/v1/users/{id}"));
}
