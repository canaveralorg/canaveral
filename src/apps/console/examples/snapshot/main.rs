//! Writes a screen of the Console to a PNG file.

mod canvas_fixture;
mod render;

use std::{env, error::Error, process::ExitCode};

use canaveral_console::model::{palette::Appearance, route::Route};
use render::{render, FakeSession, Snapshot};

const USAGE: &str = "\
Usage: cargo run --example snapshot -- <file.png> [options]

  --route <name>         The screen, such as nodes or virtual-machines, or
                         organisation, project, vm, request or route for one
                         of the fake API's, or canvas for the sample graph
                         [connection]
  --appearance <name>    light or dark [light]
  --session <name>       signed-out, signed-in, connecting, expired or
                         unreachable, from a fake API [signed-out]
  --size <w>x<h>         The size of the content, in points [1280x800]
  --scale <number>       Pixels for each point [1]
  --keys <key,key>       Keys to press first, such as tab,down";

fn main() -> ExitCode {
    match run(env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let mut file = None;
    let mut canvas = false;
    let mut snapshot = Snapshot {
        route: Route::Connection,
        appearance: Appearance::Light,
        session: FakeSession::SignedOut,
        size: (1280, 800),
        scale: 1.,
        keys: Vec::new(),
    };
    while let Some(argument) = arguments.next() {
        if !argument.starts_with("--") {
            file = Some(argument);
            continue;
        }
        let value = arguments
            .next()
            .ok_or_else(|| format!("{argument} needs a value."))?;
        let unknown = || format!("{argument} does not accept {value}.");
        match argument.as_str() {
            "--route" => {
                canvas = value == "canvas";
                if !canvas {
                    snapshot.route = Route::all()
                        .find(|route| route.title().to_lowercase().replace(' ', "-") == value)
                        .or_else(|| render::detail(&value))
                        .ok_or_else(unknown)?;
                }
            }
            "--appearance" => {
                snapshot.appearance = match value.as_str() {
                    "light" => Appearance::Light,
                    "dark" => Appearance::Dark,
                    _ => return Err(unknown().into()),
                }
            }
            "--session" => {
                snapshot.session = match value.as_str() {
                    "signed-out" => FakeSession::SignedOut,
                    "signed-in" => FakeSession::SignedIn,
                    "connecting" => FakeSession::Connecting,
                    "expired" => FakeSession::Expired,
                    "unreachable" => FakeSession::Unreachable,
                    _ => return Err(unknown().into()),
                }
            }
            "--size" => {
                let (width, height) = value.split_once('x').ok_or_else(unknown)?;
                snapshot.size = (
                    width.parse().map_err(|_| unknown())?,
                    height.parse().map_err(|_| unknown())?,
                );
            }
            "--scale" => snapshot.scale = value.parse().map_err(|_| unknown())?,
            "--keys" => snapshot.keys = value.split(',').map(Into::into).collect(),
            _ => return Err(format!("{argument} is not an option.").into()),
        }
    }
    let file = file.ok_or("Name the file to write.")?;
    let image = if canvas {
        canvas_fixture::render(snapshot.appearance, snapshot.size, snapshot.scale, true)?
    } else {
        render(&snapshot)?
    };
    image.save(file)?;
    Ok(())
}
