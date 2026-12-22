//! The `glab` global `config.lua` sees.  A full Lua, `io` and `os` included,
//! in the manner of wezterm's config: one state, on the UI thread, where an
//! opener runs as a local task and `glab.run` yields while its command runs.
//! `io.popen` and `os.execute` do not yield: they freeze the UI until done.
//!
//! ```lua
//! glab.opener("magit", function(item)
//!   glab.spawn({ "emacsclient", "-n", "--eval", ("(magit-status %q)"):format(path_of(item)) })
//! end)
//! ```
//!
//! | `glab.opener(name, fn)` | an entry in the `O` menu; `fn(item)` runs on pick |
//! | `glab.spawn(argv, {cwd=})` | starts and forgets; output to /dev/null |
//! | `glab.run(argv, {cwd=})` | waits; returns `ok, stdout, stderr` |
//! | `glab.notify(...)` | the status line |
//! | `glab.os` | `"linux"`, `"macos"`, … |

use std::process::{Command, Stdio};

use anyhow::{Result, anyhow};
use glab_core::domain::{Item, ItemKind, MergeRequest};
use mlua::{Function, Lua, Table, Variadic};
use tokio::sync::mpsc::UnboundedSender;

const OPENERS: &str = "glab.openers";

/// What a script has to say to the UI.
#[derive(Debug)]
pub enum ScriptMsg {
    /// From `glab.notify`.
    Notice(String),
    Failed(String),
}

/// What a handler sees as `item`.  Plain data, built on the UI thread and sent
/// to the Lua one.
#[derive(Debug, Clone)]
pub struct ScriptItem {
    pub kind: ItemKind,
    pub project: String,
    pub iid: String,
    pub reference: String,
    pub title: String,
    pub state: String,
    pub url: Option<String>,
    pub labels: Vec<String>,
    pub source_branch: Option<String>,
    pub target_branch: Option<String>,
}

impl ScriptItem {
    pub fn from_item(item: &impl Item) -> Self {
        Self {
            kind: item.kind(),
            project: item.project_path().to_string(),
            iid: item.iid().to_string(),
            reference: item.reference().to_string(),
            title: item.title().to_string(),
            state: item.state().to_string(),
            url: item.web_url().map(str::to_string),
            labels: item.labels().to_vec(),
            source_branch: None,
            target_branch: None,
        }
    }

    pub fn from_mr(mr: &MergeRequest) -> Self {
        Self {
            source_branch: Some(mr.source_branch.clone()),
            target_branch: Some(mr.target_branch.clone()),
            ..Self::from_item(mr)
        }
    }

    fn build_table(&self, lua: &Lua) -> mlua::Result<Table> {
        let t = lua.create_table()?;
        t.set(
            "kind",
            match self.kind {
                ItemKind::Issue => "issue",
                ItemKind::MergeRequest => "merge_request",
            },
        )?;
        t.set("project", self.project.as_str())?;
        t.set("iid", self.iid.as_str())?;
        t.set("reference", self.reference.as_str())?;
        t.set("title", self.title.as_str())?;
        t.set("state", self.state.as_str())?;
        t.set("url", self.url.as_deref())?;
        t.set("labels", self.labels.clone())?;
        t.set("source_branch", self.source_branch.as_deref())?;
        t.set("target_branch", self.target_branch.as_deref())?;
        Ok(t)
    }
}

pub struct Scripts {
    lua: Lua,
    tx: UnboundedSender<ScriptMsg>,
    /// In the order `config.lua` registered them.
    pub openers: Vec<String>,
}

impl Scripts {
    /// After `config.lua` has run, so its `glab.opener` calls are in.
    pub fn new(lua: Lua, tx: UnboundedSender<ScriptMsg>) -> Result<Self> {
        let openers = list_opener_names(&lua).map_err(|e| anyhow!("{e}"))?;
        Ok(Self { lua, tx, openers })
    }

    /// Must be called inside a `tokio::task::LocalSet`.
    pub fn open(&self, opener: String, item: &ScriptItem) {
        let tx = self.tx.clone();
        let call = find_opener(&self.lua, &opener).and_then(|f| {
            let table = item.build_table(&self.lua)?;
            Ok(f.map(|f| f.call_async::<()>(table)))
        });
        tokio::task::spawn_local(async move {
            let done = match call {
                Ok(Some(call)) => call.await,
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            };
            if let Err(e) = done {
                let _ = tx.send(ScriptMsg::Failed(format!("opener {opener}: {e}")));
            }
        });
    }
}

/// A Lua with the `glab` global, ready for `config.lua`.
pub fn create_lua(tx: UnboundedSender<ScriptMsg>) -> mlua::Result<Lua> {
    let lua = Lua::new();
    lua.set_named_registry_value(OPENERS, lua.create_table()?)?;

    let glab = lua.create_table()?;
    glab.set("os", std::env::consts::OS)?;
    glab.set(
        "opener",
        lua.create_function(|lua, (name, f): (String, Function)| {
            let openers: Table = lua.named_registry_value(OPENERS)?;
            let entry = lua.create_table()?;
            entry.set("name", name)?;
            entry.set("fn", f)?;
            openers.push(entry)
        })?,
    )?;
    glab.set(
        "spawn",
        lua.create_function(|_, (argv, opts): (Vec<String>, Option<Table>)| {
            let mut cmd = build_command(&argv, opts.as_ref())?;
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
            let mut child = cmd.spawn().map_err(|e| describe_spawn_error(&argv, &e))?;
            std::thread::spawn(move || child.wait());
            Ok(())
        })?,
    )?;
    glab.set(
        "run",
        lua.create_async_function(|_, (argv, opts): (Vec<String>, Option<Table>)| async move {
            let mut cmd = tokio::process::Command::from(build_command(&argv, opts.as_ref())?);
            let out = cmd
                .output()
                .await
                .map_err(|e| describe_spawn_error(&argv, &e))?;
            Ok((
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ))
        })?,
    )?;
    glab.set(
        "notify",
        lua.create_function(move |_, parts: Variadic<String>| {
            let _ = tx.send(ScriptMsg::Notice(parts.join(" ")));
            Ok(())
        })?,
    )?;
    lua.globals().set("glab", glab)?;
    Ok(lua)
}

/// stdin is /dev/null and the child has no controlling terminal: the TUI owns
/// the screen, so a git or ssh that would prompt for a password fails instead
/// of writing over it.
fn build_command(argv: &[String], opts: Option<&Table>) -> mlua::Result<Command> {
    let (program, rest) = argv
        .split_first()
        .ok_or_else(|| mlua::Error::runtime("argv is empty"))?;
    let mut cmd = Command::new(program);
    cmd.args(rest).stdin(Stdio::null());
    if let Some(cwd) = opts
        .map(|o| o.get::<Option<String>>("cwd"))
        .transpose()?
        .flatten()
    {
        cmd.current_dir(cwd);
    }
    // A session of its own drops the controlling terminal, so `/dev/tty`
    // cannot be opened, and keeps signals meant for glab-dash from the child.
    #[cfg(unix)]
    // SAFETY: setsid is async-signal-safe and touches no memory of ours.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(cmd)
}

fn describe_spawn_error(argv: &[String], e: &std::io::Error) -> mlua::Error {
    mlua::Error::runtime(format!("{}: {e}", argv[0]))
}

fn list_opener_names(lua: &Lua) -> mlua::Result<Vec<String>> {
    let openers: Table = lua.named_registry_value(OPENERS)?;
    openers
        .sequence_values::<Table>()
        .map(|entry| entry?.get("name"))
        .collect()
}

fn find_opener(lua: &Lua, name: &str) -> mlua::Result<Option<Function>> {
    let openers: Table = lua.named_registry_value(OPENERS)?;
    for entry in openers.sequence_values::<Table>() {
        let entry = entry?;
        if entry.get::<String>("name")? == name {
            return entry.get("fn");
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_mr() -> ScriptItem {
        ScriptItem {
            kind: ItemKind::MergeRequest,
            project: "group/proj".into(),
            iid: "7".into(),
            reference: "group/proj!7".into(),
            title: "t".into(),
            state: "opened".into(),
            url: None,
            labels: vec!["bug".into()],
            source_branch: Some("feature".into()),
            target_branch: Some("main".into()),
        }
    }

    /// Meaningful only when the tests themselves have a terminal: run them
    /// under `script -qc 'cargo test' /dev/null` to see it fail without setsid.
    #[tokio::test]
    async fn a_command_cannot_reach_the_terminal() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let lua = create_lua(tx).unwrap();
        let run: Function = lua
            .load(r#"function() return glab.run({ "sh", "-c", "(: </dev/tty) 2>/dev/null && echo tty || echo none" }) end"#)
            .eval()
            .unwrap();
        let (_, out): (bool, String) = run.call_async(()).await.unwrap();
        assert_eq!(out.trim(), "none");
    }

    #[tokio::test]
    async fn opener_sees_the_item_and_runs_commands() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let lua = create_lua(tx.clone()).unwrap();
        lua.load(
            r#"
            glab.opener("first", function() end)
            glab.opener("echo", function(item)
              local ok, out = glab.run({ "sh", "-c", "pwd; echo $0", item.source_branch }, { cwd = "/" })
              glab.notify(tostring(ok), item.kind, item.labels[1], (out:gsub("\n", " ")))
            end)
            glab.opener("boom", function() error("nope") end)
        "#,
        )
        .exec()
        .unwrap();
        let scripts = Scripts::new(lua, tx).unwrap();
        assert_eq!(scripts.openers, ["first", "echo", "boom"]);

        tokio::task::LocalSet::new()
            .run_until(async {
                scripts.open("echo".into(), &build_mr());
                let Some(ScriptMsg::Notice(msg)) = rx.recv().await else {
                    panic!("expected a notice");
                };
                assert_eq!(msg, "true merge_request bug / feature ");

                scripts.open("boom".into(), &build_mr());
                let Some(ScriptMsg::Failed(e)) = rx.recv().await else {
                    panic!("expected an error");
                };
                assert!(e.contains("nope"), "{e}");
            })
            .await;
    }
}
