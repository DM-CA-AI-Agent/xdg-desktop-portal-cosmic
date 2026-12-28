// SPDX-License-Identifier: GPL-3.0-or-later

//! The remote desktop consent dialog.

use ashpd::desktop::screencast::SourceType;
use ashpd::enumflags2::BitFlags;
use cosmic_gpui::{Button, ButtonKind, CosmicTheme, lookup_icon, rgba};
use fde::get_languages_from_env;
use freedesktop_desktop_entry as fde;
use gpui::layer_shell::{KeyboardInteractivity, Layer};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, IntoElement, Render, Window, WindowHandle, div,
    px,
};
use std::path::PathBuf;
use tokio::sync::mpsc;

use crate::dialog::{self, Card, Key, Reply};
use crate::fl;
use crate::remote_desktop::{
    DEVICE_KEYBOARD, DEVICE_POINTER, DEVICE_TOUCHSCREEN, PERSIST_NONE, PERSIST_UNTIL_REVOKED,
    PERSIST_WHILE_RUNNING,
};
use crate::screencast_dialog::{
    CaptureSources, Picker, Sources, Tab, gather_capture_sources, get_desktop_entry,
    load_desktop_entries,
};
use crate::wayland::WaylandHelper;

#[derive(Clone, Debug)]
pub struct RemoteDesktopResponse {
    pub persist_mode: u32,
    pub capture_sources: CaptureSources,
}

pub async fn hide_remote_desktop_prompt(
    subscription_tx: &mpsc::Sender<crate::subscription::Event>,
    session_handle: &zbus::ObjectPath<'_>,
) {
    let _ = subscription_tx
        .send(crate::subscription::Event::CancelRemoteDesktop(
            session_handle.to_owned(),
        ))
        .await;
}

#[allow(clippy::too_many_arguments)]
pub async fn show_remote_desktop_prompt(
    subscription_tx: &mpsc::Sender<crate::subscription::Event>,
    session_handle: &zbus::ObjectPath<'_>,
    app_id: String,
    device_types: u32,
    persist_mode: u32,
    screen_cast_enabled: bool,
    multiple: bool,
    source_types: BitFlags<SourceType>,
    wayland_helper: &WaylandHelper,
) -> Option<RemoteDesktopResponse> {
    let locales = get_languages_from_env();
    let desktop_entries = load_desktop_entries(&locales).await;
    let entry = get_desktop_entry(&desktop_entries, &app_id);
    let app_name = entry.and_then(|x| Some(x.name(&locales)?.into_owned()));
    let app_icon = entry.and_then(|x| lookup_icon(x.icon()?));

    let sources = if screen_cast_enabled {
        gather_capture_sources(wayland_helper, &desktop_entries).await
    } else {
        Sources::default()
    };

    let (tx, mut rx) = mpsc::channel(1);
    let args = Args {
        session_handle: session_handle.to_owned(),
        app_name,
        app_icon,
        device_types,
        persist_mode: persist_mode.min(PERSIST_UNTIL_REVOKED),
        screen_cast_enabled,
        multiple,
        source_types,
        sources,
        tx,
    };
    subscription_tx
        .send(crate::subscription::Event::RemoteDesktop(args))
        .await
        .ok()?;
    rx.recv().await.flatten()
}

fn device_type_icon_label(device_type: u32) -> Option<(&'static str, String)> {
    match device_type {
        DEVICE_KEYBOARD => Some(("input-keyboard-symbolic", fl!("remote-desktop", "keyboard"))),
        DEVICE_POINTER => Some(("input-mouse-symbolic", fl!("remote-desktop", "pointer"))),
        DEVICE_TOUCHSCREEN => Some((
            "input-touchpad-symbolic",
            fl!("remote-desktop", "touchscreen"),
        )),
        _ => None,
    }
}

fn device_name(device_type: u32) -> Option<String> {
    match device_type {
        DEVICE_KEYBOARD => Some(fl!("remote-desktop", "device-keyboard")),
        DEVICE_POINTER => Some(fl!("remote-desktop", "device-pointer")),
        DEVICE_TOUCHSCREEN => Some(fl!("remote-desktop", "device-touchscreen")),
        _ => None,
    }
}

/// The requested devices as they read in a sentence: "keyboard", "keyboard and
/// mouse", "keyboard, mouse and touchscreen"
fn device_list(device_types: u32) -> String {
    let names: Vec<String> = [DEVICE_KEYBOARD, DEVICE_POINTER, DEVICE_TOUCHSCREEN]
        .into_iter()
        .filter(|device_type| device_types & device_type != 0)
        .filter_map(device_name)
        .collect();

    match names.as_slice() {
        [] => fl!("remote-desktop", "device-list-fallback"),
        [name] => name.clone(),
        [rest @ .., last] => {
            // Join right to left, so the final pair gets "x and y" and anything
            // before it is comma separated.
            let mut list = last.clone();
            for (i, name) in rest.iter().rev().enumerate() {
                list = if i == 0 {
                    fl!(
                        "remote-desktop",
                        "device-list-pair",
                        first = name.as_str(),
                        second = list
                    )
                } else {
                    fl!(
                        "remote-desktop",
                        "device-list-comma",
                        first = name.as_str(),
                        second = list
                    )
                };
            }
            list
        }
    }
}

/// Label of the primary action, which grants the persistence the app asked for.
fn allow_label(persist_mode: u32) -> String {
    match persist_mode {
        PERSIST_UNTIL_REVOKED => fl!("always-allow"),
        PERSIST_WHILE_RUNNING => fl!("remote-desktop", "allow-while-running"),
        _ => fl!("allow"),
    }
}

/// Prompt above the source picker, naming the sources it offers and saying up
/// front when more than one may be picked.
fn select_sources_label(tabs: &[Tab], app_name: &str, multiple: bool) -> String {
    let outputs = tabs.contains(&Tab::Outputs);
    let windows = tabs.contains(&Tab::Windows);
    match (outputs, windows, multiple) {
        (true, true, false) => fl!(
            "remote-desktop",
            "select-screen-or-window",
            app_name = app_name
        ),
        (true, true, true) => fl!(
            "remote-desktop",
            "select-screens-or-windows",
            app_name = app_name
        ),
        (false, true, false) => fl!("remote-desktop", "select-window", app_name = app_name),
        (false, true, true) => fl!("remote-desktop", "select-windows", app_name = app_name),
        (_, _, false) => fl!("remote-desktop", "select-screen", app_name = app_name),
        (_, _, true) => fl!("remote-desktop", "select-screens", app_name = app_name),
    }
}

pub(crate) struct Args {
    pub session_handle: zbus::ObjectPath<'static>,
    app_name: Option<String>,
    app_icon: Option<PathBuf>,
    device_types: u32,
    persist_mode: u32,
    screen_cast_enabled: bool,
    multiple: bool,
    source_types: BitFlags<SourceType>,
    sources: Sources,
    tx: mpsc::Sender<Option<RemoteDesktopResponse>>,
}

pub(crate) struct RemoteDesktopDialog {
    app_name: Option<String>,
    app_icon: Option<PathBuf>,
    device_types: u32,
    persist_mode: u32,
    multiple: bool,
    /// Set if the client also wants to see the screen.
    picker: Option<Entity<Picker>>,
    reply: Reply<Option<RemoteDesktopResponse>>,
    focus: FocusHandle,
}

impl RemoteDesktopDialog {
    fn new(args: Args, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let picker = args.screen_cast_enabled.then(|| {
            let picker = cx.new(|_| Picker::new(args.sources, args.source_types, args.multiple));
            cx.observe(&picker, |_, _, cx| cx.notify()).detach();
            picker
        });
        Self {
            app_name: args.app_name,
            app_icon: args.app_icon,
            device_types: args.device_types,
            persist_mode: args.persist_mode,
            multiple: args.multiple,
            picker,
            reply: Reply::new(args.tx, || None),
            focus,
        }
    }

    /// The sources to hand over, or `None` while it may not be allowed yet. A
    /// client using ScreenCast needs a source, or it gets a session with no streams.
    fn allowable(&self, cx: &App) -> Option<CaptureSources> {
        match &self.picker {
            None => Some(CaptureSources::default()),
            Some(picker) => Some(picker.read(cx).selected.clone()).filter(|s| !s.is_empty()),
        }
    }

    /// Grants the request, persisting the consent unless it is only `once`.
    fn allow(&mut self, once: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(capture_sources) = self.allowable(cx) else {
            return;
        };
        self.reply.send(Some(RemoteDesktopResponse {
            persist_mode: if once {
                PERSIST_NONE
            } else {
                self.persist_mode
            },
            capture_sources,
        }));
        window.remove_window();
    }

    fn cancel(&mut self, window: &mut Window) {
        self.reply.send(None);
        window.remove_window();
    }
}

pub(crate) fn open(
    args: Args,
    cx: &mut App,
    opened: impl FnOnce(WindowHandle<RemoteDesktopDialog>, &mut App) + 'static,
) {
    dialog::open(
        "remote-desktop",
        Layer::Overlay,
        KeyboardInteractivity::Exclusive,
        cx,
        |window, cx| RemoteDesktopDialog::new(args, window, cx),
        opened,
    );
}

impl Render for RemoteDesktopDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = CosmicTheme::get(cx);
        let color = rgba(theme.background(false).on);
        let divider = rgba(theme.background(false).divider);
        let unknown = fl!("unknown-application");
        let app_name = self.app_name.as_deref().unwrap_or(&unknown);

        let devices = [DEVICE_KEYBOARD, DEVICE_POINTER, DEVICE_TOUCHSCREEN]
            .into_iter()
            .filter(|device| self.device_types & device != 0)
            .filter_map(device_type_icon_label)
            .map(|(icon, label)| {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.0))
                    .children(lookup_icon(icon).map(|p| cosmic_gpui::icon(p, px(32.0), color)))
                    .child(label)
            });
        let devices = div()
            .flex()
            .gap(px(24.0))
            .children(devices)
            .into_any_element();
        let mut controls: Vec<AnyElement> = vec![devices];

        let allowed = self.allowable(cx).is_some();
        let mut icon = None;
        if let Some(picker) = &self.picker {
            let label = select_sources_label(&picker.read(cx).tabs, app_name, self.multiple);
            controls.push(div().h(px(1.0)).w_full().bg(divider).into_any_element());
            controls.push(cosmic_gpui::body(label).into_any_element());
            controls.push(picker.clone().into_any_element());
        } else {
            icon = self
                .app_icon
                .clone()
                .or_else(|| lookup_icon("image-missing"))
                .map(|path| cosmic_gpui::icon(path, px(64.0), color));
        }

        let tertiary = (self.persist_mode != PERSIST_NONE).then(|| {
            Button::new("once", fl!("allow-once"))
                .kind(ButtonKind::Text)
                .disabled(!allowed)
                .on_click(cx.listener(|this, _, window, cx| this.allow(true, window, cx)))
                .into_any_element()
        });
        let buttons = vec![
            Button::new("deny", fl!("deny"))
                .on_click(cx.listener(|this, _, window, _| this.cancel(window)))
                .into_any_element(),
            Button::new("allow", allow_label(self.persist_mode))
                .kind(ButtonKind::Suggested)
                .disabled(!allowed)
                .on_click(cx.listener(|this, _, window, cx| this.allow(false, window, cx)))
                .into_any_element(),
        ];
        let card = dialog::card(
            Card {
                title: fl!("remote-desktop").into(),
                body: fl!(
                    "remote-desktop",
                    "description",
                    app_name = app_name,
                    devices = device_list(self.device_types)
                )
                .into(),
                icon,
                controls,
                tertiary,
                buttons,
            },
            cx,
        );
        card.track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, window, cx| {
                match dialog::key(event, &this.focus, window, cx) {
                    Some(Key::Accept) => this.allow(false, window, cx),
                    Some(Key::Cancel) => this.cancel(window),
                    None => {}
                }
            }))
    }
}
