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
    AnsweredBy, Language, LearnOptions, Learned, LearnedOperation, learn,
};
use ferrimock::types::MockRequest;
use http::{HeaderMap, Method};
use proptest::prelude::*;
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
            body: answer.map_or_default(ToString::to_string),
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
    learn(std::slice::from_ref(&traffic.0), &LearnOptions::default())
        .await
        .unwrap()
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
    assert_eq!(names, ["records.ts", "seed.json", "handlers.ts"]);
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
        domains: vec!["shop.example".to_string()],
        name: Some("store".to_string()),
        language: Language::Yaml,
    };
    let one = learn(std::slice::from_ref(&traffic.0), &options)
        .await
        .unwrap();
    assert_eq!(one.report.apis.len(), 1);
    let names = one.files.iter().map(|file| file.name.as_str());
    assert_eq!(
        names.collect::<Vec<_>>(),
        ["store.records.yaml", "store.yaml"]
    );
}

/// The files of several servers are in one folder, where an id is for one mock.
#[tokio::test]
async fn what_two_servers_said_is_all_there() {
    let mut traffic = Traffic::default();
    for host in ["one.example.com", "two.example.org"] {
        traffic.get(&format!("https://{host}/health"), json!(host));
    }
    let options = LearnOptions {
        language: Language::Yaml,
        ..LearnOptions::default()
    };
    let learned = learn(std::slice::from_ref(&traffic.0), &options)
        .await
        .unwrap();
    let mut ids = std::collections::BTreeSet::new();
    let mut mocks = 0;
    for file in &learned.files {
        let written = std::str::from_utf8(&file.content).unwrap();
        for id in written.lines().filter(|line| line.starts_with("- id:")) {
            mocks += 1;
            assert!(ids.insert(id.to_string()), "{id} is there twice");
        }
    }
    assert_eq!(mocks, 2, "{ids:?}");
}

#[tokio::test]
async fn numbers_in_common_do_not_make_two_things_one() {
    let mut traffic = Traffic::default();
    let user = |id: i64| json!({ "id": id, "name": format!("u{id}"), "score": id % 3 });
    let post = |id: i64| json!({ "userId": 1, "id": id, "title": format!("p{id}"), "body": "b" });
    let todo = |id: i64| json!({ "userId": 1, "id": id, "title": format!("t{id}"), "done": false });
    traffic
        .get("/users", (1..=5).map(user).collect())
        .get("/users/1", user(1))
        .get("/posts/1", post(1))
        .get("/posts?userId=1", (1..=4).map(post).collect())
        .get("/users/1/todos", (1..=4).map(todo).collect())
        .get("/todos/3", todo(3))
        .get(
            "/albums/1/photos",
            json!([{ "albumId": 1, "id": 1, "url": "https://example.com/1" }]),
        )
        .say("DELETE", "/posts/1", None, 200, json!({}))
        .say("PUT", "/posts/2", json!({ "title": "x" }), 200, {
            let mut kept = post(2);
            kept["title"] = "x".into();
            kept
        });
    let learned = learned(&traffic).await;
    let all = traffic.0.len();
    assert_eq!(learned.report.remembered(), all, "{}", summary(&learned));
    assert_eq!(
        learned.report.replayed(),
        (all, all),
        "{}",
        summary(&learned)
    );
    for entity in &learned.report.apis[0].entities {
        let links: Vec<&str> = entity.links.values().map(String::as_str).collect();
        match entity.name.as_str() {
            "Post" | "Todo" => assert_eq!(links, ["User"], "{}", entity.name),
            _ => assert!(links.is_empty(), "{}: {links:?}", entity.name),
        }
    }

    let (_dir, api) = served(&learned).await;
    assert_eq!(
        ask(&api, "DELETE", "/posts/3", None).await,
        (200, json!({}))
    );
    assert_eq!(ask(&api, "GET", "/posts/3", None).await.0, 404);
    let (_, put) = ask(&api, "PUT", "/posts/4", Some(json!({ "title": "y" }))).await;
    assert_eq!((&put["title"], &put["body"]), (&"y".into(), &"b".into()));
}

#[tokio::test]
async fn one_is_found_by_its_number_and_by_its_name() {
    let mut traffic = Traffic::default();
    let kind = |id: i64, name: &str| json!({ "id": id, "name": name, "power": id * 7 });
    let repo = |name: &str| json!({ "id": 5, "name": name, "stars": 9, "owner": { "login": "acme", "id": 3 } });
    traffic
        .get("/api/v2/type/3", kind(3, "flying"))
        .get("/api/v2/type/electric", kind(13, "electric"))
        .get("/repos/acme/one", repo("one"))
        .get("/repos/acme/two", repo("two"))
        .get(
            "/repos/acme/log/issues",
            json!([{ "id": 900, "number": 1, "title": "broken" }]),
        );
    let learned = learned(&traffic).await;
    assert_eq!(learned.report.remembered(), 5, "{}", summary(&learned));
    operation(&learned, "GET", "/repos/{repo_owner}/{repoName}/issues");

    let (_dir, api) = served(&learned).await;
    for path in ["/api/v2/type/3", "/api/v2/type/flying"] {
        assert_eq!(ask(&api, "GET", path, None).await, (200, kind(3, "flying")));
    }
    assert_eq!(ask(&api, "GET", "/api/v2/type/water", None).await.0, 404);
}

#[tokio::test]
async fn a_state_leads_where_it_was_seen_to() {
    let bill = |id: i64, status: &str| json!({ "id": id, "sum": id * 10, "status": status });
    let refused = json!({ "error": "wrong_state" });
    let mut traffic = Traffic::default();
    traffic
        .get(
            "/bills",
            json!([
                bill(1, "open"),
                bill(2, "open"),
                bill(3, "paid"),
                bill(4, "void")
            ]),
        )
        .get("/bills/1", bill(1, "open"))
        .say("POST", "/bills/1/pay", None, 200, bill(1, "paid"))
        .say("POST", "/bills/1/pay", None, 409, refused.clone())
        .say("POST", "/bills/1/refund", None, 200, bill(1, "refunded"))
        .say("POST", "/bills/2/void", None, 200, bill(2, "void"))
        .say("POST", "/bills/4/pay", None, 409, refused.clone())
        .say("POST", "/bills", json!({ "sum": 50 }), 201, bill(5, "open"));
    for language in [Language::TypeScript, Language::Yaml] {
        let options = LearnOptions {
            language,
            ..LearnOptions::default()
        };
        let learned = learn(std::slice::from_ref(&traffic.0), &options)
            .await
            .unwrap();
        let all = traffic.0.len();
        assert_eq!(
            learned.report.replayed(),
            (all, all),
            "{}",
            summary(&learned)
        );
        assert_eq!(learned.report.remembered(), all, "{}", summary(&learned));
        let [machine] = learned.report.apis[0].machines.as_slice() else {
            panic!("{:#?}", learned.report);
        };
        assert_eq!(machine.field, "Bill.status");
        assert_eq!(
            machine.states,
            json!({ "open": { "pay": "paid", "void": "void" }, "paid": { "refund": "refunded" }, "void": {}, "refunded": {} })
        );
        assert_eq!(machine.refused, ["pay in paid", "pay in void"]);
        assert!(machine.guessed.contains(&"refund in open".to_string()));

        let (_dir, api) = served(&learned).await;
        assert_eq!(
            ask(&api, "POST", "/bills/3/pay", None).await,
            (409, refused.clone())
        );
        let (status, back) = ask(&api, "POST", "/bills/3/refund", None).await;
        assert_eq!((status, &back["status"]), (200, &"refunded".into()));
        let (_, made) = ask(&api, "POST", "/bills", Some(json!({ "sum": 1 }))).await;
        assert_eq!(made["status"], "open", "that is where one starts");
    }
}

#[tokio::test]
async fn what_happened_between_two_recordings_is_nobodys_mistake() {
    let note = |id: i64, text: &str| json!({ "id": id, "text": text });
    let mut first = Traffic::default();
    first
        .get("/notes", json!([note(1, "one"), note(2, "two")]))
        .get("/notes/1", note(1, "one"))
        .get("/status", json!({ "up": 1 }));
    // By then one is gone, one is there, and one has changed.
    let mut second = Traffic::default();
    second
        .get("/notes", json!([note(2, "zwei"), note(3, "three")]))
        .say("DELETE", "/notes/3", None, 204, None)
        .say("GET", "/notes/3", None, 404, json!({ "error": "gone" }))
        .get("/status", json!({ "up": 2 }));
    for held in &mut second.0 {
        held.timestamp += jiff::SignedDuration::from_hours(24);
    }
    // In whatever order they are given.
    let learned = learn(&[second.0, first.0], &LearnOptions::default())
        .await
        .unwrap();
    assert_eq!(learned.report.remembered(), 5, "{}", summary(&learned));
    assert_eq!(learned.report.replayed(), (6, 6), "{}", summary(&learned));

    let (_dir, api) = served(&learned).await;
    let (_, all) = ask(&api, "GET", "/notes", None).await;
    assert_eq!(
        all,
        json!([note(1, "one"), note(2, "two"), note(3, "three")])
    );
    assert_eq!(ask(&api, "GET", "/status", None).await.1["up"], 2);
}

#[tokio::test]
async fn without_a_refusal_there_are_no_rules() {
    let learned = learned(&shop()).await;
    assert!(learned.report.apis[0].machines.is_empty());
    assert!(text_of(&learned, "handlers.ts").contains(r#"ship: { set: { status: "shipped""#));
}

#[tokio::test]
async fn what_is_written_is_what_somebody_would_write() {
    let learned = learned(&shop()).await;
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/learned");
    if std::env::var_os("UPDATE_DOCS").is_some() {
        std::fs::create_dir_all(&folder).unwrap();
        write(&folder, &learned);
    }
    for file in &learned.files {
        let known = std::fs::read(folder.join(&file.name)).unwrap_or_default();
        assert!(
            known == file.content,
            "{} is otherwise: UPDATE_DOCS=1 writes it anew\n{}",
            file.name,
            String::from_utf8_lossy(&file.content)
        );
    }
}

/// What did not go as it should.
fn summary(learned: &Learned) -> String {
    let mut lines = Vec::new();
    for held in learned.report.apis.iter().flat_map(|api| &api.operations) {
        if held.right < held.requests || held.reason.is_some() {
            lines.push(format!(
                "{} {} {:?}: {} of {}, {:?}",
                held.method, held.path, held.query, held.right, held.requests, held.reason
            ));
        }
    }
    lines.join("\n")
}

/// How an API writes what it says.
#[derive(Debug, Clone, Copy)]
struct Style {
    /// `0`: numbers. `1`: `cus_3fA9..`. `2`: UUIDs.
    key: u8,
    /// `0`: a bare list. `1`: `data` and `total`. `2`: `items` and what page it is.
    list: u8,
    /// Whether one record is in a `data` as well.
    wrapped: bool,
    camel: bool,
    /// Whether a ticket has its person in it, or only the key.
    embedded: bool,
    page: usize,
}

/// A small API as anybody writes one, with people and their tickets.
#[derive(Clone)]
struct Server {
    style: Style,
    people: Vec<JsonValue>,
    tickets: Vec<JsonValue>,
    made: u64,
}

impl Server {
    fn new(style: Style, people: usize, tickets: usize) -> Self {
        let mut server = Self {
            style,
            people: Vec::new(),
            tickets: Vec::new(),
            made: 0,
        };
        for n in 0..people {
            let id = server.key("per");
            server.people.push(json!({
                "id": id, "name": format!("Person {n}"), "admin": n % 2 == 0,
            }));
        }
        for n in 0..tickets {
            let owner = server.people[n * 7 % people]["id"].clone();
            let state = ["open", "closed", "waiting"][n % 3];
            server.add(
                &json!({ "title": format!("Ticket {n}"), "state": state }),
                &owner,
            );
        }
        server
    }

    fn key(&mut self, prefix: &str) -> JsonValue {
        self.made += 1;
        let mixed = self.made.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        match self.style.key {
            0 => (1000 + self.made).into(),
            1 => format!("{prefix}_{:x}a{}", mixed >> 24, self.made).into(),
            _ => uuid::Uuid::from_u64_pair(mixed, mixed.rotate_left(17))
                .to_string()
                .into(),
        }
    }

    fn field(&self, snake: &str, camel: &str) -> String {
        if self.style.camel { camel } else { snake }.to_string()
    }

    fn owner_field(&self) -> String {
        if self.style.embedded {
            "person".to_string()
        } else {
            self.field("person_id", "personId")
        }
    }

    fn add(&mut self, sent: &JsonValue, owner: &JsonValue) -> JsonValue {
        let id = self.key("tic");
        let (owner_field, created) = (self.owner_field(), self.field("created_at", "createdAt"));
        let ticket = json!({
            "id": id,
            "title": sent["title"],
            "state": sent.get("state").cloned().unwrap_or("open".into()),
            owner_field: owner,
            created: format!("2026-10-{:02}T08:00:00Z", self.made % 28 + 1),
        });
        self.tickets.push(ticket.clone());
        ticket
    }

    fn shown(&self, ticket: &JsonValue) -> JsonValue {
        let mut ticket = ticket.clone();
        if self.style.embedded {
            let field = self.owner_field();
            let owner = self
                .people
                .iter()
                .find(|person| person["id"] == ticket[&field])
                .unwrap();
            ticket[&field] = json!({ "id": owner["id"], "name": owner["name"] });
        }
        ticket
    }

    fn one(&self, record: JsonValue) -> JsonValue {
        if self.style.wrapped {
            json!({ "data": record })
        } else {
            record
        }
    }

    fn list(&self, all: &[JsonValue], page: usize) -> JsonValue {
        let size = self.style.page;
        let shown: Vec<&JsonValue> = all.iter().skip((page - 1) * size).take(size).collect();
        match self.style.list {
            0 => all.into(),
            1 => json!({ "data": shown, "total": all.len(), "has_more": page * size < all.len() }),
            _ => json!({
                "items": shown,
                "meta": { "page": page, "total_pages": all.len().div_ceil(size), "total": all.len() },
            }),
        }
    }

    fn missing() -> (u16, Option<JsonValue>) {
        (
            404,
            Some(json!({ "code": "missing", "message": "There is none." })),
        )
    }

    fn ask(
        &mut self,
        method: &str,
        url: &str,
        sent: Option<&JsonValue>,
    ) -> (u16, Option<JsonValue>) {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let page = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("page="))
            .map_or(1, |page| page.parse().unwrap());
        let path: Vec<&str> = path.trim_start_matches("/api/").split('/').collect();
        let is = |record: &JsonValue, key: &str| key_of(record) == key;
        match (method, path.as_slice()) {
            ("GET", ["people"]) => (200, Some(self.list(&self.people, page))),
            ("GET", ["people", key]) => match self.people.iter().find(|one| is(one, key)) {
                Some(person) => (200, Some(self.one(person.clone()))),
                None => Self::missing(),
            },
            ("GET", ["people", key, "tickets"]) => {
                let field = self.owner_field();
                let theirs: Vec<JsonValue> = self
                    .tickets
                    .iter()
                    .filter(|ticket| is(&json!({ "id": ticket[&field] }), key))
                    .map(|ticket| self.shown(ticket))
                    .collect();
                (200, Some(self.list(&theirs, page)))
            }
            ("GET", ["tickets"]) => {
                let state = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("state="));
                let all: Vec<JsonValue> = self
                    .tickets
                    .iter()
                    .filter(|ticket| state.is_none_or(|state| ticket["state"] == state))
                    .map(|ticket| self.shown(ticket))
                    .collect();
                (200, Some(self.list(&all, page)))
            }
            ("POST", ["tickets"]) => {
                let field = self.owner_field();
                let sent = sent.unwrap();
                let owner = match &sent[&field] {
                    JsonValue::Object(owner) => owner["id"].clone(),
                    owner => owner.clone(),
                };
                let made = self.add(sent, &owner);
                (201, Some(self.one(self.shown(&made))))
            }
            (_, ["tickets", key, rest @ ..]) => {
                let Some(at) = self.tickets.iter().position(|one| is(one, key)) else {
                    return Self::missing();
                };
                match (method, rest) {
                    ("DELETE", []) => {
                        self.tickets.remove(at);
                        return (204, None);
                    }
                    ("PATCH", []) => {
                        for (name, value) in sent.unwrap().as_object().unwrap() {
                            self.tickets[at][name] = value.clone();
                        }
                    }
                    ("POST", ["close"]) => self.tickets[at]["state"] = "closed".into(),
                    _ => {}
                }
                (200, Some(self.one(self.shown(&self.tickets[at]))))
            }
            _ => panic!("{method} {url}"),
        }
    }
}

fn key_of(record: &JsonValue) -> String {
    let id = &record["id"];
    id.as_str().map_or_else(|| id.to_string(), str::to_string)
}

/// What a client does next. Numbers are picked from what it knows by then.
#[derive(Debug, Clone, Copy)]
enum Step {
    People(usize),
    Person(usize),
    TicketsOf(usize),
    Tickets(usize),
    InState(usize),
    Ticket(usize),
    Nothing,
    Open(usize),
    Rename(usize),
    Close(usize),
    Remove(usize),
}

/// The same request to two servers that do not give the same keys.
fn request(
    server: &Server,
    step: Step,
    by: usize,
) -> Option<(&'static str, String, Option<JsonValue>)> {
    let key = |of: &[JsonValue], n: usize| {
        let id = &of.get(n % of.len().max(1))?["id"];
        Some(id.as_str().map_or_else(|| id.to_string(), str::to_string))
    };
    let page = |n: usize, of: usize| match server.style.list {
        0 => String::new(),
        _ => format!("?page={}", n % of.div_ceil(server.style.page).max(1) + 1),
    };
    let (people, tickets) = (&server.people, &server.tickets);
    Some(match step {
        Step::People(n) => ("GET", format!("/api/people{}", page(n, people.len())), None),
        Step::Person(n) => ("GET", format!("/api/people/{}", key(people, n)?), None),
        Step::TicketsOf(n) => (
            "GET",
            format!("/api/people/{}/tickets", key(people, n)?),
            None,
        ),
        Step::Tickets(n) => (
            "GET",
            format!("/api/tickets{}", page(n, tickets.len())),
            None,
        ),
        Step::InState(n) => {
            let state = ["open", "closed", "waiting"][n % 3];
            ("GET", format!("/api/tickets?state={state}"), None)
        }
        Step::Ticket(n) => ("GET", format!("/api/tickets/{}", key(tickets, n)?), None),
        Step::Nothing => {
            let none = [
                "99999999",
                "tic_00000a0",
                "00000000-0000-4000-8000-000000000000",
            ];
            (
                "GET",
                format!("/api/tickets/{}", none[server.style.key as usize]),
                None,
            )
        }
        Step::Open(n) => {
            let owner = &people[n % people.len()];
            let owner = if server.style.embedded {
                json!({ "id": owner["id"] })
            } else {
                owner["id"].clone()
            };
            let sent = json!({ "title": format!("New {by}"), "state": "open", server.owner_field(): owner });
            ("POST", "/api/tickets".to_string(), Some(sent))
        }
        Step::Rename(n) => (
            "PATCH",
            format!("/api/tickets/{}", key(tickets, n)?),
            Some(json!({ "title": format!("Renamed {by}") })),
        ),
        Step::Close(n) => (
            "POST",
            format!("/api/tickets/{}/close", key(tickets, n)?),
            None,
        ),
        Step::Remove(n) => ("DELETE", format!("/api/tickets/{}", key(tickets, n)?), None),
    })
}

fn steps(length: std::ops::Range<usize>) -> impl Strategy<Value = Vec<Step>> {
    let n = || 0_usize..64;
    let step = prop_oneof![
        1 => n().prop_map(Step::People),
        1 => n().prop_map(Step::Person),
        1 => n().prop_map(Step::TicketsOf),
        3 => n().prop_map(Step::Tickets),
        1 => n().prop_map(Step::InState),
        3 => n().prop_map(Step::Ticket),
        1 => Just(Step::Nothing),
        2 => n().prop_map(Step::Open),
        1 => n().prop_map(Step::Rename),
        1 => n().prop_map(Step::Close),
        1 => n().prop_map(Step::Remove),
    ];
    proptest::collection::vec(step, length)
}

fn styles() -> impl Strategy<Value = Style> {
    (
        0_u8..3,
        0_u8..3,
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        2_usize..8,
    )
        .prop_map(|(key, list, wrapped, camel, embedded, page)| Style {
            key,
            list,
            wrapped,
            camel,
            embedded,
            page,
        })
}

/// A client that looks at everything first, as an application that starts does.
fn walk(server: &Server) -> Vec<Step> {
    let pages = |of: usize| {
        if server.style.list == 0 {
            1
        } else {
            of.div_ceil(server.style.page)
        }
    };
    let mut all: Vec<Step> = (0..pages(server.people.len())).map(Step::People).collect();
    all.extend((0..pages(server.tickets.len())).map(Step::Tickets));
    all.extend([Step::Person(0), Step::Ticket(0), Step::Nothing]);
    all.extend([
        Step::Open(0),
        Step::Rename(1),
        Step::Close(0),
        Step::Remove(2),
        Step::TicketsOf(0),
        Step::InState(0),
    ]);
    all
}

fn cases(usual: u32) -> u32 {
    let asked = std::env::var("PROPTEST_CASES").ok();
    asked.and_then(|asked| asked.parse().ok()).unwrap_or(usual)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: cases(48), ..ProptestConfig::default() })]

    /// What was learned from one client answers another one as the server would.
    #[test]
    fn a_learned_api_goes_on_as_the_server_would(
        in_code in any::<bool>(),
        style in styles(),
        people in 1_usize..9,
        more in 1_usize..24,
        recorded in steps(0..40),
        next in steps(1..40),
    ) {
        // A page has to be full once for anybody to know how long it is.
        let start = Server::new(style, people, (style.page + more).max(3));
        let mut server = start.clone();
        let mut traffic = Traffic::default();
        for (by, step) in walk(&start).into_iter().chain(recorded).enumerate() {
            let Some((method, url, sent)) = request(&server, step, by) else { continue };
            let (status, answer) = server.ask(method, &url, sent.as_ref());
            traffic.say(method, &url, sent, status, answer);
        }

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let language = if in_code { Language::TypeScript } else { Language::Yaml };
            let options = LearnOptions { language, ..LearnOptions::default() };
            let learned = learn(std::slice::from_ref(&traffic.0), &options).await.unwrap();
            let (right, all) = learned.report.replayed();
            prop_assert_eq!(right, all, "{}", summary(&learned));
            prop_assert_eq!(learned.report.remembered(), all, "{}", summary(&learned));

            // From the start again, with other requests.
            let (_dir, api) = served(&learned).await;
            let mut server = start.clone();
            let mut keys: Vec<(String, String)> = Vec::new();
            for (by, step) in next.into_iter().enumerate() {
                let Some((method, url, sent)) = request(&server, step, by) else { continue };
                let (status, answer) = server.ask(method, &url, sent.as_ref());
                let mut theirs = url.clone();
                for (known, given) in &keys {
                    theirs = theirs.replace(known, given);
                }
                let (given_status, given) = ask(&api, method, &theirs, sent).await;
                prop_assert_eq!(given_status, status, "{} {} as {}: {}", method, url, theirs, given);
                let Some(answer) = answer else { continue };
                let mut text = given.to_string();
                if matches!(step, Step::Open(_)) {
                    let id = |answer: &JsonValue| {
                        let id = answer.get("data").unwrap_or(answer)["id"].clone();
                        id.as_str().map_or_else(|| id.to_string(), str::to_string)
                    };
                    keys.push((id(&answer), id(&given)));
                }
                for (known, given) in &keys {
                    text = text.replace(given, known);
                }
                let mut given: JsonValue = serde_json::from_str(&text).unwrap();
                // Nobody can know when the other one made it.
                let mut answer = answer;
                for said in [&mut given, &mut answer] {
                    without_times(said);
                }
                prop_assert_eq!(given, answer, "{} {} as {}", method, url, theirs);
            }
            Ok(())
        })?;
    }
}

fn without_times(value: &mut JsonValue) {
    match value {
        JsonValue::Object(fields) => {
            fields.shift_remove("created_at");
            fields.shift_remove("createdAt");
            fields.values_mut().for_each(without_times);
        }
        JsonValue::Array(items) => items.iter_mut().for_each(without_times),
        _ => {}
    }
}
