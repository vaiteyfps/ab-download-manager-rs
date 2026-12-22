//! Changing the settings, and what follows from it outside of the engine.

use crate::app::app;
use crate::registry::Registry;
use crate::{sandbox, ui};
use abdm_core::{Settings, update};
use tauri::async_runtime::spawn_blocking;

/// Change settings, save them, and bring Windows and the browsers in line with them. `edit`
/// gets the newest settings, and changes are made one after the other, so none undoes another.
/// Returns the settings with every value in its allowed range.
pub(crate) async fn change(edit: impl FnOnce(&mut Settings) + Send + 'static) -> Result<Settings, String> {
    let app = app();
    let _one_at_a_time = app.changing_settings.lock().await;
    let save = move || {
        let before = app.manager.settings();
        let mut settings = before.clone();
        edit(&mut settings);
        update::validate_repo(settings.updates.repo.trim().trim_matches('/')).map_err(|e| e.to_string())?;
        let after = if settings == before { settings } else { app.manager.update_settings(settings).map_err(|e| e.to_string())? };
        follow(&before, &after).map(|()| (before, after))
    };
    let (before, after) = spawn_blocking(save).await.map_err(|e| e.to_string())??;
    if before.integration != after.integration && !sandbox::is_test_copy() {
        app.browser.restart().await;
    }
    Ok(after)
}

/// Do what a change of the settings means for the windows and for Windows itself.
fn follow(before: &Settings, after: &Settings) -> Result<(), String> {
    if !after.app.clipboard_watch {
        ui::hide_offer();
    }
    if sandbox::is_test_copy() {
        return Ok(());
    }
    let registry = Registry::of_user();
    if before.integration.enabled != after.integration.enabled {
        registry.sync_browser_host(app().manager.data_dir(), after.integration.enabled);
    }
    if before.app.deep_links != after.app.deep_links {
        registry.sync_links(after.app.deep_links);
    }
    if before.app.start_with_windows != after.app.start_with_windows {
        registry.set_autostart(after.app.start_with_windows).map_err(|e| format!("Windows did not accept the change: {e}"))?;
    }
    Ok(())
}
