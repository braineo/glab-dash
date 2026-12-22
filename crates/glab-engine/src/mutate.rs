//! Writes to GitLab.  A change to an item is shown at once and holds until
//! the server answers; the rest read back what they changed.

use anyhow::{Context, Result};
use serde_json::json;

use glab_core::domain::{ItemKind, ItemRef, Iteration, RelatedItem, Relation, StatusValue, User};

use crate::Engine;
use crate::store::{Edit, Synced};

impl Engine {
    pub async fn close(&self, item: &ItemRef) -> Result<()> {
        let closed = Edit::State("closed");
        match item.kind {
            ItemKind::Issue => {
                self.edit_issue(item, closed, json!({ "stateEvent": "CLOSE" }))
                    .await
            }
            ItemKind::MergeRequest => {
                let call = |engine: Engine, item: ItemRef| async move {
                    engine.keep(engine.0.client.close_mr(&item.project, &item.iid).await)
                };
                self.edit(item, closed, call).await
            }
        }
    }

    pub async fn reopen(&self, item: &ItemRef) -> Result<()> {
        anyhow::ensure!(
            item.kind == ItemKind::Issue,
            "only an issue can be reopened"
        );
        let input = json!({ "stateEvent": "REOPEN" });
        self.edit_issue(item, Edit::State("opened"), input).await
    }

    /// A name the project has no label for is dropped.
    pub async fn set_labels(&self, item: &ItemRef, labels: Vec<String>) -> Result<()> {
        let old = self
            .read()
            .find(item)
            .map_or_default(|i| i.labels().to_vec());
        let ids = |names: &mut dyn Iterator<Item = &String>| -> Vec<u64> {
            let store = self.read();
            let found = names.filter_map(|name| store.find_label(&item.project, name));
            found.map(|label| label.id).collect()
        };
        match item.kind {
            ItemKind::Issue => {
                let gids = |ids: Vec<u64>| -> Vec<String> {
                    ids.iter()
                        .map(|id| format!("gid://gitlab/Label/{id}"))
                        .collect()
                };
                let added = ids(&mut labels.iter().filter(|l| !old.contains(l)));
                let removed = ids(&mut old.iter().filter(|l| !labels.contains(l)));
                let input = json!({
                    "labelsWidget": { "addLabelIds": gids(added), "removeLabelIds": gids(removed) }
                });
                self.edit_issue(item, Edit::Labels(labels), input).await
            }
            ItemKind::MergeRequest => {
                let ids = ids(&mut labels.iter());
                let call = |engine: Engine, item: ItemRef| async move {
                    let client = &engine.0.client;
                    engine.keep(client.set_mr_labels(&item.project, &item.iid, &ids).await)
                };
                self.edit(item, Edit::Labels(labels), call).await
            }
        }
    }

    /// The one assignee; whoever else was assigned is not any more.
    pub async fn set_assignee(&self, item: &ItemRef, username: &str) -> Result<()> {
        let username = username.to_string();
        let shown = User {
            id: String::new(),
            username: username.clone(),
        };
        let call = |engine: Engine, item: ItemRef| async move {
            let client = &engine.0.client;
            match item.kind {
                // `assigneesWidget` takes ids, and only the search finds one
                // by username.
                ItemKind::Issue => {
                    let users = client.search_users(&username).await?;
                    let user = users.iter().find(|user| user.username == username);
                    let user = user.with_context(|| format!("User '{username}' not found"))?;
                    let input = json!({ "assigneesWidget": { "assigneeIds": [user.id] } });
                    let gid = engine.resolve_gid(&item).await?;
                    engine.keep(client.update_issue(&gid, input).await)
                }
                ItemKind::MergeRequest => {
                    let usernames = [username];
                    engine.keep(
                        client
                            .set_mr_assignees(&item.project, &item.iid, &usernames)
                            .await,
                    )
                }
            }
        };
        self.edit(item, Edit::Assignees(vec![shown]), call).await
    }

    /// `status` names one of the project's statuses, which
    /// [`load_statuses`](Self::load_statuses) reads.
    pub async fn set_status(&self, item: &ItemRef, status: &str) -> Result<()> {
        let found = {
            let store = self.read();
            let mut statuses = store.statuses(&item.project).iter();
            statuses.find(|known| known.name == status).cloned()
        };
        let status = found.with_context(|| format!("{} has no status '{status}'", item.project))?;
        let shown = StatusValue {
            name: status.name,
            category: status.category,
        };
        let call = |engine: Engine, item: ItemRef| async move {
            let gid = engine.resolve_gid(&item).await?;
            engine
                .0
                .client
                .update_issue_status(&gid, &status.id)
                .await?;
            engine.read_again(&item).await;
            Ok(())
        };
        self.edit(item, Edit::Status(shown), call).await
    }

    /// `None` moves the issue out of every iteration.
    pub async fn move_iteration(&self, item: &ItemRef, iteration: Option<Iteration>) -> Result<()> {
        let id = iteration.as_ref().map(|iteration| iteration.id.clone());
        let call = |engine: Engine, item: ItemRef| async move {
            let gid = engine.resolve_gid(&item).await?;
            engine
                .0
                .client
                .update_issue_iteration(&gid, id.as_deref())
                .await?;
            engine.read_again(&item).await;
            Ok(())
        };
        self.edit(item, Edit::Iteration(iteration), call).await
    }

    pub async fn approve(&self, item: &ItemRef) -> Result<()> {
        let item = item.clone();
        self.offload(|engine| async move {
            engine.0.client.approve_mr(&item.project, &item.iid).await?;
            engine.read_again(&item).await;
            Ok(())
        })
        .await
    }

    /// Removes the source branch.
    pub async fn merge(&self, item: &ItemRef) -> Result<()> {
        let item = item.clone();
        self.offload(|engine| async move {
            engine.0.client.merge_mr(&item.project, &item.iid).await?;
            engine.read_again(&item).await;
            Ok(())
        })
        .await
    }

    pub async fn load_discussions(&self, item: &ItemRef) -> Result<()> {
        self.comment(item, |_, _| async { Ok(()) }).await
    }

    pub async fn create_thread(&self, item: &ItemRef, body: String) -> Result<()> {
        let post = |engine: Engine, item: ItemRef| async move {
            let client = &engine.0.client;
            client
                .create_thread(item.kind, &item.project, &item.iid, &body)
                .await
        };
        self.comment(item, post).await
    }

    pub async fn reply_to_discussion(
        &self,
        item: &ItemRef,
        discussion_id: String,
        body: String,
    ) -> Result<()> {
        let post = |engine: Engine, item: ItemRef| async move {
            let (project, iid) = (&item.project, &item.iid);
            let client = &engine.0.client;
            client
                .reply_to_discussion(item.kind, project, iid, &discussion_id, &body)
                .await
        };
        self.comment(item, post).await
    }

    pub async fn update_note(&self, item: &ItemRef, note_id: u64, body: String) -> Result<()> {
        let post = move |engine: Engine, item: ItemRef| async move {
            let client = &engine.0.client;
            client
                .update_note(item.kind, &item.project, &item.iid, note_id, &body)
                .await
        };
        self.comment(item, post).await
    }

    /// Merge requests only: GitLab has no route to resolve an issue's notes.
    pub async fn resolve_discussion(
        &self,
        item: &ItemRef,
        discussion_id: String,
        resolved: bool,
    ) -> Result<()> {
        let post = move |engine: Engine, item: ItemRef| async move {
            let client = &engine.0.client;
            client
                .resolve_discussion(&item.project, &item.iid, &discussion_id, resolved)
                .await
        };
        self.comment(item, post).await
    }

    pub async fn load_related(&self, item: &ItemRef) -> Result<()> {
        let item = item.clone();
        self.offload(|engine| async move { engine.read_related(&item).await })
            .await
    }

    /// `relation` is named from `item`'s side.  Between merge requests it is
    /// a dependency.
    pub async fn add_link(
        &self,
        item: &ItemRef,
        target: &ItemRef,
        relation: Relation,
    ) -> Result<()> {
        let (item, target) = (item.clone(), target.clone());
        self.offload(move |engine| async move {
            let client = &engine.0.client;
            let (gid, target) =
                tokio::try_join!(engine.resolve_gid(&item), engine.resolve_gid(&target))?;
            match item.kind {
                ItemKind::Issue => client.add_link(&gid, &target, relation).await?,
                ItemKind::MergeRequest => client.add_mr_dependency(&gid, &target, relation).await?,
            }
            engine.read_related(&item).await
        })
        .await
    }

    pub async fn remove_link(&self, item: &ItemRef, target: &RelatedItem) -> Result<()> {
        let (item, target, relation) = (item.clone(), target.gid.clone(), target.relation);
        self.offload(move |engine| async move {
            let client = &engine.0.client;
            let gid = engine.resolve_gid(&item).await?;
            match item.kind {
                ItemKind::Issue => client.unlink(&gid, &target).await?,
                ItemKind::MergeRequest => {
                    client.remove_mr_dependency(&gid, &target, relation).await?;
                }
            }
            engine.read_related(&item).await
        })
        .await
    }

    /// Writes the line into the merge request's description, which is where
    /// GitLab reads `relation` from.
    pub async fn mention_in_mr(
        &self,
        mr: &ItemRef,
        target: &ItemRef,
        relation: Relation,
    ) -> Result<()> {
        let (mr, target) = (mr.clone(), target.clone());
        self.offload(move |engine| async move {
            let (mr_gid, target_gid) =
                tokio::try_join!(engine.resolve_gid(&mr), engine.resolve_gid(&target))?;
            engine
                .0
                .client
                .mention_in_mr(&mr_gid, &target_gid, relation)
                .await?;
            // The target's own list is GitLab's reading of that same line.
            tokio::try_join!(engine.read_related(&mr), engine.read_related(&target)).map(drop)
        })
        .await
    }

    pub async fn load_statuses(&self, project: &str) -> Result<()> {
        let project = project.to_string();
        self.offload(|engine| async move {
            let statuses = engine.0.client.fetch_work_item_statuses(&project).await?;
            engine.write_meta(|store| store.set_statuses(project, statuses));
            Ok(())
        })
        .await
    }

    /// Shows `edit` on `item` for as long as `call` runs.  `call` stores what
    /// the server answered, so the edit comes off over the confirmed copy,
    /// or over the old one when `call` failed.
    async fn edit<Fut>(
        &self,
        item: &ItemRef,
        edit: Edit,
        call: impl FnOnce(Engine, ItemRef) -> Fut,
    ) -> Result<()>
    where
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let item = item.clone();
        let call = call(self.clone(), item.clone());
        self.offload(|engine| async move {
            let id = engine.write(|store| store.add_edit(&item, edit));
            let result = call.await;
            engine.write(|store| store.remove_edit(id, item.kind));
            result
        })
        .await
    }

    /// `input` carries the widget fields of `workItemUpdate` to change.
    async fn edit_issue(&self, item: &ItemRef, edit: Edit, input: serde_json::Value) -> Result<()> {
        let call = |engine: Engine, item: ItemRef| async move {
            let gid = engine.resolve_gid(&item).await?;
            engine.keep(engine.0.client.update_issue(&gid, input).await)
        };
        self.edit(item, edit, call).await
    }

    /// Runs `post`, then reads the item's discussions: GitLab's rendering of
    /// a note is not what was sent.
    async fn comment<T, Fut>(
        &self,
        item: &ItemRef,
        post: impl FnOnce(Engine, ItemRef) -> Fut,
    ) -> Result<()>
    where
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let item = item.clone();
        let post = post(self.clone(), item.clone());
        self.offload(|engine| async move {
            post.await?;
            let client = &engine.0.client;
            let discussions = client
                .list_discussions(item.kind, &item.project, &item.iid)
                .await?;
            engine.write(|store| store.set_discussions(item, discussions));
            Ok(())
        })
        .await
    }

    fn keep<T: Synced>(&self, answered: Result<T>) -> Result<()> {
        self.upsert(vec![answered?]);
        Ok(())
    }

    /// For a write GitLab answers without the item.  A failure is left to the
    /// next refresh: the write itself went through.
    async fn read_again(&self, item: &ItemRef) {
        if let Err(e) = self.read_items(std::slice::from_ref(item)).await {
            tracing::warn!(
                item = item.reference(),
                error = format!("{e:#}"),
                "not read again"
            );
        }
    }

    async fn resolve_gid(&self, item: &ItemRef) -> Result<String> {
        let stored = self
            .read()
            .find(item)
            .map(|stored| stored.gid().to_string());
        match stored {
            Some(gid) => Ok(gid),
            None => self.0.client.find_gid(item).await,
        }
    }

    /// GitLab owns the link ids, so a write reads the list again rather than
    /// patching it.
    async fn read_related(&self, item: &ItemRef) -> Result<()> {
        let gid = self.resolve_gid(item).await?;
        let related = self.0.client.list_related(item.kind, &gid).await?;
        self.write(|store| store.set_related(item.clone(), related));
        Ok(())
    }
}
