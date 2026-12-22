//! The native-messaging host of the browser extension.
//!
//! The extension talks to the app over HTTP on this PC. While the app is closed that fails,
//! and the extension has the browser start this small program instead (it is registered as
//! `com.abdownloadmanager`), to which it talks over the standard input and output. To add
//! links, the program starts the app in the background if needed and hands them to the app's
//! local API.
//!
//! Only the official extension may use it. Browsers compare their extensions with the ones
//! that the registration allows, and the program checks the caller that they name again.

mod app;
mod http;
mod messages;

use messages::{Content, Message};
use std::io::{self, Read, Write};
use std::process::ExitCode;

const CHROME_ORIGIN: &str = "chrome-extension://bbobopahenonfdgjgaleledndnnfhooj/";
const FIREFOX_ID: &str = "firefox-integration@abdownloadmanager.com";

/// The id in the reply to a request that cannot be read.
const UNKNOWN_ID: &str = "N_error";

fn main() -> ExitCode {
    // Chrome and Edge name the caller in the first argument, Firefox in the second.
    if !std::env::args_os().skip(1).any(|argument| argument == CHROME_ORIGIN || argument == FIREFOX_ID) {
        eprintln!("This program is started by your browser for the AB Download Manager extension.");
        return ExitCode::from(2);
    }
    // It only fails when the browser is gone, so there is nobody to tell.
    let _ = serve(&mut io::stdin().lock(), &mut io::stdout().lock());
    ExitCode::SUCCESS
}

/// Answer requests until the browser closes the connection.
fn serve(input: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
    loop {
        let json = match messages::read(input) {
            Ok(Some(json)) => json,
            Ok(None) => return Ok(()),
            // Nobody knows where the next message begins.
            Err(e) => return messages::write_reply(output, UNKNOWN_ID, Err(e.to_string())),
        };
        match serde_json::from_slice::<Message>(&json) {
            Ok(request) => messages::write_reply(output, &request.id, answer(&request.content))?,
            Err(e) => messages::write_reply(output, UNKNOWN_ID, Err(format!("invalid message: {e}")))?,
        }
    }
}

/// Do what the extension asks for. An error is a text for its user.
fn answer(request: &Content) -> Result<(), String> {
    match request.action.as_deref() {
        Some("ping") => Ok(()),
        Some("add") => app::add(&request.payload),
        Some(other) => Err(format!("Handler for '{other}' not found")),
        None => Err("missing action".into()),
    }
}
