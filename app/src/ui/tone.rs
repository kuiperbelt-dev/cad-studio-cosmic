//! Text and glyph colors by ROLE, resolved from the active theme.
//!
//! Upstream colors its text and SF Symbols with macOS's semantic label
//! hierarchy (`.primary`, `.secondary`, `.tertiary`, …): the label color at
//! falling opacities. The port resolves each role against the theme's
//! `background.on` color, so a light, dark, custom or high-contrast COSMIC
//! palette carries through, and the status roles against the theme's
//! accent / success / warning / destructive tokens.
//!
//! The opacity of a label role depends on what it sits on, as on macOS:
//! inside a material or the window titlebar, vibrancy draws labels lighter
//! than on a plain window or text background. [`Backdrop`] names those
//! three surfaces; [`Tone::alpha`] is the one table, measured off the
//! upstream light-mode gallery (shots/upstream/project-model.png in sRGB,
//! darkest label pixel against its own background):
//!
//! | backdrop | primary | secondary | tertiary | measured on |
//! |---|---|---|---|---|
//! | plain | 0.85 | 0.50 | 0.25 | the "Front" segment, the size label, chat text, the field placeholder, the schematic footer |
//! | material | 0.70 | 0.44 | 0.25 | the Parts card's names, count, chevron, link and eye glyphs |
//! | titlebar | 0.70 | 0.56 | 0.27 | the activity capsule's name / status / chevron, the toolbar glyphs, "v3", the idle Stop glyph |
//!
//! A high-contrast COSMIC theme reads a second row, the analogue of macOS's
//! Increase Contrast: every label role, hairline and fill is stronger
//! (primary 1.0, secondary 0.75, tertiary 0.55, quaternary and separator
//! 0.30), whatever the backdrop.

use cosmic::iced::Color;
use cosmic::iced::widget::text::Style;

/// What a label is drawn over: the surface decides its vibrancy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    /// A window or text background (the viewer bar, the chat pane, the
    /// schematic footer, plain windows and sheets).
    Plain,
    /// A floating material card or capsule (`.regularMaterial`: the Parts
    /// and Parameters overlays, the section/measure/motion capsules, the
    /// version and issue popovers).
    Material,
    /// The window's titlebar and toolbar.
    Titlebar,
}

/// The theme's contrast setting: which row of the alpha table applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contrast {
    Standard,
    /// A high-contrast COSMIC palette.
    High,
}

impl Contrast {
    pub fn of(theme: &cosmic::Theme) -> Self {
        if theme.cosmic().is_high_contrast {
            Self::High
        } else {
            Self::Standard
        }
    }
}

/// A text or glyph role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// `.primary` / `labelColor`.
    Primary,
    /// `.secondary` / `secondaryLabelColor`.
    Secondary,
    /// `.tertiary` / `tertiaryLabelColor`; also every disabled control's
    /// label and glyph.
    Tertiary,
    /// `.quaternary` / `quaternaryLabelColor` (fills).
    Quaternary,
    /// `separatorColor`: hairlines and dividers.
    Separator,
    /// The theme accent (`controlAccentColor`).
    Accent,
    /// A glyph or label on an accent fill.
    OnAccent,
    /// A label on a strong neutral fill (the selected segment on a
    /// material): `alternateSelectedControlTextColor`, white in both
    /// appearances.
    OnFill,
    /// `.green` status.
    Success,
    /// `.yellow` / `.orange` status.
    Warning,
    /// `.red` status.
    Danger,
}

impl Tone {
    /// The role's opacity over its solid color on `backdrop` under
    /// `theme` (1 for the solid roles).
    pub fn alpha(self, theme: &cosmic::Theme, backdrop: Backdrop) -> f32 {
        self.alpha_in(Contrast::of(theme), backdrop)
    }

    /// The alpha table: one row per contrast setting.
    pub const fn alpha_in(self, contrast: Contrast, backdrop: Backdrop) -> f32 {
        match (contrast, self, backdrop) {
            (_, Self::Accent | Self::OnAccent | Self::OnFill, _)
            | (_, Self::Success | Self::Warning | Self::Danger, _) => 1.0,
            (Contrast::High, Self::Primary, _) => 1.0,
            (Contrast::High, Self::Secondary, _) => 0.75,
            (Contrast::High, Self::Tertiary, _) => 0.55,
            (Contrast::High, Self::Quaternary | Self::Separator, _) => 0.30,
            (Contrast::Standard, Self::Primary, Backdrop::Plain) => 0.85,
            (Contrast::Standard, Self::Primary, Backdrop::Material | Backdrop::Titlebar) => 0.70,
            (Contrast::Standard, Self::Secondary, Backdrop::Plain) => 0.50,
            (Contrast::Standard, Self::Secondary, Backdrop::Material) => 0.44,
            (Contrast::Standard, Self::Secondary, Backdrop::Titlebar) => 0.56,
            (Contrast::Standard, Self::Tertiary, Backdrop::Plain | Backdrop::Material) => 0.25,
            (Contrast::Standard, Self::Tertiary, Backdrop::Titlebar) => 0.27,
            (Contrast::Standard, Self::Quaternary | Self::Separator, _) => 0.10,
        }
    }

    /// The role's opaque color: the theme token it resolves to, before
    /// [`Tone::alpha`].
    pub fn solid(self, theme: &cosmic::Theme) -> Color {
        let cosmic = theme.cosmic();
        let opaque = |color: Color| Color { a: 1.0, ..color };
        match self {
            Self::Primary
            | Self::Secondary
            | Self::Tertiary
            | Self::Quaternary
            | Self::Separator => opaque(cosmic.background(false).on.into()),
            Self::Accent => opaque(cosmic.accent_color().into()),
            Self::OnAccent => opaque(cosmic.accent.on.into()),
            Self::OnFill => Color::WHITE,
            Self::Success => opaque(cosmic.success.base.into()),
            Self::Warning => opaque(cosmic.warning.base.into()),
            Self::Danger => opaque(cosmic.destructive.base.into()),
        }
    }

    /// The role's color on `backdrop`, alpha applied.
    pub fn color(self, theme: &cosmic::Theme, backdrop: Backdrop) -> Color {
        Color {
            a: self.alpha(theme, backdrop),
            ..self.solid(theme)
        }
    }

    /// The text class drawing this role on `backdrop`. Every label under
    /// a `Button::Transparent` needs an explicit class: cosmic's
    /// transparent button hands its content a fully transparent inherited
    /// text color.
    pub fn text(self, backdrop: Backdrop) -> cosmic::theme::Text {
        cosmic::theme::Text::Custom(TEXT_STYLES[self as usize][backdrop as usize])
    }
}

/// The on-background color at `alpha`: the translucent washes fills and
/// strokes are drawn in.
pub fn wash(theme: &cosmic::Theme, alpha: f32) -> Color {
    Color {
        a: alpha,
        ..Tone::Primary.solid(theme)
    }
}

/// `a` moved toward `b` by `t`, keeping `a`'s alpha.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a,
    }
}

/// The hover wash of a borderless control.
pub const HOVER: f32 = 0.06;
/// The pressed wash of a borderless control.
pub const PRESS: f32 = 0.12;
/// The wash of a toolbar control whose menu or card is open (upstream's
/// open version menu: 214 on a 238 toolbar, 75 on a dark 55).
pub const HELD: f32 = 0.10;

/// The selected-text highlight: the accent at a third, so the selected
/// glyphs stay readable through it.
pub fn selection(theme: &cosmic::Theme) -> Color {
    Color {
        a: 0.35,
        ..Tone::Accent.solid(theme)
    }
}

/// The text style for a role: its color plus the selection highlight the
/// selectable rows (chat) draw.
pub fn text_style(theme: &cosmic::Theme, tone: Tone, backdrop: Backdrop) -> Style {
    Style {
        color: Some(tone.color(theme, backdrop)),
        selected_fill: selection(theme),
        selected_text_color: None,
    }
}

const TONES: [Tone; 11] = [
    Tone::Primary,
    Tone::Secondary,
    Tone::Tertiary,
    Tone::Quaternary,
    Tone::Separator,
    Tone::Accent,
    Tone::OnAccent,
    Tone::OnFill,
    Tone::Success,
    Tone::Warning,
    Tone::Danger,
];
const BACKDROPS: [Backdrop; 3] = [Backdrop::Plain, Backdrop::Material, Backdrop::Titlebar];

/// cosmic's `Text::Custom` takes a plain `fn`, so every (role, backdrop)
/// pair gets its own monomorphized style function.
fn style_for<const T: usize, const B: usize>(theme: &cosmic::Theme) -> Style {
    text_style(theme, TONES[T], BACKDROPS[B])
}

macro_rules! row {
    ($t:literal) => {
        [
            style_for::<$t, 0> as fn(&cosmic::Theme) -> Style,
            style_for::<$t, 1>,
            style_for::<$t, 2>,
        ]
    };
}

const TEXT_STYLES: [[fn(&cosmic::Theme) -> Style; 3]; 11] = [
    row!(0),
    row!(1),
    row!(2),
    row!(3),
    row!(4),
    row!(5),
    row!(6),
    row!(7),
    row!(8),
    row!(9),
    row!(10),
];

#[cfg(test)]
mod tests {}
