use crate::i18n::ui;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use kuku::config::ModelRef;
use kuku_client::ConnectionOptions;
use serde::Deserialize;
use tempfile::NamedTempFile;
use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::i18n::Language;
use crate::notifications::Notifications;
use crate::statusline::StatusLine;
use crate::theme::{Palette, Theme};

const FILE_NAME: &str = "tui.toml";
const STATUSLINE_ENV: &str = "KUKU_TUI_STATUSLINE";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TuiFile {
    language: Option<Language>,
    #[serde(default)]
    theme: Theme,
    #[serde(default)]
    last_model: BTreeMap<String, ModelRef>,
    #[serde(default)]
    thinking: BTreeMap<String, RouteValues>,
    #[serde(default)]
    service_tiers: BTreeMap<String, RouteValues>,
    statusline: Option<StatusLineFile>,
    notifications: Option<Notifications>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusLineFile {
    fields: Option<Vec<String>>,
}

#[derive(Debug)]
pub(crate) struct NotificationSettings {
    path: Result<PathBuf, String>,
    active: Notifications,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            path: Err(ui().service_path().into()),
            active: Notifications::default(),
        }
    }
}

impl NotificationSettings {
    pub(crate) fn active(&self) -> Notifications {
        self.active
    }

    pub(crate) fn save(&mut self, settings: Notifications) -> Result<(), String> {
        let path = self.path.as_deref().map_err(Clone::clone)?;
        save_notifications(path, settings).map_err(|error| file_problem(path, error))?;
        self.active = settings;
        Ok(())
    }
}

pub(crate) struct Preferences {
    pub(crate) language: Option<Language>,
    pub(crate) palette: Palette,
    pub(crate) models: BTreeMap<String, ModelPreferences>,
    pub(crate) notifications: NotificationSettings,
    pub(crate) statusline: StatusLineSettings,
    pub(crate) problem: Option<String>,
}

impl Preferences {
    pub(crate) fn load(options: &ConnectionOptions) -> Self {
        Self::read(options, env::var_os(STATUSLINE_ENV))
    }

    fn read(options: &ConnectionOptions, override_value: Option<OsString>) -> Self {
        let path = preferences_path(options);
        let mut statusline = StatusLineSettings {
            path: path.clone(),
            ..Default::default()
        };
        let mut notifications = NotificationSettings {
            path: path.clone(),
            ..Default::default()
        };
        let mut language = None;
        let mut models = BTreeMap::<String, ModelPreferences>::new();
        let mut palette = None;
        let mut problem = None;
        match path.as_deref().map_err(Clone::clone).and_then(load_file) {
            Ok(file) => {
                // Startup precedes discovery of the managed service's actual config.
                for (service, last) in file.last_model {
                    models.entry(service).or_default().last = Some(last);
                }
                for (service, thinking) in file.thinking {
                    models.entry(service).or_default().thinking = thinking;
                }
                for (service, tiers) in file.service_tiers {
                    models.entry(service).or_default().tiers = tiers;
                }
                language = file.language;
                notifications.active = file.notifications.unwrap_or_default();
                let locale = language
                    .unwrap_or_default()
                    .resolved(crate::i18n::Locale::system());
                match locale.using(|| file.theme.resolve()) {
                    Ok(colors) => palette = Some(colors),
                    Err(error) => problem = Some(format!("{FILE_NAME} · {error}")),
                }
                if override_value.is_none() {
                    match locale.using(|| parse_statusline(file.statusline)) {
                        Ok(line) => statusline.saved = line,
                        Err(error) => problem = Some(format!("{FILE_NAME} · {error}")),
                    }
                }
            }
            Err(error) => problem = Some(error),
        }
        if let Some(raw) = override_value {
            let parsed = raw
                .into_string()
                .map_err(|_| ui().service_env(STATUSLINE_ENV.to_string()))
                .and_then(|v| StatusLine::parse(&v).map_err(|e| format!("{STATUSLINE_ENV} · {e}")));
            match parsed {
                Ok(layout) => statusline.override_line = Some(layout),
                Err(error) => problem = Some(error),
            }
        }
        Self {
            language,
            palette: palette.unwrap_or_default(),
            models,
            statusline,
            notifications,
            problem,
        }
    }
}

fn load_file(path: &Path) -> Result<TuiFile, String> {
    let text = read_file(path).map_err(|e| file_problem(path, e))?;
    toml::from_str::<TuiFile>(&text).map_err(|e| file_problem(path, e.message()))
}

fn preferences_path(options: &ConnectionOptions) -> Result<PathBuf, String> {
    options
        .data_dir()
        .map(|path| path.join(FILE_NAME))
        .map_err(|error| ui().service_locate(FILE_NAME.to_string(), error.to_string()))
}

#[derive(Debug)]
pub(crate) struct StatusLineSettings {
    path: Result<PathBuf, String>,
    saved: StatusLine,
    override_line: Option<StatusLine>,
}

impl StatusLineSettings {
    pub(crate) fn active(&self) -> &StatusLine {
        self.override_line.as_ref().unwrap_or(&self.saved)
    }

    pub(crate) fn overridden(&self) -> bool {
        self.override_line.is_some()
    }

    pub(crate) fn read(&self) -> Result<StatusLine, String> {
        let path = self.path.as_deref().map_err(Clone::clone)?;
        let content = read_file(path).map_err(|error| file_problem(path, error))?;
        parse_file(&content).map_err(|error| file_problem(path, error))
    }

    pub(crate) fn save(&mut self, layout: StatusLine) -> Result<(), String> {
        let path = self.path.as_deref().map_err(Clone::clone)?;
        save_statusline(path, &layout).map_err(|error| file_problem(path, error))?;
        self.saved = layout;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn in_memory(layout: StatusLine) -> Self {
        Self {
            saved: layout,
            ..Self::default()
        }
    }
}

impl Default for StatusLineSettings {
    fn default() -> Self {
        Self {
            path: Err(ui().service_path().into()),
            saved: StatusLine::default(),
            override_line: None,
        }
    }
}

fn read_file(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

fn parse_file(content: &str) -> Result<StatusLine, String> {
    let config: TuiFile = toml::from_str(content).map_err(|error| error.message().to_owned())?;
    parse_statusline(config.statusline)
}

fn parse_statusline(statusline: Option<StatusLineFile>) -> Result<StatusLine, String> {
    match statusline.and_then(|table| table.fields) {
        Some(fields) => StatusLine::from_fields(fields.iter().map(String::as_str)),
        None => Ok(StatusLine::default()),
    }
}

type RouteValues = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Default)]
pub(crate) struct ModelPreferences {
    pub(crate) last: Option<ModelRef>,
    pub(crate) thinking: RouteValues,
    pub(crate) tiers: RouteValues,
}

impl TuiFile {
    fn take_models(&mut self, service: &str) -> ModelPreferences {
        ModelPreferences {
            last: self.last_model.remove(service),
            thinking: self.thinking.remove(service).unwrap_or_default(),
            tiers: self.service_tiers.remove(service).unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModelChoice {
    Last(Option<ModelRef>),
    Thinking(ModelRef, Option<String>),
    Tier(ModelRef, Option<String>),
}

impl ModelChoice {
    pub(crate) fn same_key(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Last(_), Self::Last(_)) => true,
            (Self::Thinking(a, _), Self::Thinking(b, _)) | (Self::Tier(a, _), Self::Tier(b, _)) => {
                a == b
            }
            _ => false,
        }
    }
}

impl ModelPreferences {
    pub(crate) fn replace(&mut self, choice: &ModelChoice) -> ModelChoice {
        fn set(
            values: &mut RouteValues,
            route: &ModelRef,
            value: &Option<String>,
        ) -> Option<String> {
            if let Some(value) = value {
                return values
                    .entry(route.connection.clone())
                    .or_default()
                    .insert(route.model.clone(), value.clone());
            }
            let models = values.get_mut(&route.connection)?;
            let previous = models.remove(&route.model);
            if models.is_empty() {
                values.remove(&route.connection);
            }
            previous
        }
        match choice {
            ModelChoice::Last(route) => {
                ModelChoice::Last(std::mem::replace(&mut self.last, route.clone()))
            }
            ModelChoice::Thinking(route, level) => {
                ModelChoice::Thinking(route.clone(), set(&mut self.thinking, route, level))
            }
            ModelChoice::Tier(route, tier) => {
                ModelChoice::Tier(route.clone(), set(&mut self.tiers, route, tier))
            }
        }
    }
}

pub(crate) fn remote_model_service(endpoint: &str) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "remote-{:x}",
        Sha256::digest(endpoint.trim_end_matches('/').as_bytes())
    )
}

// Both paths come from the authenticated managed service, after path resolution.
pub(crate) fn local_model_service(data_dir: &Path, config: &Path) -> String {
    use sha2::{Digest, Sha256};
    if config == data_dir.join("config.toml") {
        "local".into()
    } else {
        format!(
            "config-{:x}",
            Sha256::digest(config.as_os_str().as_encoded_bytes())
        )
    }
}

#[derive(Clone)]
pub(crate) struct ModelChange {
    pub(crate) previous: ModelChoice,
    pub(crate) choice: ModelChoice,
}

pub(crate) fn save_model_preference(
    options: &ConnectionOptions,
    service: &str,
    change: &ModelChange,
) -> ModelSave {
    let path = preferences_path(options).map_err(|error| (None, error))?;
    let mut observed = None;
    modify(&path, |file, mut parsed| {
        let current = parsed.take_models(service).replace(&change.choice);
        if current == change.choice {
            return Ok(());
        }
        if current != change.previous {
            observed = Some(current);
            return Err(ui().preferences_conflict().into());
        }
        let root = file.as_table_mut();
        match &change.choice {
            ModelChoice::Last(route) => {
                let item = route.as_ref().map(|route| {
                    let mut entry = toml_edit::InlineTable::new();
                    entry.insert("connection", route.connection.as_str().into());
                    entry.insert("model", route.model.as_str().into());
                    value(entry)
                });
                set_preference(root, &["last_model", service], item)
            }
            ModelChoice::Thinking(route, setting) | ModelChoice::Tier(route, setting) => {
                let group = if matches!(change.choice, ModelChoice::Thinking(..)) {
                    "thinking"
                } else {
                    "service_tiers"
                };
                set_preference(
                    root,
                    &[group, service, &route.connection, &route.model],
                    setting.as_deref().map(value),
                )
            }
        }
    })
    .map_err(|error| (observed, file_problem(&path, error)))
}

pub(crate) type ModelSave = Result<(), (Option<ModelChoice>, String)>;

// Only edit the selected leaf. Keep other services and hand-written comments.
fn set_preference(
    table: &mut dyn toml_edit::TableLike,
    keys: &[&str],
    item: Option<Item>,
) -> Result<(), String> {
    let key = keys[0];
    if keys.len() == 1 {
        if let Some(item) = item {
            table.insert(key, item);
        } else {
            table.remove(key);
        }
        return Ok(());
    }
    let child = table
        .entry(key)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or(ui().preferences_conflict())?;
    set_preference(child, &keys[1..], item)?;
    if child.is_empty() {
        table.remove(key);
    }
    Ok(())
}

pub(crate) type LanguageSave = Result<(), (Option<Language>, String)>;
pub(crate) fn save_language(
    options: &ConnectionOptions,
    previous: Option<Language>,
    choice: Language,
) -> LanguageSave {
    let path = preferences_path(options).map_err(|error| (previous, error))?;
    let mut observed = previous;
    modify(&path, |file, _| {
        let current = file.get("language").and_then(Item::as_str);
        if current != previous.map(Language::id) && current != Some(choice.id()) {
            observed = Language::ALL.into_iter().find(|l| Some(l.id()) == current);
            return Err(ui().language_conflict().into());
        }
        file["language"] = value(choice.id());
        Ok(())
    })
    .map_err(|e| (observed, file_problem(&path, e)))
}

fn modify(
    path: &Path,
    update: impl FnOnce(&mut DocumentMut, TuiFile) -> Result<(), String>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("toml.lock"))
        .map_err(|e| e.to_string())?;
    lock.try_lock().map_err(|e| e.to_string())?;
    let original = read_file(path).map_err(|e| e.to_string())?;
    let parsed = toml::from_str::<TuiFile>(&original).map_err(|e| e.message().to_owned())?;
    let mut file = original
        .parse::<DocumentMut>()
        .map_err(|e| e.message().to_owned())?;
    update(&mut file, parsed)?;
    let content = file.to_string();
    parse_file(&content)?;
    if read_file(path).map_err(|e| e.to_string())? != original {
        return Err(ui().preferences_conflict().into());
    }
    if original == content {
        return Ok(());
    }
    replace_file(path, &content).map_err(|e| e.to_string())
}

fn save_statusline(path: &Path, layout: &StatusLine) -> Result<(), String> {
    modify(path, |file, _| {
        let statusline = file
            .as_table_mut()
            .entry("statusline")
            .or_insert_with(|| Item::Table(Table::new()));
        let table = statusline
            .as_table_like_mut()
            .ok_or(ui().service_statusline())?;
        if let Some(fields) = layout.configured_names() {
            table.insert("fields", value(fields.into_iter().collect::<Array>()));
        } else {
            table.remove("fields");
        }
        Ok(())
    })
}

fn save_notifications(path: &Path, settings: Notifications) -> Result<(), String> {
    modify(path, |file, _| {
        let table = file
            .as_table_mut()
            .entry("notifications")
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or(ui().service_notifications())?;
        for (name, enabled) in [
            ("question", settings.question),
            ("permission", settings.permission),
            ("interrupted", settings.interrupted),
            ("completed", settings.completed),
        ] {
            table.insert(name, value(enabled));
        }
        Ok(())
    })
}

pub(crate) fn replace_file(path: &Path, content: &str) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory)?;
    let mut file = NamedTempFile::new_in(directory)?;
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map(|_| ()).map_err(|error| error.error)
}

fn file_problem(path: &Path, error: impl std::fmt::Display) -> String {
    format!("{FILE_NAME} · {error} ({})", path.display())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use kuku_client::ConnectionOptions;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use tempfile::TempDir;

    use super::{FILE_NAME, Preferences, STATUSLINE_ENV};
    use crate::app::{App, Modal};
    use crate::statusline::StatusLine;

    fn resolve_statusline(
        options: &ConnectionOptions,
        value: Option<OsString>,
    ) -> Result<StatusLine, String> {
        let settings = Preferences::read(options, value);
        settings
            .problem
            .map_or_else(|| Ok(settings.statusline.active().clone()), Err)
    }

    #[test]
    fn first_language_precedes_connection_and_preview_is_local_to_one_window() {
        use crate::{
            i18n::{Language, Locale},
            jobs::{Job, Update},
        };
        let data_dir = TempDir::new().unwrap();
        let options = ConnectionOptions {
            data_dir: Some(data_dir.path().to_owned()),
            ..ConnectionOptions::default()
        };
        let mut app = App::new(PathBuf::from("/workspace"), None);
        app.preferences(Preferences::read(&options, None));
        assert!(app.effects.is_empty());
        assert!(matches!(&app.modal,Some(Modal::Language(p)) if p.first));
        let key = |app: &mut App, code| {
            app.event(
                Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
                &Buffer::empty(Rect::new(0, 0, 80, 25)),
            )
        };
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.effects.as_slice(),
            [Job::SaveLanguage(None, Language::Chinese)]
        ));
        app.effects.clear();
        let result = super::save_language(&options, None, Language::Chinese);
        app.update(Update::LanguageSaved(Language::Chinese, result));
        assert!(matches!(app.effects.as_slice(), [Job::Connect]));
        assert_eq!(
            Preferences::read(&options, None).language,
            Some(Language::Chinese)
        );
        app.effects.clear();
        app.pane_mut().draft.insert("draft");
        app.open_language(false);
        key(&mut app, KeyCode::Down);
        assert_eq!(app.locale(), Locale::En);
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.locale(), Locale::Zh);
        assert_eq!(app.pane().draft.text(), "draft");
        assert!(app.effects.is_empty());
        assert_eq!(crate::i18n::ui(), Locale::En);
    }

    fn read_models(options: &ConnectionOptions, service: &str) -> super::ModelPreferences {
        Preferences::read(options, None)
            .models
            .remove(service)
            .unwrap_or_default()
    }

    #[test]
    fn managed_preferences_follow_the_resolved_config_not_its_argument() {
        use super::local_model_service;
        let home = TempDir::new().unwrap();
        let root = home.path().canonicalize().unwrap();
        let config = |folder: &str| {
            let dir = root.join(folder);
            fs::create_dir_all(&dir).unwrap();
            let file = dir.join("config.toml");
            fs::write(&file, "").unwrap();
            file
        };
        let a = config("project-a");
        let b = config("project-b");
        let service = |path: &std::path::Path| {
            let local = kuku_client::local::LocalService::resolve(&root, Some(path)).unwrap();
            local_model_service(local.data_dir(), local.config_path())
        };
        assert_ne!(service(&a), service(&b));
        let alias = root
            .join("project-b")
            .join("..")
            .join("project-a")
            .join("config.toml");
        assert_eq!(service(&alias), service(&a));
        assert_eq!(service(&a), local_model_service(&root, &a));
        assert_eq!(service(&config(".")), "local");
    }

    #[test]
    fn main_model_and_service_tier_survive_restart_and_clear_independently() {
        use super::{ModelChange, ModelChoice, ModelPreferences, save_model_preference};
        let dir = TempDir::new().unwrap();
        let local = ConnectionOptions {
            data_dir: Some(dir.path().into()),
            ..Default::default()
        };
        let remote = ConnectionOptions {
            remote: Some("https://other.test".into()),
            ..local.clone()
        };
        let remote_service = super::remote_model_service(remote.remote.as_deref().unwrap());
        let route = kuku::config::ModelRef::new("lab.net", "org/model.v2");
        let mut settings = ModelPreferences::default();
        let mut save = |choice| {
            let previous = settings.replace(&choice);
            save_model_preference(&local, "local", &ModelChange { previous, choice }).unwrap();
        };
        save(ModelChoice::Last(Some(route.clone())));
        save(ModelChoice::Tier(route.clone(), Some("fast".into())));
        save(ModelChoice::Thinking(route.clone(), Some("high".into())));
        let loaded = read_models(&local, "local");
        assert_eq!(loaded.last, Some(route.clone()));
        assert_eq!(loaded.tiers["lab.net"]["org/model.v2"], "fast");
        assert_eq!(loaded.thinking["lab.net"]["org/model.v2"], "high");
        let other = read_models(&remote, &remote_service);
        assert!(other.last.is_none() && other.tiers.is_empty());
        save(ModelChoice::Tier(route.clone(), None));
        let loaded = read_models(&local, "local");
        assert!(loaded.tiers.is_empty());
        assert_eq!(loaded.last, Some(route));
        save(ModelChoice::Last(None));
        let loaded = read_models(&local, "local");
        assert!(loaded.last.is_none());
        assert_eq!(loaded.thinking["lab.net"]["org/model.v2"], "high");
    }

    #[test]
    fn thinking_is_scoped_by_service_and_exact_route_and_rejects_lost_updates() {
        use super::{ModelChange, ModelChoice, save_model_preference};
        use kuku::config::ModelRef;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(FILE_NAME);
        let local = ConnectionOptions {
            data_dir: Some(dir.path().into()),
            ..Default::default()
        };
        let remote = ConnectionOptions {
            remote: Some("https://remote.test/api".into()),
            ..local.clone()
        };
        let remote_service = super::remote_model_service(remote.remote.as_deref().unwrap());
        let original = "# do not discard\nlanguage = 'en'\n[theme]\nbase='light'\n";
        fs::write(&path, original).unwrap();
        let route = ModelRef::new("lab.a", "org/model.v2");
        let level = |name: &str| ModelChoice::Thinking(route.clone(), Some(name.into()));
        let mut change = ModelChange {
            previous: ModelChoice::Thinking(route.clone(), None),
            choice: level("low"),
        };
        save_model_preference(&local, "local", &change).unwrap();
        assert!(read_models(&remote, &remote_service).thinking.is_empty());
        change.choice = level("medium");
        save_model_preference(&remote, &remote_service, &change).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(
            saved.contains(original) && !saved.contains("remote.test"),
            "{saved}"
        );
        assert!(save_model_preference(&local, "local", &change).is_err());
        assert_eq!(saved, fs::read_to_string(&path).unwrap());
        assert_eq!(
            read_models(&local, "local").thinking["lab.a"]["org/model.v2"],
            "low"
        );
        change.previous = level("low");
        change.choice = ModelChoice::Thinking(route.clone(), None);
        save_model_preference(&local, "local", &change).unwrap();
        assert!(read_models(&local, "local").thinking.is_empty());
        assert_eq!(
            read_models(&remote, &remote_service).thinking["lab.a"]["org/model.v2"],
            "medium"
        );
    }

    #[test]
    fn language_save_checks_the_observed_choice_and_preserves_other_tables() {
        use crate::i18n::Language::*;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(FILE_NAME);
        let options = ConnectionOptions {
            data_dir: Some(dir.path().to_owned()),
            ..ConnectionOptions::default()
        };
        let original = "# personal\n[theme]\nbase='light'\n[statusline]\nfields=['agent']\n";
        fs::write(&path, original).unwrap();
        super::save_language(&options, None, English).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains(original), "{saved}");
        assert_eq!(
            super::save_language(&options, None, Chinese).unwrap_err().0,
            Some(English)
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
        super::save_language(&options, Some(English), Chinese).unwrap();
        assert_eq!(Preferences::read(&options, None).language, Some(Chinese));
    }

    #[test]
    fn notification_aliases_open_one_editor_and_save_local_preferences() {
        let data_dir = TempDir::new().unwrap();
        let file = data_dir.path().join(FILE_NAME);
        fs::write(&file, "# Keep this\n[statusline]\nfields = [\"agent\"]\n").unwrap();
        let options = ConnectionOptions {
            data_dir: Some(data_dir.path().to_owned()),
            remote: Some("https://service.example".into()),
            ..ConnectionOptions::default()
        };
        let Preferences {
            notifications: settings,
            problem: error,
            ..
        } = Preferences::read(&options, None);
        assert!(error.is_none());
        assert!(settings.active().question);
        let mut app = App::new(PathBuf::from("/workspace"), options.remote.clone());
        app.notification_settings = settings;
        let buffer = Buffer::empty(Rect::new(0, 0, 100, 30));
        let press = |app: &mut App, code| {
            app.event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), &buffer);
        };
        for command in ["/notifications", "/notify", "/sound"] {
            app.pane_mut().draft.set_text(command.into());
            press(&mut app, KeyCode::Enter);
            assert!(matches!(app.modal, Some(Modal::Notifications(_))));
            press(&mut app, KeyCode::Esc);
        }
        app.open_notifications();
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);
        let Preferences {
            notifications: saved,
            problem: error,
            ..
        } = Preferences::read(&options, None);
        assert!(error.is_none());
        assert!(!saved.active().question);
        assert!(
            saved.active().permission && saved.active().interrupted && saved.active().completed
        );
        let contents = fs::read_to_string(file).unwrap();
        assert!(contents.contains("# Keep this") && contents.contains("fields = [\"agent\"]"));
    }

    #[test]
    fn local_and_remote_launches_read_statusline_from_client_data_dir() {
        let data_dir = TempDir::new().unwrap();
        let file = data_dir.path().join(FILE_NAME);
        fs::write(&file, "[statusline]\nfields = [\"workspace\", \"agent\"]").unwrap();
        let expected = StatusLine::parse("workspace,agent").unwrap();
        let mut options = ConnectionOptions {
            data_dir: Some(data_dir.path().to_owned()),
            workspace: Some(PathBuf::from("/workspace")),
            ..ConnectionOptions::default()
        };
        assert_eq!(expected, resolve_statusline(&options, None).unwrap());
        options.remote = Some("https://service.example".into());
        assert_eq!(expected, resolve_statusline(&options, None).unwrap());
    }

    #[test]
    fn empty_file_fields_disable_status_line_and_environment_takes_precedence() {
        let data_dir = TempDir::new().unwrap();
        let file = data_dir.path().join(FILE_NAME);
        let options = ConnectionOptions {
            data_dir: Some(data_dir.path().to_owned()),
            ..ConnectionOptions::default()
        };
        assert_eq!(
            StatusLine::default(),
            resolve_statusline(&options, None).unwrap()
        );
        fs::write(&file, "[statusline]\nfields = []").unwrap();
        assert_eq!(
            StatusLine::parse("none").unwrap(),
            resolve_statusline(&options, None).unwrap()
        );
        assert_eq!(
            StatusLine::parse("agent,workspace,context").unwrap(),
            resolve_statusline(&options, Some("agent,workspace,context".into())).unwrap(),
        );
        assert_eq!(
            StatusLine::default(),
            resolve_statusline(&options, Some(" ".into())).unwrap()
        );
    }

    #[test]
    fn invalid_configuration_reports_the_selected_source_and_reason() {
        let data_dir = TempDir::new().unwrap();
        let file = data_dir.path().join(FILE_NAME);
        let options = ConnectionOptions {
            data_dir: Some(data_dir.path().to_owned()),
            ..ConnectionOptions::default()
        };
        fs::write(&file, "[statusline]\nfields = [\"stats\"]").unwrap();
        let problem = resolve_statusline(&options, None).unwrap_err();
        assert!(problem.contains("tui.toml") && problem.contains("unknown field \"stats\""));
        let problem = resolve_statusline(&options, Some("agent,agent".into())).unwrap_err();
        assert!(problem.contains(STATUSLINE_ENV) && problem.contains("repeats agent"));
        fs::write(&file, "[statusline]\nfields = \"agent\"").unwrap();
        let problem = resolve_statusline(&options, None).unwrap_err();
        assert!(problem.contains("tui.toml") && problem.contains("sequence"));
        let invalid = Preferences::read(&options, Some("none".into()));
        assert_eq!(
            StatusLine::parse("none").unwrap(),
            *invalid.statusline.active()
        );
        assert!(invalid.problem.unwrap().contains("sequence"));
    }

    #[test]
    fn statusline_editor_previews_cancels_saves_and_restores_the_file_layout() {
        let directory = TempDir::new().unwrap();
        let file = directory.path().join(FILE_NAME);
        let initial =
            "# personal layout\n[statusline]\nfields = [\"agent\", \"workspace\", \"context\"]\n";
        fs::write(&file, initial).unwrap();
        let options = ConnectionOptions {
            data_dir: Some(directory.path().to_owned()),
            ..ConnectionOptions::default()
        };
        let Preferences {
            statusline: settings,
            problem: warning,
            ..
        } = Preferences::read(&options, None);
        assert!(warning.is_none());
        let mut app = App::new(PathBuf::from("/workspace"), None);
        app.statusline_settings = settings;

        open_editor(&mut app);
        press(&mut app, KeyCode::Right, KeyModifiers::NONE);
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(
            Some(vec!["workspace", "context"]),
            app.displayed_statusline().configured_names()
        );
        assert_eq!(initial, fs::read_to_string(&file).unwrap());
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(
            Some(vec!["agent", "workspace", "context"]),
            app.displayed_statusline().configured_names()
        );

        open_editor(&mut app);
        press(&mut app, KeyCode::Right, KeyModifiers::NONE);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.modal.is_none());
        let reordered = StatusLine::parse("workspace,agent,context").unwrap();
        assert_eq!(&reordered, app.displayed_statusline());
        assert_eq!(reordered, resolve_statusline(&options, None).unwrap());
        let saved = fs::read_to_string(&file).unwrap();
        assert!(saved.starts_with("# personal layout"));

        open_editor(&mut app);
        press(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
        assert_eq!(&StatusLine::default(), app.displayed_statusline());
        assert_eq!(saved, fs::read_to_string(&file).unwrap());
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            StatusLine::default(),
            resolve_statusline(&options, None).unwrap()
        );
        let restored = fs::read_to_string(&file).unwrap();
        assert!(restored.starts_with("# personal layout") && !restored.contains("fields"));
    }

    #[test]
    fn saved_preferences_under_an_environment_override_apply_without_the_override() {
        let directory = TempDir::new().unwrap();
        let file = directory.path().join(FILE_NAME);
        fs::write(&file, "[statusline]\nfields = [\"workspace\"]\n").unwrap();
        let options = ConnectionOptions {
            data_dir: Some(directory.path().to_owned()),
            remote: Some("https://service.example".into()),
            ..ConnectionOptions::default()
        };
        let Preferences {
            statusline: settings,
            problem: warning,
            ..
        } = Preferences::read(&options, Some("agent".into()));
        assert!(warning.is_none());
        let mut app = App::new(PathBuf::from("/workspace"), options.remote.clone());
        app.statusline_settings = settings;

        open_editor(&mut app);
        assert_eq!(
            Some(vec!["workspace"]),
            app.displayed_statusline().configured_names()
        );
        press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            Some(vec!["agent"]),
            app.displayed_statusline().configured_names()
        );
        assert_eq!(
            Some(Vec::new()),
            resolve_statusline(&options, None)
                .unwrap()
                .configured_names()
        );
    }

    #[test]
    fn failed_save_keeps_the_editor_and_preserves_the_invalid_file() {
        let directory = TempDir::new().unwrap();
        let file = directory.path().join(FILE_NAME);
        let contents = "[statusline\nfields = [";
        fs::write(&file, contents).unwrap();
        let options = ConnectionOptions {
            data_dir: Some(directory.path().to_owned()),
            ..ConnectionOptions::default()
        };
        let Preferences {
            statusline: settings,
            problem: warning,
            ..
        } = Preferences::read(&options, None);
        assert!(warning.is_some());
        let mut app = App::new(PathBuf::from("/workspace"), None);
        app.statusline_settings = settings;
        open_editor(&mut app);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(app.modal, Some(Modal::StatusLineEditor(_))));
        assert_eq!(contents, fs::read_to_string(file).unwrap());
    }

    fn open_editor(app: &mut App) {
        press(app, KeyCode::Char('/'), KeyModifiers::NONE);
        app.event(
            Event::Paste("/statusline".into()),
            &Buffer::empty(Rect::ZERO),
        );
        press(app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(app.modal, Some(Modal::StatusLineEditor(_))));
    }

    fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.event(
            Event::Key(KeyEvent::new(code, modifiers)),
            &Buffer::empty(Rect::ZERO),
        );
    }
}
