//! What was open when geckon was last used, so it can be opened again.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

#[derive(Debug, Default, PartialEq)]
pub struct Session {
    pub folder: Option<PathBuf>,
    /// The files open in tabs, in order. Untitled tabs are not remembered.
    pub tabs: Vec<PathBuf>,
    /// The file that was on screen.
    pub active: Option<PathBuf>,
    /// How the panels beside the editor were arranged.
    pub panels: Option<Panels>,
    /// The folders opened lately, the latest first.
    pub recent: Vec<PathBuf>,
}

/// The widths of the two panels beside the editor, in points, and whether
/// each is shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panels {
    pub side_bar_width: f32,
    pub side_bar_visible: bool,
    pub ai_panel_width: f32,
    pub ai_panel_visible: bool,
}

/// Where the session is kept: in the user's application support folder.
pub fn default_file() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let folder = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/geckon")
    } else {
        match std::env::var_os("XDG_STATE_HOME") {
            Some(state) => PathBuf::from(state).join("geckon"),
            None => home.join(".local/state/geckon"),
        }
    };
    Some(folder.join("session.json"))
}

impl Session {
    /// The session saved in `file`, if there is one and it can be read.
    pub fn load(file: &Path) -> Option<Self> {
        let saved: Value = serde_json::from_str(&fs::read_to_string(file).ok()?).ok()?;
        let path = |value: &Value| value.as_str().map(PathBuf::from);
        Some(Self {
            folder: path(&saved["folder"]),
            tabs: saved["tabs"].as_array()?.iter().filter_map(path).collect(),
            active: path(&saved["active"]),
            recent: saved["recent"].as_array().into_iter().flatten().filter_map(path).collect(),
            panels: (|| {
                let panels = &saved["panels"];
                Some(Panels {
                    side_bar_width: panels["side_bar_width"].as_f64()? as f32,
                    side_bar_visible: panels["side_bar_visible"].as_bool()?,
                    ai_panel_width: panels["ai_panel_width"].as_f64()? as f32,
                    ai_panel_visible: panels["ai_panel_visible"].as_bool()?,
                })
            })(),
        })
    }

    pub fn save(&self, file: &Path) -> io::Result<()> {
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        let saved = json!({
            "folder": self.folder,
            "tabs": self.tabs,
            "active": self.active,
            "recent": self.recent,
            "panels": self.panels.map(|panels| json!({
                "side_bar_width": panels.side_bar_width,
                "side_bar_visible": panels.side_bar_visible,
                "ai_panel_width": panels.ai_panel_width,
                "ai_panel_visible": panels.ai_panel_visible,
            })),
        });
        fs::write(file, format!("{saved:#}\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testing::TempProject;

    #[test]
    fn a_session_survives_being_saved_and_loaded() {
        let folder = TempProject::new(&[]);
        let file = folder.path("state/session.json");
        assert_eq!(Session::load(&file), None);

        let session = Session {
            folder: Some("/work/app".into()),
            tabs: vec!["/work/app/src/main.rs".into(), "/work/notes.txt".into()],
            active: Some("/work/notes.txt".into()),
            recent: vec!["/work/app".into(), "/work/old".into()],
            panels: Some(Panels {
                side_bar_width: 300.,
                side_bar_visible: false,
                ai_panel_width: 512.5,
                ai_panel_visible: true,
            }),
        };
        session.save(&file).unwrap();
        assert_eq!(Session::load(&file), Some(session));

        Session::default().save(&file).unwrap();
        assert_eq!(Session::load(&file), Some(Session::default()));
        // A file that is not a session is ignored rather than trusted.
        fs::write(&file, "not json").unwrap();
        assert_eq!(Session::load(&file), None);
    }
}
