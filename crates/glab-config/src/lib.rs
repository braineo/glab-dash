//! `config.lua`: a Lua chunk that returns the settings table, deserialized
//! straight into the domain's own types.  There is no second, stringly-typed
//! shape to convert from.

#[cfg(test)]
mod tests;

use anyhow::{Context, Result, anyhow};
use glab_core::filter::FilterCondition;
use glab_core::kanban::KanbanColumn;
use glab_core::sort::SortSpec;
use glab_core::sort::label_order::LabelOrders;
use glab_core::team::{Scope, Team};
use mlua::{Function, Lua, LuaSerdeExt, Table, Value};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub gitlab_url: String,
    pub token: String,
    /// Empty until filled from the token's owner at startup.
    #[serde(default)]
    pub me: String,
    #[serde(default = "default_refresh")]
    pub refresh_interval_secs: u64,
    #[serde(default)]
    pub teams: Vec<Team>,
    #[serde(default)]
    pub filters: Vec<FilterPreset>,
    #[serde(default)]
    pub sort_presets: Vec<SortPreset>,
    #[serde(default)]
    pub label_sort_orders: LabelOrders,
    #[serde(default)]
    pub kanban_columns: Vec<KanbanColumn>,
}

fn default_refresh() -> u64 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterPreset {
    pub name: String,
    /// Which list the preset applies to: `issue` or `merge_request`.
    pub kind: String,
    #[serde(default)]
    pub conditions: Vec<FilterCondition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortPreset {
    pub name: String,
    /// Which list the preset applies to: `issue` or `merge_request`.
    pub kind: String,
    pub specs: Vec<SortSpec>,
}

/// Written where the config should be when there is none, for the user to
/// edit.
pub const EXAMPLE: &str = include_str!("../config.example.lua");

/// The table's one key that is not data: `function(note) -> boolean`, kept
/// out of [`Config`] because it lives only as long as the `Lua` it came from.
pub const HIDE_COMMENT: &str = "hide_comment";

impl Config {
    /// Runs the file in `lua`, whose globals (`glab`) the caller has already
    /// set up, with `require` looking beside it first.
    pub fn load(lua: &Lua) -> Result<(Self, Option<Function>)> {
        let path = config_path()?;
        if !path.exists() {
            anyhow::bail!(
                "Config file not found at {}.\nCreate it with gitlab_url, token, me and teams.",
                path.display()
            );
        }
        let src = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read config at {}", path.display()))?;
        prepend_require_path(lua, &path)?;
        let (mut config, hide_comment) = Self::evaluate(lua, &src, &path.display().to_string())?;

        if let Ok(url) = std::env::var("GITLAB_URL") {
            config.gitlab_url = url;
        }
        if let Ok(token) = std::env::var("GITLAB_TOKEN") {
            config.token = token;
        }
        if config.teams.is_empty() {
            anyhow::bail!("at least one team must be configured");
        }
        if let Some(team) = config.teams.iter().find(|t| t.tracking_projects.is_empty()) {
            anyhow::bail!("team '{}' has no tracking_projects", team.name);
        }

        Ok((config, hide_comment))
    }

    /// `name` is what Lua's error messages call the chunk.
    pub fn evaluate(lua: &Lua, src: &str, name: &str) -> Result<(Self, Option<Function>)> {
        let table: Table = lua
            .load(src)
            .set_name(name)
            .eval()
            .map_err(|e| anyhow!("{e}"))?;
        let hide_comment: Option<Function> = table
            .get(HIDE_COMMENT)
            .map_err(|e| anyhow!("{HIDE_COMMENT} must be a function(note): {e}"))?;
        table
            .set(HIDE_COMMENT, Value::Nil)
            .map_err(|e| anyhow!("{e}"))?;
        let config = lua
            .from_value(Value::Table(table))
            .map_err(|e| anyhow!("{name}: {e}"))?;
        Ok((config, hide_comment))
    }

    pub fn is_tracking_project(&self, path: &str) -> bool {
        self.teams
            .iter()
            .any(|t| t.tracking_projects.iter().any(|p| p == path))
    }

    /// One fetch covers all teams, so switching teams filters rather than
    /// reloads.
    pub fn all_tracking_projects(&self) -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        for team in &self.teams {
            for p in &team.tracking_projects {
                if !all.contains(p) {
                    all.push(p.clone());
                }
            }
        }
        all
    }

    /// `None` spans every team's.
    pub fn team_tracking_projects(&self, team: Option<usize>) -> Vec<String> {
        match team.and_then(|i| self.teams.get(i)) {
            Some(t) => t.tracking_projects.clone(),
            None => self.all_tracking_projects(),
        }
    }

    fn primary_tracking_project(&self) -> &str {
        self.teams
            .first()
            .and_then(|t| t.tracking_projects.first())
            .map_or("", String::as_str)
    }

    /// Everything before the last `/`: iterations are defined on the group,
    /// not the project.
    pub fn team_tracking_group(&self, team: Option<usize>) -> &str {
        let primary = team
            .and_then(|i| self.teams.get(i))
            .and_then(|t| t.tracking_projects.first())
            .map_or_else(|| self.primary_tracking_project(), String::as_str);
        primary.rsplit_once('/').map_or(primary, |(group, _)| group)
    }

    pub fn all_members(&self) -> Vec<String> {
        let mut members: Vec<String> = self.teams.iter().flat_map(|t| t.members.clone()).collect();
        if !members.contains(&self.me) {
            members.push(self.me.clone());
        }
        members.sort();
        members.dedup();
        members
    }

    pub fn scope(&self, team: Option<usize>) -> Scope<'_> {
        Scope {
            team: team.and_then(|i| self.teams.get(i)),
            me: &self.me,
        }
    }

    /// `None` spans every team's.
    pub fn members(&self, team: Option<usize>) -> Vec<String> {
        team.map_or_else(|| self.all_members(), |idx| self.team_members(idx))
    }

    pub fn team_members(&self, team_idx: usize) -> Vec<String> {
        self.teams.get(team_idx).map_or_default(|t| {
            let mut m = t.members.clone();
            if !m.contains(&self.me) {
                m.push(self.me.clone());
            }
            m
        })
    }
}

pub fn config_path() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("GLAB_DASH_CONFIG") {
        return Ok(PathBuf::from(p));
    }
    let config_dir = dirs::config_dir().context("Could not determine config directory")?;
    Ok(config_dir.join("glab-dash").join("config.lua"))
}

pub fn write_example(path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("Failed to create {}", dir.display()))?;
    }
    std::fs::write(path, EXAMPLE).with_context(|| format!("Failed to write {}", path.display()))
}

fn prepend_require_path(lua: &Lua, config: &Path) -> Result<()> {
    let Some(dir) = config.parent() else {
        return Ok(());
    };
    let package: Table = lua.globals().get("package").map_err(|e| anyhow!("{e}"))?;
    let old: String = package.get("path").map_err(|e| anyhow!("{e}"))?;
    let dir = dir.display();
    package
        .set("path", format!("{dir}/?.lua;{dir}/?/init.lua;{old}"))
        .map_err(|e| anyhow!("{e}"))
}
