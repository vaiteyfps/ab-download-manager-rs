//! The icon in the notification area.

use crate::app::app;
use crate::sandbox;
use crate::ui::{self, text};
use std::sync::Mutex;
use tauri::App;
use tauri::menu::{MenuBuilder, MenuEvent, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

const ID: &str = "main";
const OPEN: &str = "open";
const ADD: &str = "add";
const PAUSE_ALL: &str = "pause-all";
const EXIT: &str = "exit";

pub(crate) fn create(tauri: &App) -> tauri::Result<()> {
    let item = |id, text| MenuItem::with_id(tauri, id, text, true, None::<&str>);
    let menu = MenuBuilder::new(tauri)
        .items(&[&item(OPEN, "Open AB Download Manager")?, &item(ADD, "Add new download…")?])
        .separator()
        .item(&item(PAUSE_ALL, "Pause all downloads")?)
        .separator()
        .item(&item(EXIT, "Exit")?)
        .build()?;
    let mut icon = TrayIconBuilder::with_id(ID)
        .tooltip(name())
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|_, event| chosen(&event))
        .on_tray_icon_event(|_, event| clicked(&event));
    if let Some(image) = tauri.default_window_icon() {
        icon = icon.icon(image.clone());
    }
    icon.build(tauri).map(drop)
}

fn name() -> &'static str {
    if sandbox::is_test_copy() { "AB Download Manager (test copy)" } else { "AB Download Manager" }
}

fn chosen(event: &MenuEvent) {
    match event.id().as_ref() {
        OPEN => ui::show_main(),
        ADD => ui::add_new(),
        PAUSE_ALL => app().manager.pause_all(),
        EXIT => app().quit(),
        _ => {}
    }
}

fn clicked(event: &TrayIconEvent) {
    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
        ui::show_main();
    }
}

/// Show how many downloads run, and their speed, when the mouse is on the icon.
pub(crate) fn show_activity((count, speed): (usize, u64)) {
    static SHOWN: Mutex<(usize, u64)> = Mutex::new((0, 0));
    if std::mem::replace(&mut *SHOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner), (count, speed)) == (count, speed) {
        return;
    }
    let tooltip = match count {
        0 => name().to_owned(),
        _ => format!("{}\n{count} downloading, {}", name(), text::rate(speed)),
    };
    if let Some(icon) = app().handle.tray_by_id(ID)
        && let Err(e) = icon.set_tooltip(Some(tooltip))
    {
        tracing::debug!("the tray icon kept its old text: {e}");
    }
}
