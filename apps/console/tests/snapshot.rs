//! The development renderer in `examples/snapshot`. It needs the main thread,
//! so this is a program and not a set of `#[test]` functions.

// The test draws two of the fake sessions, and the example offers all of them.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../examples/snapshot/render.rs"]
mod render;

#[cfg(target_os = "macos")]
fn main() {
    use std::collections::HashSet;

    use canaveral_console::model::{
        palette::{Appearance, Palette, Rgb},
        route::Route,
    };
    use render::{render, FakeSession, Snapshot};

    let mut images = Vec::new();
    for (appearance, scale, session) in [
        (Appearance::Light, 1., FakeSession::SignedIn),
        (Appearance::Dark, 2., FakeSession::SignedOut),
    ] {
        let image = render(&Snapshot {
            route: Route::Account,
            appearance,
            session,
            size: (800, 600),
            scale,
            keys: Vec::new(),
        })
        .unwrap();
        let pixels = scale as u32;
        assert_eq!(image.dimensions(), (800 * pixels, 600 * pixels));

        // An empty corner shows the canvas of the palette that was asked for.
        let Rgb(canvas) = Palette::of(appearance).canvas;
        let [_, red, green, blue] = canvas.to_be_bytes();
        let corner = image.get_pixel(image.width() - 1, image.height() - 1);
        assert_eq!(corner.0, [red, green, blue, 255], "{appearance:?}");

        // Text has many shades at its edges, and plain surfaces only a few.
        let shades: HashSet<_> = image.pixels().collect();
        assert!(shades.len() > 50, "{appearance:?}: {} shades", shades.len());
        images.push(image);
    }
    println!("snapshot: drew {} images", images.len());
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("snapshot: not run, because the renderer is only tried on macOS");
}
