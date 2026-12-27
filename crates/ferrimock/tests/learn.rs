//! From the traffic of an API to one that remembers.

#![cfg(all(feature = "spec", feature = "consolidator"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::path::Path;

use ferrimock::engine::{MockAction, MockMatcher, MockRegistry};
use ferrimock::recorder::{RecordedInteraction, RecordedRequest, RecordedResponse};
use ferrimock::spec::learn::{
    AnsweredBy, LearnOptions, Learned, LearnedOperation, is_untouched, learn,
};
use ferrimock::types::MockRequest;
use http::{HeaderMap, Method};
use serde_json::{Value as JsonValue, json};

fn exchange(
    at: usize,
    method: &str,
    url: &str,
    sent: Option<&JsonValue>,
    status: u16,
    answer: Option<&JsonValue>,
) -> RecordedInteraction {
    let (origin, rest) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let (host, path) = rest.split_once('/').unwrap();
            (Some(format!("{scheme}://{host}")), format!("/{path}"))
        }
        None => (None, url.to_string()),
    };
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path.to_string(), Some(query.to_string())),
        None => (rest, None),
    };
    RecordedInteraction {
        id: format!("e{at}"),
        timestamp: jiff::Timestamp::from_second(1_800_000_000 + i64::try_from(at).unwrap())
            .unwrap(),
        request: RecordedRequest {
            method: method.to_string(),
            origin,
            uri: path,
            query,
            headers: Vec::new(),
            body: sent.map(ToString::to_string),
            base64: false,
        },
        response: RecordedResponse {
            status,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: answer.map(ToString::to_string).unwrap_or_default(),
            base64: false,
        },
        duration: std::time::Duration::from_millis(3),
        sse_events: None,
    }
}

/// What a client and a shop said to each other.
#[derive(Default)]
struct Traffic(Vec<RecordedInteraction>);

impl Traffic {
    fn say(
        &mut self,
        method: &str,
        url: &str,
        sent: impl Into<Option<JsonValue>>,
        status: u16,
        answer: impl Into<Option<JsonValue>>,
    ) -> &mut Self {
        let at = self.0.len();
        self.0.push(exchange(
            at,
            method,
            url,
            sent.into().as_ref(),
            status,
            answer.into().as_ref(),
        ));
        self
    }

    fn get(&mut self, url: &str, answer: JsonValue) -> &mut Self {
        self.say("GET", url, None, 200, answer)
    }
}

async fn learned(traffic: &Traffic) -> Learned {
    learn(&traffic.0, &LearnOptions::default()).await.unwrap()
}

fn write(dir: &Path, learned: &Learned) {
    for file in &learned.files {
        let path = dir.join(&file.name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, &file.content).unwrap();
    }
}

/// The files of what was learned, read as anybody's mocks are.
async fn served(learned: &Learned) -> (tempfile::TempDir, MockMatcher) {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), learned);
    let registry = MockRegistry::isolated();
    registry.load_from_directory(dir.path()).await.unwrap();
    assert!(
        registry.load_issues().is_empty(),
        "{:?}",
        registry.load_issues()
    );
    (dir, MockMatcher::new(registry))
}

async fn ask(
    matcher: &MockMatcher,
    method: &str,
    url: &str,
    body: Option<JsonValue>,
) -> (u16, JsonValue) {
    let (path, query) = match url.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (url, None),
    };
    let method: Method = method.parse().unwrap();
    let headers = HeaderMap::new();
    let body = body.map(|body| body.to_string().into_bytes());
    let asked = MockRequest::new(&method, path, query, &headers, body.as_deref());
    let Some(MockAction::FullMock(answer)) = matcher.try_match_request(&asked).await else {
        panic!("nothing answers {method} {url}");
    };
    (
        answer.status().as_u16(),
        serde_json::from_slice(answer.body()).unwrap_or(JsonValue::Null),
    )
}

fn operation<'a>(learned: &'a Learned, method: &str, path: &str) -> &'a LearnedOperation {
    let mut all = learned.report.apis.iter().flat_map(|api| &api.operations);
    all.find(|held| held.method == method && held.path == path)
        .unwrap_or_else(|| panic!("no {method} {path} in {:#?}", learned.report))
}

fn text_of(learned: &Learned, ending: &str) -> String {
    let file = learned
        .files
        .iter()
        .find(|file| file.name.ends_with(ending));
    String::from_utf8(file.expect(ending).content.clone()).unwrap()
}

fn customer(id: i64, name: &str) -> JsonValue {
    json!({ "id": id, "name": name, "email": format!("c{id}@example.com") })
}

fn order(id: i64, customer: i64, status: &str, total: f64) -> JsonValue {
    json!({
        "id": id,
        "status": status,
        "total": total,
        "customer": { "id": customer, "name": if customer == 7 { "Ada" } else { "Alan" } },
        "created_at": format!("2026-11-0{}T10:00:00Z", id % 9 + 1),
        "shipped_at": if status == "shipped" { json!("2026-11-20T10:00:00Z") } else { JsonValue::Null },
    })
}

fn brief(order: &JsonValue) -> JsonValue {
    json!({ "id": order["id"], "status": order["status"], "total": order["total"] })
}

fn shop() -> Traffic {
    let mut traffic = Traffic::default();
    let orders = [
        order(1041, 7, "paid", 12.5),
        order(1042, 8, "open", 99.0),
        order(1043, 7, "open", 7.25),
        order(1044, 8, "paid", 31.0),
    ];
    let page = |held: &[JsonValue], next: JsonValue| json!({ "data": held.iter().map(brief).collect::<Vec<_>>(), "total": 4, "next_cursor": next });
    traffic
        .get("/v1/orders?limit=2", page(&orders[..2], json!("c_9f8a7b")))
        .get(
            "/v1/orders?limit=2&cursor=c_9f8a7b",
            page(&orders[2..], JsonValue::Null),
        )
        .get("/v1/orders/1041", orders[0].clone())
        .get("/v1/orders/1042", orders[1].clone())
        .get("/v1/orders/1043", orders[2].clone())
        .get("/v1/customers/7", customer(7, "Ada"))
        .get("/v1/customers/8", customer(8, "Alan"))
        .get(
            "/v1/customers/7/orders",
            json!([brief(&orders[0]), brief(&orders[2])]),
        )
        .get(
            "/v1/me",
            json!({ "id": 7, "name": "Ada", "email": "c7@example.com", "role": "admin" }),
        )
        .get("/v1/search?q=ad", json!({ "hits": 1, "took_ms": 4 }))
        .get("/v1/orders?status=open&limit=2", {
            let mut open = page(&[orders[1].clone(), orders[2].clone()], JsonValue::Null);
            open["total"] = 2.into();
            open
        })
        .say(
            "POST",
            "/v1/orders",
            json!({ "customer": { "id": 8, "name": "Alan" }, "total": 5.0, "status": "open" }),
            201,
            order(1045, 8, "open", 5.0),
        )
        .get("/v1/orders/1045", order(1045, 8, "open", 5.0))
        .say(
            "POST",
            "/v1/orders/1045/ship",
            None,
            200,
            order(1045, 8, "shipped", 5.0),
        )
        .say(
            "POST",
            "/v1/orders/1042/ship",
            None,
            200,
            order(1042, 8, "shipped", 99.0),
        )
        .get("/v1/orders/1042", order(1042, 8, "shipped", 99.0))
        .say(
            "PATCH",
            "/v1/customers/7",
            json!({ "name": "Ada L." }),
            200,
            customer(7, "Ada L."),
        )
        .say("DELETE", "/v1/orders/1041", None, 204, None)
        .say(
            "GET",
            "/v1/orders/1041",
            None,
            404,
            json!({ "error": "not_found" }),
        );
    traffic
}

#[tokio::test]
async fn what_was_recorded_is_answered_by_a_world() {
    let learned = learned(&shop()).await;
    let names: Vec<&str> = learned
        .files
        .iter()
        .map(|file| file.name.as_str())
        .collect();
    assert_eq!(names, ["api.yaml", "api.openapi.yaml", "api.records.yaml"]);
    let all = shop().0.len();
    assert_eq!(
        learned.report.replayed(),
        (all, all),
        "{:#?}",
        learned.report
    );
    assert_eq!(
        learned.report.remembered(),
        all - 1,
        "{:#?}",
        learned.report
    );

    let search = operation(&learned, "GET", "/v1/search");
    assert_eq!(search.answered_by, AnsweredBy::Recording);
    assert_eq!(search.reason.as_deref(), Some("it is about no record"));

    let entities = &learned.report.apis[0].entities;
    let order = entities
        .iter()
        .find(|entity| entity.name == "Order")
        .unwrap();
    assert_eq!(
        (order.key.as_str(), order.records),
        ("id", 4),
        "1045 was made while recording"
    );
    assert_eq!(order.links["customer"], "Customer");
}

#[tokio::test]
async fn a_client_that_does_something_else_finds_what_it_did() {
    let learned = learned(&shop()).await;
    let (_dir, api) = served(&learned).await;

    let sent = json!({ "customer": { "id": 7 }, "total": 8.5, "status": "open" });
    let (status, made) = ask(&api, "POST", "/v1/orders", Some(sent)).await;
    assert_eq!(status, 201);
    assert_eq!(made["customer"], json!({ "id": 7, "name": "Ada" }));
    let path = format!("/v1/orders/{}", made["id"]);
    assert_eq!(ask(&api, "GET", &path, None).await, (200, made.clone()));

    let (_, theirs) = ask(&api, "GET", "/v1/customers/7/orders", None).await;
    assert_eq!(theirs.as_array().unwrap().len(), 3, "{theirs}");
    let (_, all) = ask(&api, "GET", "/v1/orders?limit=2", None).await;
    assert_eq!(all["total"], 5);
    assert_eq!(
        all["data"][0],
        json!({ "id": 1041, "status": "paid", "total": 12.5 })
    );

    let (_, shipped) = ask(&api, "POST", &format!("{path}/ship"), None).await;
    assert_eq!(shipped["status"], "shipped");
    assert_eq!(ask(&api, "GET", &path, None).await.1["status"], "shipped");

    ask(
        &api,
        "PATCH",
        "/v1/customers/7",
        Some(json!({ "name": "Ada K." })),
    )
    .await;
    assert_eq!(ask(&api, "GET", "/v1/me", None).await.1["name"], "Ada K.");
    assert_eq!(
        ask(&api, "GET", &path, None).await.1["customer"]["name"],
        "Ada K."
    );

    assert_eq!(ask(&api, "DELETE", &path, None).await.0, 204);
    assert_eq!(
        ask(&api, "GET", &path, None).await,
        (404, json!({ "error": "not_found" }))
    );
}

#[tokio::test]
async fn a_word_is_a_key_where_the_answer_says_so() {
    let mut traffic = Traffic::default();
    for (slug, price) in [("red-shoe", 9.5), ("blue-hat", 12.0), ("bag", 3.0)] {
        traffic.get(
            &format!("/products/{slug}"),
            json!({ "slug": slug, "price": price }),
        );
    }
    traffic
        .get(
            "/products/featured",
            json!({ "title": "This week", "items": ["bag"] }),
        )
        .say(
            "GET",
            "/products/gone",
            None,
            404,
            json!({ "error": "no such product" }),
        );
    let learned = learned(&traffic).await;
    let one = operation(&learned, "GET", "/products/{product_slug}");
    assert_eq!(
        (one.answered_by, one.requests, one.right),
        (AnsweredBy::World, 4, 4)
    );
    let featured = operation(&learned, "GET", "/products/featured");
    assert_eq!(featured.answered_by, AnsweredBy::Recording);

    let (_dir, api) = served(&learned).await;
    assert_eq!(
        ask(&api, "GET", "/products/bag", None).await.1["price"],
        3.0
    );
    assert_eq!(
        ask(&api, "GET", "/products/featured", None).await.1["title"],
        "This week"
    );
    assert_eq!(
        ask(&api, "GET", "/products/other", None).await,
        (404, json!({ "error": "no such product" }))
    );
}

#[tokio::test]
async fn a_record_belongs_to_what_its_path_says() {
    let mut traffic = Traffic::default();
    for id in 1..=3 {
        traffic.get(
            &format!("/users/{id}"),
            json!({ "id": id, "name": format!("u{id}") }),
        );
        let theirs: Vec<JsonValue> = (0..2)
            .map(|n| json!({ "id": id * 10 + n, "title": format!("t{id}{n}") }))
            .collect();
        traffic.get(&format!("/users/{id}/posts"), theirs.into());
    }
    traffic
        .say(
            "POST",
            "/users/2/posts",
            json!({ "title": "new" }),
            201,
            json!({ "id": 77, "title": "new" }),
        )
        .get(
            "/users/2/posts",
            json!([
                { "id": 20, "title": "t20" }, { "id": 21, "title": "t21" }, { "id": 77, "title": "new" }
            ]),
        );
    let learned = learned(&traffic).await;
    let all = traffic.0.len();
    assert_eq!(learned.report.remembered(), all, "{:#?}", learned.report);
    assert_eq!(
        learned.report.replayed(),
        (all, all),
        "{:#?}",
        learned.report
    );

    let (_dir, api) = served(&learned).await;
    let (_, made) = ask(
        &api,
        "POST",
        "/users/3/posts",
        Some(json!({ "title": "x" })),
    )
    .await;
    assert_eq!(
        made.as_object().unwrap().len(),
        2,
        "whose it is does not show: {made}"
    );
    let (_, theirs) = ask(&api, "GET", "/users/3/posts", None).await;
    assert_eq!(theirs.as_array().unwrap().last(), Some(&made));
    assert_eq!(
        ask(&api, "GET", "/users/1/posts", None)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn an_answer_that_a_world_would_get_wrong_is_the_recorded_one() {
    let mut traffic = Traffic::default();
    let items: Vec<JsonValue> = (1..=6)
        .map(|id| json!({ "id": id, "name": format!("n{id}") }))
        .collect();
    traffic.get("/items", items.clone().into());
    // Nothing says what a search looks at.
    traffic.get("/items?search=zz", json!([items[4], items[1]]));
    traffic.get("/items/3", items[2].clone());
    let learned = learned(&traffic).await;
    let mut lists = learned.report.apis[0]
        .operations
        .iter()
        .filter(|held| held.does == "list");
    let (plain, searched) = (lists.next().unwrap(), lists.next().unwrap());
    assert_eq!(
        (plain.answered_by, plain.query.len()),
        (AnsweredBy::World, 0)
    );
    assert_eq!(searched.answered_by, AnsweredBy::Recording);
    assert_eq!(
        searched.reason.as_deref(),
        Some("4 more records came than it showed")
    );

    let (_dir, api) = served(&learned).await;
    assert_eq!(
        ask(&api, "GET", "/items?search=zz", None).await.1,
        json!([items[4], items[1]])
    );
}

#[tokio::test]
async fn a_list_that_says_it_has_more_is_filled_up() {
    let mut traffic = Traffic::default();
    let track = |id: i64| json!({ "id": id, "title": format!("Track {id}"), "seconds": 100 + id });
    let page: Vec<JsonValue> = (1..=20).map(track).collect();
    traffic.get(
        "/tracks",
        json!({ "items": page, "page": 1, "pages": 5, "total": 93 }),
    );
    traffic.get("/tracks/4", track(4));
    let learned = learned(&traffic).await;
    assert_eq!(learned.report.remembered(), 2, "{:#?}", learned.report);

    let (_dir, api) = served(&learned).await;
    let (_, last) = ask(&api, "GET", "/tracks?page=5", None).await;
    assert_eq!(
        (&last["page"], &last["pages"], &last["total"]),
        (&5.into(), &5.into(), &93.into())
    );
    let shown = last["items"].as_array().unwrap();
    assert_eq!(shown.len(), 13);
    for track in shown {
        let seconds = track["seconds"].as_i64().unwrap();
        assert!((101..=120).contains(&seconds), "{track}");
    }
    let (_, first) = ask(&api, "GET", "/tracks", None).await;
    assert_eq!(
        first["items"],
        JsonValue::from((1..=20).map(track).collect::<Vec<_>>())
    );
}

#[tokio::test]
async fn two_apis_are_two_and_what_a_page_is_made_of_is_none() {
    let mut traffic = Traffic::default();
    traffic
        .get(
            "https://api.shop.example/users/1",
            json!({ "id": 1, "name": "Ada" }),
        )
        .get(
            "https://auth.example.com/users/9",
            json!({ "id": 9, "mail": "ada@example.com" }),
        )
        .say("GET", "https://cdn.example.net/app.js", None, 200, None);
    traffic.0[2].response.headers[0].1 = "text/javascript".to_string();
    let learned = learned(&traffic).await;
    assert_eq!(learned.report.assets, 1);
    let names: Vec<&str> = learned
        .report
        .apis
        .iter()
        .map(|api| api.name.as_str())
        .collect();
    assert_eq!(names, ["shop", "example"]);
    let of = |at: usize| learned.report.apis[at].entities[0].name.clone();
    assert_ne!(of(0), of(1), "they share one world: {:#?}", learned.report);
    let (_dir, _) = served(&learned).await;

    let options = LearnOptions {
        hosts: vec!["*.shop.example".to_string()],
        name: Some("store".to_string()),
    };
    let one = learn(&traffic.0, &options).await.unwrap();
    assert_eq!(one.report.apis.len(), 1);
    assert_eq!(one.files[0].name, "store.yaml");
}

#[tokio::test]
async fn a_file_shows_whether_somebody_changed_it() {
    let learned = learned(&shop()).await;
    let text = text_of(&learned, "api.records.yaml");
    assert!(is_untouched(&text));
    assert!(!is_untouched(&text.replace("Alan", "Allan")));
    assert!(!is_untouched("mocks: []\n"));
}
