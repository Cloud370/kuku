use super::{App, Modal};
use crate::{
    i18n::{Language, Locale, ui},
    jobs::Job,
    keys::Shortcut,
    theme,
};
use crossterm::event::{Event, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
    widgets::Paragraph,
};

#[derive(Default)]
pub(super) struct State {
    system: Locale,
    active: Language,
    saved: Option<Language>,
    saving: bool,
    connect_after_save: bool,
    conflict: bool,
}

#[derive(Debug)]
pub(crate) struct LanguagePicker {
    pub(crate) first: bool,
    selected: Language,
    system: Locale,
    rows: Rect,
}

impl LanguagePicker {
    pub(crate) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let local = ui();
        let system = if self.system == Locale::Zh {
            "简体中文"
        } else {
            "English"
        };
        let title = if self.first {
            "kuku    语言 / Language"
        } else {
            "/language    语言 / Language"
        };
        let mut lines = vec![Line::styled(title, theme::emphasis(theme::ACCENT))];
        if area.height >= 7 {
            lines.push(Line::styled(
                local.choose_language(),
                theme::emphasis(theme::SURFACE_TEXT),
            ));
        }
        if area.height >= 9 {
            lines.push(Line::default());
        }
        self.rows = Rect::new(
            area.x,
            area.y.saturating_add(lines.len() as u16),
            area.width,
            3,
        )
        .intersection(area);
        for language in Language::ALL {
            let name = match language {
                Language::System => local.system_language(system),
                Language::English => "English".into(),
                Language::Chinese => "简体中文".into(),
            };
            lines.push(if language == self.selected {
                Line::styled(format!("› {name}"), theme::focused_row())
            } else {
                Line::raw(format!("  {name}"))
            });
        }
        if area.height >= 9 {
            lines.push(Line::default());
        }
        if area.height >= 7 {
            lines.push(Line::raw(local.language_preview()));
        }
        let help = if self.first {
            local.language_start()
        } else {
            local.language_confirm()
        };
        lines.push(Line::styled(help, theme::emphasis(theme::MUTED)));
        frame.render_widget(Paragraph::new(lines), area);
    }
}

impl App {
    #[cfg(feature = "ui-lab")]
    pub(crate) fn preview_language(&mut self, locale: Locale) {
        let language = if locale == Locale::Zh {
            Language::Chinese
        } else {
            Language::English
        };
        self.language = State {
            active: language,
            saved: Some(language),
            system: locale,
            ..State::default()
        };
        if let Some(Modal::Language(picker)) = &mut self.modal {
            picker.selected = language;
            picker.system = locale;
        }
    }

    pub(crate) fn preferences(&mut self, prefs: crate::config::Preferences) {
        self.statusline_settings = prefs.statusline;
        self.notification_settings = prefs.notifications;
        self.palette = prefs.palette;
        self.thinking = Some(super::thinking::Remembered::new(prefs.thinking));
        self.language = State {
            active: prefs.language.unwrap_or_default(),
            saved: prefs.language,
            system: Locale::system(),
            ..State::default()
        };
        if let Some(error) = prefs.problem {
            self.problem(crate::text::single_line(&error));
        }
        if self.language.saved.is_none() {
            self.effects
                .retain(|effect| !matches!(effect, Job::Connect));
            self.open_language(true);
        }
    }

    pub(crate) fn locale(&self) -> Locale {
        match &self.modal {
            Some(Modal::Language(picker)) => picker.selected,
            _ => self.language.active,
        }
        .resolved(self.language.system)
    }

    pub(crate) fn open_language(&mut self, first: bool) {
        self.modal = Some(Modal::Language(LanguagePicker {
            first,
            selected: if self.language.conflict {
                self.language.saved.unwrap_or_default()
            } else {
                self.language.active
            },
            system: self.language.system,
            rows: Rect::ZERO,
        }));
    }

    // Serialize preference writes. A second confirmation while saving only
    // changes the intended language. It cannot race the first file update.
    fn persist_language(&mut self) {
        let state = &mut self.language;
        if !state.saving && state.saved != Some(state.active) {
            state.saving = true;
            self.effects
                .push(Job::SaveLanguage(state.saved, state.active));
        }
    }

    pub(super) fn language_saved(
        &mut self,
        language: Language,
        result: crate::config::LanguageSave,
    ) {
        self.language.saving = false;
        match result {
            Ok(()) => {
                self.language.saved = Some(language);
                if self.language.active == language {
                    self.confirmation(ui().language_saved());
                } else {
                    self.persist_language();
                }
            }
            Err((observed, detail)) => {
                self.language.conflict = observed != self.language.saved;
                self.language.saved = observed;
                self.problem(ui().language_unsaved(crate::text::single_line(&detail)));
            }
        }
        if std::mem::take(&mut self.language.connect_after_save) {
            self.effects.push(Job::Connect);
        }
    }

    pub(crate) fn language_event(&mut self, event: Event) {
        let Some(Modal::Language(picker)) = &mut self.modal else {
            return;
        };
        let items = Language::ALL;
        match event {
            Event::Key(key) if Shortcut::accepts_event(key) => {
                if Shortcut::ESCAPE.matches(key) || Shortcut::CLEAR.matches(key) {
                    if picker.first {
                        self.quit = true;
                    }
                    self.modal = None;
                } else if Shortcut::ENTER.matches(key) {
                    let choice = picker.selected;
                    let first = picker.first;
                    self.modal = None;
                    self.language.active = choice;
                    self.language.conflict = false;
                    self.language.connect_after_save |= first;
                    self.persist_language();
                } else if let Some(by) = Shortcut::list_offset(key) {
                    let index = items
                        .iter()
                        .position(|item| item == &picker.selected)
                        .unwrap_or(0);
                    picker.selected =
                        items[(index as isize + by).rem_euclid(items.len() as isize) as usize];
                }
            }
            Event::Mouse(mouse)
                if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
                    && picker.rows.contains(Position::new(mouse.column, mouse.row)) =>
            {
                picker.selected = items[usize::from(mouse.row - picker.rows.y)];
            }
            _ => {}
        }
    }
}
