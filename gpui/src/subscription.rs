// SPDX-License-Identifier: GPL-3.0-or-later

//! The D-Bus service. It runs on tokio and hands requests to the GPUI thread.

use cosmic_theme::palette::Srgba;
use futures::StreamExt;
use tokio::sync::mpsc::{Sender, UnboundedReceiver};
use zbus::{Connection, fdo};

use crate::access::Access;
use crate::file_chooser::FileChooser;
use crate::remote_desktop::RemoteDesktop;
use crate::screencast::ScreenCast;
use crate::screenshot::Screenshot;
use crate::{
    ACCENT_COLOR_KEY, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, CONTRAST_KEY, ColorScheme, Contrast,
    DBUS_NAME, DBUS_PATH, Settings, wayland,
};

pub(crate) enum Event {
    Access(crate::access::AccessDialogArgs),
    FileChooser(crate::file_chooser::Args),
    Screenshot(crate::screenshot::Args),
    Screencast(crate::screencast_dialog::Args),
    CancelScreencast(zbus::ObjectPath<'static>),
    RemoteDesktop(crate::remote_desktop_dialog::Args),
    CancelRemoteDesktop(zbus::ObjectPath<'static>),
    /// The bus name is gone, or could not be had.
    Stop,
}

/// What the settings portal reports about the theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Appearance {
    pub dark: bool,
    pub high_contrast: bool,
    pub accent: Srgba,
}

impl From<&cosmic_theme::Theme> for Appearance {
    fn from(theme: &cosmic_theme::Theme) -> Self {
        Self {
            dark: theme.is_dark,
            high_contrast: theme.is_high_contrast,
            accent: theme.accent_color(),
        }
    }
}

async fn connect(
    wayland_helper: &wayland::WaylandHelper,
    settings: Settings,
    events: &Sender<Event>,
) -> zbus::Result<Connection> {
    let tx = events.clone();
    let connection = zbus::connection::Builder::session()
        .serve_at(DBUS_PATH, Access::new(wayland_helper.clone(), tx.clone()))
        .serve_at(DBUS_PATH, FileChooser::new(tx.clone()))
        .serve_at(
            DBUS_PATH,
            RemoteDesktop::new(wayland_helper.clone(), tx.clone()),
        )
        .serve_at(
            DBUS_PATH,
            Screenshot::new(wayland_helper.clone(), tx.clone()),
        )
        .serve_at(
            DBUS_PATH,
            ScreenCast::new(wayland_helper.clone(), tx.clone()),
        )
        .serve_at(DBUS_PATH, settings)
        .build()
        .await?;

    // Create the name lost stream before requesting the name.
    let dbus = fdo::DBusProxy::new(&connection).await?;
    let mut name_lost = dbus.receive_name_lost().await?;
    tokio::spawn(async move {
        while let Some(signal) = name_lost.next().await {
            if signal.args().is_ok_and(|args| args.name == DBUS_NAME) {
                let _ = tx.send(Event::Stop).await;
            }
        }
    });

    connection.request_name(DBUS_NAME).await?;
    Ok(connection)
}

/// Serves the portals until the process ends, announcing theme changes.
pub(crate) async fn serve(
    wayland_helper: wayland::WaylandHelper,
    theme: cosmic_theme::Theme,
    events: Sender<Event>,
    mut changes: UnboundedReceiver<Appearance>,
) {
    let connection = match connect(&wayland_helper, Settings::new(&theme), &events).await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::error!("could not serve the portals: {error}");
            let _ = events.send(Event::Stop).await;
            return;
        }
    };
    let mut current = Appearance::from(&theme);
    while let Some(appearance) = changes.recv().await {
        if let Err(error) = announce(&connection, current, appearance).await {
            tracing::error!("could not announce the new theme: {error}");
        }
        current = appearance;
    }
    // Nothing will change any more, but the portals are still to be served.
    std::future::pending::<()>().await;
}

/// Updates the settings portal and signals what differs.
async fn announce(connection: &Connection, old: Appearance, new: Appearance) -> zbus::Result<()> {
    let iface = connection
        .object_server()
        .interface::<_, Settings>(DBUS_PATH)
        .await?;
    let emitter = iface.signal_emitter();
    let mut settings = iface.get_mut().await;
    if old.accent != new.accent {
        settings.accent = new.accent.into_format();
        let accent = [
            settings.accent.red,
            settings.accent.green,
            settings.accent.blue,
        ];
        settings
            .setting_changed(
                emitter,
                APPEARANCE_NAMESPACE,
                ACCENT_COLOR_KEY,
                zbus::Array::from(accent.as_slice()).into(),
            )
            .await?;
    }
    if old.dark != new.dark {
        settings.color_scheme = if new.dark {
            ColorScheme::PreferDark
        } else {
            ColorScheme::PreferLight
        };
        settings
            .setting_changed(
                emitter,
                APPEARANCE_NAMESPACE,
                COLOR_SCHEME_KEY,
                zbus::Variant::from(settings.color_scheme as u32),
            )
            .await?;
    }
    if old.high_contrast != new.high_contrast {
        settings.contrast = if new.high_contrast {
            Contrast::High
        } else {
            Contrast::NoPreference
        };
        settings
            .setting_changed(
                emitter,
                APPEARANCE_NAMESPACE,
                CONTRAST_KEY,
                zbus::Variant::from(settings.contrast as u32),
            )
            .await?;
    }
    Ok(())
}
