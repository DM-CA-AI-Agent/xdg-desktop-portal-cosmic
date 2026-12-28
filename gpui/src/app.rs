// SPDX-License-Identifier: GPL-3.0-or-later

//! The GPUI application: no window of its own, only those the requests ask for.

use cosmic_gpui::{CosmicTheme, Mode};
use gpui::{App, Global, QuitMode, UpdateGlobal as _, WindowHandle};
use tokio::sync::mpsc;

use crate::access::AccessDialog;
use crate::remote_desktop_dialog::RemoteDesktopDialog;
use crate::screencast_dialog::ScreencastDialog;
use crate::subscription::{self, Appearance, Event};
use crate::wayland::WaylandHelper;
use crate::{access, dialog, file_chooser, remote_desktop_dialog, screencast_dialog, screenshot};

/// The one dialog of a kind which may be open. A newer request, or the client
/// giving up, replaces it, including one whose window is still opening.
struct Slot<V: 'static> {
    generation: u64,
    session: Option<zbus::ObjectPath<'static>>,
    window: Option<WindowHandle<V>>,
}

impl<V> Default for Slot<V> {
    fn default() -> Self {
        Self {
            generation: 0,
            session: None,
            window: None,
        }
    }
}

impl<V> Slot<V> {
    /// Closes what is there, and returns the number the next window must show.
    fn replace(&mut self, session: Option<zbus::ObjectPath<'static>>, cx: &mut App) -> u64 {
        if let Some(window) = self.window.take() {
            dialog::close(window, cx);
        }
        self.session = session;
        self.generation += 1;
        self.generation
    }

    fn cancel(&mut self, session: &zbus::ObjectPath<'static>, cx: &mut App) {
        if self.session.as_ref() == Some(session) {
            self.replace(None, cx);
        }
    }

    /// Keeps the window which was asked for as `generation`, if that is still wanted.
    fn opened(&mut self, generation: u64, window: WindowHandle<V>, cx: &mut App) {
        if generation == self.generation {
            self.window = Some(window);
        } else {
            dialog::close(window, cx);
        }
    }
}

#[derive(Default)]
struct Portal {
    access: Slot<AccessDialog>,
    screencast: Slot<ScreencastDialog>,
    remote_desktop: Slot<RemoteDesktopDialog>,
    screenshot: screenshot::Overlays,
}

impl Global for Portal {}

fn handle(event: Event, cx: &mut App) {
    Portal::update_global(cx, |portal, cx| match event {
        Event::Access(args) => {
            let generation = portal.access.replace(None, cx);
            dialog::open(
                "access portal",
                gpui::layer_shell::Layer::Top,
                gpui::layer_shell::KeyboardInteractivity::OnDemand,
                cx,
                |window, cx| access::AccessDialog::new(args, window, cx),
                move |window, cx| {
                    Portal::update_global(cx, |portal, cx| {
                        portal.access.opened(generation, window, cx)
                    })
                },
            );
        }
        Event::FileChooser(args) => file_chooser::show(args, cx),
        Event::Screenshot(args) => portal.screenshot.show(args, cx),
        Event::Screencast(args) => {
            let session = args.session_handle.clone();
            let generation = portal.screencast.replace(Some(session), cx);
            screencast_dialog::open(args, cx, move |window, cx| {
                Portal::update_global(cx, |portal, cx| {
                    portal.screencast.opened(generation, window, cx)
                })
            });
        }
        Event::CancelScreencast(session) => portal.screencast.cancel(&session, cx),
        Event::RemoteDesktop(args) => {
            let session = args.session_handle.clone();
            let generation = portal.remote_desktop.replace(Some(session), cx);
            remote_desktop_dialog::open(args, cx, move |window, cx| {
                Portal::update_global(cx, |portal, cx| {
                    portal.remote_desktop.opened(generation, window, cx)
                })
            });
        }
        Event::CancelRemoteDesktop(session) => portal.remote_desktop.cancel(&session, cx),
        Event::Stop => {
            tracing::warn!("'{}' is not ours. Exiting.", crate::DBUS_NAME);
            cx.quit();
        }
    });
}

pub(crate) fn run() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let wayland = wayland_client::Connection::connect_to_env()?;
    let wayland_helper = WaylandHelper::new(wayland.clone());
    read_wayland_events(wayland)?;
    let tokio = runtime.handle().clone();

    gpui_platform::application()
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            // zbus and the tasks the requests spawn need the runtime.
            let _runtime = tokio.enter();
            CosmicTheme::set_mode(Mode::System, cx);
            CosmicTheme::follow_changes(cx);
            cosmic_files_gpui::init(cx);
            cx.set_global(Portal::default());

            let (events, mut requests) = mpsc::channel(10);
            let (changes, appearance) = mpsc::unbounded_channel();
            let theme = CosmicTheme::get(cx).clone();
            tokio.spawn(subscription::serve(
                wayland_helper,
                theme,
                events,
                appearance,
            ));
            cx.observe_global::<CosmicTheme>(move |cx| {
                let _ = changes.send(Appearance::from(CosmicTheme::get(cx)));
            })
            .detach();
            cx.spawn(async move |cx| {
                while let Some(event) = requests.recv().await {
                    cx.update(|cx| handle(event, cx));
                }
            })
            .detach();
        });
    Ok(())
}

/// Reads the capture connection's socket. The shared helper only dispatches what another thread has
/// read: in the libcosmic portal that is iced's event loop. Without this, captures never finish.
fn read_wayland_events(connection: wayland_client::Connection) -> std::io::Result<()> {
    struct Reader;
    std::thread::Builder::new()
        .name("wayland-reader".into())
        .spawn(move || {
            let mut queue = connection.new_event_queue::<Reader>();
            loop {
                // Nothing is ever queued here; the call is for the socket read it makes.
                if let Err(err) = queue.blocking_dispatch(&mut Reader) {
                    tracing::error!("wayland read: {err}");
                    break;
                }
            }
        })?;
    Ok(())
}
