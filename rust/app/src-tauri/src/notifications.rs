//! Notifications of Windows.

use crate::app::app;
use rfd::{MessageDialog, MessageLevel};
use tauri::async_runtime::spawn_blocking;
use tauri_plugin_notification::NotificationExt;

/// Show a notification.
pub(crate) fn show(title: impl Into<String>, text: impl Into<String>) {
    let (title, text) = (title.into(), text.into());
    // Windows can take a moment for this.
    spawn_blocking(move || {
        if let Err(e) = app().handle.notification().builder().title(title).body(text).show() {
            tracing::debug!("a notification was not shown: {e}");
        }
    });
}

/// Say something in a box of its own, and wait until the user has read it. For what is important while
/// there are no windows.
pub(crate) fn alert(text: &str) {
    MessageDialog::new().set_level(MessageLevel::Error).set_title("AB Download Manager").set_description(text).show();
}
