# glab-dash

Ultra-fast TUI for managing GitLab issues and merge requests across teams.

Built with Rust, ratatui, and the GitLab GraphQL API. Data is cached in SQLite for instant startup; incremental fetches keep things in sync.

## Install

```bash
# From source
cargo install --path .

# Or just build
cargo build --release
```

## Setup

The config is `~/.config/glab-dash/config.lua`: a Lua 5.4 chunk, bundled with
glab-dash, that returns the settings table — in the manner of wezterm's config.
Run `glab-dash` once without one and it writes
[an example](crates/glab-config/config.example.lua) there to edit:

```lua
return {
  gitlab_url = "https://gitlab.com",
  token = os.getenv("GITLAB_TOKEN"),   -- needs api scope
  -- me = "your-username",             -- defaults to the token's owner

  -- Issues assigned to members are fetched, plus every item of the projects
  -- a team tracks. Teams may share projects.
  teams = {
    { name = "my-team", members = { "alice", "bob" }, tracking_projects = { "org/team-tracker" } },
  },

  -- Which comments the conversation view hides; leave it out to hide nothing.
  hide_comment = function(note)
    return note.author:match("bot") ~= nil
  end,
}
```

A `hide_comment` that raises on a note keeps that note rather than losing it to
a typo. A misspelled key is an error, not silently ignored. `require` looks in
the config directory first, so the file can be split into modules.

You can override with environment variables: `GITLAB_URL`, `GITLAB_TOKEN`.
Or set `GLAB_DASH_CONFIG` to use a config file at a custom path.

### Open with…

`O` on an issue or merge request opens a menu of the openers the config
registers with `glab.opener`:

```lua
local function git(dir, ...)
  return glab.run({ "git", "-C", dir, ... })
end

-- The clone itself, switched to the MR's branch, unless it has changes;
-- then a worktree under `.worktree/`, which an earlier open may have made.
local function checkout(item)
  local repo = os.getenv("HOME") .. "/src/" .. item.project
  if item.kind ~= "merge_request" then return repo end
  local wt = repo .. "/.worktree/mr-" .. item.iid
  if glab.run({ "test", "-d", wt }) then return wt end
  local ok, _, err = git(repo, "fetch", "origin", item.source_branch)
  if not ok then error(err) end
  local _, changes = git(repo, "status", "--porcelain", "--untracked-files=no")
  if changes == "" and git(repo, "switch", item.source_branch) then return repo end
  ok, _, err = git(repo, "worktree", "add", wt, item.source_branch)
  if not ok then error(err) end
  return wt
end

glab.opener("magit", function(item)
  glab.spawn({ "emacsclient", "-n", "--eval", ("(magit-status %q)"):format(checkout(item)) })
end)

glab.opener("claude desktop", function(item)
  local open = glab.os == "macos" and "open" or "xdg-open"
  glab.spawn({ open, "claude://code/new?folder=" .. checkout(item) })
end)

return { --[[ settings ]] }
```

|                            |                                                              |
| -------------------------- | ------------------------------------------------------------ |
| `glab.opener(name, fn)`    | a menu entry; `fn(item)` runs when picked                    |
| `glab.spawn(argv, {cwd=})` | starts a program and does not wait                           |
| `glab.run(argv, {cwd=})`   | waits, without freezing the UI; returns `ok, stdout, stderr` |
| `glab.notify(...)`         | writes to the status line                                    |
| `glab.os`                  | `"linux"` or `"macos"`                                       |

`item` has `kind` (`issue` / `merge_request`), `project`, `iid`, `reference`,
`title`, `state`, `url`, `labels`, and on a merge request `source_branch` and
`target_branch`. An error a handler raises is shown like any other failure.

Openers run on the UI thread, as wezterm's event handlers do: `glab.run` yields
while its command runs, but `io.popen` and `os.execute` freeze the UI until
they return. Commands run in a session of their own, with no stdin and no
terminal: a git or ssh that would ask for a password fails with an error instead
of writing over the screen, and closing glab-dash's terminal leaves them running.

### Saved filters

Add reusable filters to the table:

```lua
filters = {
  {
    name = "My open MRs",
    kind = "merge_request",
    conditions = {
      { field = "author", op = "eq", value = "$me" },
      { field = "state", op = "eq", value = "opened" },
    },
  },
},
```

## Views

Switch views with number keys:

| Key | View           | Description                         |
| --- | -------------- | ----------------------------------- |
| `1` | Dashboard      | Iteration board with health metrics |
| `2` | Issues         | All tracked issues                  |
| `3` | Merge Requests | All tracked MRs                     |
| `4` | Planning       | Issues grouped by iteration         |

## Key Bindings

Press `?` in any view to see the full help overlay.

### Global

| Key            | Action                  |
| -------------- | ----------------------- |
| `1-4`          | Switch view             |
| `q` / `Ctrl+c` | Quit                    |
| `Esc`          | Go back / close overlay |
| `?`            | Toggle help             |
| `t`            | Switch team             |
| `E`            | Show last error         |

### Lists (Issues, MRs, Planning, Dashboard)

| Key        | Action                      |
| ---------- | --------------------------- |
| `j/k`      | Move down/up                |
| `g/G`      | Jump to top/bottom          |
| `Ctrl+d/u` | Page down/up                |
| `Enter`    | Open detail view            |
| `/`        | Fuzzy search                |
| `r`        | Refresh                     |
| `R`        | Full refresh (re-fetch all) |
| `o`        | Open in browser             |
| `f`        | Filter menu                 |
| `F`        | Clear all filters           |
| `S`        | Sort by field               |
| `Tab`      | Focus filter bar            |

### Issue Actions

| Key | Action            |
| --- | ----------------- |
| `s` | Set status        |
| `x` | Close / Reopen    |
| `l` | Set labels        |
| `a` | Set assignee      |
| `c` | Add comment       |
| `i` | Move to iteration |
| `o` | Open in browser   |
| `O` | Open with…        |

### MR Actions

| Key | Action          |
| --- | --------------- |
| `A` | Approve MR      |
| `M` | Merge MR        |
| `x` | Close MR        |
| `l` | Set labels      |
| `a` | Set assignee    |
| `c` | Add comment     |
| `o` | Open in browser |
| `O` | Open with…      |

### Detail View

| Key   | Action                                         |
| ----- | ---------------------------------------------- |
| `j/k` | Scroll down/up                                 |
| `o`   | Open in browser                                |
| `r`   | Reply to thread (or new comment if no threads) |

### Dashboard

| Key   | Action                            |
| ----- | --------------------------------- |
| `Tab` | Toggle health panel / board focus |
| `[/]` | Switch column                     |

## Data & Cache

Data is stored in `~/.cache/glab-dash/data.db` (SQLite).

On startup, cached data is loaded instantly. A background fetch syncs with GitLab incrementally (only items updated since the last fetch). Auto-refresh runs every 60 seconds by default.

### Reset fetch timestamp

If you need to re-sync without pulling every issue:

```bash
# Re-fetch everything updated in the last 24 hours
sqlite3 ~/.cache/glab-dash/data.db \
  "INSERT OR REPLACE INTO kv (key, value) VALUES ('last_fetched_at', $(date -d '24 hours ago' +%s))"

# Or clear entirely (next fetch pulls everything)
sqlite3 ~/.cache/glab-dash/data.db "DELETE FROM kv WHERE key = 'last_fetched_at'"
```

### Clear all cached data

```bash
rm ~/.cache/glab-dash/data.db
```

## Development

```bash
cargo build --workspace  # dev build
cargo run                # run
cargo test --workspace   # run tests
make all                 # format + lint + test (pre-commit check)
make install             # build release + install
```
