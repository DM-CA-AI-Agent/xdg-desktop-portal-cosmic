// SPDX-License-Identifier: GPL-3.0-or-later

//! The access portal. The D-Bus half is the libcosmic portal's `access.rs`.

#![allow(dead_code, unused_variables)]

use cosmic_gpui::{Button, ButtonKind, CosmicTheme, lookup_icon, rgba};
use gpui::prelude::*;
use gpui::{AnyElement, Context, FocusHandle, IntoElement, Render, Window, div, px};
use std::collections::HashMap;
use tokio::sync::mpsc::Sender;

use crate::dialog::{self, Card, Key, Reply};
use crate::wayland::WaylandHelper;
use crate::{PortalResponse, fl, subscription};

//(ID returned with the response, choices (ID, label), label, initial selection or "" meaning the portal should choose)
type AccessDialogChoice = (String, String, Vec<(String, String)>, String);

#[derive(zbus::DeserializeDict, zbus::Type, Debug, Clone)]
#[zbus(signature = "a{sv}")]
pub(crate) struct AccessDialogOptions {
    modal: Option<bool>,
    deny_label: Option<String>,
    grant_label: Option<String>,
    icon: Option<String>,
    choices: Option<Vec<AccessDialogChoice>>,
}

#[derive(zbus::SerializeDict, zbus::Type, Debug, Clone)]
#[zbus(signature = "a{sv}")]
pub struct AccessDialogResult {
    choices: Vec<(String, String)>,
}

pub struct Access {
    wayland_helper: WaylandHelper,
    tx: Sender<subscription::Event>,
}

impl Access {
    pub fn new(wayland_helper: WaylandHelper, tx: Sender<subscription::Event>) -> Self {
        Self { wayland_helper, tx }
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Access")]
impl Access {
    #[allow(clippy::too_many_arguments)]
    async fn access_dialog(
        &self,
        handle: zbus::ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        title: &str,
        subtitle: &str,
        body: &str,
        options: AccessDialogOptions,
    ) -> PortalResponse<AccessDialogResult> {
        // TODO send event to subscription via channel
        // await response via channel
        tracing::debug!(
            "Access dialog {app_id} {parent_window} {title} {subtitle} {body} {options:?}"
        );
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let active_choices = options
            .choices
            .iter()
            .flatten()
            .map(|(id, _, choices, initial)| {
                // A choice without options is a boolean, shown as an unchecked checkbox by default
                if choices.is_empty() && initial.is_empty() {
                    (id.clone(), "false".to_owned())
                } else {
                    (id.clone(), initial.clone())
                }
            })
            .filter(|(_, value)| !value.is_empty())
            .collect();
        if let Err(err) = self
            .tx
            .send(subscription::Event::Access(AccessDialogArgs {
                handle: handle.to_owned(),
                app_id: app_id.to_string(),
                parent_window: parent_window.to_string(),
                title: title.to_string(),
                subtitle: subtitle.to_string(),
                body: body.to_string(),
                options,
                active_choices,
                tx,
            }))
            .await
        {
            tracing::error!("Failed to send access dialog event, {err}");
        }
        if let Some(res) = rx.recv().await {
            res
        } else {
            PortalResponse::Cancelled::<AccessDialogResult>
        }
    }
}

#[derive(Debug)]
pub(crate) struct AccessDialogArgs {
    pub handle: zbus::ObjectPath<'static>,
    pub app_id: String,
    pub parent_window: String,
    pub title: String,
    pub subtitle: String,
    pub body: String,
    pub options: AccessDialogOptions,
    pub active_choices: HashMap<String, String>,
    pub tx: Sender<PortalResponse<AccessDialogResult>>,
}

/// The dialog asking whether an app may have some access.
pub(crate) struct AccessDialog {
    args: AccessDialogArgs,
    reply: Reply<PortalResponse<AccessDialogResult>>,
    /// The choice whose options are listed.
    expanded: Option<usize>,
    focus: FocusHandle,
}

impl AccessDialog {
    pub fn new(args: AccessDialogArgs, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let reply = Reply::new(args.tx.clone(), || PortalResponse::Cancelled);
        Self {
            args,
            reply,
            expanded: None,
            focus,
        }
    }

    fn result(&self) -> AccessDialogResult {
        AccessDialogResult {
            choices: self.args.active_choices.clone().into_iter().collect(),
        }
    }

    /// Grants the access, or refuses it while still reporting the choices.
    fn answer(&mut self, allow: bool, window: &mut Window) {
        let result = self.result();
        self.reply.send(if allow {
            PortalResponse::Success(result)
        } else {
            PortalResponse::CancelledWith(result)
        });
        window.remove_window();
    }

    /// Escape, which reports no choices.
    fn cancel(&mut self, window: &mut Window) {
        self.reply.send(PortalResponse::Cancelled);
        window.remove_window();
    }

    /// A checkbox for a choice without options, otherwise the options in a list
    /// which opens in place.
    fn choice(&self, i: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, label, options, _) = self.args.options.choices.as_ref()?.get(i)?;
        let current = self.args.active_choices.get(id);
        if options.is_empty() {
            let checked = current.is_some_and(|v| v == "true");
            let id = id.clone();
            return Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        cosmic_gpui::switch(("check", i), checked, cx).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.args
                                    .active_choices
                                    .insert(id.clone(), (!checked).to_string());
                                cx.notify();
                            },
                        )),
                    )
                    .child(label.clone())
                    .into_any_element(),
            );
        }
        let chosen = current
            .and_then(|wanted| options.iter().find(|(x, _)| x == wanted))
            .map_or_else(|| "—".to_owned(), |(_, label)| label.clone());
        let open = self.expanded == Some(i);
        let row = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(label.clone())
            .child(
                Button::new(("choice", i), format!("{chosen} ▾")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.expanded = (this.expanded != Some(i)).then_some(i);
                        cx.notify();
                    },
                )),
            );
        let list = open.then(|| {
            div()
                .flex()
                .flex_col()
                .children(options.iter().enumerate().map(|(j, (option, text))| {
                    let (id, option) = (id.clone(), option.clone());
                    Button::new(("option", j), text.clone())
                        .kind(ButtonKind::Text)
                        .selected(current == Some(&option))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.args.active_choices.insert(id.clone(), option.clone());
                            this.expanded = None;
                            cx.notify();
                        }))
                }))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(row)
                .children(list)
                .into_any_element(),
        )
    }
}

impl Render for AccessDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let choices = self.args.options.choices.as_ref().map_or(0, Vec::len);
        let mut controls = Vec::new();
        if !self.args.body.is_empty() {
            controls.push(cosmic_gpui::body(self.args.body.clone()).into_any_element());
        }
        controls.extend((0..choices).filter_map(|i| self.choice(i, cx)));
        let color = rgba(CosmicTheme::get(cx).background(false).on);
        let icon = self
            .args
            .options
            .icon
            .as_deref()
            .and_then(lookup_icon)
            .or_else(|| lookup_icon("image-missing"))
            .map(|path| cosmic_gpui::icon(path, px(64.0), color));
        let deny = self.args.options.deny_label.clone();
        let grant = self.args.options.grant_label.clone();
        let buttons = vec![
            Button::new("deny", deny.unwrap_or_else(|| fl!("cancel")))
                .on_click(cx.listener(|this, _, window, _| this.answer(false, window)))
                .into_any_element(),
            Button::new("allow", grant.unwrap_or_else(|| fl!("allow")))
                .kind(ButtonKind::Suggested)
                .on_click(cx.listener(|this, _, window, _| this.answer(true, window)))
                .into_any_element(),
        ];
        let card = dialog::card(
            Card {
                title: self.args.title.clone().into(),
                body: self.args.subtitle.clone().into(),
                icon,
                controls,
                tertiary: None,
                buttons,
            },
            cx,
        );
        card.track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, window, cx| {
                match dialog::key(event, &this.focus, window, cx) {
                    Some(Key::Accept) => this.answer(true, window),
                    Some(Key::Cancel) => this.cancel(window),
                    None => {}
                }
            }))
    }
}
