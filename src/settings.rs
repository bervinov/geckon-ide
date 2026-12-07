//! The user's settings: a small JSON file that is read at startup and again
//! whenever it is saved from inside the editor.

use std::fs;
use std::path::{Path, PathBuf};

use gpui::{App, Global};
use serde_json::{Value, json};

use crate::ai;
use crate::theme;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The font of the code, by family name.
    pub font_family: String,
    /// Its size in points.
    pub font_size: f32,
    /// Have the language server lay a file out whenever it is saved.
    pub format_on_save: bool,
    /// Take the blanks off the ends of lines and end the file with one line
    /// break whenever it is saved.
    pub tidy_on_save: bool,
    /// Save a file on its own a moment after it stops being typed in. The
    /// text is written as it is: tidying and formatting wait for a save
    /// that is asked for.
    pub auto_save: bool,
    /// Say in the status bar who last changed the line of the cursor, and
    /// in which commit.
    pub blame: bool,
    /// Keep the lines that head what is at the top of a file in view
    /// there: the function and the block one is reading the middle of.
    pub sticky_scroll: bool,
    /// The colours: dark, light, or whichever the system is set to.
    pub theme: theme::Choice,
    /// Carry a line too long for the view on in the rows under it, in
    /// place of scrolling sideways to read it.
    pub soft_wrap: bool,
    /// Show what a language server adds to be read with the code: the
    /// types of names, the names of parameters.
    pub inlay_hints: bool,
    /// The model the AI panel and inline edits talk to: one of Claude's,
    /// OpenAI's or DeepSeek's, by its name.
    pub ai_model: String,
    /// Whose the model is: "auto" goes by its name, and "anthropic",
    /// "openai" or "deepseek" says it for a name that does not.
    pub ai_provider: String,
    /// Where that provider's requests go, if not to its own address. Empty
    /// unless `ai_provider` names the provider whose address it is.
    pub ai_base_url: String,
    /// Suggest how the line goes on while typing; Tab takes the suggestion.
    /// Off unless asked for, because every suggestion is a paid request.
    pub ai_completions: bool,
    /// How many tokens a conversation with the assistant may come to
    /// before its earlier part is summarised to make room.
    pub ai_summarise_at_tokens: u64,
    /// How often, in minutes, git asks the other side what is new while
    /// a repository is open; nought for never.
    pub git_fetch_minutes: u64,
}

/// Where a conversation is summarised unless the settings say otherwise:
/// well inside what any of the models can hold.
pub const SUMMARISE_AT_TOKENS: u64 = 150_000;

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_family: "Menlo".to_string(),
            font_size: 13.,
            format_on_save: false,
            tidy_on_save: true,
            auto_save: false,
            blame: true,
            sticky_scroll: true,
            theme: theme::Choice::Fixed(theme::Theme::DARK),
            soft_wrap: false,
            inlay_hints: true,
            ai_model: ai::MODEL.to_string(),
            ai_provider: "auto".to_string(),
            ai_base_url: String::new(),
            ai_completions: false,
            ai_summarise_at_tokens: SUMMARISE_AT_TOKENS,
            git_fetch_minutes: 5,
        }
    }
}

impl Global for Settings {}

/// Where the settings are kept, so that saving that file applies them.
pub struct SettingsFile(pub PathBuf);

impl Global for SettingsFile {}

impl SettingsFile {
    /// The file of MCP servers, which is kept beside the settings.
    pub fn mcp_servers(&self) -> PathBuf {
        self.0.with_file_name("mcp.json")
    }

    /// The file of the user's own keys, which is kept there too.
    pub fn keys(&self) -> PathBuf {
        self.0.with_file_name("keys.json")
    }

    /// The file of the user's own snippets, beside them.
    pub fn snippets(&self) -> PathBuf {
        self.0.with_file_name("snippets.json")
    }
}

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
        // These two may be left empty, which is to leave them out.
        let any_text_of = |key: &str, target: &mut String| match &saved[key] {
            Value::Null => Ok(()),
            Value::String(value) => {
                *target = value.trim().to_string();
                Ok(())
            }
            _ => Err(format!("\"{key}\" must be a string")),
        };
        any_text_of("ai_provider", &mut settings.ai_provider)?;
        any_text_of("ai_base_url", &mut settings.ai_base_url)?;
        settings.ai_provider = match ai::provider::chosen(&settings.ai_provider, &settings.ai_base_url)?.0 {
            Some(provider) => provider.key().to_string(),
            None => "auto".to_string(),
        };
        flag_of("format_on_save", &mut settings.format_on_save)?;
        flag_of("tidy_on_save", &mut settings.tidy_on_save)?;
        flag_of("auto_save", &mut settings.auto_save)?;
        flag_of("blame", &mut settings.blame)?;
        flag_of("sticky_scroll", &mut settings.sticky_scroll)?;
        flag_of("soft_wrap", &mut settings.soft_wrap)?;
        flag_of("inlay_hints", &mut settings.inlay_hints)?;
        flag_of("ai_completions", &mut settings.ai_completions)?;
        match &saved["theme"] {
            Value::Null => {}
            name => match name.as_str().and_then(theme::Choice::named) {
                Some(choice) => settings.theme = choice,
                None => return Err(format!("\"theme\" must be one of {}", theme::Choice::NAMES.join(", "))),
            },
        }
        match &saved["ai_summarise_at_tokens"] {
            Value::Null => {}
            count => match count.as_u64() {
                Some(count) if (10_000..=2_000_000).contains(&count) => settings.ai_summarise_at_tokens = count,
                _ => return Err("\"ai_summarise_at_tokens\" must be a whole number from 10000 to 2000000".to_string()),
            },
        }
        match &saved["git_fetch_minutes"] {
            Value::Null => {}
            minutes => match minutes.as_u64() {
                Some(minutes) if minutes <= 1440 => settings.git_fetch_minutes = minutes,
                _ => return Err("\"git_fetch_minutes\" must be a whole number from 0 (never) to 1440".to_string()),
            },
        }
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
            "tidy_on_save": self.tidy_on_save,
            "auto_save": self.auto_save,
            "blame": self.blame,
            "sticky_scroll": self.sticky_scroll,
            "theme": self.theme.name(),
            "soft_wrap": self.soft_wrap,
            "inlay_hints": self.inlay_hints,
            "ai_model": self.ai_model,
            "ai_provider": self.ai_provider,
            "ai_base_url": self.ai_base_url,
            "ai_completions": self.ai_completions,
            "ai_summarise_at_tokens": self.ai_summarise_at_tokens,
            "git_fetch_minutes": self.git_fetch_minutes,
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

    /// Changes one setting in the settings file and leaves the rest of the
    /// file, unknown keys included, as it is. A file that does not exist yet
    /// is written out whole.
    pub fn save_value(&self, file: &Path, key: &str, value: Value) -> std::io::Result<()> {
        let mut saved = fs::read_to_string(file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| serde_json::from_str(&self.to_json()).expect("to_json writes JSON"));
        saved[key] = value;
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(file, format!("{saved:#}\n"))
    }

    /// Puts the settings in force for the whole app.
    pub fn apply(self, cx: &mut App) {
        ai::set_model(&self.ai_model);
        // What `parse` took, this takes.
        ai::provider::choose(&self.ai_provider, &self.ai_base_url).ok();
        theme::set(self.theme.theme(cx.window_appearance()));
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

        let custom = Settings::parse(r#"{"font_size": 15, "format_on_save": true, "keymap": "ignored"}"#).unwrap();
        assert_eq!((custom.font_size, custom.format_on_save), (15., true));
        assert!(custom.tidy_on_save);
        assert!(!Settings::parse(r#"{"tidy_on_save": false}"#).unwrap().tidy_on_save);
        assert!(custom.blame);
        assert!(!Settings::parse(r#"{"blame": false}"#).unwrap().blame);
        assert!(custom.sticky_scroll);
        assert!(!Settings::parse(r#"{"sticky_scroll": false}"#).unwrap().sticky_scroll);
        assert!(Settings::parse(r#"{"soft_wrap": true}"#).unwrap().soft_wrap);
        assert!(!Settings::default().soft_wrap);
        assert!(!Settings::parse(r#"{"inlay_hints": false}"#).unwrap().inlay_hints);
        assert!(Settings::default().inlay_hints);
        assert_eq!(custom.theme, theme::Choice::Fixed(theme::Theme::DARK));
        assert_eq!(Settings::parse(r#"{"theme": "light"}"#).unwrap().theme, theme::Choice::Fixed(theme::Theme::LIGHT));
        assert_eq!(Settings::parse(r#"{"theme": "gecko"}"#).unwrap().theme.name(), "gecko");
        assert_eq!(Settings::parse(r#"{"theme": "auto"}"#).unwrap().theme, theme::Choice::Auto);
        assert_eq!(custom.font_family, defaults.font_family);
        assert_eq!(custom.line_height(), 23.);
        assert_eq!(defaults.line_height(), 20.);
    }

    #[test]
    fn one_setting_is_saved_without_touching_the_others() {
        let folder = crate::project::testing::TempProject::new(&[]);
        let file = folder.path("settings.json");
        let settings = Settings::default();
        // With no file yet, everything is written out.
        settings.save_value(&file, "font_size", json!(15)).unwrap();
        assert_eq!(Settings::load(&file).0.font_size, 15.);
        assert_eq!(Settings::load(&file).0.font_family, settings.font_family);
        // A key the editor does not know stays where the user put it.
        fs::write(&file, r#"{"font_size": 12, "keymap": "mine"}"#).unwrap();
        settings.save_value(&file, "font_size", json!(18)).unwrap();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved, json!({"font_size": 18, "keymap": "mine"}));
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
        assert!(error(r#"{"theme": "neon"}"#).starts_with("\"theme\" must be one of dark, light, graphite, gecko,"));
        assert!(error(r#"{"theme": 1}"#).ends_with("contrast-light, auto"));
    }

    #[test]
    fn the_provider_and_its_address_are_read_together() {
        let settings = Settings::parse(r#"{"ai_model": "deepseek-v4-pro"}"#).unwrap();
        assert_eq!((settings.ai_provider.as_str(), settings.ai_base_url.as_str()), ("auto", ""));
        let settings = Settings::parse(r#"{"ai_model": "my-model", "ai_provider": " OpenAI ", "ai_base_url": "http://127.0.0.1:8080"}"#).unwrap();
        assert_eq!((settings.ai_provider.as_str(), settings.ai_base_url.as_str()), ("openai", "http://127.0.0.1:8080"));
        // Left empty is left out.
        let settings = Settings::parse(r#"{"ai_provider": "", "ai_base_url": ""}"#).unwrap();
        assert_eq!(settings.ai_provider, "auto");
        assert!(Settings::parse(r#"{"ai_provider": "mistral"}"#).unwrap_err().contains("ai_provider"));
        assert!(Settings::parse(r#"{"ai_base_url": "https://example.com"}"#).unwrap_err().contains("ai_provider"));
        assert!(Settings::parse(r#"{"ai_provider": 3}"#).unwrap_err().contains("must be a string"));
        // What is written out is read back the same.
        let written = Settings::parse(&settings.to_json()).unwrap();
        assert_eq!((written.ai_provider.as_str(), written.ai_base_url.as_str()), ("auto", ""));
    }
}
