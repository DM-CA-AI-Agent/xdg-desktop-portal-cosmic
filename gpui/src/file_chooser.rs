// SPDX-License-Identifier: GPL-3.0-or-later

//! The file chooser portal. The D-Bus half is the libcosmic portal's
//! `file_chooser.rs`; the window is cosmic-files' chooser.

use cosmic_files_gpui::chooser::{
    self, ChooserSettings, DialogChoice, DialogChoiceOption, DialogFilter, DialogFilterPattern,
    DialogKind, Selection,
};
use gpui::App;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use tokio::sync::mpsc::Sender;

use crate::{PortalResponse, subscription};

type Choices = Vec<(String, String, Vec<(String, String)>, String)>;
type Filter = (String, Vec<(u32, String)>);
type Filters = Vec<Filter>;

#[derive(zbus::DeserializeDict, zbus::Type, Clone, Debug)]
#[zbus(signature = "a{sv}")]
pub struct OpenFileOptions {
    accept_label: Option<String>,
    #[allow(dead_code)]
    modal: Option<bool>,
    multiple: Option<bool>,
    directory: Option<bool>,
    filters: Option<Filters>,
    current_filter: Option<Filter>,
    choices: Option<Choices>,
    current_folder: Option<Vec<u8>>,
}

#[derive(zbus::DeserializeDict, zbus::Type, Clone, Debug)]
#[zbus(signature = "a{sv}")]
pub struct SaveFileOptions {
    accept_label: Option<String>,
    #[allow(dead_code)]
    modal: Option<bool>,
    filters: Option<Filters>,
    current_filter: Option<Filter>,
    choices: Option<Choices>,
    current_name: Option<String>,
    current_folder: Option<Vec<u8>>,
    #[allow(dead_code)]
    current_file: Option<Vec<u8>>,
}

#[derive(zbus::DeserializeDict, zbus::Type, Clone, Debug)]
#[zbus(signature = "a{sv}")]
pub struct SaveFilesOptions {
    accept_label: Option<String>,
    #[allow(dead_code)]
    modal: Option<bool>,
    choices: Option<Choices>,
    current_folder: Option<Vec<u8>>,
    #[allow(dead_code)]
    files: Option<Vec<Vec<u8>>>,
}

#[derive(Clone, Debug)]
pub enum FileChooserOptions {
    OpenFile(OpenFileOptions),
    SaveFile(SaveFileOptions),
    SaveFiles(SaveFilesOptions),
}

impl FileChooserOptions {
    fn accept_label(&self) -> Option<String> {
        match self {
            Self::OpenFile(x) => x.accept_label.clone(),
            Self::SaveFile(x) => x.accept_label.clone(),
            Self::SaveFiles(x) => x.accept_label.clone(),
        }
    }

    fn choices(&self) -> Option<Choices> {
        match self {
            Self::OpenFile(x) => x.choices.clone(),
            Self::SaveFile(x) => x.choices.clone(),
            Self::SaveFiles(x) => x.choices.clone(),
        }
    }

    fn filters(&self) -> Option<Filters> {
        match self {
            Self::OpenFile(x) => x.filters.clone(),
            Self::SaveFile(x) => x.filters.clone(),
            Self::SaveFiles(_) => None,
        }
    }

    fn current_filter(&self) -> Option<Filter> {
        match self {
            Self::OpenFile(x) => x.current_filter.clone(),
            Self::SaveFile(x) => x.current_filter.clone(),
            Self::SaveFiles(_) => None,
        }
    }

    #[allow(dead_code)]
    fn modal(&self) -> bool {
        // Defaults to true
        match self {
            Self::OpenFile(x) => x.modal,
            Self::SaveFile(x) => x.modal,
            Self::SaveFiles(x) => x.modal,
        }
        .unwrap_or(true)
    }

    fn current_folder(&self) -> Option<PathBuf> {
        match self {
            Self::OpenFile(x) => x.current_folder.clone(),
            Self::SaveFile(x) => x.current_folder.clone(),
            Self::SaveFiles(x) => x.current_folder.clone(),
        }
        .map(|mut x| {
            // Trim leading NULs
            while x.last() == Some(&0) {
                x.pop();
            }
            PathBuf::from(OsString::from_vec(x))
        })
    }
}

#[derive(zbus::SerializeDict, zbus::Type)]
#[zbus(signature = "a{sv}")]
pub struct FileChooserResult {
    uris: Vec<String>,
    choices: Vec<(String, String)>,
    current_filter: Option<Filter>,
}

pub struct FileChooser {
    tx: Sender<subscription::Event>,
}

impl FileChooser {
    pub fn new(tx: Sender<subscription::Event>) -> Self {
        Self { tx }
    }

    async fn run(
        &self,
        handle: zbus::ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        title: &str,
        options: FileChooserOptions,
    ) -> PortalResponse<FileChooserResult> {
        tracing::debug!("file chooser {handle}, {app_id}, {parent_window}, {title}, {options:?}");

        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        if let Err(err) = self
            .tx
            .send(subscription::Event::FileChooser(Args {
                handle: handle.to_owned(),
                app_id: app_id.to_string(),
                parent_window: parent_window.to_string(),
                title: title.to_string(),
                options,
                tx,
            }))
            .await
        {
            tracing::error!("failed to send file chooser event: {}", err);
            return PortalResponse::Other;
        }
        if let Some(res) = rx.recv().await {
            res
        } else {
            PortalResponse::Cancelled
        }
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooser {
    async fn open_file(
        &self,
        handle: zbus::ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        title: &str,
        options: OpenFileOptions,
    ) -> PortalResponse<FileChooserResult> {
        self.run(
            handle,
            app_id,
            parent_window,
            title,
            FileChooserOptions::OpenFile(options),
        )
        .await
    }

    async fn save_file(
        &self,
        handle: zbus::ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        title: &str,
        options: SaveFileOptions,
    ) -> PortalResponse<FileChooserResult> {
        self.run(
            handle,
            app_id,
            parent_window,
            title,
            FileChooserOptions::SaveFile(options),
        )
        .await
    }

    async fn save_files(
        &self,
        handle: zbus::ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        title: &str,
        options: SaveFilesOptions,
    ) -> PortalResponse<FileChooserResult> {
        self.run(
            handle,
            app_id,
            parent_window,
            title,
            FileChooserOptions::SaveFiles(options),
        )
        .await
    }
}

#[derive(Debug)]
pub(crate) struct Args {
    #[allow(dead_code)]
    pub handle: zbus::ObjectPath<'static>,
    #[allow(dead_code)]
    pub app_id: String,
    #[allow(dead_code)]
    pub parent_window: String,
    pub title: String,
    pub options: FileChooserOptions,
    pub tx: Sender<PortalResponse<FileChooserResult>>,
}

fn kind(options: &FileChooserOptions) -> DialogKind {
    match options {
        FileChooserOptions::OpenFile(options) => {
            match (
                options.directory.unwrap_or(false),
                options.multiple.unwrap_or(false),
            ) {
                (true, true) => DialogKind::OpenMultipleFolders,
                (true, false) => DialogKind::OpenFolder,
                (false, true) => DialogKind::OpenMultipleFiles,
                (false, false) => DialogKind::OpenFile,
            }
        }
        FileChooserOptions::SaveFile(options) => DialogKind::SaveFile {
            filename: options.current_name.clone().unwrap_or_default(),
        },
        FileChooserOptions::SaveFiles(options) => {
            tracing::error!("{options:?} not supported");
            DialogKind::OpenFolder
        }
    }
}

/// The request as the chooser takes it.
fn settings(title: String, options: &FileChooserOptions) -> ChooserSettings {
    let mut settings = ChooserSettings::new(kind(options));
    settings.folder = options.current_folder();
    settings.title = Some(title);
    settings.accept_label = options.accept_label();
    settings.choices = options
        .choices()
        .unwrap_or_default()
        .into_iter()
        .map(|(id, label, options, selected)| {
            if options.is_empty() {
                DialogChoice::CheckBox {
                    id,
                    label,
                    value: selected == "true",
                }
            } else {
                let options: Vec<_> = options
                    .into_iter()
                    .map(|(id, label)| DialogChoiceOption { id, label })
                    .collect();
                let selected = options.iter().position(|x| x.id == selected);
                DialogChoice::ComboBox {
                    id,
                    label,
                    options,
                    selected,
                }
            }
        })
        .collect();

    let mut filters = options.filters().unwrap_or_default();
    settings.filter = match options.current_filter() {
        Some(current) => match filters.iter().position(|x| *x == current) {
            Some(i) => Some(i),
            None => {
                filters.insert(0, current);
                Some(0)
            }
        },
        None => (!filters.is_empty()).then_some(0),
    };
    settings.filters = filters
        .into_iter()
        .map(|(label, patterns)| DialogFilter {
            label,
            patterns: patterns
                .into_iter()
                .filter_map(|(kind, value)| match kind {
                    0 => Some(DialogFilterPattern::Glob(value)),
                    1 => Some(DialogFilterPattern::Mime(value)),
                    _ => {
                        tracing::warn!("unsupported filter pattern {:?}", (kind, value));
                        None
                    }
                })
                .collect(),
        })
        .collect();
    settings
}

/// The accepted selection as the reply. `filters` are the ones which were offered.
fn response(filters: &[DialogFilter], selection: Selection) -> PortalResponse<FileChooserResult> {
    let uris: Vec<String> = selection
        .paths
        .iter()
        .filter_map(|path| match url::Url::from_file_path(path) {
            Ok(url) => Some(url.to_string()),
            Err(()) => {
                tracing::error!("failed to convert to URL: {path:?}");
                None
            }
        })
        .collect();
    if uris.is_empty() {
        return PortalResponse::Other;
    }
    let choices = selection
        .choices
        .iter()
        .filter_map(|choice| match choice {
            DialogChoice::CheckBox { id, value, .. } => Some((id.clone(), value.to_string())),
            DialogChoice::ComboBox {
                id,
                options,
                selected,
                ..
            } => {
                // If nothing is selected, fall back to the first selection.
                let option = options.get(selected.unwrap_or(0))?;
                Some((id.clone(), option.id.clone()))
            }
        })
        .collect();
    let current_filter = selection.filter.and_then(|i| filters.get(i)).map(|filter| {
        let patterns = filter
            .patterns
            .iter()
            .map(|pattern| match pattern {
                DialogFilterPattern::Glob(glob) => (0u32, glob.clone()),
                DialogFilterPattern::Mime(mime) => (1u32, mime.clone()),
            })
            .collect();
        (filter.label.clone(), patterns)
    });
    PortalResponse::Success(FileChooserResult {
        uris,
        choices,
        current_filter,
    })
}

/// Shows the chooser and answers the request with what comes of it.
pub(crate) fn show(args: Args, cx: &mut App) {
    let settings = settings(args.title, &args.options);
    let filters = settings.filters.clone();
    let answer = chooser::open(settings, cx);
    cx.spawn(async move |_| {
        let response = match answer.await {
            Ok(selection) => response(&filters, selection),
            Err(_) => PortalResponse::Cancelled,
        };
        if args.tx.send(response).await.is_err() {
            tracing::warn!("nobody is waiting for the chosen file any more");
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(filters: Option<Filters>, current: Option<Filter>) -> FileChooserOptions {
        FileChooserOptions::OpenFile(OpenFileOptions {
            accept_label: None,
            modal: None,
            multiple: Some(true),
            directory: None,
            filters,
            current_filter: current,
            choices: Some(vec![
                ("box".into(), "Box".into(), Vec::new(), "true".into()),
                (
                    "list".into(),
                    "List".into(),
                    vec![("a".into(), "A".into()), ("b".into(), "B".into())],
                    "b".into(),
                ),
            ]),
            current_folder: Some(b"/tmp\0".to_vec()),
        })
    }

    #[test]
    fn a_request_becomes_chooser_settings() {
        let text: Filter = (
            "Text".into(),
            vec![(1, "text/plain".into()), (7, "?".into())],
        );
        let settings = settings("Title".into(), &open(None, Some(text)));
        assert!(matches!(settings.kind, DialogKind::OpenMultipleFiles));
        assert_eq!(settings.folder, Some(PathBuf::from("/tmp")));
        // A current filter that is not among the filters is added, unknown kinds are not.
        assert_eq!(settings.filter, Some(0));
        assert_eq!(settings.filters.len(), 1);
        assert_eq!(settings.filters[0].patterns.len(), 1);
    }

    #[test]
    fn a_selection_is_reported_with_its_choices_and_filter() {
        let png: Filter = ("Images".into(), vec![(0, "*.png".into())]);
        let settings = settings("Title".into(), &open(Some(vec![png.clone()]), None));
        let PortalResponse::Success(result) = response(
            &settings.filters,
            Selection {
                paths: vec!["/tmp/a b.png".into()],
                filter: Some(0),
                choices: settings.choices,
            },
        ) else {
            panic!("expected success");
        };
        assert_eq!(result.uris, ["file:///tmp/a%20b.png"]);
        assert_eq!(
            result.choices,
            [("box".into(), "true".into()), ("list".into(), "b".into())]
        );
        assert_eq!(result.current_filter, Some(png));
    }

    #[test]
    fn no_paths_is_an_error() {
        let selection = Selection {
            paths: vec!["relative".into()],
            filter: None,
            choices: Vec::new(),
        };
        assert!(matches!(response(&[], selection), PortalResponse::Other));
    }
}
