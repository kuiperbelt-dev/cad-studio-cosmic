//! A text field whose typed value takes effect when the field is left, not
//! only on Return, and is dropped on Escape.

use cosmic::Element;
use cosmic::iced::advanced::text::Renderer as TextRenderer;
use cosmic::iced::advanced::widget::{Operation, Tree, tree};
use cosmic::iced::advanced::{Clipboard, Layout, Shell, Widget, layout, renderer};
use cosmic::iced::keyboard::{self, Key, key::Named};
use cosmic::iced::{Event, Length, Rectangle, Size, mouse};

type State = cosmic::iced::widget::text_input::State<<cosmic::Renderer as TextRenderer>::Paragraph>;

/// `input` (an iced text input) holding a draft when `pending` is set: `leave`
/// is published once it no longer has the caret, `cancel` on Escape.
pub fn field<'a, M: Clone + 'a>(
    input: impl Into<Element<'a, M>>,
    pending: bool,
    leave: M,
    cancel: M,
) -> Element<'a, M> {
    Element::new(Field {
        content: input.into(),
        pending,
        leave,
        cancel,
    })
}

struct Field<'a, M> {
    content: Element<'a, M>,
    pending: bool,
    leave: M,
    cancel: M,
}

impl<M: Clone> Widget<M, cosmic::Theme, cosmic::Renderer> for Field<'_, M> {
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&mut self, tree: &mut Tree) {
        self.content.as_widget_mut().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &cosmic::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content.as_widget_mut().layout(tree, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &cosmic::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &cosmic::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let escape = matches!(
            event,
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            })
        );
        let had_caret = tree.state.downcast_ref::<State>().is_focused();
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
        let has_caret = tree.state.downcast_ref::<State>().is_focused();
        if escape && had_caret && !has_caret {
            shell.publish(self.cancel.clone());
        } else if self.pending && !has_caret {
            // also reached after Tab, which moves the caret without an event
            // of this widget's own
            shell.publish(self.leave.clone());
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &cosmic::Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut cosmic::Renderer,
        theme: &cosmic::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content
            .as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
    }
}
