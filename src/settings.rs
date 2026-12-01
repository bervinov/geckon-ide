//! The user's settings: a small JSON file that is read at startup and again
//! whenever it is saved from inside the editor.

use std::fs;
use std::path::{Path, PathBuf};

use gpui::{App, Global};
use serde_json::{Value, json};

use crate::ai;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The font of the code, by family name.
    pub font_family: String,
    /// Its size in points.
    pub font_size: f32,
    /// Have the language server lay a file out whenever it is saved.
    pub format_on_save: bool,
    /// The model the AI panel and inline edits talk to.
    pub ai_model: String,
    /// Suggest how the line goes on while typing; Tab takes the suggestion.
    /// Off unless asked for, because every suggestion is a paid request.
    pub ai_completions: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_family: "Menlo".to_string(),
            font_size: 13.,
            format_on_save: false,
            ai_model: ai::MODEL.to_string(),
            ai_completions: false,
        }
    }
}

impl Global for Settings {}

/// Where the settings are kept, so that saving that file applies them.
pub struct SettingsFile(pub PathBuf);

impl Global for SettingsFile {}

/// The settings file in the user's application support folder.
pub fn default_file() -> Option<PathBuf> {
    crate::session::default_file().map(|session| session.with_file_name("settings.json"))
}

impl Settings {
    /// The settings in force, which are the defaults until some are applied.
    pub fn get(cx: &App) -> Settings {
        cx.try_global::<Settings>().cloned().unwrap_or_default()
    }

    /// The height of a line of code for the chosen font size.
    pub fn line_height(&self) -> f32 {
        (self.font_size * 1.54).round()
    }

    /// Reads settings from the text of a settings file. Keys that are left
    /// out keep their defaults and unknown keys are ignored; a key with the
    /// wrong kind of value is an error that names it.
    pub fn parse(text: &str) -> Result<Self, String> {
        let saved: Value = serde_json::from_str(text).map_err(|cause| format!("not valid JSON: {cause}"))?;
        if !saved.is_object() {
            return Err("the settings must be a JSON object".to_string());
        }
        let mut settings = Self::default();
        let text_of = |key: &str, target: &mut String| match &saved[key] {
            Value::Null => Ok(()),
            Value::String(value) if !value.trim().is_empty() => {
                *target = value.trim().to_string();
                Ok(())
            }
            _ => Err(format!("\"{key}\" must be a non-empty string")),
        };
        let flag_of = |key: &str, target: &mut bool| match &saved[key] {
            Value::Null => Ok(()),
            Value::Bool(value) => {
                *target = *value;
                Ok(())
            }
            _ => Err(format!("\"{key}\" must be true or false")),
        };
        text_of("font_family", &mut settings.font_family)?;
        text_of("ai_model", &mut settings.ai_model)?;
        flag_of("format_on_save", &mut settings.format_on_save)?;
        flag_of("ai_completions", &mut settings.ai_completions)?;
        match &saved["font_size"] {
            Value::Null => {}
            size => match size.as_f64() {
                Some(size) if (6. ..=72.).contains(&size) => settings.font_size = size as f32,
                _ => return Err("\"font_size\" must be a number from 6 to 72".to_string()),
            },
        }
        Ok(settings)
    }

    /// The settings as the text of a settings file, every key spelled out.
    pub fn to_json(&self) -> String {
        let saved = json!({
            "font_family": self.font_family,
            "font_size": self.font_size,
            "format_on_save": self.format_on_save,
            "ai_model": self.ai_model,
            "ai_completions": self.ai_completions,
        });
        format!("{saved:#}\n")
    }

    /// Reads the settings file. A file that is missing gives the defaults; one
    /// that cannot be understood gives the defaults and the reason.
    pub fn load(file: &Path) -> (Self, Option<String>) {
        match fs::read_to_string(file) {
            Err(_) => (Self::default(), None),
            Ok(text) => match Self::parse(&text) {
                Ok(settings) => (settings, None),
                Err(reason) => (Self::default(), Some(reason)),
            },
        }
    }

    /// Puts the settings in force for the whole app.
    pub fn apply(self, cx: &mut App) {
        ai::set_model(&self.ai_model);
        cx.set_global(self);
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_fill_in_what_is_left_out() {
        let defaults = Settings::default();
        assert_eq!(Settings::parse(&defaults.to_json()), Ok(defaults.clone()));
        assert_eq!(Settings::parse("{}"), Ok(defaults.clone()));

        let custom = Settings::parse(r#"{"font_size": 15, "format_on_save": true, "theme": "ignored"}"#).unwrap();
        assert_eq!((custom.font_size, custom.format_on_save), (15., true));
        assert_eq!(custom.font_family, defaults.font_family);
        assert_eq!(custom.line_height(), 23.);
        assert_eq!(defaults.line_height(), 20.);
    }

    #[test]
    fn a_wrong_value_is_named() {
        let error = |text: &str| Settings::parse(text).unwrap_err();
        assert!(error("{").starts_with("not valid JSON"));
        assert_eq!(error("[]"), "the settings must be a JSON object");
        assert_eq!(error(r#"{"font_size": "big"}"#), "\"font_size\" must be a number from 6 to 72");
        assert_eq!(error(r#"{"font_size": 500}"#), "\"font_size\" must be a number from 6 to 72");
        assert_eq!(error(r#"{"format_on_save": "yes"}"#), "\"format_on_save\" must be true or false");
        assert_eq!(error(r#"{"font_family": ""}"#), "\"font_family\" must be a non-empty string");
    }
}
