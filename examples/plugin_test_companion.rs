//! Companion fixture for the isolated Windows plugin supervisor tests.

#[path = "../src/plugins/framing.rs"]
mod framing;

use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use wisp_plugin_api::{
    Action, Button, Buttons, ClockFace, ClockInput, DockView, LauncherItem, LauncherItems, Menu, Message, Route, Text,
    Tile, TileIndex, TileState,
    lifecycle::{Plugin, PluginEvent},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let (Some(pipe_flag), Some(name), Some(data_flag), Some(data), None) =
        (args.next(), args.next(), args.next(), args.next(), args.next())
    else {
        return Err("test fixture expects --pipe and --data".into());
    };
    if pipe_flag != "--pipe" || !name.to_string_lossy().starts_with(r"\\.\pipe\wisp-plugin-") {
        return Err("test fixture expects a local Wisp pipe".into());
    }
    let data = std::path::PathBuf::from(data);
    if data_flag != "--data" || !data.is_absolute() || !data.is_dir() {
        return Err("test fixture expects an absolute plugin data directory".into());
    }
    std::fs::write(data.join("fixture.txt"), "plugin data")?;
    let mut pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(0x0011_0000)
        .open(name)?;
    let mut protocol = Plugin::connected(100);
    start(&mut protocol, &mut pipe)?;
    serve(&mut protocol, &mut pipe)
}

fn start(protocol: &mut Plugin, pipe: &mut std::fs::File) -> Result<(), Box<dyn std::error::Error>> {
    let command = framing::read_message(&mut *pipe, || Ok(()))?;
    let PluginEvent::Initialize(id) = protocol.received(0, 100, "fixture@wisp", command)? else {
        return Err("expected initialize".into());
    };
    framing::write_message(&protocol.reply(0, id, true)?, &mut *pipe)?;
    let mut buttons = Buttons::default();
    buttons.push(Button {
        action: Some(Action::Plugin(1)),
        ..Button::default()
    })?;
    buttons.push(Button {
        action: Some(Action::Plugin(2)),
        ..Button::default()
    })?;
    let view = DockView::new(Text::new("Fixture playing")?, buttons, Menu::default())?;
    framing::write_message(&protocol.view(Some(view))?, &mut *pipe)?;
    if std::env::current_exe()?
        .file_stem()
        .is_some_and(|name| name == "clock-companion")
    {
        let face = ClockFace {
            text: Some(Text::new("4:59")?),
            ..ClockFace::default()
        };
        framing::write_message(&protocol.clock_view(Some(face))?, &mut *pipe)?;
    }
    write_tile(protocol, false, pipe)?;
    // Four at once: the host's burst is three, so the fourth is dropped.
    for title in ["Fixture 1", "Fixture 2", "Fixture 3", "Fixture 4"] {
        framing::write_message(
            &protocol.notify(Text::new(title)?, Text::new("A tile is ready")?, Some(5))?,
            &mut *pipe,
        )?;
    }
    Ok(())
}

fn serve(protocol: &mut Plugin, pipe: &mut std::fs::File) -> Result<(), Box<dyn std::error::Error>> {
    let mut on = false;
    loop {
        let command = match framing::read_message(&mut *pipe, || Ok(())) {
            Ok(message) => message,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.into()),
        };
        let event = protocol.received(0, 100, "fixture@wisp", command)?;
        let (id, action, current) = match event {
            // Launcher queries: one item, unless the text asks for a delay or a crash.
            PluginEvent::Query { id, text } => {
                match text.as_str() {
                    "crash" => std::process::exit(5),
                    "slow" => std::thread::sleep(std::time::Duration::from_millis(250)),
                    _ => {}
                }
                let mut items = LauncherItems::default();
                items.push(LauncherItem::new(Text::new("Fixture result")?, 1))?;
                framing::write_message(&Message::V01(Route::Results { id, done: true, items }), &mut *pipe)?;
                continue;
            }
            PluginEvent::OpenResult { id, action } => {
                framing::write_message(&protocol.reply(0, id, action == 1)?, &mut *pipe)?;
                continue;
            }
            PluginEvent::Activate {
                id, action, current, ..
            } => (id, action, current),
            PluginEvent::TileActivate {
                id, action, current, ..
            } => {
                tile_reply(protocol, &mut on, id, current, action, pipe)?;
                continue;
            }
            PluginEvent::Shortcut { id, shortcut } => {
                framing::write_message(&protocol.shortcut_reply(0, id)?, &mut *pipe)?;
                write_tile(protocol, shortcut == 0, pipe)?;
                continue;
            }
            PluginEvent::ClockActivate { id, input } => {
                let face = match input {
                    ClockInput::Click => None,
                    ClockInput::Scroll(_) => Some(ClockFace {
                        text: Some(Text::new("4:58")?),
                        progress: Some(640),
                        ..ClockFace::default()
                    }),
                };
                framing::write_message(&protocol.reply(0, id, true)?, &mut *pipe)?;
                framing::write_message(&protocol.clock_view(face)?, &mut *pipe)?;
                continue;
            }
            PluginEvent::Environment(_) => continue,
            _ => return Err("expected activate".into()),
        };
        if current && action == 1 {
            // Exit mid-request to test crash recovery.
            std::process::exit(3);
        }
        if current && action == 2 {
            // Stay alive and withhold a result to exercise the host deadline.
            write_tile(protocol, on, pipe)?;
            loop {
                std::thread::park();
            }
        }
        framing::write_message(&protocol.reply(0, id, current)?, &mut *pipe)?;
    }
    Ok(())
}

fn tile_reply(
    protocol: &mut Plugin,
    on: &mut bool,
    id: wisp_plugin_api::Number,
    current: bool,
    action: u16,
    pipe: &mut std::fs::File,
) -> Result<(), Box<dyn std::error::Error>> {
    if current && action == 5 {
        *on = !*on;
    }
    framing::write_message(&protocol.reply(0, id, current)?, &mut *pipe)?;
    write_tile(protocol, *on, pipe)
}

fn write_tile(protocol: &mut Plugin, on: bool, pipe: &mut std::fs::File) -> Result<(), Box<dyn std::error::Error>> {
    let mut tile = Tile::new(Text::new("Fixture tile")?);
    tile.state = if on { TileState::On } else { TileState::Off };
    tile.action = Some(5);
    framing::write_message(&protocol.tile_view(TileIndex::FIRST, Some(tile))?, &mut *pipe)?;
    Ok(())
}
