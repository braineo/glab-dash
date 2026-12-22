mod logging;

use anyhow::{Context, Result, anyhow};
use clap::Parser;
use glab_api::GitLabClient;
use glab_config::Config;
use glab_store::Db;
use glab_tui::app::App;
use tokio::sync::mpsc;

/// Ultra-fast TUI for managing GitLab issues and merge requests across teams.
#[derive(Parser)]
#[command(name = "glab-dash", version, about)]
struct Cli;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let _log_guard = logging::init()?;
    Cli::parse();
    let path = glab_config::config_path()?;
    if !path.exists() {
        glab_config::write_example(&path)?;
        println!(
            "Wrote an example config to {}.\nFill in your GitLab URL, token and teams, then run glab-dash again.",
            path.display()
        );
        return Ok(());
    }

    let (async_tx, async_rx) = mpsc::unbounded_channel();
    let lua = glab_tui::script::create_lua(async_tx.clone()).map_err(|e| anyhow!("{e}"))?;
    let (mut config, hide_comment) = Config::load(&lua).context("Failed to load configuration")?;
    let client = GitLabClient::new(&config.gitlab_url, &config.token)
        .context("Failed to create GitLab client")?;
    if config.me.is_empty() {
        config.me = fetch_token_owner(&client)
            .await
            .context("`me` is not set, and asking GitLab who owns the token failed")?;
    }
    let db = Db::open().context("Failed to open database")?;

    let app = App::new(config, lua, hide_comment, client, async_tx, db)?;

    // Openers run as local tasks: the Lua state cannot leave this thread.
    tokio::task::LocalSet::new()
        .run_until(Box::pin(glab_tui::run::run(app, async_rx)))
        .await
}

async fn fetch_token_owner(client: &GitLabClient) -> Result<String> {
    let user = client.get_authenticated_user().await?;
    user.get("username")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .context("no username in GitLab's answer")
}
