//! The themes: each a few colours chosen by eye, from which every other
//! colour of the window is worked out. A colour worked out or chosen that
//! would be hard to read on what it is drawn on is moved towards the text
//! until it is not, so every theme reads as well as the first two.
//!
//! Colours here are 0xRRGGBB; opacity is added where they are used.

use super::Role;

/// What a theme is made from.
pub struct Spec {
    /// The name in the settings file.
    pub name: &'static str,
    /// The name shown.
    pub title: &'static str,
    pub dark: bool,
    ground: u32,
    text: u32,
    accent: u32,
    /// The colours of code: keywords, functions, strings, types, constants,
    /// operators, properties, comments.
    code: [u32; 8],
    /// What stands for an error, for something added, and for a warning.
    red: u32,
    green: u32,
    yellow: u32,
}

const fn spec(name: &'static str, title: &'static str, dark: bool, [ground, text, accent]: [u32; 3], code: [u32; 8], [red, green, yellow]: [u32; 3]) -> Spec {
    Spec { name, title, dark, ground, text, accent, code, red, green, yellow }
}

const DARK: bool = true;
const LIGHT: bool = false;

/// Every theme. The first two have their colours written out role by role
/// in `theme.rs`; what is given for them here is only their names.
pub const SPECS: [Spec; 32] = [
    //                                              ground    text      accent      keyword   function  string    type      constant  operator  property  comment      red       green     yellow
    spec("dark", "geckon Dark", DARK, [0x1e1f22, 0xd7dae0, 0x61afef], [0xc678dd, 0x61afef, 0x98c379, 0xe5c07b, 0xd19a66, 0x56b6c2, 0xe06c75, 0x7f848e], [0xe06c75, 0x98c379, 0xe5c07b]),
    spec("light", "geckon Light", LIGHT, [0xfafafa, 0x2a2c33, 0x275bb4], [0xa626a4, 0x3a6cda, 0x3e803d, 0x976900, 0x986801, 0x0b7b9d, 0xca4336, 0x7c7d85], [0xbc3838, 0x2d6a30, 0x8a5f00]),
    // Dark.
    spec("graphite", "Graphite", DARK, [0x161718, 0xe4e4e2, 0xe2a64b], [0xb4a7d6, 0x8fb8d8, 0xa5c48a, 0xd9b77a, 0xd9a27a, 0x9fc4c0, 0xd99a8f, 0x62656a], [0xe5736a, 0x9cbf7d, 0xe2c07a]),
    spec("gecko", "Gecko", DARK, [0x131917, 0xdde6e1, 0x5fd39a], [0x7cc6b4, 0xa8e07c, 0xe3c27a, 0x8fb8e8, 0xf0a77a, 0x9ad0c8, 0xe89a8a, 0x5a6b64], [0xf07a6c, 0x5fd39a, 0xe8c66a]),
    spec("midnight", "Midnight", DARK, [0x0f1420, 0xd6deeb, 0x7fb2ff], [0xb39cf0, 0x7fb2ff, 0xa8d98a, 0xf2c879, 0xf4997a, 0x7fd6e8, 0xee8a96, 0x5d6a86], [0xef7a85, 0xa8d98a, 0xf2c879]),
    spec("ember", "Ember", DARK, [0x1c1614, 0xebdcd2, 0xff8a4c], [0xe58f6f, 0xf2c46d, 0xb8c97a, 0xe8a87c, 0xf59e6b, 0xd9b48f, 0xe57b6f, 0x7a685e], [0xef6b5b, 0xa9c47a, 0xf2c46d]),
    spec("deep-sea", "Deep Sea", DARK, [0x0e1a1f, 0xd3e4e8, 0x4fd1d9], [0x6fb8e8, 0x7fe0c8, 0xc9d987, 0xf0c674, 0xf2a07a, 0x8fd3e0, 0xe88a8a, 0x557078], [0xef7b7b, 0x8fd99a, 0xf0c674]),
    spec("plum", "Plum", DARK, [0x1b1622, 0xe6dcef, 0xc38bff], [0xe08bd0, 0x9fb4ff, 0xb6e3a0, 0xf2c97d, 0xf5a67a, 0x9bd8e6, 0xf08aa0, 0x6e6280], [0xf07a8e, 0xb6e3a0, 0xf2c97d]),
    spec("moss", "Moss", DARK, [0x1a1c16, 0xe2e4d6, 0xb5d46a], [0xc9a86a, 0xd4e08a, 0x9fcf8a, 0xe6c48a, 0xe09a6a, 0xa8c8b0, 0xd98f7f, 0x6b705c], [0xe07a6a, 0x9fcf8a, 0xe6c48a]),
    spec("carbon", "Carbon", DARK, [0x101010, 0xf0f0f0, 0x4da3ff], [0xff7ab6, 0x7cc4ff, 0x9be38a, 0xffd166, 0xffa36c, 0x66e0e0, 0xff8080, 0x6e6e6e], [0xff6b6b, 0x8be07a, 0xffd166]),
    spec("dusk", "Dusk", DARK, [0x1d1f2b, 0xdcdff0, 0x8fa0ff], [0xb899f5, 0x8ac0f5, 0xa9dc9a, 0xefcf86, 0xf0a283, 0x88d4dc, 0xea8f9e, 0x676b85], [0xf07f8f, 0xa9dc9a, 0xefcf86]),
    spec("copper", "Copper", DARK, [0x1a1817, 0xe6e0da, 0xe8743b], [0xe0855a, 0xe8c27a, 0xa8c890, 0xd9b38c, 0xf0a070, 0xb8c4c0, 0xd88a7a, 0x716a64], [0xe8655a, 0xa8c890, 0xe8c27a]),
    spec("aurora", "Aurora", DARK, [0x141721, 0xdfe3ee, 0x6ee7b7], [0xf093c6, 0x6ee7b7, 0xb8e986, 0xfbd38d, 0xfca5a5, 0x7dd3fc, 0xf9a8d4, 0x5f677d], [0xf87171, 0x6ee7b7, 0xfbd38d]),
    spec("sakura", "Sakura", DARK, [0x1f1a1d, 0xeee0e6, 0xff8fb8], [0xff8fb8, 0xa8c8ff, 0xc8e6a0, 0xf5d08a, 0xf5a68a, 0xa0dcd8, 0xf0a0b8, 0x75656d], [0xf77a7a, 0xc8e6a0, 0xf5d08a]),
    spec("arctic", "Arctic", DARK, [0x172029, 0xdbe7f0, 0x88d0f0], [0x9ab8e8, 0x88d0f0, 0xa8d8a8, 0xe8d098, 0xe8a888, 0x98d8e0, 0xe09898, 0x5c6e7e], [0xe88a8a, 0xa8d8a8, 0xe8d098]),
    spec("ink", "Ink", DARK, [0x0b0f17, 0xcdd6e4, 0x5b9cff], [0x9d8cff, 0x5bb8ff, 0x7fd4a0, 0xe8c070, 0xff9e7a, 0x70d6e6, 0xf58c9a, 0x4f5a6e], [0xf57a85, 0x7fd4a0, 0xe8c070]),
    spec("coffee", "Coffee", DARK, [0x211b17, 0xe9dfd3, 0xd9a066], [0xd98f6a, 0xe0c080, 0xa8c08a, 0xd9b48a, 0xe8a070, 0xb0c0b0, 0xd89080, 0x7a6c60], [0xe57a6a, 0xa8c08a, 0xe0c080]),
    spec("forest", "Forest", DARK, [0x101a14, 0xd8e8dc, 0x7ed6a0], [0x7ec8a8, 0xd8e08a, 0xa8d888, 0xe8c890, 0xe8a880, 0x9ad0c0, 0xe09a8a, 0x587060], [0xe8806e, 0xa8d888, 0xe8c890]),
    spec("violet", "Violet Night", DARK, [0x17132a, 0xe2dcf5, 0xa78bfa], [0xf472b6, 0xa5b4fc, 0x86efac, 0xfcd34d, 0xfdba74, 0x67e8f9, 0xfda4af, 0x625a85], [0xfb7185, 0x86efac, 0xfcd34d]),
    spec("contrast-dark", "High Contrast Dark", DARK, [0x000000, 0xffffff, 0x3ea6ff], [0xff7ad9, 0x66ccff, 0x7dff8a, 0xffe066, 0xffaa66, 0x66ffee, 0xff8888, 0xa8a8a8], [0xff6666, 0x7dff8a, 0xffe066]),
    // Light.
    spec("paper", "Paper", LIGHT, [0xfbfaf6, 0x2a2925, 0x2f7a62], [0x7a3f96, 0x1f5aa6, 0x3d7a2e, 0x935e00, 0xa24d14, 0x0b7383, 0xb3402f, 0x8f8b80], [0xb3402f, 0x3d7a2e, 0x8a6200]),
    spec("sand", "Sand", LIGHT, [0xf5efe2, 0x3a3226, 0xa0522d], [0x8f3f71, 0x2e5f8a, 0x5a7a1e, 0x8a5a00, 0xb0471a, 0x2f7a7a, 0xa03a2a, 0x958a76], [0xa83a2a, 0x4f7418, 0x855800]),
    spec("snow", "Snow", LIGHT, [0xf7f9fc, 0x1f2733, 0x2563eb], [0x7c3aed, 0x1d4ed8, 0x15803d, 0xa16207, 0xc2410c, 0x0e7490, 0xb91c1c, 0x7a8698], [0xb91c1c, 0x15803d, 0x92560a]),
    spec("mint", "Mint", LIGHT, [0xf3f8f4, 0x1f2d25, 0x1e8a5a], [0x7a3e9d, 0x1e6a9a, 0x2e7d32, 0x8a6100, 0xb04a1a, 0x0a7a7a, 0xb83a3a, 0x7d8f84], [0xb83a3a, 0x2e7d32, 0x855c00]),
    spec("rose", "Rose", LIGHT, [0xfbf5f6, 0x33262a, 0xc03a6b], [0xa0307a, 0x2f5fa0, 0x4a7a2a, 0x8a5a00, 0xb8481a, 0x1a7a80, 0xb83040, 0x9a8a8e], [0xb83040, 0x4a7a2a, 0x855800]),
    spec("lavender", "Lavender", LIGHT, [0xf6f4fb, 0x2a2438, 0x6d4ad8], [0x8a2fbf, 0x2b5fc0, 0x2e7a3a, 0x8a6000, 0xb44a1c, 0x0a7385, 0xb8323a, 0x8a84a0], [0xb8323a, 0x2e7a3a, 0x855a00]),
    spec("sky", "Sky", LIGHT, [0xf2f7fb, 0x1c2a38, 0x0f7bc0], [0x8a3fb0, 0x0f6ab0, 0x2e7a32, 0x8a5e00, 0xb4501a, 0x0a7a8a, 0xb03535, 0x7c8a98], [0xb03535, 0x2e7a32, 0x855a00]),
    spec("cream", "Cream", LIGHT, [0xfdf8e8, 0x3a3320, 0xb06a00], [0x9a3a7a, 0x2a5a9a, 0x4a7a10, 0x8a5400, 0xb04010, 0x1a7070, 0xa83020, 0x948a68], [0xa83020, 0x4a7a10, 0x7f5000]),
    spec("stone", "Stone", LIGHT, [0xf2f2f0, 0x262624, 0x3858c8], [0x8a3a9a, 0x2a5aa8, 0x3a7a30, 0x8a5a00, 0xa84a18, 0x107080, 0xa83a30, 0x868680], [0xa83a30, 0x3a7a30, 0x825500]),
    spec("sage", "Sage", LIGHT, [0xf4f6f0, 0x262b22, 0x5a7a2e], [0x7a3e8a, 0x2a5a90, 0x4a7a20, 0x8a5800, 0xa84a1a, 0x1a6e6e, 0xa8382e, 0x868e7c], [0xa8382e, 0x4a7a20, 0x825400]),
    spec("dawn", "Dawn", LIGHT, [0xfdf6f0, 0x37282a, 0xc0502a], [0xa83a6a, 0x3a5aa0, 0x4a7a2a, 0x8a5a10, 0xb44a18, 0x2a7a80, 0xb83a3a, 0x9a8680], [0xb83a3a, 0x4a7a2a, 0x85560a]),
    spec("contrast-light", "High Contrast Light", LIGHT, [0xffffff, 0x000000, 0x0050c8], [0x8a00a8, 0x0040b0, 0x006a00, 0x7a4a00, 0xa03000, 0x005a6a, 0xa00000, 0x5a5a5a], [0xa00000, 0x006a00, 0x7a4a00]),
];

/// The names the settings file takes, each theme's and then "auto".
pub const NAMES: &[&str] = &[
    "dark", "light", "graphite", "gecko", "midnight", "ember", "deep-sea", "plum", "moss", "carbon", "dusk", "copper", "aurora", "sakura", "arctic", "ink", "coffee", "forest", "violet",
    "contrast-dark", "paper", "sand", "snow", "mint", "rose", "lavender", "sky", "cream", "stone", "sage", "dawn", "contrast-light", "auto",
];

const BLACK: u32 = 0x000000;
const WHITE: u32 = 0xffffff;

/// `one` taken `share` of the way to `other`.
fn mix(one: u32, other: u32, share: f32) -> u32 {
    let channel = |shift: u32| {
        let (from, to) = (((one >> shift) & 0xff) as f32, ((other >> shift) & 0xff) as f32);
        ((from + (to - from) * share).round().clamp(0., 255.) as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// How bright a colour looks, from 0 for black to 1 for white.
fn luminance(color: u32) -> f32 {
    let channel = |shift: u32| {
        let level = ((color >> shift) & 0xff) as f32 / 255.;
        if level <= 0.03928 { level / 12.92 } else { ((level + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

fn contrast(one: u32, other: u32) -> f32 {
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

/// `color`, moved as little as it takes towards `toward` to stand out by
/// `least` from every one of `grounds`.
fn readable(color: u32, grounds: &[u32], least: f32, toward: u32) -> u32 {
    let worst = |color: u32| grounds.iter().map(|ground| contrast(color, *ground)).fold(f32::MAX, f32::min);
    (0..=40).map(|step| mix(color, toward, step as f32 / 40.)).find(|candidate| worst(*candidate) >= least).unwrap_or(toward)
}

/// `color` with opacity `alpha`, as 0xRRGGBBAA.
fn with(color: u32, alpha: u32) -> u32 {
    color << 8 | alpha
}

/// `color` laid over `ground` with opacity `alpha`, as it comes out.
fn over(color: u32, alpha: u32, ground: u32) -> u32 {
    mix(ground, color, alpha as f32 / 255.)
}

/// A tint of `color` with opacity `alpha`, or less if `text` would be hard
/// to read on it over `ground`.
fn see_through(color: u32, alpha: u32, ground: u32, text: u32, least: f32) -> u32 {
    let alpha = (0x10..=alpha).rev().step_by(4).find(|alpha| contrast(text, over(color, *alpha, ground)) >= least).unwrap_or(0x10);
    with(color, alpha)
}

/// A surface beside `ground` that can be told from it: towards black by
/// `share`, or, on a ground too dark for that to show, towards `text`.
fn beside(ground: u32, text: u32, share: f32) -> u32 {
    let darker = mix(ground, BLACK, share);
    match contrast(darker, ground) >= 1.05 {
        true => darker,
        false => mix(ground, text, share * 0.45),
    }
}

/// Every colour of a theme, by role.
pub fn palette(spec: &Spec) -> [u32; Role::COUNT] {
    let dark = spec.dark;
    let (ground, text, accent) = (spec.ground, spec.text, spec.accent);
    let [keyword, function, string, kind, constant, operator, property, comment] = spec.code;
    // Where a colour goes to stand out more: towards the text's end.
    let edge = if dark { WHITE } else { BLACK };
    let pick = |on_dark: f32, on_light: f32| if dark { on_dark } else { on_light };

    let panel = beside(ground, text, pick(0.18, 0.035));
    let bar = beside(ground, text, pick(0.27, 0.065));
    let popup = if dark { mix(ground, text, 0.045) } else { mix(ground, WHITE, 0.85) };
    let input = if dark { mix(ground, text, 0.055) } else { mix(ground, WHITE, 0.85) };
    let hover = mix(panel, text, pick(0.075, 0.07));
    let selected = mix(mix(panel, text, pick(0.07, 0.08)), accent, pick(0.12, 0.14));
    let code_block = if dark { beside(ground, text, 0.35) } else { mix(ground, WHITE, 0.6) };
    let terminal = if dark { bar } else { mix(ground, BLACK, 0.02) };
    let surfaces = [ground, panel, bar, popup, code_block];

    let text = readable(text, &[ground, panel, bar, popup, input, selected, code_block], 7., edge);
    let soft = readable(mix(text, ground, 0.18), &[panel, hover, selected], 6.2, edge);
    let dim = readable(mix(text, ground, 0.42), &surfaces, 4.3, edge);
    let glanced = |color: u32| readable(color, &surfaces, 4.3, edge);
    let seen = |color: u32| readable(color, &[ground, input], 2.6, edge);
    let line_number = seen(mix(text, ground, 0.6));
    let accent = glanced(accent);
    let (red, green, yellow) = (glanced(spec.red), glanced(spec.green), glanced(spec.yellow));
    let in_code = |color: u32| readable(color, &[ground, code_block], 4.3, edge);
    let ansi = |color: u32| readable(color, &[terminal], 3.1, edge);
    let bright = |color: u32| ansi(mix(color, edge, 0.15));
    // A light theme's yellow is dark, to be read as text; laid over the
    // ground as a highlight it would come out brown, so a clearer one is used.
    let highlight = if dark { spec.yellow } else { mix(spec.yellow, 0xffc000, 0.65) };
    let tint = |color: u32, on_dark: u32, on_light: u32| see_through(color, if dark { on_dark } else { on_light }, ground, text, 6.3);

    let colour = |role: Role| -> u32 {
        use Role::*;
        match role {
            Background => with(ground, 0xff),
            Panel => with(panel, 0xff),
            Bar => with(bar, 0xff),
            Popup => with(popup, 0xff),
            PopupBorder => with(mix(ground, text, pick(0.17, 0.2)), 0xff),
            Border => with(mix(ground, text, pick(0.085, 0.13)), 0xff),
            Input => with(input, 0xff),
            Hover => with(hover, 0xff),
            Selected | UserBubble => with(selected, 0xff),
            CurrentLine => with(mix(ground, text, pick(0.045, 0.04)), 0xff),
            CodeBlock => with(code_block, 0xff),
            DropTarget => with(mix(panel, accent, 0.2), 0xff),
            IndentGuide => with(mix(ground, text, pick(0.09, 0.1)), 0xff),
            PinnedEdge => with(mix(ground, text, 0.15), 0xff),

            Text => with(text, 0xff),
            SoftText | ActiveLineNumber => with(soft, 0xff),
            Dim => with(dim, 0xff),
            StatusText => with(readable(mix(text, ground, 0.28), &[bar], 6.2, edge), 0xff),
            LineNumber | Placeholder => with(line_number, 0xff),

            Accent | Cursor => with(accent, 0xff),
            Error => with(red, 0xff),
            Warning | Modified | Match => with(yellow, 0xff),
            Added => with(green, 0xff),
            LineAdded => with(seen(spec.green), 0xff),
            LineModified => with(seen(function), 0xff),
            LineRemoved => with(seen(spec.red), 0xff),
            Breakpoint => with(if dark { mix(spec.red, BLACK, 0.15) } else { spec.red }, 0xff),
            ConditionalBreakpoint => with(mix(mix(spec.yellow, spec.red, 0.35), BLACK, pick(0.15, 0.1)), 0xff),
            BreakpointNumber => with(WHITE, 0xff),

            StoppedLine => tint(highlight, 0x33, 0x48),
            Selection => tint(accent, 0x55, 0x40),
            Occurrence => tint(text, 0x24, 0x1c),
            SearchMatch => tint(highlight, 0x38, 0x50),
            ActiveSearchMatch => see_through(highlight, if dark { 0x60 } else { 0xa0 }, ground, text, 4.7),
            MatchingBracket => tint(accent, 0x50, 0x40),
            AiEdit => tint(spec.green, 0x30, 0x30),
            ConflictOurs => tint(function, 0x26, 0x26),
            ConflictTheirs | DiffAdded => tint(spec.green, 0x26, 0x2c),
            DiffRemoved => tint(spec.red, 0x26, 0x26),
            DropTint => tint(accent, 0x22, 0x22),
            ResizeHandle => tint(accent, 0x66, 0x66),
            ScrollbarThumb => tint(edge, 0x2e, 0x2e),
            ScrollbarThumbDragged => tint(edge, 0x5c, 0x5c),

            TokenKeyword => with(in_code(keyword), 0xff),
            TokenFunction => with(in_code(function), 0xff),
            TokenString => with(in_code(string), 0xff),
            TokenType => with(in_code(kind), 0xff),
            TokenConstant => with(in_code(constant), 0xff),
            TokenOperator => with(in_code(operator), 0xff),
            TokenProperty => with(in_code(property), 0xff),
            TokenComment => with(seen(comment), 0xff),
            TokenPunctuation => with(readable(mix(text, ground, 0.2), &[ground], 6.2, edge), 0xff),

            TerminalBackground => with(terminal, 0xff),
            TerminalForeground => with(readable(text, &[terminal], 7., edge), 0xff),
            TerminalSelection => with(mix(terminal, accent, pick(0.35, 0.25)), 0xff),
            TerminalCursor => with(accent, 0xb0),
            TerminalCursorUnfocused => with(accent, 0x50),

            // Black is a grey the ground can be told from in a dark theme,
            // and nearly the text in a light one; white the other way round.
            Ansi0 => with(if dark { mix(ground, text, 0.2) } else { ansi(mix(text, ground, 0.1)) }, 0xff),
            Ansi1 => with(ansi(spec.red), 0xff),
            Ansi2 => with(ansi(spec.green), 0xff),
            Ansi3 => with(ansi(spec.yellow), 0xff),
            Ansi4 => with(ansi(function), 0xff),
            Ansi5 => with(ansi(keyword), 0xff),
            Ansi6 => with(ansi(operator), 0xff),
            Ansi7 => with(ansi(mix(text, ground, pick(0.05, 0.3))), 0xff),
            Ansi8 => with(ansi(mix(text, ground, 0.5)), 0xff),
            Ansi9 => with(bright(spec.red), 0xff),
            Ansi10 => with(bright(spec.green), 0xff),
            Ansi11 => with(bright(spec.yellow), 0xff),
            Ansi12 => with(bright(function), 0xff),
            Ansi13 => with(bright(keyword), 0xff),
            Ansi14 => with(bright(operator), 0xff),
            Ansi15 => with(if dark { WHITE } else { mix(text, BLACK, 0.4) }, 0xff),
        }
    };
    std::array::from_fn(|index| colour(Role::ALL[index]))
}
