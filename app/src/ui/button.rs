//! Borderless buttons: an icon or a label with no chrome of its own
//! (SwiftUI's `.borderless` / `.plain` / `.link` styles), and the toolbar
//! look with a hover wash. A button is enabled exactly when it has a
//! message: `on_press: None` both disables it and draws its content at
//! the disabled tone, so the two can never disagree.

use cosmic::Element;
use cosmic::iced::Background;
use cosmic::widget::{button, tooltip};

use super::icon::{self, Symbol};
use super::surface::Corner;
use super::tone::{Backdrop, HELD, HOVER, PRESS, Tone, wash};
use crate::typography;

/// Between a sheet's or dialog's action buttons.
pub fn action_gap() -> u16 {
    super::space().space_xxs
}

/// The tone a button's content draws in: `tone` while it has a message,
/// tertiary while disabled.
pub fn content_tone<M>(tone: Tone, on_press: &Option<M>) -> Tone {
    if on_press.is_some() {
        tone
    } else {
        Tone::Tertiary
    }
}

/// A button class that draws nothing in any state: the content carries
/// every pixel.
pub fn plain() -> cosmic::theme::Button {
    fn style(_theme: &cosmic::Theme) -> button::Style {
        button::Style::new()
    }
    cosmic::theme::Button::Custom {
        active: Box::new(|_, theme| style(theme)),
        disabled: Box::new(style),
        hovered: Box::new(|_, theme| style(theme)),
        pressed: Box::new(|_, theme| style(theme)),
    }
}

/// The hairline around a bordered toolbar pill.
const BORDER: f32 = 0.05;

/// The toolbar button: no fill at rest, a rounded wash on hover and press
/// (macOS toolbar items), or, `bordered`, the hairline pill a toolbar
/// `Menu` label sits in.
pub fn hover_wash(bordered: bool, corner: Corner) -> cosmic::theme::Button {
    held_wash(bordered, corner, false)
}

/// [`hover_wash`] for a control that opens a menu or card: while `held`
/// (open) it rests at the [`HELD`] wash. cosmic's custom button classes
/// never see the button's `selected` flag (src/theme/style/button.rs:209
/// at the pinned rev), so the state rides in the class.
pub fn held_wash(bordered: bool, corner: Corner, held: bool) -> cosmic::theme::Button {
    let style = move |theme: &cosmic::Theme, fill: f32| {
        let mut style = button::Style::new();
        style.background = (fill > 0.0).then(|| Background::Color(wash(theme, fill)));
        style.border_radius = corner.radius(theme);
        if bordered {
            style.border_width = 1.0;
            style.border_color = wash(theme, BORDER);
        }
        style
    };
    let rest = if held { HELD } else { 0.0 };
    cosmic::theme::Button::Custom {
        active: Box::new(move |_, theme| style(theme, rest)),
        disabled: Box::new(move |theme| style(theme, 0.0)),
        hovered: Box::new(move |_, theme| style(theme, HOVER.max(rest))),
        pressed: Box::new(move |_, theme| style(theme, PRESS)),
    }
}

/// `content` as a borderless button: no padding, no fill, at least a
/// button's height.
pub fn borderless<'a, M: Clone + 'a>(
    content: impl Into<Element<'a, M>>,
    on_press: Option<M>,
) -> cosmic::widget::Button<'a, M> {
    button::custom(super::min_height(content, super::control_height()))
        .padding(0)
        .class(plain())
        .on_press_maybe(on_press)
}

/// `element` with `help` as its tooltip, in macOS's 11 pt tooltip text.
pub fn with_help<'a, M: 'a>(
    element: impl Into<Element<'a, M>>,
    help: String,
    position: tooltip::Position,
) -> Element<'a, M> {
    tooltip(
        element,
        cosmic::widget::text(help).size(typography::SMALL_CONTROL),
        position,
    )
    .into()
}

/// An icon button (`Button { Image(systemName:) }.buttonStyle(.borderless)`):
/// the bare glyph `height` px tall in a square a button high, the help
/// string as tooltip and accessible name.
pub fn icon<M: Clone + 'static>(
    symbol: Symbol,
    height: f32,
    tone: Tone,
    backdrop: Backdrop,
    help: String,
    on_press: Option<M>,
) -> Element<'static, M> {
    let tone = content_tone(tone, &on_press);
    let cell = super::control_height();
    let glyph = icon::in_cell(symbol, height, cell, tone, backdrop);
    let body = borderless(glyph, on_press).name(help.clone());
    with_help(body, help, tooltip::Position::Bottom)
}

/// A text button (`Button("…")` under `.borderless`, or `.link` with
/// [`Tone::Accent`]): the label at `size` in `tone`.
pub fn text<M: Clone + 'static>(
    label: String,
    size: f32,
    tone: Tone,
    backdrop: Backdrop,
    on_press: Option<M>,
) -> Element<'static, M> {
    let tone = content_tone(tone, &on_press);
    borderless(
        cosmic::widget::text(label)
            .size(size)
            .class(tone.text(backdrop)),
        on_press,
    )
    .padding([0, super::space().space_xxs])
    .into()
}

/// How tall a push button lays out.
pub fn push_height() -> f32 {
    f32::from(super::space().space_l)
}

/// Which push button: a plain one, or the sheet's default action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushRole {
    /// `Button("…")`: COSMIC's standard button.
    Plain,
    /// `.keyboardShortcut(.defaultAction)` / `.borderedProminent`: COSMIC's
    /// suggested button.
    Default,
}

/// A form's push button (`Button("…")` in a grouped Form): COSMIC's own
/// button; disabled without a message.
pub fn push<'a, M: Clone + 'static>(label: String, on_press: Option<M>) -> Element<'a, M> {
    push_as(PushRole::Plain, label, on_press)
}

/// A push button in `role`: the sheets' Cancel / Continue rows put the
/// [`PushRole::Default`] one last.
pub fn push_as<'a, M: Clone + 'static>(
    role: PushRole,
    label: String,
    on_press: Option<M>,
) -> Element<'a, M> {
    match role {
        PushRole::Plain => button::standard(label).on_press_maybe(on_press).into(),
        PushRole::Default => button::suggested(label).on_press_maybe(on_press).into(),
    }
}
