//! Writes to GitLab.  A change to an item is shown at once and holds until
//! the server answers; the rest read back what they changed.

use anyhow::{Context, Result};
use serde_json::json;

use glab_core::domain::{ItemKind, ItemRef, Iteration, RelatedItem, Relation, StatusValue, User};

use crate::store::{Edit, Synced};
use crate::{Engine, Pending};

impl Engine {
    pub fn close(&self, item: &ItemRef) -> Pending {
        let closed = Edit::State("closed");
        match item.kind {
            ItemKind::Issue => self.edit_issue(item, closed, json!({ "stateEvent": "CLOSE" })),
            ItemKind::MergeRequest => self.edit(item, closed, |engine, item| async move {
                engine.keep(engine.0.client.close_mr(&item.project, &item.iid).await)
            }),
        }
    }

    /// An issue only.
    pub fn reopen(&self, item: &ItemRef) -> Pending {
        let input = json!({ "stateEvent": "REOPEN" });
        self.edit_issue(item, Edit::State("opened"), input)
    }

    /// A name the project has no label for is dropped.
    pub fn set_labels(&self, item: &ItemRef, labels: Vec<String>) -> Pending {
        self.edit(
            item,
            Edit::Labels(labels.clone()),
            |engine, item| async move {
                let (added, removed, all) = {
                    let store = engine.read();
                    let old = store
                        .find_server(&item)
                        .map_or_default(|i| i.labels().to_vec());
                    let ids = |names: &mut dyn Iterator<Item = &String>| -> Vec<u64> {
                        let found = names.filter_map(|name| store.find_label(&item.project, name));
                        found.map(|label| label.id).collect()
                    };
                    let added = ids(&mut labels.iter().filter(|l| !old.contains(l)));
                    let removed = ids(&mut old.iter().filter(|l| !labels.contains(l)));
                    (added, removed, ids(&mut labels.iter()))
                };
                let client = &engine.0.client;
                match item.kind {
                    ItemKind::Issue => {
                        let gids = |ids: Vec<u64>| -> Vec<String> {
                            let gid = |id: &u64| format!("gid://gitlab/Label/{id}");
                            ids.iter().map(gid).collect()
                        };
                        let (added, removed) = (gids(added), gids(removed));
                        let input = json!({
                            "labelsWidget": { "addLabelIds": added, "removeLabelIds": removed }
                        });
                        let gid = engine.resolve_gid(&item).await?;
                        engine.keep(client.update_issue(&gid, input).await)
                    }
                    ItemKind::MergeRequest => {
                        engine.keep(client.set_mr_labels(&item.project, &item.iid, &all).await)
                    }
                }
            },
        )
    }

    /// The one assignee; whoever else was assigned is not any more.
    pub fn set_assignee(&self, item: &ItemRef, username: &str) -> Pending {
        let username = username.to_string();
        let shown = User {
            id: String::new(),
            username: username.clone(),
        };
        self.edit(
            item,
            Edit::Assignees(vec![shown]),
            |engine, item| async move {
                let client = &engine.0.client;
                let (project, iid) = (&item.project, &item.iid);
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
                        engine.keep(client.set_mr_assignees(project, iid, &[username]).await)
                    }
                }
            },
        )
    }

    /// `status` names one of the project's statuses, which
    /// [`load_statuses`](Self::load_statuses) reads.
    pub fn set_status(&self, item: &ItemRef, status: &str) -> Pending {
        let (item, name) = (item.clone(), status.to_string());
        self.offload(|engine| async move {
            let known = {
                let store = engine.read();
                let mut statuses = store.statuses(&item.project).iter();
                statuses.find(|known| known.name == name).cloned()
            };
            let status =
                known.with_context(|| format!("{} has no status '{name}'", item.project))?;
            let shown = StatusValue {
                name: status.name,
                category: status.category,
            };
            let call = async {
                let gid = engine.resolve_gid(&item).await?;
                let client = &engine.0.client;
                client.update_issue_status(&gid, &status.id).await?;
                engine.read_again(&item).await;
                Ok(())
            };
            engine.show(&item, Edit::Status(shown), call).await
        })
    }

    /// `None` moves the issue out of every iteration.
    pub fn move_iteration(&self, item: &ItemRef, iteration: Option<Iteration>) -> Pending {
        let id = iteration.as_ref().map(|iteration| iteration.id.clone());
        self.edit(
            item,
            Edit::Iteration(iteration),
            |engine, item| async move {
                let gid = engine.resolve_gid(&item).await?;
                let client = &engine.0.client;
                client.update_issue_iteration(&gid, id.as_deref()).await?;
                engine.read_again(&item).await;
                Ok(())
            },
        )
    }

    pub fn approve(&self, item: &ItemRef) -> Pending {
        let item = item.clone();
        self.offload(|engine| async move {
            engine.0.client.approve_mr(&item.project, &item.iid).await?;
            engine.read_again(&item).await;
            Ok(())
        })
    }

    /// Removes the source branch.
    pub fn merge(&self, item: &ItemRef) -> Pending {
        let item = item.clone();
        self.offload(|engine| async move {
            engine.0.client.merge_mr(&item.project, &item.iid).await?;
            engine.read_again(&item).await;
            Ok(())
        })
    }

    pub fn load_discussions(&self, item: &ItemRef) -> Pending {
        self.comment(item, |_, _| async { Ok(()) })
    }

    pub fn create_thread(&self, item: &ItemRef, body: String) -> Pending {
        self.comment(item, |engine, item| async move {
            let (kind, project, iid) = (item.kind, &item.project, &item.iid);
            let client = &engine.0.client;
            client.create_thread(kind, project, iid, &body).await
        })
    }

    pub fn reply_to_discussion(
        &self,
        item: &ItemRef,
        discussion_id: String,
        body: String,
    ) -> Pending {
        self.comment(item, |engine, item| async move {
            let (kind, project, iid) = (item.kind, &item.project, &item.iid);
            let client = &engine.0.client;
            client
                .reply_to_discussion(kind, project, iid, &discussion_id, &body)
                .await
        })
    }

    pub fn update_note(&self, item: &ItemRef, note_id: u64, body: String) -> Pending {
        self.comment(item, move |engine, item| async move {
            let (kind, project, iid) = (item.kind, &item.project, &item.iid);
            let client = &engine.0.client;
            client.update_note(kind, project, iid, note_id, &body).await
        })
    }

    /// Merge requests only: GitLab has no route to resolve an issue's notes.
    pub fn resolve_discussion(
        &self,
        item: &ItemRef,
        discussion_id: String,
        resolved: bool,
    ) -> Pending {
        self.comment(item, move |engine, item| async move {
            let (project, iid) = (&item.project, &item.iid);
            let client = &engine.0.client;
            client
                .resolve_discussion(project, iid, &discussion_id, resolved)
                .await
        })
    }

    pub fn load_related(&self, item: &ItemRef) -> Pending {
        let item = item.clone();
        self.offload(|engine| async move { engine.read_related(&item).await })
    }

    /// `relation` is named from `item`'s side.  Between merge requests it is
    /// a dependency.
    pub fn add_link(&self, item: &ItemRef, target: &ItemRef, relation: Relation) -> Pending {
        let (item, target) = (item.clone(), target.clone());
        self.offload(move |engine| async move {
            let client = &engine.0.client;
            let gids = (engine.resolve_gid(&item), engine.resolve_gid(&target));
            let (gid, target) = tokio::try_join!(gids.0, gids.1)?;
            match item.kind {
                ItemKind::Issue => client.add_link(&gid, &target, relation).await?,
                ItemKind::MergeRequest => client.add_mr_dependency(&gid, &target, relation).await?,
            }
            engine.read_related(&item).await
        })
    }

    pub fn remove_link(&self, item: &ItemRef, target: &RelatedItem) -> Pending {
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
    }

    /// Writes the line into the merge request's description, which is where
    /// GitLab reads `relation` from.
    pub fn mention_in_mr(&self, mr: &ItemRef, target: &ItemRef, relation: Relation) -> Pending {
        let (mr, target) = (mr.clone(), target.clone());
        self.offload(move |engine| async move {
            let client = &engine.0.client;
            let gids = (engine.resolve_gid(&mr), engine.resolve_gid(&target));
            let (mr_gid, target_gid) = tokio::try_join!(gids.0, gids.1)?;
            client.mention_in_mr(&mr_gid, &target_gid, relation).await?;
            // The target's own list is GitLab's reading of that same line.
            tokio::try_join!(engine.read_related(&mr), engine.read_related(&target)).map(drop)
        })
    }

    pub fn load_statuses(&self, project: &str) -> Pending {
        let project = project.to_string();
        self.offload(|engine| async move {
            let statuses = engine.0.client.fetch_work_item_statuses(&project).await?;
            engine.write_meta(|store| store.set_statuses(project, statuses));
            Ok(())
        })
    }

    fn edit<Fut>(
        &self,
        item: &ItemRef,
        edit: Edit,
        call: impl FnOnce(Engine, ItemRef) -> Fut,
    ) -> Pending
    where
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let item = item.clone();
        let call = call(self.clone(), item.clone());
        self.offload(|engine| async move { engine.show(&item, edit, call).await })
    }

    /// Shows `edit` on `item` for as long as `call` runs.  `call` stores what
    /// the server answered, so the edit comes off over the confirmed copy,
    /// or over the old one when `call` failed.
    async fn show(
        &self,
        item: &ItemRef,
        edit: Edit,
        call: impl Future<Output = Result<()>>,
    ) -> Result<()> {
        let id = self.write(|store| store.add_edit(item, edit));
        let result = call.await;
        self.write(|store| store.remove_edit(id, item.kind));
        result
    }

    /// `input` carries the widget fields of `workItemUpdate` to change.
    fn edit_issue(&self, item: &ItemRef, edit: Edit, input: serde_json::Value) -> Pending {
        self.edit(item, edit, |engine, item| async move {
            anyhow::ensure!(
                item.kind == ItemKind::Issue,
                "{} is not an issue",
                item.reference()
            );
            let gid = engine.resolve_gid(&item).await?;
            engine.keep(engine.0.client.update_issue(&gid, input).await)
        })
    }

    /// Runs `post`, then reads the item's discussions: GitLab's rendering of
    /// a note is not what was sent.
    fn comment<T, Fut>(&self, item: &ItemRef, post: impl FnOnce(Engine, ItemRef) -> Fut) -> Pending
    where
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let item = item.clone();
        let post = post(self.clone(), item.clone());
        self.offload(|engine| async move {
            post.await?;
            let (kind, project, iid) = (item.kind, &item.project, &item.iid);
            let listed = engine.0.client.list_discussions(kind, project, iid).await;
            // A 404 for the item itself: deleted, moved, or hidden from the
            // token.
            if listed
                .as_ref()
                .is_err_and(anyhow::Error::is::<glab_api::NotFound>)
            {
                engine.remove(&item);
            }
            let discussions = listed?;
            engine.write(|store| store.set_discussions(item, discussions));
            Ok(())
        })
    }

    fn keep<T: Synced>(&self, answered: Result<T>) -> Result<()> {
        self.upsert(vec![answered?]);
        Ok(())
    }

    /// For a write GitLab answers without the item.  A failure is left to the
    /// next refresh: the write itself went through.
    async fn read_again(&self, item: &ItemRef) {
        if let Err(e) = self.read_items(std::slice::from_ref(item)).await {
            let error = format!("{e:#}");
            tracing::warn!(item = item.reference(), error, "not read again");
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
