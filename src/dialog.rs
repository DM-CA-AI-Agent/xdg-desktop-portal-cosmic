// SPDX-License-Identifier: GPL-3.0-or-later

//! What the consent dialogs share: a layer surface as big as its card, the card
//! itself, and a reply which is sent exactly once.

use cosmic_gpui::{CosmicTheme, radius, rgba};
use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Render, SharedString, Size,
    Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions,
    canvas, div, point, px, size,
};
use tokio::sync::mpsc::Sender;

pub const WIDTH: f32 = 572.0;

/// The answer to one request. A dialog which goes away unanswered, whether it
/// was replaced, closed by the compositor or never opened, answers with the
/// fallback, so that no request is left waiting.
pub struct Reply<T> {
    tx: Option<Sender<T>>,
    fallback: fn() -> T,
}

impl<T> Reply<T> {
    pub fn new(tx: Sender<T>, fallback: fn() -> T) -> Self {
        Self {
            tx: Some(tx),
            fallback,
        }
    }

    pub fn is_sent(&self) -> bool {
        self.tx.is_none()
    }

    /// Answers. Only the first answer counts.
    pub fn send(&mut self, value: T) {
        if let Some(tx) = self.tx.take()
            && tx.try_send(value).is_err()
        {
            tracing::warn!("nobody is waiting for the answer any more");
        }
    }
}

impl<T> Drop for Reply<T> {
    fn drop(&mut self) {
        if self.tx.is_some() {
            let value = (self.fallback)();
            self.send(value);
        }
    }
}

/// Opens a surface in the middle of the screen. Its height follows the card once
/// that has been laid out, see [`card`].
pub fn open<V: Render>(
    namespace: &'static str,
    layer: Layer,
    keyboard_interactivity: KeyboardInteractivity,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
    opened: impl FnOnce(WindowHandle<V>, &mut App) + 'static,
) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(WIDTH), px(320.0)),
        })),
        titlebar: None,
        window_background: WindowBackgroundAppearance::Transparent,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: namespace.into(),
            layer,
            anchor: Anchor::empty(),
            keyboard_interactivity,
            ..Default::default()
        }),
        ..Default::default()
    };
    let window = cx.open_window(options, |window, cx| cx.new(|cx| build(window, cx)));
    cx.spawn(async move |cx| match window.await {
        Ok(handle) => cx.update(|cx| opened(handle, cx)),
        Err(error) => tracing::error!("failed to open the {namespace} dialog: {error:#}"),
    })
    .detach();
}

/// Closes a dialog's window if it is still there.
pub fn close<V: 'static>(handle: WindowHandle<V>, cx: &mut App) {
    // An error means it is already gone.
    let _ = handle.update(cx, |_, window, _| window.remove_window());
}

/// Keys every dialog takes. Enter accepts only while no control has the focus,
/// so that pressing it on a focused Cancel button cannot grant anything.
pub fn key(
    event: &KeyDownEvent,
    root: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Option<Key> {
    match event.keystroke.key.as_str() {
        "escape" => Some(Key::Cancel),
        "enter" if root.is_focused(window) => Some(Key::Accept),
        "tab" => {
            if event.keystroke.modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            None
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Accept,
    Cancel,
}

/// The card: an icon beside the title, body and controls, with the buttons at the
/// bottom. The surface is resized to fit it.
pub struct Card {
    pub title: SharedString,
    pub body: SharedString,
    pub icon: Option<AnyElement>,
    pub controls: Vec<AnyElement>,
    /// At the left of the button row.
    pub tertiary: Option<AnyElement>,
    pub buttons: Vec<AnyElement>,
}

pub fn card(card: Card, cx: &App) -> Div {
    let theme = CosmicTheme::get(cx);
    let background = theme.background(false);
    let gap = px(theme.space_s().into());
    let text = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(gap)
        .child(cosmic_gpui::title4(card.title))
        .when(!card.body.is_empty(), |d| {
            d.child(cosmic_gpui::body(card.body))
        })
        .children(card.controls);
    let measure = canvas(
        |bounds, window, _| {
            let wanted = Size {
                width: px(WIDTH),
                height: bounds.size.height.ceil(),
            };
            if (window.viewport_size().height - wanted.height).abs() > px(1.0) {
                window.on_next_frame(move |window, _| window.resize(wanted));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
    .top_0()
    .left_0();
    let content = div()
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(WIDTH))
        .p(px(theme.space_m().into()))
        .gap(px(theme.space_m().into()))
        .bg(rgba(background.base))
        .text_color(rgba(background.on))
        .border_1()
        .border_color(rgba(background.divider))
        .rounded(radius(theme.radius_m()))
        .child(measure)
        .child(div().flex().gap(gap).children(card.icon).child(text))
        .child(
            div()
                .flex()
                .items_center()
                .gap(gap)
                .children(card.tertiary)
                .child(div().flex_1())
                .children(card.buttons),
        );
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_start()
        .font_family(CosmicTheme::font_family(cx))
        .child(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_is_sent_once_and_falls_back_when_dropped() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let mut reply = Reply::new(tx.clone(), || "cancelled");
        reply.send("allowed");
        reply.send("again");
        drop(reply);
        assert_eq!(rx.try_recv(), Ok("allowed"));
        assert!(rx.try_recv().is_err());

        drop(Reply::new(tx, || "cancelled"));
        assert_eq!(rx.try_recv(), Ok("cancelled"));
    }
}
