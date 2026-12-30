//! Upstream `CodeBlock` (MessageView.swift:114-144): 11 pt mono text with
//! padding 8 (+24 trailing for the button), horizontally scrollable, on a
//! quaternary fill in a small-radius rectangle, with a borderless copy
//! button overlaid top-trailing. The chat's code and tool rows and the
//! agent-missing sheet's install commands draw it.

use cosmic::Element;
use cosmic::iced::Length;
use cosmic::iced::alignment::Horizontal;
use cosmic::iced::widget::text::{LineHeight, Wrapping};
use cosmic::widget::{button, container, tooltip};

use super::icon::{self, Symbol};
use super::surface::{self, Corner};
use super::tone::{Backdrop, Tone};
use crate::fl;
use crate::typography;

/// `.system(size: 11)` mono on its 14 pt line.
const SIZE: f32 = typography::SMALL_CONTROL;
const LINE_HEIGHT: f32 = typography::scaled(14.0);
/// The copy glyph's height.
const COPY_GLYPH: f32 = 12.0;

/// `code` as a code block, cut to `line_limit` lines when given (SwiftUI
/// `lineLimit`); the copy button sends `on_copy`.
pub fn code_block<'a, M: Clone + 'a>(
    code: &str,
    line_limit: Option<usize>,
    on_copy: M,
) -> Element<'a, M> {
    let shown = match line_limit {
        Some(limit) => clip_lines(code, limit),
        None => code.to_string(),
    };
    let text = cosmic::widget::text(shown)
        .size(SIZE)
        .line_height(LineHeight::Absolute(LINE_HEIGHT.into()))
        .font(cosmic::font::mono())
        .wrapping(Wrapping::None)
        .class(Tone::Primary.text(Backdrop::Plain));
    let room = f32::from(super::space().space_xxs);
    let scroller = cosmic::widget::scrollable::horizontal(container(text).padding([
        room,
        room + super::HIT,
        room,
        room,
    ]))
    .width(Length::Fill);
    let copy = super::button::with_help(
        button::custom(icon::in_cell(
            Symbol::DocOnDoc,
            COPY_GLYPH,
            super::HIT,
            Tone::Secondary,
            Backdrop::Plain,
        ))
        .padding(0)
        .class(cosmic::theme::Button::Icon)
        .on_press(on_copy)
        .name(fl!("copia")),
        fl!("copia"),
        tooltip::Position::FollowCursor,
    );
    cosmic::iced::widget::stack![
        container(scroller).width(Length::Fill).class(surface::fill(
            Tone::Quaternary,
            0.5,
            Corner::S,
            None
        )),
        container(copy)
            .width(Length::Fill)
            .padding(super::space().space_xxxs)
            .align_x(Horizontal::Right),
    ]
    .into()
}

/// SwiftUI `lineLimit(n)` over a code string: the first `n` lines, the
/// last of them ending in "…" when more were cut.
pub fn clip_lines(code: &str, limit: usize) -> String {
    let lines: Vec<&str> = code.lines().collect();
    if lines.len() <= limit {
        return code.to_string();
    }
    let mut out = lines[..limit].join("\n");
    out.push('…');
    out
}
