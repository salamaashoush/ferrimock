//! What a host gets back from the operations.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::path::{Path, PathBuf};

use ferrimock_ops::{
    Consolidate, CreateMock, ImportHar, Probe, ValidateInput, consolidate, create_mock, export_har,
    format_mocks, import_har, list_mocks, list_recordings, probe, show_mock, validate,
};

const ORDERS: &str = "\
mocks:
  - id: one-order
    match: GET /orders/:id
    response:
      headers: { x-kind: order }
      template: '{\"id\": \"{{ captures.id }}\"}'
  - id: new-order
    match: POST /orders
    response: { status: 201, json: { ok: true } }
";

fn directory(files: &[(&str, &str)]) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(directory.path().join(name), text).unwrap();
    }
    directory
}

#[tokio::test]
async fn a_list_is_data() {
    let mocks = directory(&[("orders.yaml", ORDERS)]);
    let all = list_mocks(mocks.path(), None).await.unwrap();
    assert_eq!(all.len(), 2);
    let made = list_mocks(mocks.path(), Some("new")).await.unwrap();
    let json = serde_json::to_value(&made).unwrap();
    assert_eq!(json[0]["id"], "new-order");
    assert_eq!(json[0]["methods"][0], "POST");
    assert_eq!(json[0]["status"], 201);
}

#[tokio::test]
async fn a_mock_is_shown_as_it_is_written() {
    let mocks = directory(&[("orders.yaml", ORDERS)]);
    let shown = show_mock(mocks.path(), "new-order").await.unwrap();
    assert_eq!(shown.definition.id, "new-order");
    assert!(shown.written.unwrap().starts_with("- id: new-order\n"));
    assert!(show_mock(mocks.path(), "none").await.is_err());
}

#[tokio::test]
async fn mistakes_are_a_result_and_no_exit() {
    let mocks = directory(&[
        ("a.yaml", ORDERS),
        ("b.yaml", "mocks: [{ id: 1, match: [ }]"),
    ]);
    let checked = validate(ValidateInput {
        path: mocks.path().to_string_lossy().into_owned(),
    })
    .await
    .unwrap();
    assert!(!checked.is_valid);
    assert_eq!(checked.total_errors, 1);
    assert_eq!(checked.results.len(), 2);
}

#[tokio::test]
async fn a_probe_says_which_mock_answers_and_with_what() {
    let mocks = directory(&[("orders.yaml", ORDERS)]);
    let mut request = Probe {
        mocks: Some(mocks.path().to_path_buf()),
        method: "get".into(),
        path: "/orders/a%20b?full=1".into(),
        render: true,
        ..Probe::default()
    };
    let probed = probe(&request).await.unwrap();
    assert_eq!(probed.mock.unwrap().id, "one-order");
    assert_eq!(probed.captures, [("id".to_string(), "a b".to_string())]);
    let answer = probed.response.unwrap().unwrap();
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body, br#"{"id": "a b"}"#);

    request.path = "/nothing".into();
    request.explain = true;
    let probed = probe(&request).await.unwrap();
    assert!(probed.mock.is_none() && probed.response.is_none());
    assert_eq!(probed.report.unwrap().attempts.len(), 2);
}

#[tokio::test]
async fn formatting_says_what_changed() {
    let mocks = directory(&[
        ("good.yaml", "mocks: []\n"),
        ("bad.yaml", "mocks: [\n"),
        (
            "loose.json",
            "{\"mocks\":[{\"id\":\"a\",\"match\":\"GET /a\",\"response\":{\"file\":\"body.json\"}}]}",
        ),
    ]);
    std::fs::create_dir(mocks.path().join("sub")).unwrap();
    let loose = mocks.path().join("loose.json");
    let before = std::fs::read_to_string(&loose).unwrap();
    let named = |files: &[ferrimock_ops::FormattedFile], name: &str| {
        files
            .iter()
            .find(|f| f.path.ends_with(name))
            .unwrap()
            .clone()
    };

    let checked = format_mocks(mocks.path(), true).unwrap();
    assert!(named(&checked, "loose.json").changed);
    assert!(named(&checked, "bad.yaml").error.is_some());
    assert_eq!(std::fs::read_to_string(&loose).unwrap(), before);

    std::fs::write(mocks.path().join("body.json"), "{\"a\":1}").unwrap();
    let done = format_mocks(&loose, false).unwrap();
    assert_eq!(done[0].changed_references, [mocks.path().join("body.json")]);
    assert_ne!(std::fs::read_to_string(&loose).unwrap(), before);
    assert!(!format_mocks(&loose, true).unwrap()[0].changed);
}

#[tokio::test]
async fn mocks_go_to_a_recording_and_back() {
    let mocks = directory(&[("orders.yaml", ORDERS)]);
    let (har, count) = export_har(mocks.path(), Some("new")).await.unwrap();
    assert_eq!(count, 1);
    let recording = mocks.path().join("traffic.har");
    std::fs::write(&recording, serde_json::to_string(&har).unwrap()).unwrap();
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    let output = text(mocks.path().join("out/imported.yaml"));
    let imported = import_har(&ImportHar {
        input: text(recording),
        output: output.clone(),
        ..ImportHar::default()
    })
    .await
    .unwrap();
    assert_eq!(imported.mocks.len(), 1);
    assert_eq!(list_mocks(Path::new(&output), None).await.unwrap().len(), 1);

    let merged = consolidate(Consolidate {
        input: output,
        output: text(mocks.path().join("merged.json")),
        ..Consolidate::default()
    })
    .await
    .unwrap();
    assert_eq!(merged.stats.original_count, 1);
    assert!(merged.fidelity.is_none());
    assert_eq!(list_recordings(mocks.path()).unwrap().len(), 2);
}

#[test]
fn a_new_mock_does_not_replace_a_file() {
    let mocks = directory(&[]);
    let wanted = CreateMock {
        url: "/users/:id".into(),
        directory: Some(mocks.path().to_path_buf()),
        ..CreateMock::default()
    };
    let made = create_mock(wanted.clone()).unwrap();
    assert_eq!(made.path, mocks.path().join(format!("{}.yaml", made.id)));
    assert!(create_mock(wanted).is_err());
}

#[cfg(feature = "server")]
#[tokio::test]
async fn a_server_stops_when_it_is_told_to() {
    let mocks = directory(&[("orders.yaml", ORDERS)]);
    let server = ferrimock_ops::MockServer::bind(ferrimock_ops::MockServerConfig {
        port: 0,
        mocks: Some(mocks.path().to_path_buf()),
        ..ferrimock_ops::MockServerConfig::default()
    })
    .await
    .unwrap();
    assert_eq!(server.count, 2);
    assert!(server.address.starts_with("http://127.0.0.1:"));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(server.run(async move {
        let _ = stopped.await;
    }));
    stop.send(()).unwrap();
    assert_eq!(running.await.unwrap().unwrap(), None);
}

/// Whoever switches scripts off hears of a script, wherever it is.
#[cfg(not(feature = "scripting"))]
#[tokio::test]
async fn a_script_is_an_error_without_the_feature() {
    let mocks = directory(&[
        ("orders.yaml", ORDERS),
        (
            "users.ts",
            "http.get('/users', () => HttpResponse.json([]))",
        ),
    ]);
    for path in [mocks.path().to_path_buf(), mocks.path().join("users.ts")] {
        let error = list_mocks(&path, None).await.unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains("users.ts") && error.contains("`scripting`"),
            "{error}"
        );
    }
}

#[cfg(not(feature = "spec"))]
#[tokio::test]
async fn a_schema_is_an_error_without_the_feature() {
    let mocks = directory(&[("shop.graphql", "type Query { a: Int }")]);
    let error = list_mocks(mocks.path(), None).await.unwrap_err();
    assert!(format!("{error:#}").contains("`spec`"), "{error:#}");
}
