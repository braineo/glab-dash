use std::io;
use std::time::Duration;

use anyhow::Result;
use crossterm::{
    event::{
        DisableMouseCapture, EnableMouseCapture, Event as CEvent, EventStream,
        KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::supports_keyboard_enhancement,
};
use futures::StreamExt;
use tokio::sync::mpsc;

use crate::app::{App, Done};
use crate::script::ScriptMsg;

pub async fn run(
    mut app: App,
    mut done_rx: mpsc::UnboundedReceiver<Done>,
    mut script_rx: mpsc::UnboundedReceiver<ScriptMsg>,
) -> Result<()> {
    // `try_init` gives raw mode, the alternate screen and a panic hook that
    // undoes both.  Mouse capture and the keyboard flags are ours to unset.
    // ponytail: the panic hook does not know about those two, so a panic leaves
    // mouse capture on.  Wrap them in the hook if that ever bites.
    let mut terminal = ratatui::try_init()?;
    let mut stdout = io::stdout();
    let has_keyboard_enhancement = supports_keyboard_enhancement().unwrap_or(false);
    execute!(stdout, EnableMouseCapture)?;
    if has_keyboard_enhancement {
        execute!(
            stdout,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }

    let mut event_stream = EventStream::new();

    let mut changed = app.ctx.engine.subscribe();

    // Block on select! for the first event, then drain the rest before
    // rendering once, so a burst of held keys coalesces into one paint.
    loop {
        if app.ui.needs_redraw {
            terminal.draw(|frame| app.render(frame))?;
            app.ui.needs_redraw = false;
        }

        tokio::select! {
            Some(Ok(event)) = event_stream.next() => {
                match event {
                    CEvent::Key(key)
                        if key.kind == crossterm::event::KeyEventKind::Press
                            && app.process_key(key) =>
                    {
                        break; // quit
                    }
                    CEvent::Resize(_, _) => {
                        app.ui.needs_redraw = true;
                    }
                    _ => {}
                }
            }
            Some(done) = done_rx.recv() => app.process_done(done),
            Some(msg) = script_rx.recv() => app.process_script_msg(msg),
            Ok(()) = changed.changed() => app.process_change(),
        }

        let mut quit = false;
        while crossterm::event::poll(Duration::ZERO)? {
            if let CEvent::Key(key) = crossterm::event::read()?
                && key.kind == crossterm::event::KeyEventKind::Press
                && app.process_key(key)
            {
                quit = true;
                break;
            }
        }
        while let Ok(done) = done_rx.try_recv() {
            app.process_done(done);
        }
        if quit {
            break;
        }
    }

    if has_keyboard_enhancement {
        execute!(terminal.backend_mut(), PopKeyboardEnhancementFlags)?;
    }
    execute!(terminal.backend_mut(), DisableMouseCapture)?;
    terminal.show_cursor()?;
    ratatui::try_restore()?;

    Ok(())
}
