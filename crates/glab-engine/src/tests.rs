//! The engine against a GitLab that answers from a few lists, with no UI
//! and nothing on disk.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};

use glab_api::GitLabClient;
use glab_config::Config;
use glab_core::domain::{Issue, ItemKind, ItemRef, MergeRequest};

use crate::Engine;
use crate::db::Db;
use crate::store::Edit;

#[derive(Default)]
struct Gitlab {
    /// `WorkItemFields` nodes.
    issues: Vec<Value>,
    /// `MrFields` nodes.
    mrs: Vec<Value>,
    /// By group.
    iterations: HashMap<String, Vec<Value>>,
    /// A query answered with an error.
    broken: Option<&'static str>,
    /// Each query's name and variables, in the order asked.
    asked: Vec<(&'static str, Value)>,
}

const QUERIES: [&str; 9] = [
    "mergeRequestUpdate",
    "listChangedIssues",
    "listChangedMrs",
    "listWorkItems",
    "listAssignedIssues",
    "listProjectMrs",
    "listUserMrs",
    "listIterations",
    "fetchStatuses",
];

struct Fake(Arc<Mutex<Gitlab>>);

fn page(nodes: &[Value]) -> Value {
    json!({ "nodes": nodes, "pageInfo": { "hasNextPage": false, "endCursor": null } })
}

fn updated_at(node: &Value) -> DateTime<Utc> {
    node["updatedAt"].as_str().unwrap().parse().unwrap()
}

/// What a walk document lists of `nodes` for the project in `vars[path]`:
/// the named iids in full, or everything matching as reference and date.
fn select(nodes: &[Value], vars: &Value, path: &str) -> Vec<Value> {
    let project = vars[path].as_str().unwrap();
    let in_project = |n: &&Value| n["reference"].as_str().unwrap().starts_with(project);
    let mut nodes: Vec<&Value> = nodes.iter().filter(in_project).collect();
    nodes.sort_by_key(|n| updated_at(n));
    if let Some(iids) = vars["iids"].as_array() {
        assert!(iids.len() <= 100, "GitLab refuses more than 100 iids");
        let named = nodes.into_iter().filter(|n| iids.contains(&n["iid"]));
        return named.cloned().collect();
    }
    let after = vars["updatedAfter"]
        .as_str()
        .map(|at| at.parse::<DateTime<Utc>>().unwrap());
    let is_open = |n: &Value| {
        n["state"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .starts_with("open")
    };
    nodes
        .into_iter()
        .filter(|n| vars["state"].is_null() || is_open(n))
        .filter(|n| after.is_none_or(|after| updated_at(n) > after))
        .map(|n| json!({ "reference": n["reference"], "updatedAt": n["updatedAt"] }))
        .collect()
}

/// What changed after `vars[updatedAfter]`, anywhere, with nobody on it.
fn select_changed(nodes: &[Value], vars: &Value) -> Vec<Value> {
    let after: DateTime<Utc> = vars["updatedAfter"].as_str().unwrap().parse().unwrap();
    let mut changed: Vec<&Value> = nodes.iter().filter(|n| updated_at(n) > after).collect();
    changed.sort_by_key(|n| updated_at(n));
    let node = |n: &Value| {
        json!({
            "reference": n["reference"], "updatedAt": n["updatedAt"], "author": null,
            "assignees": { "nodes": [] }, "reviewers": { "nodes": [] },
        })
    };
    changed.into_iter().map(node).collect()
}

impl Respond for Fake {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut gitlab = self.0.lock().unwrap();
        if request.url.path().contains("/api/v4/") {
            return ResponseTemplate::new(200).set_body_json(json!([]));
        }
        let body: Value = request.body_json().unwrap();
        // Several queries in one request are answered in the order asked.
        let answer = match body.as_array() {
            Some(queries) => queries.iter().map(|query| gitlab.answer(query)).collect(),
            None => gitlab.answer(&body),
        };
        ResponseTemplate::new(200).set_body_json(answer)
    }
}

impl Gitlab {
    fn answer(&mut self, body: &Value) -> Value {
        let gitlab = self;
        let (query, vars) = (body["query"].as_str().unwrap(), &body["variables"]);
        let name = QUERIES
            .into_iter()
            .find(|name| query.contains(name))
            .unwrap();
        gitlab.asked.push((name, vars.clone()));
        if gitlab.broken == Some(name) {
            return json!({ "data": null, "errors": [{ "message": "broken" }] });
        }
        let data = match name {
            "listWorkItems" => {
                json!({ "namespace": { "workItems": page(&select(&gitlab.issues, vars, "path")) } })
            }
            "listProjectMrs" => {
                let mrs = select(&gitlab.mrs, vars, "projectPath");
                json!({ "project": { "mergeRequests": page(&mrs) } })
            }
            "mergeRequestUpdate" => {
                let iid = &vars["input"]["iid"];
                let mr = gitlab.mrs.iter_mut().find(|mr| mr["iid"] == *iid).unwrap();
                mr["state"] = json!("closed");
                mr["updatedAt"] = json!(LATER);
                json!({ "mergeRequestUpdate": { "errors": [], "mergeRequest": mr } })
            }
            "listChangedIssues" => json!({ "issues": page(&select_changed(&gitlab.issues, vars)) }),
            "listChangedMrs" => {
                json!({ "mergeRequests": page(&select_changed(&gitlab.mrs, vars)) })
            }
            "listAssignedIssues" => json!({ "issues": page(&[]) }),
            "listUserMrs" => json!({ "user": { "authoredMergeRequests": page(&[]) } }),
            "listIterations" => {
                let group = vars["path"].as_str().unwrap();
                let iterations = gitlab.iterations.get(group).cloned().unwrap_or_default();
                json!({ "group": { "iterations": page(&iterations) } })
            }
            _ => json!({ "namespace": null }),
        };
        json!({ "data": data })
    }
}

fn work_item(reference: &str, state: &str, updated_at: &str) -> Value {
    let iid = reference.rsplit_once('#').unwrap().1;
    json!({
        "id": format!("gid://gitlab/WorkItem/{iid}"),
        "iid": iid,
        "title": "an issue",
        "state": state,
        "author": null,
        "createdAt": "2026-01-01T00:00:00Z",
        "updatedAt": updated_at,
        "closedAt": null,
        "webUrl": "https://gitlab.test/issue",
        "reference": reference,
        "widgets": [],
    })
}

fn mr_node(iid: &str, state: &str, updated_at: &str) -> Value {
    let fixture = include_str!("../../glab-core/tests/mr_graphql_response.json");
    let mut node: Value = serde_json::from_str(fixture).unwrap();
    node["iid"] = json!(iid);
    node["id"] = json!(format!("gid://gitlab/MergeRequest/{iid}"));
    node["reference"] = json!(format!("g/p!{iid}"));
    node["state"] = json!(state);
    node["updatedAt"] = json!(updated_at);
    node
}

struct Lab {
    rt: Runtime,
    gitlab: Arc<Mutex<Gitlab>>,
    engine: Engine,
    _server: MockServer,
}

impl Lab {
    /// One team tracking `g/p`, unless `teams` says otherwise.
    fn new(teams: Option<Value>) -> Self {
        let rt = Runtime::new().unwrap();
        let gitlab = Arc::new(Mutex::new(Gitlab::default()));
        let server = rt.block_on(async {
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(Fake(gitlab.clone()))
                .mount(&server)
                .await;
            server
        });
        let teams = teams.unwrap_or_else(
            || json!([{ "name": "a", "members": [], "tracking_projects": ["g/p"] }]),
        );
        let config: Config = serde_json::from_value(json!({
            "gitlab_url": server.uri(), "token": "t", "me": "me", "teams": teams,
        }))
        .unwrap();
        let client = GitLabClient::new(&config.gitlab_url, &config.token).unwrap();
        let db = Db::open_in_memory().unwrap();
        let engine = Engine::build(config, client, db, rt.handle().clone()).unwrap();
        Self {
            rt,
            gitlab,
            engine,
            _server: server,
        }
    }

    fn gitlab(&self) -> std::sync::MutexGuard<'_, Gitlab> {
        self.gitlab.lock().unwrap()
    }

    fn state_of(&self, item: &ItemRef) -> Option<String> {
        let store = self.engine.read();
        store.find(item).map(|found| found.state().to_string())
    }
}

const NOON: &str = "2026-01-01T12:00:00Z";
const LATER: &str = "2026-01-01T13:00:00Z";

impl Lab {
    /// `g/p!5`, open, as GitLab has it and as the engine stored it.
    fn with_a_merge_request() -> (Self, ItemRef) {
        let lab = Self::new(None);
        let node = mr_node("5", "opened", NOON);
        lab.engine.upsert(vec![
            serde_json::from_value::<MergeRequest>(node.clone()).unwrap(),
        ]);
        lab.gitlab().mrs.push(node);
        (lab, ItemRef::merge_request("g/p", "5"))
    }

    fn stored_mr_state(&self) -> String {
        let stored: Vec<MergeRequest> =
            self.engine.db().load_items(ItemKind::MergeRequest).unwrap();
        stored[0].state.clone()
    }
}

#[test]
fn an_edit_is_shown_and_never_stored() {
    let lab = Lab::new(None);
    let item = ItemRef::issue("g/p", "7");
    lab.engine.upsert(vec![Issue {
        iid: "7".into(),
        reference: "g/p#7".into(),
        state: "opened".into(),
        ..Default::default()
    }]);
    let ticks = *lab.engine.subscribe().borrow();

    lab.engine
        .write(|store| store.add_edit(&item, Edit::State("closed")));

    assert_eq!(lab.state_of(&item).as_deref(), Some("closed"));
    assert_eq!(*lab.engine.subscribe().borrow(), ticks + 1);
    let stored: Vec<Issue> = lab.engine.db().load_items(ItemKind::Issue).unwrap();
    assert_eq!(stored[0].state, "opened");

    lab.engine.remove(&item);
    assert_eq!(lab.state_of(&item), None);
    let stored: Vec<Issue> = lab.engine.db().load_items(ItemKind::Issue).unwrap();
    assert!(stored.is_empty());
}

#[test]
fn a_walk_resumes_from_where_it_got_to_whatever_the_others_did() {
    let lab = Lab::new(None);
    {
        let mut gitlab = lab.gitlab();
        gitlab.issues.push(work_item("g/p#1", "OPEN", NOON));
        gitlab.mrs.push(mr_node("5", "opened", NOON));
        gitlab.broken = Some("listProjectMrs");
    }

    let failed = lab.rt.block_on(lab.engine.refresh());

    assert!(failed.is_err());
    assert!(lab.engine.read().sync_status().last_error.is_some());
    let issue = ItemRef::issue("g/p", "1");
    assert_eq!(lab.state_of(&issue).as_deref(), Some("opened"));
    assert_eq!(lab.state_of(&ItemRef::merge_request("g/p", "5")), None);

    lab.gitlab().broken = None;
    lab.gitlab().asked.clear();
    lab.rt.block_on(lab.engine.refresh()).unwrap();

    assert!(lab.engine.read().sync_status().last_error.is_none());
    assert_eq!(
        lab.state_of(&ItemRef::merge_request("g/p", "5")).as_deref(),
        Some("opened")
    );
    // The issue walk asks only for what changed after the issue it stored,
    // a second back, and reads nothing in full.
    let gitlab = lab.gitlab();
    let issues: Vec<&Value> = gitlab
        .asked
        .iter()
        .filter(|(name, vars)| *name == "listWorkItems" && vars["iids"].is_null())
        .map(|(_, vars)| vars)
        .collect();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["updatedAfter"], "2026-01-01T11:59:59+00:00");
}

#[test]
fn once_the_walks_are_at_the_present_one_listing_moves_them_and_what_they_do_not_list() {
    let lab = Lab::new(None);
    lab.gitlab().issues.push(work_item("g/p#1", "OPEN", NOON));
    // The second finds every walk at its end with a time to hold them to.
    lab.rt.block_on(lab.engine.refresh()).unwrap();
    lab.rt.block_on(lab.engine.refresh()).unwrap();
    // Outside the tracking project and assigned to nobody: no walk lists it.
    let outside = ItemRef::issue("x/y", "3");
    lab.engine.upsert(vec![Issue {
        iid: "3".into(),
        reference: "x/y#3".into(),
        state: "opened".into(),
        ..Default::default()
    }]);
    {
        let mut gitlab = lab.gitlab();
        gitlab.issues.push(work_item("x/y#3", "CLOSED", LATER));
        gitlab.issues.push(work_item("x/y#4", "OPEN", LATER));
        gitlab.issues.push(work_item("g/p#2", "OPEN", LATER));
        gitlab.asked.clear();
    }

    lab.rt.block_on(lab.engine.refresh()).unwrap();

    assert_eq!(lab.state_of(&outside).as_deref(), Some("closed"));
    assert_eq!(
        lab.state_of(&ItemRef::issue("g/p", "2")).as_deref(),
        Some("opened")
    );
    assert_eq!(lab.state_of(&ItemRef::issue("x/y", "4")), None, "nobody's");
    let gitlab = lab.gitlab();
    let listed = |name| {
        gitlab
            .asked
            .iter()
            .filter(move |(asked, vars)| *asked == name && vars["iids"].is_null())
    };
    assert_eq!(listed("listChangedIssues").count(), 1);
    assert_eq!(
        listed("listWorkItems").count(),
        0,
        "the walk did not page itself"
    );
}

#[test]
fn more_items_than_one_request_may_name_are_all_read() {
    let lab = Lab::new(None);
    for iid in 1..=101 {
        let closed = work_item(&format!("g/p#{iid}"), "CLOSED", NOON);
        lab.gitlab().issues.push(closed);
    }

    lab.rt.block_on(lab.engine.refresh()).unwrap();

    assert_eq!(lab.engine.read().issues().len(), 101);
}

#[test]
fn a_recheck_drops_what_gitlab_no_longer_has() {
    let lab = Lab::new(None);
    let mr = |iid: &str| MergeRequest {
        iid: iid.into(),
        reference: format!("g/p!{iid}"),
        state: "opened".into(),
        updated_at: NOON.parse().unwrap(),
        ..Default::default()
    };
    lab.engine.upsert(vec![mr("1"), mr("9")]);
    // Same `updatedAt` as the stored copy: only a full read shows the merge.
    lab.gitlab().mrs.push(mr_node("1", "opened", NOON));

    lab.rt.block_on(lab.engine.recheck_open()).unwrap();

    assert_eq!(lab.state_of(&ItemRef::merge_request("g/p", "9")), None);
    assert!(lab.state_of(&ItemRef::merge_request("g/p", "1")).is_some());
    let stored: Vec<MergeRequest> = lab.engine.db().load_items(ItemKind::MergeRequest).unwrap();
    assert_eq!(stored.len(), 1);
    let full_reads = lab
        .gitlab()
        .asked
        .iter()
        .filter(|(_, vars)| vars["iids"].is_array())
        .count();
    assert_eq!(full_reads, 1, "the listed merge request is read in full");
}

#[test]
fn iterations_are_kept_for_every_teams_group() {
    let lab = Lab::new(Some(json!([
        { "name": "a", "members": [], "tracking_projects": ["one/app"] },
        { "name": "b", "members": [], "tracking_projects": ["two/app"] },
    ])));
    let iteration = |id: &str| json!({ "id": id, "title": null, "startDate": null, "dueDate": null, "state": "current" });
    lab.gitlab()
        .iterations
        .insert("one".into(), vec![iteration("i1")]);
    lab.gitlab()
        .iterations
        .insert("two".into(), vec![iteration("i2")]);

    lab.rt.block_on(lab.engine.refresh()).unwrap();

    let store = lab.engine.read();
    assert_eq!(store.find_current_iteration("one").unwrap().id, "i1");
    assert_eq!(store.find_current_iteration("two").unwrap().id, "i2");
}

#[test]
fn a_confirmed_edit_leaves_the_servers_copy() {
    let (lab, item) = Lab::with_a_merge_request();

    lab.rt.block_on(lab.engine.close(&item)).unwrap();

    let store = lab.engine.read();
    let mr = store.find_mr(&item).unwrap();
    assert_eq!(mr.state, "closed");
    assert_eq!(mr.updated_at, LATER.parse::<DateTime<Utc>>().unwrap());
    assert_eq!(lab.stored_mr_state(), "closed");
}

#[test]
fn a_refused_edit_leaves_the_item_as_it_was() {
    let (lab, item) = Lab::with_a_merge_request();
    lab.gitlab().broken = Some("mergeRequestUpdate");

    let refused = lab.rt.block_on(lab.engine.close(&item));

    assert!(refused.is_err());
    assert_eq!(lab.state_of(&item).as_deref(), Some("opened"));
    assert_eq!(lab.stored_mr_state(), "opened");
}

#[test]
fn an_approval_reads_that_merge_request_again() {
    let (lab, item) = Lab::with_a_merge_request();
    {
        let mut gitlab = lab.gitlab();
        gitlab.mrs[0]["detailedMergeStatus"] = json!("MERGEABLE");
        gitlab.mrs[0]["updatedAt"] = json!(LATER);
    }

    lab.rt.block_on(lab.engine.approve(&item)).unwrap();

    let merge_status = lab
        .engine
        .read()
        .find_mr(&item)
        .unwrap()
        .detailed_merge_status
        .clone();
    assert_eq!(merge_status.as_deref(), Some("mergeable"));
    let gitlab = lab.gitlab();
    assert_eq!(gitlab.asked.len(), 1);
    assert_eq!(gitlab.asked[0].1["iids"], json!(["5"]));
}

/// What a gpui host needs: no tokio context on the awaiting thread.
#[test]
fn a_call_and_a_tick_can_be_awaited_from_any_executor() {
    let (lab, item) = Lab::with_a_merge_request();
    let mut ticks = lab.engine.subscribe();

    futures::executor::block_on(async {
        lab.engine.close(&item).await.unwrap();
        ticks.changed().await.unwrap();
    });

    assert_eq!(lab.state_of(&item).as_deref(), Some("closed"));
}
