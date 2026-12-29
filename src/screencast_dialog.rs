// SPDX-License-Identifier: GPL-3.0-or-later

//! The screen and window picker of the screencast portal, which the remote
//! desktop dialog shares.

use ashpd::desktop::screencast::SourceType;
use ashpd::enumflags2::BitFlags;
use cosmic_gpui::{Button, ButtonKind, CosmicTheme, lookup_icon, radius, rgba};
use fde::unicase::Ascii;
use fde::{DesktopEntry, get_languages_from_env};
use freedesktop_desktop_entry as fde;
use gpui::layer_shell::{KeyboardInteractivity, Layer};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, IntoElement, ObjectFit, Render, RenderImage,
    SharedString, Window, WindowHandle, div, img, px,
};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;

use crate::dialog::{self, Card, Key, Reply};
use crate::fl;
use crate::wayland::{CaptureSource, WaylandHelper};

pub async fn hide_screencast_prompt(
    subscription_tx: &mpsc::Sender<crate::subscription::Event>,
    session_handle: &zbus::ObjectPath<'_>,
) {
    let _ = subscription_tx
        .send(crate::subscription::Event::CancelScreencast(
            session_handle.to_owned(),
        ))
        .await;
}

/// `None` if the person cancelled.
pub async fn show_screencast_prompt(
    subscription_tx: &mpsc::Sender<crate::subscription::Event>,
    session_handle: &zbus::ObjectPath<'_>,
    app_id: String,
    multiple: bool,
    source_types: BitFlags<SourceType>,
    wayland_helper: &WaylandHelper,
) -> Option<CaptureSources> {
    let locales = get_languages_from_env();
    let desktop_entries = load_desktop_entries(&locales).await;
    let sources = gather_capture_sources(wayland_helper, &desktop_entries).await;
    let app_name = get_desktop_entry(&desktop_entries, &app_id)
        .and_then(|x| Some(x.name(&locales)?.into_owned()));

    let (tx, mut rx) = mpsc::channel(1);
    let args = Args {
        session_handle: session_handle.to_owned(),
        app_name,
        multiple,
        source_types,
        sources,
        tx,
    };
    subscription_tx
        .send(crate::subscription::Event::Screencast(args))
        .await
        .ok()?;
    rx.recv().await.flatten()
}

pub(crate) async fn load_desktop_entries(locales: &[String]) -> Vec<DesktopEntry> {
    let mut entries = Vec::new();
    for p in fde::Iter::new(fde::default_paths()) {
        if let Ok(data) = tokio::fs::read_to_string(&p).await
            && let Ok(entry) = DesktopEntry::from_str(&p, &data, Some(locales))
        {
            entries.push(entry.to_owned());
        }
    }
    entries
}

pub(crate) fn get_desktop_entry<'a>(
    entries: &'a [DesktopEntry],
    id: &str,
) -> Option<&'a DesktopEntry> {
    fde::find_app_by_id(entries, Ascii::new(id))
}

// TODO order?
#[derive(Clone, Debug, Default)]
pub struct CaptureSources {
    pub outputs: Vec<WlOutput>,
    pub toplevels: Vec<ExtForeignToplevelHandleV1>,
}

impl CaptureSources {
    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty() && self.toplevels.is_empty()
    }

    pub fn clear(&mut self) {
        self.outputs.clear();
        self.toplevels.clear();
    }

    pub fn toggle_output(&mut self, output: WlOutput, multiple: bool) {
        if let Some(idx) = self.outputs.iter().position(|x| x == &output) {
            self.outputs.remove(idx);
        } else {
            if !multiple && !self.is_empty() {
                self.clear();
            }
            self.outputs.push(output);
        }
    }

    pub fn toggle_toplevel(&mut self, toplevel: ExtForeignToplevelHandleV1, multiple: bool) {
        if let Some(idx) = self.toplevels.iter().position(|t| t == &toplevel) {
            self.toplevels.remove(idx);
        } else {
            if !multiple && !self.is_empty() {
                self.clear();
            }
            self.toplevels.push(toplevel);
        }
    }
}

/// Gathers the outputs, each with a thumbnail, and the windows which can be captured.
pub(crate) async fn gather_capture_sources(
    wayland_helper: &WaylandHelper,
    desktop_entries: &[DesktopEntry],
) -> Sources {
    let toplevels = wayland_helper
        .toplevels()
        .into_iter()
        .map(|info| ToplevelSource {
            icon: get_desktop_entry(desktop_entries, &info.app_id)
                .and_then(|x| lookup_icon(x.icon()?)),
            title: info.title.clone().into(),
            handle: info.foreign_toplevel.clone(),
        })
        .collect();

    let mut outputs = Vec::new();
    for output in wayland_helper.outputs() {
        let Some(info) = wayland_helper.output_info(&output) else {
            continue;
        };
        let image = wayland_helper
            .capture_source_shm(CaptureSource::Output(output.clone()), false)
            .await
            .and_then(|image| image.image_transformed().ok())
            .and_then(|image| {
                cosmic_gpui::rgba_image(image.width(), image.height(), image.as_raw())
            });
        let (x, y) = info.logical_position.unwrap_or((0, 0));
        let (width, height) = info.logical_size.unwrap_or((1920, 1080));
        outputs.push(OutputSource {
            output,
            name: info.name.clone().unwrap_or_default().into(),
            geometry: (x, y, width.max(1), height.max(1)),
            image,
        });
    }
    // In the order of the display arrangement.
    outputs.sort_by_key(|source| (source.geometry.0, source.geometry.1));

    Sources { outputs, toplevels }
}

pub(crate) struct OutputSource {
    output: WlOutput,
    name: SharedString,
    /// Logical `(x, y, width, height)`.
    geometry: (i32, i32, i32, i32),
    image: Option<Arc<RenderImage>>,
}

pub(crate) struct ToplevelSource {
    handle: ExtForeignToplevelHandleV1,
    title: SharedString,
    icon: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) struct Sources {
    outputs: Vec<OutputSource>,
    toplevels: Vec<ToplevelSource>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Outputs,
    Windows,
}

/// Which kinds of source to offer. Windows are left out when there are none,
/// unless they are all that was asked for.
fn tabs(source_types: BitFlags<SourceType>, has_toplevels: bool) -> Vec<Tab> {
    let outputs = source_types.contains(SourceType::Monitor);
    let windows = source_types.contains(SourceType::Window) && (has_toplevels || !outputs);
    let mut tabs = Vec::new();
    if outputs {
        tabs.push(Tab::Outputs);
    }
    if windows {
        tabs.push(Tab::Windows);
    }
    tabs
}

/// `(x, y, width, height)` on screen.
type Region = (f32, f32, f32, f32);

/// Where each display goes when the arrangement is scaled into `target`, as
/// `(x, y, width, height)`, and the size of the whole.
fn arrangement(
    geometry: &[(i32, i32, i32, i32)],
    target: (f32, f32),
    gap: f32,
) -> (Vec<Region>, (f32, f32)) {
    let min_x = geometry.iter().map(|g| g.0).min().unwrap_or(0);
    let min_y = geometry.iter().map(|g| g.1).min().unwrap_or(0);
    let max_x = geometry.iter().map(|g| g.0 + g.2).max().unwrap_or(1);
    let max_y = geometry.iter().map(|g| g.1 + g.3).max().unwrap_or(1);
    let width = (max_x - min_x).max(1) as f32;
    let height = (max_y - min_y).max(1) as f32;
    let scale = (target.0 / width).min(target.1 / height);
    let regions = geometry
        .iter()
        .map(|&(x, y, w, h)| {
            (
                (x - min_x) as f32 * scale + gap / 2.0,
                (y - min_y) as f32 * scale + gap / 2.0,
                (w as f32 * scale - gap).max(1.0),
                (h as f32 * scale - gap).max(1.0),
            )
        })
        .collect();
    (regions, (width * scale, height * scale))
}

/// The source picker: a tab for screens and one for windows.
pub(crate) struct Picker {
    sources: Sources,
    pub selected: CaptureSources,
    pub tabs: Vec<Tab>,
    tab: Tab,
    multiple: bool,
}

impl Picker {
    pub fn new(sources: Sources, source_types: BitFlags<SourceType>, multiple: bool) -> Self {
        let tabs = tabs(source_types, !sources.toplevels.is_empty());
        Self {
            sources,
            selected: CaptureSources::default(),
            tab: tabs.first().copied().unwrap_or(Tab::Outputs),
            tabs,
            multiple,
        }
    }

    fn outputs(&self, cx: &mut Context<Self>) -> AnyElement {
        let geometry: Vec<_> = self.sources.outputs.iter().map(|o| o.geometry).collect();
        let (regions, (width, height)) = arrangement(&geometry, (520.0, 320.0), 6.0);
        let theme = CosmicTheme::get(cx);
        let accent = rgba(theme.accent_color());
        let background = theme.background(false);
        let (idle, label_bg, label_fg) = (
            rgba(background.divider),
            rgba(background.component.base),
            rgba(background.component.on),
        );
        let corner = radius(theme.radius_s());
        let thumbnails = self.sources.outputs.iter().zip(regions).enumerate().map(
            |(i, (source, (x, y, w, h)))| {
                let selected = self.selected.outputs.contains(&source.output);
                let output = source.output.clone();
                div()
                    .id(("output", i))
                    .tab_index(0)
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w))
                    .h(px(h))
                    .border_2()
                    .border_color(if selected { accent } else { idle })
                    .focus_visible(move |s| s.border_color(label_fg))
                    .rounded(corner)
                    .overflow_hidden()
                    .cursor_pointer()
                    .children(
                        source
                            .image
                            .clone()
                            .map(|image| img(image).size_full().object_fit(ObjectFit::Fill)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(4.0))
                            .bottom(px(4.0))
                            .px(px(6.0))
                            .rounded(corner)
                            .bg(if selected { accent } else { label_bg })
                            .text_color(label_fg)
                            .child(source.name.clone()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected.toggle_output(output.clone(), this.multiple);
                        cx.notify();
                    }))
            },
        );
        div()
            .flex()
            .justify_center()
            .child(
                div()
                    .relative()
                    .w(px(width))
                    .h(px(height))
                    .children(thumbnails),
            )
            .into_any_element()
    }

    fn windows(&self, cx: &mut Context<Self>) -> AnyElement {
        let color = rgba(CosmicTheme::get(cx).background(false).on);
        let rows = self
            .sources
            .toplevels
            .iter()
            .enumerate()
            .map(|(i, source)| {
                let selected = self.selected.toplevels.contains(&source.handle);
                let handle = source.handle.clone();
                let mark = if selected { "✓ " } else { "" };
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(match source.icon.clone() {
                        Some(path) => cosmic_gpui::icon(path, px(24.0), color),
                        None => div().size(px(24.0)).flex_none().into_any_element(),
                    })
                    .child(
                        div().flex_1().min_w_0().child(
                            Button::new(("window", i), format!("{mark}{}", source.title))
                                .kind(ButtonKind::Text)
                                .selected(selected)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selected.toggle_toplevel(handle.clone(), this.multiple);
                                    cx.notify();
                                })),
                        ),
                    )
            });
        div()
            .id("windows")
            .flex()
            .flex_col()
            .gap(px(4.0))
            .max_h(px(380.0))
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }
}

impl Render for Picker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = (self.tabs.len() > 1).then(|| {
            div()
                .flex()
                .justify_center()
                .gap(px(8.0))
                .children(self.tabs.iter().copied().map(|tab| {
                    let (id, label) = match tab {
                        Tab::Outputs => ("outputs-tab", fl!("output")),
                        Tab::Windows => ("windows-tab", fl!("window")),
                    };
                    Button::new(id, label)
                        .kind(ButtonKind::Text)
                        .selected(self.tab == tab)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.tab = tab;
                            cx.notify();
                        }))
                }))
        });
        let list = match self.tab {
            Tab::Outputs => self.outputs(cx),
            Tab::Windows => self.windows(cx),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .children(tabs)
            .child(list)
    }
}

pub(crate) struct Args {
    pub session_handle: zbus::ObjectPath<'static>,
    app_name: Option<String>,
    multiple: bool,
    source_types: BitFlags<SourceType>,
    sources: Sources,
    tx: mpsc::Sender<Option<CaptureSources>>,
}

pub(crate) struct ScreencastDialog {
    app_name: Option<String>,
    picker: Entity<Picker>,
    reply: Reply<Option<CaptureSources>>,
    focus: FocusHandle,
}

impl ScreencastDialog {
    fn new(args: Args, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let picker = cx.new(|_| Picker::new(args.sources, args.source_types, args.multiple));
        cx.observe(&picker, |_, _, cx| cx.notify()).detach();
        Self {
            app_name: args.app_name,
            picker,
            reply: Reply::new(args.tx, || None),
            focus,
        }
    }

    fn share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.picker.read(cx).selected.clone();
        // Sharing nothing is not an answer, however it was asked for.
        if !selected.is_empty() {
            self.reply.send(Some(selected));
            window.remove_window();
        }
    }

    fn cancel(&mut self, window: &mut Window) {
        self.reply.send(None);
        window.remove_window();
    }
}

pub(crate) fn open(
    args: Args,
    cx: &mut App,
    opened: impl FnOnce(WindowHandle<ScreencastDialog>, &mut App) + 'static,
) {
    dialog::open(
        "screencast",
        Layer::Overlay,
        KeyboardInteractivity::Exclusive,
        cx,
        |window, cx| ScreencastDialog::new(args, window, cx),
        opened,
    );
}

impl Render for ScreencastDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let unknown = fl!("unknown-application");
        let app_name = self.app_name.as_deref().unwrap_or(&unknown);
        let nothing = self.picker.read(cx).selected.is_empty();
        let buttons = vec![
            Button::new("cancel", fl!("cancel"))
                .on_click(cx.listener(|this, _, window, _| this.cancel(window)))
                .into_any_element(),
            Button::new("share", fl!("share"))
                .kind(ButtonKind::Suggested)
                .disabled(nothing)
                .on_click(cx.listener(|this, _, window, cx| this.share(window, cx)))
                .into_any_element(),
        ];
        let card = dialog::card(
            Card {
                title: fl!("share-screen").into(),
                body: fl!("share-screen", "description", app_name = app_name).into(),
                icon: None,
                controls: vec![self.picker.clone().into_any_element()],
                tertiary: None,
                buttons,
            },
            cx,
        );
        card.track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, window, cx| {
                match dialog::key(event, &this.focus, window, cx) {
                    Some(Key::Accept) => this.share(window, cx),
                    Some(Key::Cancel) => this.cancel(window),
                    None => {}
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_are_offered_when_there_are_some_or_nothing_else() {
        let both = SourceType::Monitor | SourceType::Window;
        assert_eq!(tabs(both, true), [Tab::Outputs, Tab::Windows]);
        assert_eq!(tabs(both, false), [Tab::Outputs]);
        assert_eq!(tabs(SourceType::Window.into(), false), [Tab::Windows]);
        assert_eq!(tabs(SourceType::Monitor.into(), true), [Tab::Outputs]);
    }

    #[test]
    fn displays_keep_their_places_when_scaled() {
        let (regions, size) = arrangement(
            &[(-1000, 0, 1000, 500), (0, 0, 1000, 500)],
            (500.0, 500.0),
            0.0,
        );
        assert_eq!(size, (500.0, 125.0));
        assert_eq!(
            regions,
            [(0.0, 0.0, 250.0, 125.0), (250.0, 0.0, 250.0, 125.0)]
        );
    }
}
