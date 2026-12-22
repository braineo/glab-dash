//! The listings a replica follows, paged several to a request.

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use chrono::{DateTime, Utc};
use glab_core::domain::{ItemKind, ItemRef};

use crate::client::{GitLabClient, PAGE_SIZE, UpdatedAtPage, read_page, with_retry};
use crate::issues::{IssueState, assigned_walk, namespace_walk};
use crate::merge_requests::{MrState, UserMrRole, project_walk, user_walk};
use crate::wire::{ChangedQuery, UpdatedAtQuery};

/// GitLab holds the queries of one request together to a complexity of 250,
/// and `queryComplexity` scores a page at 17.
const PAGES_A_REQUEST: usize = 14;

/// One listing GitLab offers of issues or merge requests, oldest change
/// first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Walk {
    /// A namespace's issues, its descendant projects' included.
    Namespace(String),
    /// The issues assigned to a member, instance-wide.
    Member(String),
    MrProject(String),
    MrMember(String, UserMrRole),
}

impl Walk {
    pub fn kind(&self) -> ItemKind {
        match self {
            Walk::Namespace(_) | Walk::Member(_) => ItemKind::Issue,
            Walk::MrProject(_) | Walk::MrMember(..) => ItemKind::MergeRequest,
        }
    }
}

/// One page of a walk.
pub struct PageAsk {
    pub walk: Walk,
    pub open_only: bool,
    /// ISO 8601.
    pub updated_after: Option<String>,
    /// The cursor the page before returned.
    pub after: Option<String>,
}

/// An item that changed, and the usernames on it: its author and assignees,
/// and a merge request's reviewers.
pub struct Changed {
    pub item: ItemRef,
    pub updated_at: DateTime<Utc>,
    pub people: Vec<String>,
}

impl PageAsk {
    fn body(&self) -> Value {
        let (since, after) = (self.updated_after.as_deref(), self.after.as_deref());
        let issues = self.open_only.then_some(IssueState::Opened);
        let mrs = self.open_only.then_some(MrState::Opened);
        let issue_walk = |walk: crate::issues::IssueWalk, key| {
            let variables = (walk.variables)(key, issues, since, after);
            (walk.updated_at_query, variables)
        };
        let mr_walk = |walk: crate::merge_requests::MrWalk, key| {
            let variables = (walk.variables)(key, mrs, since, after);
            (walk.updated_at_query, variables)
        };
        let (query, variables) = match &self.walk {
            Walk::Namespace(namespace) => issue_walk(namespace_walk(), namespace),
            Walk::Member(member) => issue_walk(assigned_walk(), member),
            Walk::MrProject(project) => mr_walk(project_walk(), project),
            Walk::MrMember(member, role) => mr_walk(user_walk(*role), member),
        };
        // GitLab also caps the text of a request's queries, at 10,000
        // characters.
        let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
        json!({ "query": query, "variables": variables })
    }
}

impl GitLabClient {
    /// The pages asked for, in that order.  A page GitLab refuses fails
    /// alone; a request that fails takes the pages sent with it.
    pub async fn list_pages(&self, asks: &[PageAsk]) -> Vec<Result<UpdatedAtPage>> {
        let mut requests = tokio::task::JoinSet::new();
        for (index, asks) in asks.chunks(PAGES_A_REQUEST).enumerate() {
            let client = self.clone();
            let queries: Vec<Value> = asks.iter().map(PageAsk::body).collect();
            requests.spawn(async move { (index, client.list_request(queries).await) });
        }
        let mut answered = requests.join_all().await;
        answered.sort_by_key(|(index, _)| *index);
        answered.into_iter().flat_map(|(_, pages)| pages).collect()
    }

    /// One page of everything of `kind` the token can see that changed after
    /// `updated_after`, oldest change first, then the next page's cursor.
    pub async fn list_changed(
        &self,
        kind: ItemKind,
        updated_after: &str,
        after: Option<&str>,
    ) -> Result<(Vec<Changed>, Option<String>)> {
        let (op, field, people) = match kind {
            ItemKind::Issue => ("listChangedIssues", "issues(types: [ISSUE],", ""),
            ItemKind::MergeRequest => {
                let reviewers = "reviewers { nodes { username } }";
                ("listChangedMrs", "mergeRequests(", reviewers)
            }
        };
        let query = format!(
            "query {op}($updatedAfter: Time, $after: String, $first: Int) {{
                {field} updatedAfter: $updatedAfter, after: $after, first: $first, sort: UPDATED_ASC) {{
                    nodes {{
                        reference(full: true) updatedAt
                        author {{ username }} assignees {{ nodes {{ username }} }} {people}
                    }}
                    pageInfo {{ hasNextPage endCursor }}
                }}
            }}"
        );
        let variables =
            json!({ "updatedAfter": updated_after, "after": after, "first": PAGE_SIZE });
        self.page::<_, ChangedQuery>(op, &query, variables).await
    }

    async fn list_request(&self, queries: Vec<Value>) -> Vec<Result<UpdatedAtPage>> {
        let answers = with_retry("listPages", || async {
            let answers: Vec<Value> = Self::send(self.graphql_post().json(&queries)).await?;
            anyhow::ensure!(answers.len() == queries.len(), "an answer is missing");
            Ok(answers)
        });
        match answers.await {
            Ok(answers) => {
                let pages = answers.into_iter();
                pages.map(read_page::<_, UpdatedAtQuery>).collect()
            }
            Err(e) => {
                let pages = queries.iter();
                pages.map(|_| Err(anyhow!("{e:#}"))).collect()
            }
        }
    }
}
