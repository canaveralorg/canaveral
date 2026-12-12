#![forbid(unsafe_code)]

// A standalone live-media program. Neither the installed daemon nor its
// general-purpose API accepts installation requests.
#[cfg(unix)]
mod disk;
#[cfg(unix)]
mod setup;

#[cfg(unix)]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    setup::serve().await
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("USB installation requires Linux");
    std::process::ExitCode::FAILURE
}
