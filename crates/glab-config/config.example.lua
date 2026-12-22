-- glab-dash configuration: a Lua 5.4 chunk that returns the settings table.
-- `io`, `os` and `require` are available; `require` looks in this directory
-- first.  A misspelled key is an error, not silently ignored.

-- `O` on an issue or merge request lists the openers registered here.  See the
-- README for the `glab` functions and what `item` holds.
--
-- glab.opener("browser", function(item)
--   glab.spawn({ glab.os == "macos" and "open" or "xdg-open", item.url })
-- end)

return {
  gitlab_url = "https://gitlab.com",

  -- A personal access token with the `api` scope, from
  -- <gitlab_url>/-/user_settings/personal_access_tokens.
  token = os.getenv("GITLAB_TOKEN") or "glpat-xxxxxxxxxxxxxxxxxxxx",

  -- Your username.  Leave it out to use whoever the token belongs to.
  -- me = "your-username",

  -- Issues assigned to members are fetched, plus every item of the projects a
  -- team tracks.  Teams may share projects.
  teams = {
    {
      name = "my-team",
      members = { "alice", "bob" },
      tracking_projects = { "my-group/my-project" },
    },
  },

  filters = {
    {
      name = "My open issues",
      kind = "issue",
      conditions = {
        { field = "assignee", op = "eq", value = "$me" },
        { field = "state", op = "eq", value = "opened" },
      },
    },
    {
      name = "Unassigned issues",
      kind = "issue",
      conditions = {
        { field = "assignee", op = "eq", value = "none" },
        { field = "state", op = "eq", value = "opened" },
      },
    },
    {
      name = "My open MRs",
      kind = "merge_request",
      conditions = {
        { field = "author", op = "eq", value = "$me" },
        { field = "state", op = "eq", value = "opened" },
      },
    },
    {
      name = "Needs my review",
      kind = "merge_request",
      conditions = {
        { field = "reviewer", op = "contains", value = "$me" },
        { field = "draft", op = "eq", value = "false" },
        { field = "approved_by", op = "not_contains", value = "$me" },
        { field = "state", op = "eq", value = "opened" },
      },
    },
    {
      name = "Ready to merge",
      kind = "merge_request",
      conditions = {
        { field = "draft", op = "eq", value = "false" },
        { field = "state", op = "eq", value = "opened" },
      },
    },
  },

  -- Which comments the conversation view hides.  This one hides accounts with
  -- `bot` as a hyphen-delimited word (`testing-bot`, `bot-testing`, not
  -- `robot`) and comments whose first word is a quick action (`/test`), while
  -- one opening on a path like `/etc/hosts` stays.  Lua patterns have no
  -- alternation, hence the hyphen padding.
  hide_comment = function(note)
    local first = note.body:match("^%S+")
    return ("-" .. note.author .. "-"):match("%-bot%-") ~= nil
        or (first ~= nil and first:match("^/%a[%w_-]*$") ~= nil)
  end,
}
