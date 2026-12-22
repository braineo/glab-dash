use glab_api::{GitLabClient, PageAsk, Walk};
use glab_core::domain::ItemRef;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

struct Script(std::sync::Mutex<std::vec::IntoIter<Value>>);

impl Script {
    fn new(pages: Vec<Value>) -> Self {
        Script(std::sync::Mutex::new(pages.into_iter()))
    }
}

impl Respond for Script {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        let body = self
            .0
            .lock()
            .unwrap()
            .next()
            .expect("more GraphQL requests than scripted pages");
        ResponseTemplate::new(200).set_body_json(body)
    }
}

fn work_item(iid: &str) -> Value {
    json!({
        "id": format!("gid://gitlab/WorkItem/{iid}"),
        "iid": iid,
        "title": format!("issue {iid}"),
        "state": "OPEN",
        "author": null,
        "createdAt": "2026-01-01T00:00:00Z",
        "updatedAt": "2026-01-02T00:00:00Z",
        "closedAt": null,
        "webUrl": format!("https://gitlab.test/g/p/-/issues/{iid}"),
        "reference": format!("g/p#{iid}"),
        "widgets": [],
    })
}

fn work_item_page(nodes: &[Value], next: Option<&str>) -> Value {
    json!({
        "data": { "namespace": { "workItems": {
            "nodes": nodes,
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
        }}}
    })
}

async fn mock_graphql(pages: Vec<Value>) -> (MockServer, GitLabClient) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(Script::new(pages))
        .mount(&server)
        .await;
    let client = GitLabClient::new(&server.uri(), "token").unwrap();
    (server, client)
}

#[tokio::test]
async fn follows_the_cursor_to_the_last_page() {
    let (server, client) = mock_graphql(vec![
        work_item_page(&[work_item("1"), work_item("2")], Some("cursor-1")),
        work_item_page(&[work_item("3")], None),
    ])
    .await;

    let issues = client
        .find_issues(&[ItemRef::issue("g/p", "1")])
        .await
        .unwrap();

    assert_eq!(
        issues.iter().map(|i| i.iid.as_str()).collect::<Vec<_>>(),
        ["1", "2", "3"]
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn resumes_from_the_cursor_the_previous_page_returned() {
    let (server, client) = mock_graphql(vec![
        work_item_page(&[work_item("1")], Some("cursor-1")),
        work_item_page(&[], None),
    ])
    .await;

    client
        .find_issues(&[ItemRef::issue("g/p", "1")])
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let vars = |r: &Request| r.body_json::<Value>().unwrap()["variables"].clone();
    assert_eq!(vars(&requests[0])["after"], Value::Null);
    assert_eq!(vars(&requests[1])["after"], "cursor-1");
}

#[tokio::test]
async fn stops_when_the_connection_is_absent() {
    let (_server, client) = mock_graphql(vec![json!({ "data": { "project": null } })]).await;

    let mrs = client
        .find_mrs(&[ItemRef::merge_request("g/gone", "1")])
        .await
        .unwrap();

    assert!(mrs.is_empty());
}

#[tokio::test]
async fn deduplicates_across_namespaces() {
    let (_server, client) = mock_graphql(vec![
        work_item_page(&[work_item("1"), work_item("2")], None),
        work_item_page(&[work_item("2"), work_item("3")], None),
    ])
    .await;

    let issues = client
        .find_issues(&[ItemRef::issue("g/a", "1"), ItemRef::issue("g/b", "1")])
        .await
        .unwrap();

    // The two walks run concurrently, so either may get the first page.
    let mut iids: Vec<_> = issues.iter().map(|i| i.iid.as_str()).collect();
    iids.sort_unstable();
    assert_eq!(iids, ["1", "2", "3"]);
}

#[tokio::test]
async fn top_level_errors_fail_the_call() {
    let (_server, client) = mock_graphql(vec![json!({
        "data": null,
        "errors": [{ "message": "Field 'weight' doesn't exist" }],
    })])
    .await;

    let err = client
        .find_issues(&[ItemRef::issue("g/p", "1")])
        .await
        .unwrap_err();

    assert!(
        err.to_string().contains("Field 'weight' doesn't exist"),
        "{err}"
    );
}

#[tokio::test]
async fn mutation_errors_fail_the_call() {
    let (_server, client) = mock_graphql(vec![json!({
        "data": { "workItemUpdate": {
            "errors": ["Status is not available", "Iteration is not in the cadence"],
            "workItem": null,
        }}
    })])
    .await;

    let err = client
        .update_issue_status("gid://gitlab/WorkItem/1", "gid://gitlab/Status/9")
        .await
        .unwrap_err();

    assert_eq!(
        err.to_string(),
        "Status is not available, Iteration is not in the cadence"
    );
}

#[tokio::test]
async fn retries_a_page_the_transport_failed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(ResponseTemplate::new(502))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(work_item_page(&[work_item("1")], None)),
        )
        .mount(&server)
        .await;
    let client = GitLabClient::new(&server.uri(), "token").unwrap();

    let issues = client
        .find_issues(&[ItemRef::issue("g/p", "1")])
        .await
        .unwrap();

    assert_eq!(issues.len(), 1);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

async fn issue_from(work_item: Value) -> glab_core::domain::Issue {
    let (_server, client) = mock_graphql(vec![work_item_page(&[work_item], None)]).await;
    client
        .find_issues(&[ItemRef::issue("g/p", "1")])
        .await
        .unwrap()
        .pop()
        .expect("one issue")
}

fn base(widgets: &Value) -> Value {
    json!({
        "id": "gid://gitlab/WorkItem/42",
        "iid": "42",
        "title": "Ship the thing",
        "state": "OPEN",
        "author": { "id": 7, "username": "ada", "name": "Ada", "webUrl": "https://gitlab.test/ada" },
        "createdAt": "2026-01-01T09:00:00Z",
        "updatedAt": "2026-01-02T09:00:00Z",
        "closedAt": null,
        "webUrl": "https://gitlab.test/g/p/-/issues/42",
        "reference": "g/p#42",
        "widgets": widgets,
    })
}

#[tokio::test]
async fn folds_every_widget_onto_the_issue() {
    let issue = issue_from(base(&json!([
        { "assignees": { "nodes": [
            { "id": 1, "username": "ada", "name": "Ada", "webUrl": "https://gitlab.test/ada" }
        ]}},
        { "labels": { "nodes": [{ "title": "bug" }, { "title": "team::core" }] } },
        { "milestone": { "title": "v2" } },
        { "status": { "name": "In progress", "category": "in_progress" } },
        { "description": "the body" },
        { "iteration": {
            "id": "gid://gitlab/Iteration/3", "title": "Sprint 3",
            "startDate": "2026-01-01", "dueDate": "2026-01-14", "state": "current"
        }},
        { "weight": 5 },
    ])))
    .await;

    assert_eq!(issue.assignees.len(), 1);
    assert_eq!(issue.labels, ["bug", "team::core"]);
    assert_eq!(issue.milestone.as_ref().unwrap().title, "v2");
    assert_eq!(issue.status_name(), Some("In progress"));
    assert_eq!(issue.description.as_deref(), Some("the body"));
    let iteration = issue.iteration.as_ref().unwrap();
    assert_eq!(iteration.title.as_deref(), Some("Sprint 3"));
    assert_eq!(issue.weight, Some(5));
}

#[tokio::test]
async fn an_issue_with_no_widgets_set_keeps_its_own_fields() {
    let issue = issue_from(base(&json!([]))).await;

    assert_eq!(issue.iid, "42");
    assert_eq!(issue.title, "Ship the thing");
    assert_eq!(issue.reference, "g/p#42");
    assert!(issue.assignees.is_empty());
    assert_eq!(issue.labels, [] as [std::string::String; 0]);
    assert_eq!(issue.weight, None);
}

#[tokio::test]
async fn work_item_state_is_normalized_to_the_rest_spelling() {
    // `workItems` answers OPEN/CLOSED where the root `issues` query and the
    // database both use opened/closed.
    let opened = issue_from(base(&json!([]))).await;
    assert_eq!(opened.state, "opened");

    let mut closed_node = base(&json!([]));
    closed_node["state"] = json!("CLOSED");
    closed_node["closedAt"] = json!("2026-01-03T09:00:00Z");
    let closed = issue_from(closed_node).await;
    assert_eq!(closed.state, "closed");
    assert!(closed.closed_at.is_some());
}

fn updated_at_page(reference: &str) -> Value {
    json!({
        "nodes": [{ "reference": reference, "updatedAt": "2026-01-02T00:00:00Z" }],
        "pageInfo": { "hasNextPage": false, "endCursor": null },
    })
}

#[tokio::test]
async fn reads_updated_at_from_wherever_the_walk_keeps_its_connection() {
    let (server, client) = mock_graphql(vec![json!([
        { "data": { "namespace": { "workItems": updated_at_page("g/p#1") } } },
        { "data": { "issues": updated_at_page("g/p#2") } },
        { "data": { "project": { "mergeRequests": updated_at_page("g/p!3") } } },
        { "data": { "user": { "reviewRequestedMergeRequests": updated_at_page("g/p!4") } } },
        { "data": { "user": null } },
        { "data": null, "errors": [{ "message": "refused" }] },
    ])])
    .await;
    let reviewer = glab_api::UserMrRole::Reviewer;
    let asks = [
        Walk::Namespace("g".into()),
        Walk::Member("me".into()),
        Walk::MrProject("g/p".into()),
        Walk::MrMember("me".into(), reviewer),
        Walk::MrMember("gone".into(), reviewer),
        Walk::Member("refused".into()),
    ]
    .map(|walk| PageAsk {
        walk,
        open_only: false,
        updated_after: None,
        after: None,
    });

    let mut pages = client.list_pages(&asks).await;

    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let refused = pages.pop().unwrap().unwrap_err();
    assert!(refused.to_string().contains("refused"), "{refused}");
    let mut references = Vec::new();
    for page in pages {
        let (nodes, next) = page.unwrap();
        assert!(next.is_none());
        references.extend(nodes.into_iter().map(|(item, _)| item.reference()));
    }
    assert_eq!(references, ["g/p#1", "g/p#2", "g/p!3", "g/p!4"]);
}

#[tokio::test]
async fn finds_issues_by_asking_each_project_for_its_iids() {
    let (server, client) = mock_graphql(vec![work_item_page(&[work_item("1")], None)]).await;

    let asked = ["1", "2"].map(|iid| glab_core::domain::ItemRef::issue("g/p", iid));
    let found = client.find_issues(&asked).await.unwrap();

    assert_eq!(found.len(), 1, "the one GitLab no longer has is left out");
    let requests = server.received_requests().await.unwrap();
    let body: Value = requests[0].body_json().unwrap();
    assert_eq!(body["variables"]["path"], "g/p");
    assert_eq!(body["variables"]["iids"], json!(["1", "2"]));
}
