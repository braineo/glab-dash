mod logging;

use anyhow::{Context, Result, anyhow};
use clap::Parser;
use glab_config::Config;
use glab_engine::Engine;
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

    let (done_tx, done_rx) = mpsc::unbounded_channel();
    let (script_tx, script_rx) = mpsc::unbounded_channel();
    let lua = glab_tui::script::create_lua(script_tx.clone()).map_err(|e| anyhow!("{e}"))?;
    let (config, hide_comment) = Config::load(&lua).context("Failed to load configuration")?;
    let engine = Engine::open(config, tokio::runtime::Handle::current()).await?;
    let app = App::new(engine, lua, hide_comment, done_tx, script_tx)?;

    // Openers run as local tasks: the Lua state cannot leave this thread.
    tokio::task::LocalSet::new()
        .run_until(Box::pin(glab_tui::run::run(app, done_rx, script_rx)))
        .await
}
