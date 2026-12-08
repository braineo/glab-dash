mod logging;
mod onboarding;
#[cfg(test)]
mod onboarding_tests;

use anyhow::{Context, Result};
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
    let config = if onboarding::needs_onboarding() {
        onboarding::run_onboarding().await?
    } else {
        Config::load().context("Failed to load configuration")?
    };
    let client = GitLabClient::new(&config.gitlab_url, &config.token)
        .context("Failed to create GitLab client")?;
    let db = Db::open().context("Failed to open database")?;

    let (async_tx, async_rx) = mpsc::unbounded_channel();
    let app = App::new(config, client, async_tx, db);

    glab_tui::run::run(app, async_rx).await
}
