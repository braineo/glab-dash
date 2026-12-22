use anyhow::{Context, Result};
use reqwest::header::{self, HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use serde_json::Value;

use chrono::{DateTime, Utc};
use glab_core::domain::{ItemKind, ItemRef};
use urlencoding::encode;

use crate::wire::{Page, Paged, Response};

#[derive(Clone)]
pub struct GitLabClient {
    http: reqwest::Client,
    base_url: String,
}

impl GitLabClient {
    pub fn new(gitlab_url: &str, token: &str) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(
            "PRIVATE-TOKEN",
            HeaderValue::from_str(token).context("Invalid token")?,
        );
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));

        let http = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(std::time::Duration::from_secs(30))
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .context("Failed to create HTTP client")?;

        Ok(Self {
            http,
            base_url: gitlab_url.trim_end_matches('/').to_string(),
        })
    }

    pub(crate) fn rest(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}/api/v4{path}", self.base_url))
    }

    /// Retried on failure, so a mutation uses `graphql_once` instead.
    pub(crate) async fn graphql(
        &self,
        op: &'static str,
        query: &str,
        variables: Value,
    ) -> Result<Value> {
        with_retry(op, || self.graphql_once(op, query, variables.clone())).await
    }

    /// A top-level `errors` array fails the call: GitLab reports a malformed
    /// or unauthorized query there with a 200 status.
    pub(crate) async fn graphql_once(
        &self,
        op: &'static str,
        query: &str,
        variables: Value,
    ) -> Result<Value> {
        let body = serde_json::json!({ "query": query, "variables": variables });
        let started = std::time::Instant::now();
        tracing::debug!(op, vars = %variables, "graphql →");

        let result = Self::send::<Value>(self.graphql_post().json(&body)).await;

        let elapsed_ms = started.elapsed().as_millis();
        let json = match result {
            Ok(json) => json,
            Err(e) => {
                tracing::debug!(op, error = ?e, elapsed_ms, "graphql ✗");
                return Err(e);
            }
        };
        tracing::debug!(op, elapsed_ms, "graphql ✓");

        check_errors(json)
    }

    pub(crate) fn graphql_post(&self) -> reqwest::RequestBuilder {
        self.http.post(format!("{}/api/graphql", self.base_url))
    }

    /// `variables` is called once per page with the cursor to resume from,
    /// `None` for the first.  A response whose path to the connection is absent
    /// — an unknown project, a user the token cannot see — ends the walk with
    /// what has been collected rather than failing.
    pub(crate) async fn paginate<T, D>(
        &self,
        op: &'static str,
        query: &str,
        mut variables: impl FnMut(Option<&str>) -> Value,
    ) -> Result<Vec<T>>
    where
        D: DeserializeOwned + Paged<T>,
    {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let (nodes, next) = self
                .page::<T, D>(op, query, variables(cursor.as_deref()))
                .await?;
            all.extend(nodes);
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    /// The cursor is `None` on the last page.
    pub(crate) async fn page<T, D>(
        &self,
        op: &'static str,
        query: &str,
        variables: Value,
    ) -> Result<(Vec<T>, Option<String>)>
    where
        D: DeserializeOwned + Paged<T>,
    {
        read_page::<T, D>(self.graphql(op, query, variables).await?)
    }

    /// One paginated walk per key, all at once; `variables` gets the key and
    /// the page cursor.  See [`join_walks`] for order and duplicates.
    pub(crate) async fn walk_each<T, D>(
        &self,
        op: &'static str,
        query: String,
        keys: &[String],
        id: impl Fn(&T) -> &str,
        variables: impl Fn(&str, Option<&str>) -> Value + Clone + Send + Sync + 'static,
    ) -> Result<Vec<T>>
    where
        T: Send + 'static,
        D: DeserializeOwned + Paged<T> + Send,
    {
        let mut set = tokio::task::JoinSet::new();
        for (idx, key) in keys.iter().cloned().enumerate() {
            let (client, query, variables) = (self.clone(), query.clone(), variables.clone());
            set.spawn(async move {
                let items = client
                    .paginate::<T, D>(op, &query, |after| variables(&key, after))
                    .await;
                (idx, items)
            });
        }
        join_walks(set, id).await
    }

    /// Retried on failure, so a write uses `send` instead: this can send
    /// twice.
    pub(crate) async fn fetch<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T> {
        with_retry("rest", || async {
            let request = request
                .try_clone()
                .context("request body cannot be replayed")?;
            Self::send(request).await
        })
        .await
    }

    pub(crate) async fn send<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T> {
        let resp = request.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let url = resp.url().to_string();
            let body = resp.text().await.unwrap_or_default();
            tracing::debug!(%status, %url, %body, "http ✗");
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(NotFound.into());
            }
            anyhow::bail!("{status}: {body}");
        }
        resp.json::<T>()
            .await
            .context("Failed to parse GitLab response")
    }
}

/// A GitLab mutation answers 200 with its failures in the payload's `errors`
/// array, so the HTTP status alone accepts a rejected write.
pub(crate) fn get_mutation_payload<'a>(json: &'a Value, mutation: &str) -> Result<&'a Value> {
    let payload = json
        .pointer(&format!("/data/{mutation}"))
        .with_context(|| format!("missing {mutation} in mutation response"))?;

    if let Some(errors) = payload.get("errors").and_then(Value::as_array)
        && !errors.is_empty()
    {
        anyhow::bail!("{}", join_messages(errors, None));
    }
    Ok(payload)
}

/// A mutation's errors are bare strings (`field` is `None`); a top-level
/// GraphQL error is an object carrying its text under the named field.
fn join_messages(errors: &[Value], field: Option<&str>) -> String {
    errors
        .iter()
        .filter_map(|e| match field {
            Some(field) => e.get(field)?.as_str(),
            None => e.as_str(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn state_value(state: Option<impl Into<&'static str>>) -> Value {
    state.map_or(Value::Null, |s| Value::from(s.into()))
}

/// Both kinds hang their sub-collections off the same shape, under the segment
/// naming the kind.
pub(crate) fn item_path(kind: ItemKind, project: &str, iid: &str, tail: &str) -> String {
    let segment = match kind {
        ItemKind::Issue => "issues",
        ItemKind::MergeRequest => "merge_requests",
    };
    format!("/projects/{}/{segment}/{iid}/{tail}", encode(project))
}

const USER_FIELDS: &str = r"
    fragment UserFields on User {
        id username name webUrl
    }
";

pub(crate) const PAGE_SIZE: u32 = 100;

/// A top-level `errors` array fails the answer: GitLab reports a malformed or
/// unauthorized query there with a 200 status.
fn check_errors(json: Value) -> Result<Value> {
    if let Some(errors) = json.get("errors").and_then(Value::as_array)
        && !errors.is_empty()
    {
        return Err(ResponseErrors(join_messages(errors, Some("message"))).into());
    }
    Ok(json)
}

/// An answer whose path to the connection is absent is an empty last page.
pub(crate) fn read_page<T, D>(json: Value) -> Result<(Vec<T>, Option<String>)>
where
    D: DeserializeOwned + Paged<T>,
{
    let resp: Response<D> =
        serde_json::from_value(check_errors(json)?).context("failed to deserialize a page")?;
    let Some(Page { nodes, page_info }) = resp.data.page() else {
        return Ok((Vec::new(), None));
    };
    let next = page_info.end_cursor.filter(|_| page_info.has_next_page);
    Ok((nodes, next))
}

/// Each item's reference and `updatedAt`, then the cursor of the next page.
pub type UpdatedAtPage = (Vec<(ItemRef, DateTime<Utc>)>, Option<String>);

/// `doc` with its nodes cut down to what tells a stored copy is stale: a tenth
/// of the bytes, and a third to a tenth of the time, of the full selection.
/// `spread` is the fragment spread `doc` selects its nodes with.
pub(crate) fn select_updated_at(doc: &str, spread: &str) -> String {
    doc.replace(spread, "reference(full: true) updatedAt")
}

pub(crate) fn group_iids(items: &[ItemRef]) -> std::collections::HashMap<String, Vec<String>> {
    let mut iids = std::collections::HashMap::<String, Vec<String>>::new();
    for item in items {
        iids.entry(item.project.clone())
            .or_default()
            .push(item.iid.clone());
    }
    iids
}

const ATTEMPTS: u32 = 3;

/// An error in the response body rather than the transport: a malformed query,
/// a field the token may not read.  Permanent, so [`with_retry`] gives up.
#[derive(Debug)]
struct ResponseErrors(String);

impl std::fmt::Display for ResponseErrors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GraphQL: {}", self.0)
    }
}

impl std::error::Error for ResponseErrors {}

/// A REST 404.  GitLab answers one for an item that was deleted, moved, or
/// made invisible to the token alike.
#[derive(Debug)]
pub struct NotFound;

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("404 Not Found")
    }
}

impl std::error::Error for NotFound {}

/// Reads only — an `attempt` that writes can write twice.
pub(crate) async fn with_retry<T, Fut: Future<Output = Result<T>>>(
    op: &str,
    attempt: impl Fn() -> Fut,
) -> Result<T> {
    let mut delay = std::time::Duration::from_millis(500);
    let mut tries = 1;
    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(e) if tries >= ATTEMPTS || e.is::<ResponseErrors>() || e.is::<NotFound>() => {
                return Err(e);
            }
            Err(e) => {
                tracing::debug!(op, tries, error = ?e, ?delay, "retrying");
                tokio::time::sleep(delay).await;
                delay *= 2;
                tries += 1;
            }
        }
    }
}

/// Duplicates are dropped — the same item is reachable from more than one
/// namespace, project or member — and spawn order is restored, so the result
/// does not depend on which request answered first.
///
/// The first failed walk returns, dropping the set, which aborts the rest.
pub(crate) async fn join_walks<T: Send + 'static>(
    mut set: tokio::task::JoinSet<(usize, Result<Vec<T>>)>,
    id: impl Fn(&T) -> &str,
) -> Result<Vec<T>> {
    let mut walks = Vec::with_capacity(set.len());
    while let Some(joined) = set.join_next().await {
        let (idx, items) = joined.context("list task failed")?;
        walks.push((idx, items?));
    }
    walks.sort_by_key(|(idx, _)| *idx);

    let mut seen = std::collections::HashSet::new();
    Ok(walks
        .into_iter()
        .flat_map(|(_, items)| items)
        .filter(|item| seen.insert(id(item).to_string()))
        .collect())
}

/// `doc` followed by the fragments it spreads: `fields`, and the `UserFields`
/// that in turn spreads.
pub(crate) fn document(doc: &str, fields: &str) -> String {
    format!("{doc}{fields}{USER_FIELDS}")
}
