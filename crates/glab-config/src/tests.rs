use crate::{Config, EXAMPLE};
use glab_core::filter::{Field, Op};
use mlua::Lua;

fn parse(src: &str) -> anyhow::Result<Config> {
    Config::evaluate(&Lua::new(), src, "config.lua").map(|(config, _)| config)
}

#[test]
fn test_parse_config() {
    let config = parse(
        r#"
return {
  gitlab_url = "https://gitlab.example.com",
  token = "glpat-test",
  me = "binbin",
  teams = {
    { name = "frontend", members = { "alice", "bob" }, tracking_projects = { "org/tracker" } },
    { name = "platform", members = { "charlie", "dave" }, tracking_projects = { "org/tracker" } },
  },
  filters = {
    {
      name = "My issues",
      kind = "issue",
      conditions = { { field = "assignee", op = "eq", value = "$me" } },
    },
  },
}
"#,
    )
    .unwrap();
    assert_eq!(config.gitlab_url, "https://gitlab.example.com");
    assert_eq!(config.token, "glpat-test");
    assert_eq!(config.me, "binbin");
    assert_eq!(config.all_tracking_projects(), vec!["org/tracker"]);
    assert!(config.is_tracking_project("org/tracker"));
    assert!(!config.is_tracking_project("other/repo"));
    assert_eq!(config.teams.len(), 2);
    assert_eq!(config.teams[0].name, "frontend");
    assert_eq!(config.teams[0].members, vec!["alice", "bob"]);
    assert_eq!(config.teams[1].name, "platform");
    assert_eq!(config.filters.len(), 1);
    assert_eq!(config.filters[0].name, "My issues");
    assert_eq!(config.filters[0].conditions[0].field, Field::Assignee);
    assert_eq!(config.filters[0].conditions[0].op, Op::Eq);
    assert_eq!(config.filters[0].conditions[0].value, "$me");
    assert_eq!(config.refresh_interval_secs, 60); // default
}

fn with_team(team: &str) -> String {
    format!(
        r#"return {{
  gitlab_url = "https://gitlab.com", token = "test", me = "binbin",
  teams = {{ {team} }},
}}"#
    )
}

#[test]
fn test_parse_config_multi_project() {
    let config = parse(&with_team(
        r#"{ name = "team", members = { "alice" }, tracking_projects = { "org/tracker", "org/other-tracker" } }"#,
    ))
    .unwrap();
    assert_eq!(config.all_tracking_projects().len(), 2);
    assert!(config.is_tracking_project("org/tracker"));
    assert!(config.is_tracking_project("org/other-tracker"));
    assert!(!config.is_tracking_project("org/unrelated"));
    assert_eq!(config.primary_tracking_project(), "org/tracker");
}

#[test]
fn test_team_members_includes_me() {
    let config = parse(&with_team(
        r#"{ name = "team", members = { "alice", "bob" }, tracking_projects = { "org/repo" } }"#,
    ))
    .unwrap();
    let members = config.team_members(0);
    assert!(members.iter().any(|m| m == "alice"));
    assert!(members.iter().any(|m| m == "bob"));
    assert!(members.iter().any(|m| m == "binbin"));
}

#[test]
fn test_team_members_no_duplicate_me() {
    let config = parse(
        r#"return {
  gitlab_url = "https://gitlab.com", token = "test", me = "alice",
  teams = { { name = "team", members = { "alice", "bob" }, tracking_projects = { "org/repo" } } },
}"#,
    )
    .unwrap();
    let members = config.team_members(0);
    assert_eq!(members.iter().filter(|m| *m == "alice").count(), 1);
}

#[test]
fn test_team_members_invalid_index() {
    let config = parse(&with_team("")).unwrap();
    let members = config.team_members(99);
    assert_eq!(members, Vec::<String>::new());
}

fn with(section: &str) -> String {
    format!(
        r#"return {{
  gitlab_url = "https://gitlab.com", token = "test", me = "binbin",
  teams = {{ {{ name = "team", members = {{ "alice" }}, tracking_projects = {{ "org/repo" }} }} }},
  {section}
}}"#
    )
}

#[test]
fn a_misspelled_field_is_rejected_rather_than_dropped() {
    let err = parse(&with(
        r#"filters = { { name = "Mine", kind = "issue",
           conditions = { { field = "assignees", op = "eq", value = "$me" } } } },"#,
    ))
    .unwrap_err();
    assert!(err.to_string().contains("assignees"), "{err}");
}

#[test]
fn a_misspelled_key_is_rejected_rather_than_ignored() {
    let err = parse(&with("refresh_interval_sec = 30,")).unwrap_err();
    assert!(err.to_string().contains("refresh_interval_sec"), "{err}");
}

#[test]
fn an_operator_parses_from_either_its_name_or_its_symbol() {
    let filter = |op: &str| {
        with(&format!(
            r#"filters = {{ {{ name = "Mine", kind = "merge_request",
               conditions = {{ {{ field = "approved_by", op = "{op}", value = "$me" }} }} }} }},"#
        ))
    };
    let named = parse(&filter("not_contains")).unwrap();
    let symbolic = parse(&filter("!~")).unwrap();
    assert_eq!(named.filters[0].conditions[0].op, Op::NotContains);
    assert_eq!(symbolic.filters[0].conditions[0].op, Op::NotContains);
}

#[test]
fn a_sort_preset_may_leave_the_direction_out() {
    let config = parse(&with(
        r#"sort_presets = { { name = "Newest", kind = "issue", specs = { { field = "updated_at" } } } },"#,
    ))
    .unwrap();
    let spec = &config.sort_presets[0].specs[0];
    assert_eq!(spec.field, glab_core::sort::SortField::UpdatedAt);
    assert_eq!(spec.direction, glab_core::sort::SortDirection::Desc);
}

#[test]
fn label_orders_and_kanban_columns_parse_into_the_domain_shapes() {
    let config = parse(&with(
        r#"label_sort_orders = { { scope = "workflow", values = { "todo", "doing", "done" } } },
           kanban_columns = { { name = "Doing", statuses = { "In Progress", "In Review" } } },"#,
    ))
    .unwrap();
    assert_eq!(
        config.label_sort_orders.values("workflow"),
        ["todo", "doing", "done"]
    );
    assert!(config.kanban_columns[0].matches(Some("in progress")));
}

#[test]
fn hide_comment_is_handed_back_as_a_function_not_a_field() {
    let lua = Lua::new();
    let (_, hide) = Config::evaluate(
        &lua,
        &with("hide_comment = function(note) return true end,"),
        "config.lua",
    )
    .unwrap();
    assert!(hide.unwrap().call::<bool>(()).unwrap());
    assert!(parse(&with(r#"hide_comment = "not a function","#)).is_err());
}

#[test]
fn the_example_parses() {
    let lua = Lua::new();
    let (config, hide_comment) = Config::evaluate(&lua, EXAMPLE, "config.lua").unwrap();
    assert_eq!(config.me, "");
    assert_eq!(config.teams[0].tracking_projects, ["my-group/my-project"]);
    assert!(config.filters.iter().any(|f| f.name == "Needs my review"));
    assert!(hide_comment.is_some());
}

#[test]
fn the_example_hides_bot_threads_and_quick_actions_but_keeps_paths() {
    use chrono::Utc;
    use glab_core::comment_filter::CommentFilter;
    use glab_core::domain::{Discussion, Note, User};

    let note = |author: &str, body: &str| Note {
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
    };
    let thread = |id: &str, notes: Vec<Note>| Discussion {
        id: id.to_string(),
        notes,
    };

    let lua = Lua::new();
    let (_, hide_comment) = Config::evaluate(&lua, EXAMPLE, "config.lua").unwrap();
    let filter = CommentFilter::new(lua, hide_comment.unwrap());
    let threads = vec![
        thread("bot", vec![note("gitlab-bot", "e2e results: all green")]),
        thread("prefix", vec![note("bot-testing", "coverage dropped")]),
        thread("robot", vec![note("robotnik", "not a bot account")]),
        thread("cmd", vec![note("alice", "/test --some-param --other")]),
        thread(
            "mixed",
            vec![
                note("gitlab-bot", "pipeline passed"),
                note("alice", "looks good"),
            ],
        ),
        thread("path", vec![note("alice", "/etc/hosts needs the entry")]),
        thread("prose", vec![note("alice", "see /etc/hosts\nand fix it")]),
    ];
    let kept = filter.visible_threads(threads);
    let ids: Vec<&str> = kept.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["robot", "mixed", "path", "prose"]);
    assert_eq!(kept[0].notes.len(), 1);
}

fn scoped_config() -> Config {
    parse(
        r#"
return {
  gitlab_url = "https://gitlab.example.com",
  token = "t",
  me = "binbin",
  teams = {
    { name = "alpha", members = { "alice" }, tracking_projects = { "org/shared" } },
    { name = "beta", members = { "bob" }, tracking_projects = { "org/shared" } },
    { name = "gamma", members = { "carol" }, tracking_projects = { "org/gamma" } },
  },
}
"#,
    )
    .unwrap()
}

#[test]
fn each_team_names_its_own_projects_and_all_spans_them() {
    let config = scoped_config();
    assert_eq!(config.team_tracking_projects(Some(0)), ["org/shared"]);
    assert_eq!(config.team_tracking_projects(Some(2)), ["org/gamma"]);
    assert_eq!(
        config.team_tracking_projects(None),
        ["org/shared", "org/gamma"]
    );
    assert_eq!(config.all_tracking_projects(), ["org/shared", "org/gamma"]);
    assert_eq!(config.team_tracking_group(Some(2)), "org");
}
