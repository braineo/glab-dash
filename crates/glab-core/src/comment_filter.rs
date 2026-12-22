//! The config's `hide_comment`: `function(note) -> boolean`.

use mlua::{Function, Lua};

use crate::domain::{Discussion, Note};

#[derive(Default)]
pub struct CommentFilter {
    /// The `Lua` is kept because a `Function` does not keep its state alive.
    script: Option<(Lua, Function)>,
}

impl CommentFilter {
    // ponytail: no instruction-count hook, so `while true do end` in the config
    // hangs whoever calls `visible_threads`.  Add `Lua::set_hook` if that bites.
    pub fn new(lua: Lua, hide_comment: Function) -> Self {
        Self {
            script: Some((lua, hide_comment)),
        }
    }

    pub fn visible_threads(&self, discussions: Vec<Discussion>) -> Vec<Discussion> {
        discussions
            .into_iter()
            .filter_map(|mut d| {
                d.notes.retain(|n| !self.hides(n));
                let any = d.comments().next().is_some();
                any.then_some(d)
            })
            .collect()
    }

    pub fn hides(&self, note: &Note) -> bool {
        let Some((lua, predicate)) = &self.script else {
            return false;
        };
        match note_table(lua, note).and_then(|t| predicate.call::<bool>(t)) {
            Ok(hide) => hide,
            Err(e) => {
                tracing::warn!("hide_comment failed: {e}");
                false
            }
        }
    }
}

fn note_table(lua: &Lua, note: &Note) -> mlua::Result<mlua::Table> {
    let t = lua.create_table()?;
    t.set("author", note.author.username.as_str())?;
    t.set("body", note.body.as_str())?;
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::CommentFilter;
    use crate::domain::{Note, User};
    use chrono::Utc;

    fn note(author: &str, body: &str) -> Note {
        Note {
            id: 1,
            body: body.to_string(),
            author: User {
                id: "1".into(),
                username: author.to_string(),
            },
            created_at: Utc::now(),
            system: false,
            resolvable: false,
            resolved: false,
        }
    }

    fn compile(src: &str) -> CommentFilter {
        let lua = mlua::Lua::new();
        let f = lua.load(src).eval().unwrap();
        CommentFilter::new(lua, f)
    }

    #[test]
    fn the_default_filter_hides_nothing() {
        assert!(!CommentFilter::default().hides(&note("gitlab-bot", "/test")));
    }

    #[test]
    fn a_raising_script_keeps_the_note() {
        let filter = compile("function(note) error('boom') end");
        assert!(!filter.hides(&note("alice", "hi")));
    }
}
