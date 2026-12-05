//! Every colour of the editor, in one place: what each is for, and what it
//! is in each theme.
//!
//! The rest of the code names a colour by its role and asks for it with
//! `rgb` when it draws, so a change of theme shows with the next frame and
//! nothing keeps a colour of its own.

use std::cell::Cell;
use std::sync::LazyLock;

use gpui::{Rgba, WindowAppearance};

mod specs;

/// A set of colours: one of [`Theme::all`], by its place among them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Theme(u8);

impl Theme {
    /// The dark theme geckon has always had, and the light one.
    pub const DARK: Theme = Theme(0);
    pub const LIGHT: Theme = Theme(1);

    /// Every theme, the two first.
    pub fn all() -> impl Iterator<Item = Theme> {
        (0..specs::SPECS.len() as u8).map(Theme)
    }

    /// The name the settings file knows it by.
    pub fn name(self) -> &'static str {
        specs::SPECS[self.0 as usize].name
    }

    /// The name it is shown by.
    pub fn title(self) -> &'static str {
        specs::SPECS[self.0 as usize].title
    }

    /// Whether its ground is dark.
    pub fn is_dark(self) -> bool {
        specs::SPECS[self.0 as usize].dark
    }

    pub fn named(name: &str) -> Option<Theme> {
        Theme::all().find(|theme| theme.name() == name)
    }
}

/// The theme the settings ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Fixed(Theme),
    /// The dark theme or the light one, as the system is set.
    Auto,
}

impl Default for Choice {
    fn default() -> Self {
        Choice::Fixed(Theme::DARK)
    }
}

impl Choice {
    /// Every name the settings file takes: each theme's, then "auto".
    pub const NAMES: &'static [&'static str] = specs::NAMES;

    pub fn named(name: &str) -> Option<Choice> {
        match name {
            "auto" => Some(Choice::Auto),
            name => Theme::named(name).map(Choice::Fixed),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Choice::Fixed(theme) => theme.name(),
            Choice::Auto => "auto",
        }
    }

    /// The theme this choice comes to while the system looks as `system` says.
    pub fn theme(self, system: WindowAppearance) -> Theme {
        match self {
            Choice::Fixed(theme) => theme,
            Choice::Auto => match system {
                WindowAppearance::Light | WindowAppearance::VibrantLight => Theme::LIGHT,
                WindowAppearance::Dark | WindowAppearance::VibrantDark => Theme::DARK,
            },
        }
    }
}

/// Every theme's colours, worked out once: by theme, then by role.
static PALETTES: LazyLock<Vec<[u32; Role::COUNT]>> = LazyLock::new(|| {
    Theme::all()
        .map(|theme| match theme {
            Theme::DARK | Theme::LIGHT => std::array::from_fn(|index| Role::ALL[index].written(theme == Theme::DARK)),
            theme => specs::palette(&specs::SPECS[theme.0 as usize]),
        })
        .collect()
});

thread_local! {
    // Everything is drawn on one thread, and a test has a thread of its own,
    // so one test's theme is never another's.
    static CURRENT: Cell<Theme> = const { Cell::new(Theme::DARK) };
}

/// Makes `theme` the one colours are taken from, from the next frame on.
pub fn set(theme: Theme) {
    CURRENT.with(|current| current.set(theme));
}

pub fn current() -> Theme {
    CURRENT.with(Cell::get)
}

/// The colour for `role` in the theme in force.
pub fn rgb(role: Role) -> Rgba {
    gpui::rgba(role.value(current()))
}

/// The same as `rgb`: a role knows how far its colour lets through what is
/// under it. Kept so that code which draws a see-through colour says so.
pub fn rgba(role: Role) -> Rgba {
    rgb(role)
}

/// Lists the roles: for each its name, then its colour in the dark theme and
/// in the light one geckon has always had, as red, green, blue and opacity.
/// The other themes work theirs out (see `specs`).
macro_rules! roles {
    ($($(#[$doc:meta])* $name:ident = $dark:literal, $light:literal;)*) => {
        /// What a colour is for.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Role {
            $($(#[$doc])* $name,)*
        }

        impl Role {
            /// Every role, in order.
            pub const ALL: &'static [Role] = &[$(Role::$name,)*];
            pub const COUNT: usize = Role::ALL.len();

            /// The colour in the first two themes, as written here.
            const fn written(self, dark: bool) -> u32 {
                match self {
                    $(Role::$name => if dark { $dark } else { $light },)*
                }
            }

            /// The colour in `theme`, as 0xRRGGBBAA.
            pub fn value(self, theme: Theme) -> u32 {
                PALETTES[theme.0 as usize][self as usize]
            }
        }
    };
}

roles! {
    // Surfaces, from the one the text is on outwards.
    /// Behind the text of a file.
    Background = 0x1e1f22ff, 0xfafafaff;
    /// Behind the side panels and the bars that open over the text.
    Panel = 0x1a1b1eff, 0xf1f1f3ff;
    /// The strips along the edges: tabs, status, and behind the terminal.
    Bar = 0x17181aff, 0xe9e9ecff;
    /// What opens over everything else: menus, pickers, cards.
    Popup = 0x232428ff, 0xffffffff;
    PopupBorder = 0x3a3d44ff, 0xc9cad0ff;
    /// The lines between parts of the window.
    Border = 0x2c2e33ff, 0xdadbdfff;
    /// A field to type in.
    Input = 0x26282dff, 0xffffffff;
    /// A row with the pointer on it.
    Hover = 0x26282dff, 0xe3e4e8ff;
    /// The row that is chosen, in a list or a tree.
    Selected = 0x2c313aff, 0xd6dae3ff;
    /// The line of a file the cursor is in.
    CurrentLine = 0x26282dff, 0xf0f0f2ff;
    /// The user's own messages in the chat.
    UserBubble = 0x2c313aff, 0xe2e6eeff;
    /// Code in the chat.
    CodeBlock = 0x131416ff, 0xfafafaff;
    /// A panel with files held over it, about to be dropped.
    DropTarget = 0x2a3140ff, 0xdce6f7ff;
    IndentGuide = 0x2f3238ff, 0xe3e4e8ff;
    /// The line under the lines kept at the top of a file.
    PinnedEdge = 0x34373dff, 0xd0d1d6ff;

    // Text.
    Text = 0xd7dae0ff, 0x2a2c33ff;
    /// Text that is not the point of what it is in: names in a tree.
    SoftText = 0xabb2bfff, 0x464852ff;
    /// Text one can do without: hints, counts, paths.
    Dim = 0x7f848eff, 0x646772ff;
    StatusText = 0x9da5b4ff, 0x484a54ff;
    LineNumber = 0x5c6370ff, 0x94969dff;
    ActiveLineNumber = 0xabb2bfff, 0x2a2c33ff;
    Placeholder = 0x5c6370ff, 0x94969dff;

    // What stands out.
    /// Links, focus, the thing being acted on.
    Accent = 0x61afefff, 0x275bb4ff;
    Cursor = 0x61afefff, 0x3a66f0ff;
    Error = 0xe06c75ff, 0xbc3838ff;
    Warning = 0xe5c07bff, 0x8a5f00ff;
    /// A file that is new, and one that is changed.
    Added = 0x98c379ff, 0x2d6a30ff;
    Modified = 0xe5c07bff, 0x7e5700ff;
    /// The part of a found line that was looked for.
    Match = 0xe5c07bff, 0x976100ff;

    // Marks beside the text for lines changed since the last commit.
    LineAdded = 0x3fb950ff, 0x2ca04cff;
    LineModified = 0x61afefff, 0x275bb4ff;
    LineRemoved = 0xe06c75ff, 0xd9363eff;

    // Debugging: the plate behind the number of a line with a breakpoint,
    // and the number on it.
    Breakpoint = 0xc94f5aff, 0xd9363eff;
    /// One that stops the program only on its terms.
    ConditionalBreakpoint = 0xb9772eff, 0xc46a12ff;
    BreakpointNumber = 0xffffffff, 0xffffffff;

    // Tints laid over text, which shows through them.
    /// The line the program being debugged has stopped at.
    StoppedLine = 0xe5c07b33, 0xf0b40048;
    Selection = 0x3d6fb480, 0x3a78e040;
    /// The other places the selected text or the name at the cursor occurs.
    Occurrence = 0xabb2bf24, 0x2a2c331c;
    SearchMatch = 0xe5c07b38, 0xf0b40050;
    ActiveSearchMatch = 0xe5c07b60, 0xf0a000a0;
    MatchingBracket = 0x61afef50, 0x3a78e040;
    /// What the assistant wrote, until it is kept or undone.
    AiEdit = 0x3fb95030, 0x2da44e30;
    /// The two sides of a conflict a merge left: the branch the folder is
    /// on, and the one merged in.
    ConflictOurs = 0x61afef26, 0x3a78e026;
    ConflictTheirs = 0x3fb95026, 0x2da44e2c;
    /// Lines put in and taken out, where a change is shown.
    DiffAdded = 0x3fb95026, 0x2da44e2c;
    DiffRemoved = 0xe06c7526, 0xd9363e26;
    /// Where a dragged tab would land.
    DropTint = 0x61afef22, 0x3a78e022;
    ResizeHandle = 0x61afef66, 0x3a78e066;
    ScrollbarThumb = 0xffffff2e, 0x0000002e;
    ScrollbarThumbDragged = 0xffffff5c, 0x0000005c;

    // The colours of code.
    TokenConstant = 0xd19a66ff, 0x986801ff;
    TokenComment = 0x7f848eff, 0x7c7d85ff;
    TokenFunction = 0x61afefff, 0x3a6cdaff;
    TokenKeyword = 0xc678ddff, 0xa626a4ff;
    TokenOperator = 0x56b6c2ff, 0x0b7b9dff;
    TokenProperty = 0xe06c75ff, 0xca4336ff;
    TokenPunctuation = 0xabb2bfff, 0x383a42ff;
    TokenString = 0x98c379ff, 0x3e803dff;
    TokenType = 0xe5c07bff, 0x976900ff;

    // The terminal.
    TerminalBackground = 0x17181aff, 0xf4f4f6ff;
    TerminalForeground = 0xd7dae0ff, 0x2a2c33ff;
    TerminalSelection = 0x2f4f7cff, 0xbcd3f7ff;
    TerminalCursor = 0x61afefb0, 0x3a66f0b0;
    TerminalCursorUnfocused = 0x61afef50, 0x3a66f050;
    // The sixteen colours programs ask for by name: the eight ordinary
    // ones, then their bright versions. On a light ground "white" is a grey
    // that can be read there, and "bright white" the darkest of them.
    Ansi0 = 0x3f4451ff, 0x383a42ff;
    Ansi1 = 0xe06c75ff, 0xc44134ff;
    Ansi2 = 0x98c379ff, 0x3c7c3bff;
    Ansi3 = 0xe5c07bff, 0x936600ff;
    Ansi4 = 0x61afefff, 0x3969d5ff;
    Ansi5 = 0xc678ddff, 0xa626a4ff;
    Ansi6 = 0x56b6c2ff, 0x0b7898ff;
    Ansi7 = 0xd7dae0ff, 0x555863ff;
    Ansi8 = 0x5c6370ff, 0x868891ff;
    Ansi9 = 0xe06c75ff, 0xb93737ff;
    Ansi10 = 0x98c379ff, 0x317334ff;
    Ansi11 = 0xe5c07bff, 0x885e00ff;
    Ansi12 = 0x61afefff, 0x2a63c3ff;
    Ansi13 = 0xc678ddff, 0x8e1f9aff;
    Ansi14 = 0x56b6c2ff, 0x086f8eff;
    Ansi15 = 0xffffffff, 0x1b1c20ff;
}

impl Role {
    /// The sixteen named colours of the terminal, in their order.
    pub const ANSI: [Role; 16] = [
        Role::Ansi0,
        Role::Ansi1,
        Role::Ansi2,
        Role::Ansi3,
        Role::Ansi4,
        Role::Ansi5,
        Role::Ansi6,
        Role::Ansi7,
        Role::Ansi8,
        Role::Ansi9,
        Role::Ansi10,
        Role::Ansi11,
        Role::Ansi12,
        Role::Ansi13,
        Role::Ansi14,
        Role::Ansi15,
    ];

    /// The red, green and blue of the colour in the theme in force.
    pub fn channels(self) -> (u8, u8, u8) {
        let value = self.value(current());
        ((value >> 24) as u8, (value >> 16) as u8, (value >> 8) as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How bright a colour looks, from 0 for black to 1 for white, as the
    /// accessibility guidelines for the web work it out.
    fn luminance(value: u32) -> f32 {
        let channel = |shift: u32| {
            let level = ((value >> shift) & 0xff) as f32 / 255.;
            if level <= 0.03928 { level / 12.92 } else { ((level + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * channel(24) + 0.7152 * channel(16) + 0.0722 * channel(8)
    }

    /// How far apart two colours are in brightness: 1 for the same, 21 for
    /// black on white.
    fn contrast(one: u32, other: u32) -> f32 {
        let (one, other) = (luminance(one), luminance(other));
        (one.max(other) + 0.05) / (one.min(other) + 0.05)
    }

    /// `tint` laid over `ground`, as it comes out on screen.
    fn over(tint: u32, ground: u32) -> u32 {
        let opacity = (tint & 0xff) as f32 / 255.;
        let mix = |shift: u32| {
            let (top, under) = (((tint >> shift) & 0xff) as f32, ((ground >> shift) & 0xff) as f32);
            ((top * opacity + under * (1. - opacity)).round() as u32) << shift
        };
        mix(24) | mix(16) | mix(8) | 0xff
    }

    #[test]
    fn text_can_be_read_on_what_it_is_drawn_on_in_every_theme() {
        use Role::*;
        // What is read at length must stand out more than what is glanced at.
        let read = [
            (Text, Background),
            (Text, Panel),
            (Text, Popup),
            (Text, Input),
            (Text, UserBubble),
            (Text, CodeBlock),
            (Text, Selected),
            (SoftText, Panel),
            (SoftText, Hover),
            (SoftText, Selected),
            (StatusText, Bar),
            (ActiveLineNumber, Background),
            (TerminalForeground, TerminalBackground),
            (TokenPunctuation, Background),
        ];
        let glanced = [
            (Dim, Panel),
            (Dim, Bar),
            (Dim, Popup),
            (Dim, Background),
            (Accent, Panel),
            (Accent, Background),
            (Accent, Popup),
            (Error, Panel),
            (Error, Bar),
            (Error, Background),
            (Warning, Background),
            (Warning, Bar),
            (Added, Panel),
            (Modified, Panel),
            (Match, Panel),
            (TokenConstant, Background),
            (TokenFunction, Background),
            (TokenKeyword, Background),
            (TokenOperator, Background),
            (TokenProperty, Background),
            (TokenString, Background),
            (TokenType, Background),
            (TokenKeyword, CodeBlock),
            (TokenString, CodeBlock),
        ];
        // Seen, not read: a number beside a line, a comment one skips.
        let seen = [
            (LineNumber, Background),
            (Placeholder, Input),
            (TokenComment, Background),
            (Cursor, Background),
            (LineAdded, Background),
            (LineModified, Background),
            (LineRemoved, Background),
        ];
        let ansi = Role::ANSI.iter().map(|color| (*color, TerminalBackground));
        for theme in Theme::all() {
            let check = |pairs: &[(Role, Role)], least: f32| {
                for (text, ground) in pairs {
                    let found = contrast(text.value(theme), ground.value(theme));
                    assert!(found >= least, "{}: {text:?} on {ground:?} is {found:.2}, under {least}", theme.name());
                }
            };
            check(&read, 6.);
            check(&glanced, 4.1);
            check(&seen, 2.4);
            // The terminal's black is the ground itself in the dark theme,
            // as it is in every terminal, so it is left out there.
            let ansi: Vec<(Role, Role)> = ansi.clone().filter(|(color, _)| *color != Ansi0 || !theme.is_dark()).collect();
            check(&ansi, 2.9);
        }
    }

    #[test]
    fn text_shows_through_the_tints_laid_over_it() {
        use Role::*;
        let tints = [Selection, Occurrence, SearchMatch, ActiveSearchMatch, MatchingBracket, AiEdit, ConflictOurs, ConflictTheirs, DiffAdded, DiffRemoved, StoppedLine];
        for theme in Theme::all() {
            for tint in tints {
                let ground = over(tint.value(theme), Background.value(theme));
                let found = contrast(Text.value(theme), ground);
                // The match a search stands on is the strongest tint, and
                // still leaves the text under it easy to read.
                let least = if tint == ActiveSearchMatch { 4.5 } else { 6. };
                assert!(found >= least, "{}: text under {tint:?} is {found:.2}", theme.name());
                // And the tint itself can be told from the bare ground.
                let apart = contrast(ground, Background.value(theme));
                assert!(apart >= 1.04, "{}: {tint:?} is {apart:.3} from the ground", theme.name());
            }
            // The parts of the window can be told from each other.
            // The match a search stands on is told from the others.
            let (on, others) = (over(ActiveSearchMatch.value(theme), Background.value(theme)), over(SearchMatch.value(theme), Background.value(theme)));
            assert!(contrast(on, others) >= 1.25, "{}: the current match is {:.3} from the others", theme.name(), contrast(on, others));
            for (one, other) in [(Background, CurrentLine), (Panel, Hover), (Panel, Selected), (Popup, Selected), (Bar, Background)] {
                let apart = contrast(one.value(theme), other.value(theme));
                assert!(apart >= 1.04, "{}: {one:?} and {other:?} are {apart:.3} apart", theme.name());
            }
        }
    }

    #[test]
    fn the_theme_in_force_is_the_one_set() {
        assert_eq!(current(), Theme::DARK);
        assert_eq!(rgb(Role::Background), gpui::rgb(0x1e1f22));
        set(Theme::LIGHT);
        assert_eq!(rgb(Role::Background), gpui::rgb(0xfafafa));
        assert_eq!(rgba(Role::ScrollbarThumb), gpui::rgba(0x0000002e));
        assert_eq!(Role::Ansi1.channels(), (0xc4, 0x41, 0x34));
        set(Theme::DARK);
        assert_eq!(Role::Ansi1.channels(), (0xe0, 0x6c, 0x75));

        let light = Choice::Fixed(Theme::LIGHT);
        assert_eq!(Choice::named("light"), Some(light));
        assert_eq!(Choice::named("neon"), None);
        assert_eq!(Choice::Auto.name(), "auto");
        assert_eq!(Choice::Auto.theme(WindowAppearance::Light), Theme::LIGHT);
        assert_eq!(Choice::Auto.theme(WindowAppearance::VibrantDark), Theme::DARK);
        assert_eq!(light.theme(WindowAppearance::Dark), Theme::LIGHT);
        let gecko = Theme::named("gecko").unwrap();
        assert_eq!((gecko.title(), gecko.is_dark(), Choice::named("gecko").unwrap().name()), ("Gecko", true, "gecko"));
        set(gecko);
        assert_ne!(rgb(Role::Background), gpui::rgb(0x1e1f22));
        set(Theme::DARK);
        // Every role has a colour that is not see-through by accident.
        assert!(Theme::all().all(|theme| Role::ALL.iter().all(|role| role.value(theme) & 0xff != 0)));
    }

    #[test]
    fn there_are_thirty_two_themes_each_named_once_and_of_its_own() {
        let themes: Vec<Theme> = Theme::all().collect();
        assert_eq!(themes.len(), 32);
        assert_eq!(themes.iter().filter(|theme| theme.is_dark()).count(), 19);
        // The settings take every theme by its name, and "auto".
        let names: Vec<&str> = themes.iter().map(|theme| theme.name()).chain(["auto"]).collect();
        assert_eq!(names, Choice::NAMES);
        let titles: std::collections::HashSet<&str> = themes.iter().map(|theme| theme.title()).collect();
        assert_eq!(titles.len(), 32);
        // No two look the same: their grounds and accents differ.
        let looks: std::collections::HashSet<(u32, u32)> = themes.iter().map(|theme| (Role::Background.value(*theme), Role::Accent.value(*theme))).collect();
        assert_eq!(looks.len(), 32);
        // A dark theme's ground is dark and a light one's light.
        for theme in themes {
            let ground = luminance(Role::Background.value(theme));
            assert_eq!(ground < 0.2, theme.is_dark(), "{}: ground {ground:.2}", theme.name());
        }
    }

    /// Prints every theme's colours as JSON, for a page that shows them
    /// side by side: `cargo test -- --ignored print_the_themes --nocapture`.
    #[test]
    #[ignore]
    fn print_the_themes() {
        let themes: Vec<serde_json::Value> = Theme::all()
            .map(|theme| {
                let colours: serde_json::Map<String, serde_json::Value> =
                    Role::ALL.iter().map(|role| (format!("{role:?}"), format!("#{:08x}", role.value(theme)).into())).collect();
                serde_json::json!({"name": theme.name(), "title": theme.title(), "dark": theme.is_dark(), "colours": colours})
            })
            .collect();
        println!("THEMES {}", serde_json::Value::Array(themes));
    }

    #[test]
    fn no_colour_is_written_down_anywhere_else() {
        // A colour given as a number outside this file would stay as it is
        // in every theme.
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<std::path::PathBuf> = Vec::new();
        for folder in [source.clone(), source.join("editor")] {
            let listed = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path());
            files.extend(listed.filter(|path| path.extension().is_some_and(|extension| extension == "rs")));
        }
        assert!(files.len() > 20, "{} files found", files.len());
        let looks_like_a_colour = |word: &str| {
            let digits = word.strip_prefix("0x").unwrap_or("");
            matches!(digits.len(), 6 | 8) && digits.chars().all(|digit| digit.is_ascii_hexdigit())
        };
        for file in files.iter().filter(|file| !file.ends_with("theme.rs")) {
            let text = std::fs::read_to_string(file).unwrap();
            for (number, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                let found = code.split(|ch: char| !ch.is_ascii_alphanumeric()).find(|word| looks_like_a_colour(word));
                // Tests may compare against the numbers themselves.
                let compares = code.contains("gpui::rgb(") || code.contains("gpui::rgba(");
                assert!(found.is_none() || compares, "{}:{}: {} belongs in theme.rs", file.display(), number + 1, found.unwrap());
            }
        }
    }
}
