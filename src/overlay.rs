// SPDX-License-Identifier: GPL-3.0-or-later

//! The interactive screenshot: one surface over each display, showing the frozen
//! screen, on which a rectangle, a window or a screen is picked.

use cosmic_config::CosmicConfigEntry;
use cosmic_gpui::{Button, ButtonKind, CosmicTheme, icon_button, radius, rgba};
use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, ClipboardKind, Context, CursorStyle, Entity,
    FocusHandle, Image, ImageFormat, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, Pixels, Point, Render, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, canvas, div, img, linear_color_stop,
    linear_gradient, point, px, size,
};
use image::RgbaImage;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::config::screenshot::ImageSaveLocation;
use crate::config::{self};
use crate::dialog::{self, Key, Reply};
use crate::screenshot::{
    Args, Rect, Screenshot, ScreenshotImage, ScreenshotResult, combined_image,
};
use crate::{PortalResponse, fl};

const DEFAULT_WALLPAPER: &str = "/usr/share/backgrounds/cosmic/orion_nebula_nasa_heic0601a.jpg";
const EDGE_GRAB: f32 = 8.0;
const CORNER: f32 = 16.0;

/// What is to be captured.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Choice {
    Output(String),
    Rectangle(Rect),
    Window(String, Option<usize>),
}

impl From<&Choice> for config::screenshot::Choice {
    fn from(value: &Choice) -> Self {
        match value {
            Choice::Window(..) => config::screenshot::Choice::Window,
            Choice::Rectangle(..) => config::screenshot::Choice::Rectangle,
            Choice::Output(output) => config::screenshot::Choice::Output(Some(output.clone())),
        }
    }
}

/// Which edge or corner of the rectangle is being dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handle {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

/// The handle under `(x, y)`, in the same coordinates as `rect`.
fn hit(rect: Rect, x: f32, y: f32) -> Option<Handle> {
    let (left, top) = (rect.left as f32, rect.top as f32);
    let (right, bottom) = (rect.right as f32, rect.bottom as f32);
    let near = |a: f32, b: f32, size: f32| (a - b).abs() <= size / 2.0;
    let corner = |cx: f32, cy: f32| near(x, cx, CORNER) && near(y, cy, CORNER);
    if rect.dimensions().is_none() {
        None
    } else if corner(left, top) {
        Some(Handle::NW)
    } else if corner(right, top) {
        Some(Handle::NE)
    } else if corner(left, bottom) {
        Some(Handle::SW)
    } else if corner(right, bottom) {
        Some(Handle::SE)
    } else if (left..=right).contains(&x) && near(y, top, EDGE_GRAB) {
        Some(Handle::N)
    } else if (left..=right).contains(&x) && near(y, bottom, EDGE_GRAB) {
        Some(Handle::S)
    } else if (top..=bottom).contains(&y) && near(x, left, EDGE_GRAB) {
        Some(Handle::W)
    } else if (top..=bottom).contains(&y) && near(x, right, EDGE_GRAB) {
        Some(Handle::E)
    } else {
        None
    }
}

/// Moves `handle` of `prev` to `(x, y)`. Dragging past the opposite side turns it
/// into the opposite handle.
fn drag(prev: Rect, handle: Handle, x: i32, y: i32) -> (Rect, Handle) {
    use Handle::*;
    // The side which stays put. Edges use only one of the two.
    let (ax, ay) = match handle {
        NW => (prev.right, prev.bottom),
        N => (0, prev.bottom),
        NE => (prev.left, prev.bottom),
        E => (prev.left, 0),
        SE => (prev.left, prev.top),
        S => (0, prev.top),
        SW => (prev.right, prev.top),
        W => (prev.right, 0),
    };
    let handle = match handle {
        SE | NW | NE | SW => {
            if x < ax && y < ay {
                NW
            } else if x > ax && y > ay {
                SE
            } else if x > ax && y < ay {
                NE
            } else if x < ax && y > ay {
                SW
            } else {
                handle
            }
        }
        N | S => {
            if y < ay {
                N
            } else {
                S
            }
        }
        E | W => {
            if x > ax {
                E
            } else {
                W
            }
        }
    };
    let (left, top, right, bottom) = match handle {
        NW => (x, y, ax, ay),
        NE => (ax, y, x, ay),
        SE => (ax, ay, x, y),
        SW => (x, ay, ax, y),
        N => (prev.left, y, prev.right, ay),
        E => (ax, prev.top, x, prev.bottom),
        S => (prev.left, ay, prev.right, y),
        W => (x, prev.top, ax, prev.bottom),
    };
    (
        Rect {
            left,
            top,
            right,
            bottom,
        },
        handle,
    )
}

/// A display, by name and place in the layout.
#[derive(Clone, Debug)]
struct Screen {
    name: String,
    rect: Rect,
}

enum Wallpaper {
    Path(PathBuf),
    Color([f32; 3]),
    Gradient([f32; 3], [f32; 3], f32),
}

fn wallpapers() -> HashMap<String, Wallpaper> {
    use cosmic_bg_config::{Color, Source};
    let state = cosmic_config::Config::new_state(
        cosmic_bg_config::NAME,
        cosmic_bg_config::state::State::version(),
    )
    .map(|c| match cosmic_bg_config::state::State::get_entry(&c) {
        Ok(state) => state,
        Err((errors, state)) => {
            tracing::error!("Failed to get bg config state: {errors:?}");
            state
        }
    });
    let Ok(state) = state else {
        tracing::error!("Failed to get bg config state");
        return HashMap::new();
    };
    state
        .wallpapers
        .into_iter()
        .filter_map(|(name, source)| {
            let wallpaper = match source {
                Source::Path(path) => Wallpaper::Path(path),
                Source::Color(Color::Single(c)) => Wallpaper::Color(c),
                Source::Color(Color::Gradient(gradient)) => {
                    let first = *gradient.colors.first()?;
                    let last = *gradient.colors.last()?;
                    Wallpaper::Gradient(first, last, gradient.radius)
                }
            };
            Some((name, wallpaper))
        })
        .collect()
}

/// The picture a choice stands for.
fn compose(
    choice: &Choice,
    images: &HashMap<String, ScreenshotImage>,
    windows: &HashMap<String, Vec<ScreenshotImage>>,
    screens: &[(String, Rect)],
) -> Option<RgbaImage> {
    match choice {
        Choice::Output(name) => Some(images.get(name)?.rgba.clone()),
        Choice::Rectangle(rect) => {
            rect.dimensions()?;
            let frames = screens
                .iter()
                .filter(|(_, screen)| rect.intersect(*screen).is_some())
                .filter_map(|(name, screen)| Some((images.get(name)?.rgba.clone(), *screen)))
                .collect();
            Some(combined_image(*rect, frames))
        }
        Choice::Window(output, i) => Some(windows.get(output)?.get((*i)?)?.rgba.clone()),
    }
}

/// The state the surfaces share.
pub(crate) struct Shot {
    images: HashMap<String, ScreenshotImage>,
    windows: HashMap<String, Vec<ScreenshotImage>>,
    screens: Vec<Screen>,
    wallpapers: HashMap<String, Wallpaper>,
    choice: Choice,
    location: ImageSaveLocation,
    /// The rectangle's handle, while it is being dragged.
    dragging: Option<Handle>,
    reply: Reply<PortalResponse<ScreenshotResult>>,
    surfaces: Vec<WindowHandle<Overlay>>,
}

impl Shot {
    fn close(&mut self, cx: &mut Context<Self>) {
        let surfaces = std::mem::take(&mut self.surfaces);
        // Deferred, as one of them is the window being handled.
        cx.defer(move |cx| {
            for surface in surfaces {
                dialog::close(surface, cx);
            }
        });
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.reply.send(PortalResponse::Cancelled);
        self.close(cx);
    }

    /// Saves what is chosen, puts it on the clipboard, and answers. Does nothing
    /// if nothing is chosen yet.
    fn capture(&mut self, cx: &mut Context<Self>) {
        let screens: Vec<_> = self
            .screens
            .iter()
            .map(|s| (s.name.clone(), s.rect))
            .collect();
        let Some(image) = compose(&self.choice, &self.images, &self.windows, &screens) else {
            return;
        };
        let path = Screenshot::get_img_path(self.location);
        let response = match Screenshot::save_rgba(&image, path.as_deref()) {
            Ok(png) => {
                let png = Image::from_bytes(ImageFormat::PNG, png);
                cx.write_clipboard(ClipboardKind::Standard, ClipboardItem::new_image(&png));
                PortalResponse::Success(ScreenshotResult {
                    uri: match path {
                        Some(path) => format!("file://{}", path.display()),
                        None => "clipboard:///".to_string(),
                    },
                })
            }
            Err(error) => {
                tracing::error!("Failed to capture screenshot: {error:?}");
                PortalResponse::Other
            }
        };
        self.reply.send(response);
        self.close(cx);
    }

    fn save_config(&self, choice: bool) {
        let (mut current, handler) = config::Config::load();
        let Some(handler) = handler else {
            tracing::error!("Failed to save config: No config handler");
            return;
        };
        let mut screenshot = current.screenshot.clone();
        if choice {
            screenshot.choice = (&self.choice).into();
            if let Choice::Rectangle(r) = &self.choice {
                screenshot.last_rectangle = Some(config::screenshot::Rect {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                });
            }
        } else {
            screenshot.save_location = self.location;
        }
        if let Err(error) = current.set_screenshot(&handler, screenshot) {
            tracing::error!("Failed to save screenshot config: {error}");
        }
    }

    fn choose(&mut self, choice: Choice, cx: &mut Context<Self>) {
        self.choice = choice;
        self.dragging = None;
        self.save_config(true);
        cx.notify();
    }

    /// The pointer went down at `(x, y)` in the layout.
    fn press(&mut self, x: i32, y: i32, cx: &mut Context<Self>) {
        let Choice::Rectangle(rect) = self.choice else {
            return;
        };
        match hit(rect, x as f32, y as f32) {
            Some(handle) => self.dragging = Some(handle),
            None => {
                self.dragging = Some(Handle::SE);
                self.choice = Choice::Rectangle(Rect {
                    left: x,
                    top: y,
                    right: x + 1,
                    bottom: y + 1,
                });
            }
        }
        cx.notify();
    }

    fn move_to(&mut self, x: i32, y: i32, cx: &mut Context<Self>) {
        if let (Some(handle), Choice::Rectangle(rect)) = (self.dragging, &self.choice) {
            let (rect, handle) = drag(*rect, handle, x, y);
            self.dragging = Some(handle);
            self.choice = Choice::Rectangle(rect);
            cx.notify();
        }
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        if self.dragging.take().is_some() {
            self.save_config(true);
            cx.notify();
        }
    }
}

/// The interactive screenshot being taken, if any.
#[derive(Default)]
pub(crate) struct Overlays(Option<Entity<Shot>>);

impl Overlays {
    /// Covers every display, replacing a screenshot already being taken.
    pub fn show(&mut self, args: Args, cx: &mut App) {
        if let Some(old) = self.0.take() {
            old.update(cx, |shot, cx| shot.cancel(cx));
        }
        let Args {
            output_images: images,
            toplevel_images: windows,
            choice,
            location,
            tx,
            ..
        } = args;
        // Dropping the reply on any way out answers that it was cancelled.
        let reply = Reply::new(tx, || PortalResponse::Cancelled);

        let mut screens = Vec::new();
        let mut displays = Vec::new();
        for display in cx.displays() {
            let Ok(uuid) = display.uuid() else {
                continue;
            };
            let Some(name) = images.keys().find(|name| {
                uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, name.as_bytes()) == uuid
            }) else {
                continue;
            };
            let bounds = display.bounds();
            let left = f32::from(bounds.origin.x) as i32;
            let top = f32::from(bounds.origin.y) as i32;
            screens.push(Screen {
                name: name.clone(),
                rect: Rect {
                    left,
                    top,
                    right: left + f32::from(bounds.size.width) as i32,
                    bottom: top + f32::from(bounds.size.height) as i32,
                },
            });
            displays.push(display.id());
        }
        if screens.len() != images.len() || screens.is_empty() {
            tracing::error!(
                "Screenshot output count mismatch: {} != {}",
                screens.len(),
                images.len()
            );
            return;
        }

        let shot = cx.new(|_| Shot {
            images,
            windows,
            screens,
            wallpapers: wallpapers(),
            choice,
            location,
            dragging: None,
            reply,
            surfaces: Vec::new(),
        });
        for (i, display) in displays.into_iter().enumerate() {
            open_surface(shot.clone(), i, display, cx);
        }
        self.0 = Some(shot);
    }
}

fn open_surface(shot: Entity<Shot>, screen: usize, display: gpui::DisplayId, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.0), px(0.0)),
            // The anchors give the real size.
            size: size(px(0.0), px(0.0)),
        })),
        titlebar: None,
        display_id: Some(display),
        window_background: WindowBackgroundAppearance::Transparent,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "screenshot".into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: Some(px(-1.0)),
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            ..Default::default()
        }),
        ..Default::default()
    };
    let view = shot.clone();
    let opened = cx.open_window(options, move |window, cx| {
        cx.new(|cx| Overlay::new(view, screen, window, cx))
    });
    cx.spawn(async move |cx| match opened.await {
        Ok(handle) => cx.update(|cx| {
            shot.update(cx, |shot, cx| {
                shot.surfaces.push(handle);
                // It may have been answered while this one was opening.
                if shot.reply.is_sent() {
                    shot.close(cx);
                }
            })
        }),
        Err(error) => {
            tracing::error!("failed to cover a display: {error:#}");
            cx.update(|cx| shot.update(cx, |shot, cx| shot.cancel(cx)));
        }
    })
    .detach();
}

struct Overlay {
    shot: Entity<Shot>,
    screen: usize,
    focus: FocusHandle,
    /// Where the pointer is, for the cursor's shape.
    pointer: Point<Pixels>,
    locations_open: bool,
}

impl Overlay {
    fn new(shot: Entity<Shot>, screen: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.observe(&shot, |_, _, cx| cx.notify()).detach();
        Self {
            shot,
            screen,
            focus,
            pointer: Point::default(),
            locations_open: false,
        }
    }

    fn background(&self, screen: &Screen, shot: &Shot) -> AnyElement {
        let full = |path: PathBuf| {
            img(path)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        };
        let color = |c: [f32; 3]| gpui::Rgba {
            r: c[0],
            g: c[1],
            b: c[2],
            a: 1.0,
        };
        if !matches!(shot.choice, Choice::Window(..)) {
            return match shot.images.get(&screen.name) {
                Some(image) => img(image.handle.clone())
                    .size_full()
                    .object_fit(ObjectFit::Fill)
                    .into_any_element(),
                None => div().into_any_element(),
            };
        }
        match shot.wallpapers.get(&screen.name) {
            Some(Wallpaper::Path(path)) => full(path.clone()),
            Some(Wallpaper::Color(c)) => div().size_full().bg(color(*c)).into_any_element(),
            Some(Wallpaper::Gradient(from, to, angle)) => div()
                .size_full()
                .bg(linear_gradient(
                    *angle,
                    linear_color_stop(color(*from), 0.0),
                    linear_color_stop(color(*to), 1.0),
                ))
                .into_any_element(),
            None => full(DEFAULT_WALLPAPER.into()),
        }
    }

    /// The part of the rectangle choice which shows on this display.
    fn rectangle(&self, screen: &Screen, rect: Rect, cx: &App) -> Vec<AnyElement> {
        let theme = CosmicTheme::get(cx);
        let accent = rgba(theme.accent_color());
        let dim = gpui::rgba(0x0000_004d);
        let width = (screen.rect.right - screen.rect.left) as f32;
        let height = (screen.rect.bottom - screen.rect.top) as f32;
        let block = |x: f32, y: f32, w: f32, h: f32| {
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w.max(0.0)))
                .h(px(h.max(0.0)))
        };
        let Some(inner) = rect.dimensions().and_then(|_| rect.intersect(screen.rect)) else {
            return vec![block(0.0, 0.0, width, height).bg(dim).into_any_element()];
        };
        let left = (inner.left - screen.rect.left) as f32;
        let top = (inner.top - screen.rect.top) as f32;
        let right = (inner.right - screen.rect.left) as f32;
        let bottom = (inner.bottom - screen.rect.top) as f32;
        let mut parts = vec![
            block(0.0, 0.0, width, top).bg(dim),
            block(0.0, bottom, width, height - bottom).bg(dim),
            block(0.0, top, left, bottom - top).bg(dim),
            block(right, top, width - right, bottom - top).bg(dim),
            block(left, top, right - left, bottom - top)
                .border_2()
                .border_color(accent),
        ];
        for (x, y) in [
            (rect.left, rect.top),
            (rect.right, rect.top),
            (rect.left, rect.bottom),
            (rect.right, rect.bottom),
        ] {
            let inside = (screen.rect.left..=screen.rect.right).contains(&x)
                && (screen.rect.top..=screen.rect.bottom).contains(&y);
            if inside {
                let x = (x - screen.rect.left) as f32 - CORNER / 2.0;
                let y = (y - screen.rect.top) as f32 - CORNER / 2.0;
                parts.push(
                    block(x, y, CORNER, CORNER)
                        .rounded(radius(theme.radius_s()))
                        .bg(accent),
                );
            }
        }
        parts
            .into_iter()
            .map(IntoElement::into_any_element)
            .collect()
    }

    fn window_choices(&self, screen: &Screen, cx: &mut Context<Self>) -> AnyElement {
        let shot = self.shot.read(cx);
        let images = shot
            .windows
            .get(&screen.name)
            .map_or(&[][..], Vec::as_slice);
        let total: u32 = images.iter().map(ScreenshotImage::width).sum();
        let accent = rgba(CosmicTheme::get(cx).accent_color());
        let choices: Vec<_> = images
            .iter()
            .enumerate()
            .map(|(i, image)| (i, image.handle.clone(), image.width()))
            .collect();
        let height = (screen.rect.bottom - screen.rect.top) as f32;
        let name = screen.name.clone();
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(24.0))
            .p(px(24.0))
            .children(choices.into_iter().map(|(i, image, width)| {
                let name = name.clone();
                let mut choice = div()
                    .id(("toplevel", i))
                    .tab_index(0)
                    .flex()
                    .justify_center()
                    .min_w_0()
                    .h(px(height * 0.7))
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .hover(move |s| s.border_color(accent))
                    .focus_visible(move |s| s.border_color(accent))
                    .cursor_pointer()
                    .child(img(image).size_full().object_fit(ObjectFit::ScaleDown))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.shot.update(cx, |shot, cx| {
                            shot.choice = Choice::Window(name.clone(), Some(i));
                            shot.capture(cx);
                        });
                    }));
                // Wider windows get more of the row.
                let style = choice.style();
                style.flex_grow = Some(width as f32 / total.max(1) as f32);
                style.flex_basis = Some(px(0.0).into());
                choice
            }))
            .into_any_element()
    }

    fn menu(&self, screen: &Screen, cx: &mut Context<Self>) -> AnyElement {
        let shot = self.shot.read(cx);
        let choice = shot.choice.clone();
        let location = shot.location;
        let ready = !matches!(choice, Choice::Rectangle(r) if r.dimensions().is_none())
            && !matches!(choice, Choice::Window(_, None));
        let theme = CosmicTheme::get(cx);
        let component = &theme.background(false).component;
        let (base, on) = (rgba(component.base), rgba(component.on));
        let selected = rgba(theme.text_button.selected);
        let divider_color = rgba(theme.background(false).divider);
        let corner = radius(theme.radius_s());

        let modes = [
            (
                "rectangle",
                "screenshot-selection-symbolic",
                "▭",
                matches!(choice, Choice::Rectangle(..)),
                Choice::Rectangle(Rect::default()),
            ),
            (
                "window",
                "screenshot-window-symbolic",
                "❐",
                matches!(choice, Choice::Window(..)),
                Choice::Window(screen.name.clone(), None),
            ),
            (
                "screen",
                "screenshot-screen-symbolic",
                "▣",
                matches!(choice, Choice::Output(..)),
                Choice::Output(screen.name.clone()),
            ),
        ];
        let modes = modes.map(|(id, icon, fallback, active, new)| {
            icon_button(id, icon, fallback, cx)
                .size(px(48.0))
                .when(active, |b| b.bg(selected))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let new = new.clone();
                    this.shot.update(cx, |shot, cx| shot.choose(new, cx));
                }))
        });

        let label = |location| match location {
            ImageSaveLocation::Clipboard => fl!("save-to", "clipboard"),
            ImageSaveLocation::Pictures => fl!("save-to", "pictures"),
            ImageSaveLocation::Documents => fl!("save-to", "documents"),
        };
        let locations = self.locations_open.then(|| {
            div().flex().flex_col().children(
                [
                    ImageSaveLocation::Clipboard,
                    ImageSaveLocation::Pictures,
                    ImageSaveLocation::Documents,
                ]
                .into_iter()
                .enumerate()
                .map(|(i, new)| {
                    Button::new(("location", i), label(new))
                        .kind(ButtonKind::Text)
                        .selected(new == location)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.locations_open = false;
                            this.shot.update(cx, |shot, cx| {
                                shot.location = new;
                                shot.save_config(false);
                                cx.notify();
                            });
                            cx.notify();
                        }))
                }),
            )
        });
        let divider = || div().w(px(1.0)).h(px(48.0)).bg(divider_color);
        let bar = div()
            .id("menu")
            .flex()
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .py(px(8.0))
            .rounded(corner)
            .bg(base)
            .text_color(on)
            // Clicks on the menu are not the start of a rectangle.
            .occlude()
            .cursor(CursorStyle::Arrow)
            .children(modes)
            .child(divider())
            .child(
                Button::new("capture", fl!("capture"))
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.shot.update(cx, |shot, cx| shot.capture(cx));
                    })),
            )
            .child(divider())
            .child(
                Button::new("save-to", format!("{} ▾", label(location))).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.locations_open = !this.locations_open;
                        cx.notify();
                    },
                )),
            )
            .child(divider())
            .child(
                icon_button("close", "window-close-symbolic", "✕", cx)
                    .size(px(48.0))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.shot.update(cx, |shot, cx| shot.cancel(cx));
                    })),
            );
        div()
            .absolute()
            .bottom(px(32.0))
            .left_0()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.0))
            .children(locations.map(|list| list.bg(base).text_color(on).rounded(corner).occlude()))
            .child(bar)
            .into_any_element()
    }

    /// The pointer's place in the layout.
    fn global(&self, position: Point<Pixels>, cx: &App) -> (i32, i32) {
        let rect = self.shot.read(cx).screens[self.screen].rect;
        (
            rect.left + f32::from(position.x) as i32,
            rect.top + f32::from(position.y) as i32,
        )
    }

    fn cursor(&self, cx: &App) -> CursorStyle {
        let shot = self.shot.read(cx);
        let Choice::Rectangle(rect) = shot.choice else {
            return CursorStyle::Arrow;
        };
        let (x, y) = self.global(self.pointer, cx);
        match shot.dragging.or_else(|| hit(rect, x as f32, y as f32)) {
            Some(Handle::N | Handle::S) => CursorStyle::ResizeUpDown,
            Some(Handle::E | Handle::W) => CursorStyle::ResizeLeftRight,
            Some(Handle::NW | Handle::SE) => CursorStyle::ResizeUpLeftDownRight,
            Some(Handle::NE | Handle::SW) => CursorStyle::ResizeUpRightDownLeft,
            None => CursorStyle::Crosshair,
        }
    }
}

impl Render for Overlay {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shot = self.shot.read(cx);
        let screen = shot.screens[self.screen].clone();
        let choice = shot.choice.clone();
        let background = self.background(&screen, shot);

        let picker = match &choice {
            Choice::Rectangle(rect) => {
                let entity = cx.entity();
                // Followed here rather than on an element, so that a drag which
                // leaves this display is still seen.
                let follow = canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        let on_move = entity.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase.bubble() {
                                on_move.update(cx, |this, cx| {
                                    this.pointer = event.position;
                                    let (x, y) = this.global(event.position, cx);
                                    this.shot.update(cx, |shot, cx| shot.move_to(x, y, cx));
                                    cx.notify();
                                });
                            }
                        });
                        let on_up = entity.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase.bubble() && event.button == MouseButton::Left {
                                on_up.update(cx, |this, cx| {
                                    this.shot.update(cx, |shot, cx| shot.release(cx));
                                });
                            }
                        });
                    },
                );
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .cursor(self.cursor(cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            let (x, y) = this.global(event.position, cx);
                            this.shot.update(cx, |shot, cx| shot.press(x, y, cx));
                        }),
                    )
                    .children(self.rectangle(&screen, *rect, cx))
                    .child(follow)
                    .into_any_element()
            }
            Choice::Output(name) => {
                let chosen = *name == screen.name;
                let accent = rgba(CosmicTheme::get(cx).accent_color());
                let hovered = screen.name.clone();
                div()
                    .id("output")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .cursor_pointer()
                    .when(chosen, |d| d.border_4().border_color(accent))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        let hovered = Choice::Output(hovered.clone());
                        this.shot.update(cx, |shot, cx| {
                            if shot.choice != hovered {
                                shot.choice = hovered;
                                cx.notify();
                            }
                        });
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.shot.update(cx, |shot, cx| shot.capture(cx));
                    }))
                    .into_any_element()
            }
            Choice::Window(..) => self.window_choices(&screen, cx),
        };

        div()
            .size_full()
            .relative()
            .font_family(CosmicTheme::font_family(cx))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let keys = &event.keystroke;
                let location = match keys.key.as_str() {
                    "c" if keys.modifiers.control => Some(ImageSaveLocation::Clipboard),
                    "s" if keys.modifiers.control => Some(ImageSaveLocation::Pictures),
                    _ => None,
                };
                if let Some(location) = location {
                    this.shot.update(cx, |shot, cx| {
                        shot.location = location;
                        shot.capture(cx);
                    });
                    return;
                }
                match dialog::key(event, &this.focus, window, cx) {
                    Some(Key::Accept) => this.shot.update(cx, |shot, cx| shot.capture(cx)),
                    Some(Key::Cancel) => this.shot.update(cx, |shot, cx| shot.cancel(cx)),
                    None => {}
                }
            }))
            .child(background)
            .child(picker)
            .child(self.menu(&screen, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn shot(width: u32, height: u32, value: u8) -> ScreenshotImage {
        let rgba = RgbaImage::from_pixel(width, height, image::Rgba([value, 0, 0, 255]));
        let handle = cosmic_gpui::rgba_image(width, height, rgba.as_raw()).unwrap();
        ScreenshotImage { rgba, handle }
    }

    #[test]
    fn corners_and_edges_can_be_grabbed() {
        let r = rect(100, 100, 300, 200);
        assert_eq!(hit(r, 100.0, 100.0), Some(Handle::NW));
        assert_eq!(hit(r, 305.0, 195.0), Some(Handle::SE));
        assert_eq!(hit(r, 200.0, 103.0), Some(Handle::N));
        assert_eq!(hit(r, 297.0, 150.0), Some(Handle::E));
        assert_eq!(hit(r, 200.0, 150.0), None);
        assert_eq!(hit(Rect::default(), 0.0, 0.0), None);
    }

    #[test]
    fn dragging_past_the_other_side_flips_the_handle() {
        let r = rect(100, 100, 300, 200);
        assert_eq!(
            drag(r, Handle::SE, 50, 60),
            (rect(50, 60, 100, 100), Handle::NW)
        );
        assert_eq!(
            drag(r, Handle::E, 40, 999),
            (rect(40, 100, 100, 200), Handle::W)
        );
        assert_eq!(
            drag(r, Handle::N, 999, 250),
            (rect(100, 200, 300, 250), Handle::S)
        );
    }

    #[test]
    fn a_rectangle_is_cut_from_every_display_it_touches() {
        let images = HashMap::from([
            ("a".to_string(), shot(10, 10, 1)),
            ("b".into(), shot(10, 10, 2)),
        ]);
        let screens = [
            ("a".to_string(), rect(0, 0, 10, 10)),
            ("b".to_string(), rect(10, 0, 20, 10)),
        ];
        let none = HashMap::new();
        let cut = compose(
            &Choice::Rectangle(rect(8, 0, 12, 2)),
            &images,
            &none,
            &screens,
        )
        .unwrap();
        assert_eq!(cut.dimensions(), (4, 2));
        assert_eq!(cut.get_pixel(0, 0).0[0], 1);
        assert_eq!(cut.get_pixel(3, 1).0[0], 2);
        let empty = Choice::Rectangle(Rect::default());
        assert!(compose(&empty, &images, &none, &screens).is_none());
        assert!(
            compose(
                &Choice::Window("a".into(), None),
                &images,
                &images_by_output(),
                &screens
            )
            .is_none()
        );
    }

    fn images_by_output() -> HashMap<String, Vec<ScreenshotImage>> {
        HashMap::from([("a".to_string(), vec![shot(2, 2, 3)])])
    }
}
