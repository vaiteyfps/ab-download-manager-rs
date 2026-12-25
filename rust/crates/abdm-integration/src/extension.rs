//! The official browser extension, as browsers name it.

/// In Chrome and its relatives: how they name it to a program that they start. The `Origin` of
/// its requests is the same without the slash at the end.
pub const CHROME_EXTENSION: &str = "chrome-extension://bbobopahenonfdgjgaleledndnnfhooj/";
/// In Firefox. (There, the `Origin` of its requests is another one in every profile.)
pub const FIREFOX_EXTENSION: &str = "firefox-integration@abdownloadmanager.com";
