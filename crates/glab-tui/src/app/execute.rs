use anyhow::Result;
use glab_api::GitLabClient;
use glab_core::domain::ItemKind;

use crate::cmd::{Cmd, GidOrRef};

use super::{App, AsyncMsg, FetchState, ViewState};

impl App {
    pub(super) fn persist_issues(&self, ids: Vec<String>) {
        let ids: std::collections::HashSet<String> = ids.into_iter().collect();
        let changed: Vec<_> = self
            .data
            .issues
            .iter()
            .filter(|i| ids.contains(&i.id))
            .cloned()
            .collect();
        let _ = self.ctx.db.upsert_issues(&changed);
    }

    pub(super) fn persist_mrs(&self, ids: Vec<String>) {
        let ids: std::collections::HashSet<String> = ids.into_iter().collect();
        let changed: Vec<_> = self
            .data
            .mrs
            .iter()
            .filter(|m| ids.contains(&m.id))
            .cloned()
            .collect();
        let _ = self.ctx.db.upsert_mrs(&changed);
    }

    pub(super) fn execute_pending_cmds(&mut self) {
        let cmds = std::mem::take(&mut self.ui.pending_cmds);
        for cmd in cmds {
            self.execute_cmd(cmd);
        }
    }

    fn execute_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::PersistIssues(ids) => self.persist_issues(ids),
            Cmd::PersistMrs(ids) => self.persist_mrs(ids),
            Cmd::PersistLabels => {
                let _ = self.ctx.db.upsert_labels(&self.data.labels);
            }
            Cmd::PersistIterations => {
                let _ = self.ctx.db.upsert_iterations(&self.data.iterations);
            }
            Cmd::PersistStatuses { ref project } => {
                if let Some(statuses) = self.data.work_item_statuses.get(project) {
                    let _ = self.ctx.db.set_work_item_statuses(project, statuses);
                }
            }
            Cmd::PersistViewState => {
                let ivs = ViewState {
                    conditions: self.ui.views.issue_list.filter.conditions.clone(),
                    sort_specs: self.ui.views.issue_list.filter.sort_specs.clone(),
                    fuzzy_query: self.ui.views.issue_list.filter.fuzzy_query.clone(),
                };
                let mvs = ViewState {
                    conditions: self.ui.views.mr_list.filter.conditions.clone(),
                    sort_specs: self.ui.views.mr_list.filter.sort_specs.clone(),
                    fuzzy_query: self.ui.views.mr_list.filter.fuzzy_query.clone(),
                };
                let _ = self.ctx.db.set_kv("issues_view", &ivs);
                let _ = self.ctx.db.set_kv("mrs_view", &mvs);

                let team = self.active_team().map(|t| t.name.clone());
                let _ = self.ctx.db.set_kv("active_team", &team);
                let _ = self
                    .ctx
                    .db
                    .set_kv("theme", &crate::ui::styles::theme_name().to_string());
            }
            Cmd::PersistUnplannedWork => {
                let _ = self
                    .ctx
                    .db
                    .set_kv("unplanned_work_dates", &self.data.unplanned_work_cache);
            }
            Cmd::PersistLabelUsage => {
                let _ = self.ctx.db.set_kv("label_usage", &self.data.label_usage);
            }
            Cmd::PersistLastFetchedAt(ts) => {
                let _ = self.ctx.db.set_kv("last_fetched_at", &ts);
            }

            Cmd::FetchAll => self.fetch_all(),
            Cmd::RecheckOpen => {
                self.data.unplanned_work_state = FetchState::Idle;
                self.fetch_all();
                self.recheck_open();
            }
            Cmd::FetchHealthData => self.fetch_unplanned_work_data(),

            Cmd::SpawnCloseIssue { issue_id } => self.spawn_issue_state(issue_id, "CLOSE"),
            Cmd::SpawnReopenIssue { issue_id } => self.spawn_issue_state(issue_id, "REOPEN"),
            Cmd::SpawnCloseMr { project, iid } => {
                self.ctx.spawn(|client| async move {
                    AsyncMsg::MrUpdated(client.close_mr(&project, &iid).await)
                });
            }
            Cmd::SpawnApproveMr { project, iid } => {
                self.ctx.spawn(|client| async move {
                    AsyncMsg::ActionDone(client.approve_mr(&project, &iid).await)
                });
            }
            Cmd::SpawnMergeMr { project, iid } => {
                self.ctx.spawn(|client| async move {
                    AsyncMsg::ActionDone(client.merge_mr(&project, &iid).await)
                });
            }
            Cmd::SpawnMoveIteration {
                issue_id,
                target_gid,
                old_iteration,
            } => {
                self.ctx.spawn(|client| async move {
                    let result = client
                        .update_issue_iteration(&issue_id, target_gid.as_deref())
                        .await;
                    AsyncMsg::IterationUpdated(result, issue_id, old_iteration)
                });
            }
            // GitLab owns the link ids, so a write re-reads rather than
            // patching.
            Cmd::FetchRelated { kind, gid } => {
                self.refresh_related(vec![(kind, gid)], |_, _| async { Ok(()) });
            }
            Cmd::AddLink {
                kind,
                gid,
                target,
                relation,
            } => {
                self.refresh_related(vec![(kind, gid)], move |client, gid| async move {
                    let target = resolve(&client, target).await?;
                    match kind {
                        ItemKind::Issue => client.add_link(&gid, &target, relation).await,
                        ItemKind::MergeRequest => {
                            client.add_mr_dependency(&gid, &target, relation).await
                        }
                    }
                });
            }
            // The line lands in the merge request, but the issue's own list is
            // GitLab's reading of that same line, so both sides re-read.
            Cmd::MentionInMr {
                mr,
                target,
                relation,
            } => {
                let mut reads = Vec::new();
                if let GidOrRef::Gid(gid) = &mr {
                    reads.push((ItemKind::MergeRequest, gid.clone()));
                }
                if let GidOrRef::Gid(gid) = &target {
                    reads.push((ItemKind::Issue, gid.clone()));
                }
                self.refresh_related(reads, move |client, _| async move {
                    let mr = resolve(&client, mr).await?;
                    let target = resolve(&client, target).await?;
                    client.mention_in_mr(&mr, &target, relation).await
                });
            }
            Cmd::RemoveLink {
                kind,
                gid,
                target_gid,
                relation,
            } => {
                self.refresh_related(vec![(kind, gid)], move |client, gid| async move {
                    match kind {
                        ItemKind::Issue => client.unlink(&gid, &target_gid).await,
                        ItemKind::MergeRequest => {
                            client
                                .remove_mr_dependency(&gid, &target_gid, relation)
                                .await
                        }
                    }
                });
            }
            Cmd::SpawnSetStatus {
                project,
                issue_id,
                iid,
                status_id,
                status_display,
            } => {
                self.ctx.spawn(|client| async move {
                    let result = client
                        .update_issue_status(&issue_id, &status_id)
                        .await
                        .map(|()| (project, iid, status_display));
                    AsyncMsg::IssueStatusUpdated(result)
                });
            }
        }
    }

    fn spawn_issue_state(&self, issue_id: String, event: &'static str) {
        self.ctx.spawn(|client| async move {
            let input = serde_json::json!({ "stateEvent": event });
            AsyncMsg::IssueUpdated(client.update_issue(&issue_id, input).await)
        });
    }

    /// Re-reads every item in `reads`, not just the one written: one write can
    /// change both sides.  A plain read passes a `write` that does nothing.
    fn refresh_related<F, Fut>(&self, reads: Vec<(ItemKind, String)>, write: F)
    where
        F: FnOnce(GitLabClient, String) -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send,
    {
        let client = self.ctx.client.clone();
        let tx = self.ctx.async_tx.clone();
        tokio::spawn(async move {
            let Some((_, written)) = reads.first().cloned() else {
                return;
            };
            if let Err(e) = write(client.clone(), written.clone()).await {
                let _ = tx.send(AsyncMsg::RelatedLoaded(Err(e), written));
                return;
            }
            for (kind, gid) in reads {
                let result = client.list_related(kind, &gid).await;
                let _ = tx.send(AsyncMsg::RelatedLoaded(result, gid));
            }
        });
    }
}

async fn resolve(client: &GitLabClient, item: GidOrRef) -> Result<String> {
    match item {
        GidOrRef::Gid(gid) => Ok(gid),
        GidOrRef::Ref(item) => client.find_gid(&item).await,
    }
}
