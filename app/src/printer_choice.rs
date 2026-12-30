//! The choice of a project's printer: the control showing it by name, the
//! card it opens (the printers set up in the slicers, or one typed in) and
//! how many filaments it loads at once. It holds no files: the host lists
//! the printers off the UI thread and keeps what was chosen.

use cosmic::Element;
use cosmic::iced::core::text::{Ellipsize, EllipsizeHeightLimit};
use cosmic::iced::widget::text::Wrapping;
use cosmic::iced::{Alignment, Length};
use cosmic::widget::{Column, Row, Space, container, popover, text};

use engine::printers::{Found, Printer, PrinterSource, Slicer};
use engine::project::printer::MAX_SLOTS;
use engine::settings::Settings;
use engine::slicing::fit::Needs;

use crate::fl;
use crate::typography;
use crate::ui::surface::{self, Corner, Shadow};
use crate::ui::{self, Backdrop, Tone, button, picker};

/// The open card's width.
const CARD_WIDTH: f32 = 300.0;
/// The list's height cap.
const LIST_HEIGHT: f32 = 264.0;
/// A list longer than this gets a filter field.
const FILTER_FROM: usize = 10;
/// The size fields' width in the typed printer's form.
const NUMBER_WIDTH: f32 = 96.0;
/// The label column beside the two controls.
const LABEL_WIDTH: f32 = 64.0;
/// The control rows' height.
const BACKDROP: Backdrop = Backdrop::Material;

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Open,
    Close,
    /// Escape: from the form back to the list, from the list closed.
    Escape,
    /// What the listing with this number found, and what the plates need.
    Listed(u64, Found, Option<Needs>),
    Filter(String),
    /// A printer of the list.
    Pick(Printer),
    /// Show the form for a printer of the user's own description.
    Enter,
    Field(Field, String),
    /// Take the typed printer.
    Submit,
    /// Leave the form for the list.
    Back,
    /// Drop the printer, for the app-wide one.
    UseDefault,
    Slots(u8),
    /// The filaments menu opened or closed.
    SlotsMenu(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Width,
    Depth,
    Height,
    Nozzle,
}

/// What a message asks of the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    /// List the printers, and answer [`Message::Listed`] with this number.
    List(u64),
    /// The printer or its filaments changed.
    Changed,
    /// The slicer's preset of the chosen printer reads differently now, and
    /// the choice has taken it over.
    Refreshed,
}

/// The typed printer's fields as entered.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Form {
    pub name: String,
    pub width: String,
    pub depth: String,
    pub height: String,
    pub nozzle: String,
}

impl Form {
    /// The form filled from a typed printer, so that it can be corrected;
    /// empty for any other.
    fn of(printer: Option<&Printer>) -> Form {
        match printer {
            Some(printer) if printer.source == PrinterSource::Manual => Form {
                name: printer.name.clone(),
                width: number(printer.bed[0]),
                depth: number(printer.bed[1]),
                height: printer.height.map(number).unwrap_or_default(),
                nozzle: printer
                    .nozzles
                    .first()
                    .copied()
                    .map(number)
                    .unwrap_or_default(),
            },
            _ => Form {
                nozzle: "0.4".to_string(),
                ..Form::default()
            },
        }
    }

    fn field(&mut self, field: Field) -> &mut String {
        match field {
            Field::Name => &mut self.name,
            Field::Width => &mut self.width,
            Field::Depth => &mut self.depth,
            Field::Height => &mut self.height,
            Field::Nozzle => &mut self.nozzle,
        }
    }

    /// The printer described, once every field holds a name or a size.
    pub fn printer(&self) -> Option<Printer> {
        let size = |text: &str| {
            text.trim()
                .replace(',', ".")
                .parse::<f64>()
                .ok()
                .filter(|size| size.is_finite() && *size > 0.0)
        };
        let name = self.name.trim();
        (!name.is_empty()).then_some(())?;
        Some(Printer {
            source: PrinterSource::Manual,
            name: name.to_string(),
            bed: [size(&self.width)?, size(&self.depth)?],
            height: Some(size(&self.height)?),
            nozzles: vec![size(&self.nozzle)?],
            filaments: Vec::new(),
        })
    }
}

/// Whose printer is chosen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Scope {
    /// The project's; without one the app-wide setting is in force.
    #[default]
    Project,
    /// One plate's; without one the project's is in force.
    Plate,
    /// The app-wide one, of projects without their own.
    Default,
}

#[derive(Debug, Clone, Default)]
pub struct PrinterChoice {
    scope: Scope,
    /// The printer in force without a choice, by name.
    wider: Option<String>,
    /// The printer chosen; `None` while the wider choice is in force.
    pub printer: Option<Printer>,
    /// How many filaments it loads at once.
    pub slots: u8,
    open: bool,
    /// Whether the filaments menu is up.
    slots_menu: bool,
    /// The last printers found; `None` before the first answer.
    list: Option<Vec<Printer>>,
    /// How many printers at the start of the list print the plates; `None`
    /// when there are no plates to tell by.
    fitting: Option<usize>,
    /// Whether that answer met presets it could not read.
    unreadable: bool,
    /// The number of the last listing asked for.
    listing: u64,
    filter: String,
    form: Option<Form>,
}

impl PrinterChoice {
    pub fn new(printer: Option<Printer>, slots: Option<u8>) -> PrinterChoice {
        let slots = printer.as_ref().map_or(1, |printer| {
            engine::project::printer::slots_or_default(slots, printer)
        });
        PrinterChoice {
            printer,
            slots,
            ..PrinterChoice::default()
        }
    }

    /// The choice of one plate's own printer.
    pub fn of_plate(printer: Option<Printer>, slots: Option<u8>) -> PrinterChoice {
        PrinterChoice {
            scope: Scope::Plate,
            ..PrinterChoice::new(printer, slots)
        }
    }

    /// The choice of the app-wide printer. One typed by name before there
    /// was a list to choose from shows as in force.
    pub fn app_wide(settings: &Settings) -> PrinterChoice {
        let (printer, slots) = (settings.default_printer())
            .map(|(printer, slots)| (printer.clone(), slots))
            .unzip();
        PrinterChoice {
            scope: Scope::Default,
            wider: settings.printer_model.clone(),
            ..PrinterChoice::new(printer, slots)
        }
    }

    /// Make the choice the app-wide printer; a name typed by hand stays while
    /// nothing is chosen.
    pub fn store_app_wide(&self, settings: &mut Settings) {
        let chosen = self.printer.as_ref().map(|printer| (printer, self.slots));
        if chosen.is_some() || self.wider.is_none() {
            settings.set_default_printer(chosen);
        }
    }

    /// Name the printer in force while none is chosen here.
    pub fn set_wider(&mut self, name: Option<String>) {
        self.wider = name;
    }

    /// The printer new projects start with: the default one, else the one
    /// last chosen.
    pub fn last(settings: &Settings) -> PrinterChoice {
        let last = || {
            let printer = settings.last_printer.as_ref()?;
            Some((printer, settings.slots_for(printer)))
        };
        let (printer, slots) = (settings.default_printer().or_else(last))
            .map(|(printer, slots)| (printer.clone(), slots))
            .unzip();
        PrinterChoice::new(printer, slots)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Take `printer` with the filaments `settings` remember for it.
    fn take(&mut self, printer: Printer, settings: &Settings) -> Outcome {
        self.slots = settings.slots_for(&printer);
        self.printer = Some(printer);
        self.open = false;
        self.form = None;
        Outcome::Changed
    }

    /// Fold one message in; `settings` are read for a newly chosen printer.
    pub fn update(&mut self, message: Message, settings: impl FnOnce() -> Settings) -> Outcome {
        match message {
            Message::Open if self.open => self.open = false,
            Message::Open => {
                self.open = true;
                // the card may stand where the filaments are
                self.slots_menu = false;
                self.filter.clear();
                self.form = None;
                self.listing += 1;
                return Outcome::List(self.listing);
            }
            Message::Close => {
                self.open = false;
                self.form = None;
            }
            Message::Escape => {
                if self.form.take().is_none() {
                    self.open = false;
                }
            }
            Message::Listed(number, found, needs) => {
                if number == self.listing {
                    self.unreadable = !found.unreadable.is_empty();
                    let mut printers = found.printers;
                    self.fitting = needs.map(|needs| {
                        let settings = settings();
                        let fits = |printer: &Printer| {
                            needs.met_by(printer, settings.slots_set_for(printer))
                        };
                        let (mut fit, rest): (Vec<_>, Vec<_>) = printers.drain(..).partition(fits);
                        let count = fit.len();
                        fit.extend(rest);
                        printers = fit;
                        count
                    });
                    let fresh = self.printer.as_ref().and_then(|mine| {
                        let same = |listed: &&Printer| {
                            matches!(mine.source, PrinterSource::Preset { .. })
                                && listed.source == mine.source
                        };
                        printers.iter().find(same).filter(|listed| *listed != mine)
                    });
                    let fresh = fresh.cloned();
                    self.list = Some(printers);
                    if fresh.is_some() {
                        self.printer = fresh;
                        return Outcome::Refreshed;
                    }
                }
            }
            Message::Filter(filter) => self.filter = filter,
            Message::Pick(printer) => return self.take(printer, &settings()),
            Message::Enter => self.form = Some(Form::of(self.printer.as_ref())),
            Message::Field(field, value) => {
                if let Some(form) = &mut self.form {
                    *form.field(field) = value;
                }
            }
            Message::Submit => {
                if let Some(printer) = self.form.as_ref().and_then(Form::printer) {
                    return self.take(printer, &settings());
                }
            }
            Message::Back => self.form = None,
            Message::UseDefault => {
                self.open = false;
                let typed = self.scope == Scope::Default && self.wider.take().is_some();
                if self.printer.take().is_some() || typed {
                    self.slots = 1;
                    self.slots_menu = false;
                    return Outcome::Changed;
                }
            }
            Message::SlotsMenu(open) => self.slots_menu = open,
            Message::Slots(slots) => {
                self.slots_menu = false;
                if self.printer.is_some() && slots != self.slots && (1..=MAX_SLOTS).contains(&slots)
                {
                    self.slots = slots;
                    return Outcome::Changed;
                }
            }
        }
        Outcome::Nothing
    }

    /// Show `printer` and its filaments, as the project has them stored.
    pub fn show(&mut self, printer: Option<Printer>, slots: Option<u8>) {
        let stored = PrinterChoice::new(printer, slots);
        (self.printer, self.slots) = (stored.printer, stored.slots);
        self.slots_menu &= self.printer.is_some();
    }

    /// The quiet line of the card: the list still being read, presets that
    /// could not be, or no printer at all.
    fn status(&self) -> Option<String> {
        match &self.list {
            None => Some(fl!("printer-loading")),
            Some(_) if self.unreadable => Some(fl!("printer-unreadable")),
            Some(list) if list.is_empty() => Some(fl!("printer-none-found")),
            Some(_) => None,
        }
    }

    /// The places in the list of the printers the filter lets through.
    fn matching(&self) -> Vec<usize> {
        let wanted = self.filter.trim().to_lowercase();
        self.list
            .iter()
            .flatten()
            .enumerate()
            .filter(|(_, printer)| printer.name.to_lowercase().contains(&wanted))
            .map(|(index, _)| index)
            .collect()
    }

    fn unset_label(&self) -> String {
        match (self.scope, &self.wider) {
            (Scope::Plate, _) => fl!("printer-projects"),
            (Scope::Project, Some(name)) => fl!("printer-default-named", printer = name.as_str()),
            (Scope::Default, Some(name)) => name.clone(),
            (_, None) => fl!("printer-choose"),
        }
    }

    /// The button showing the printer's name; it opens the card.
    fn button(&self) -> Element<'_, Message> {
        let name = self
            .printer
            .as_ref()
            .map_or_else(|| self.unset_label(), |printer| printer.name.clone());
        let face = picker::face(name, Tone::Primary);
        let pressed = button::borderless(face, Some(Message::Open)).width(Length::Fill);
        match &self.printer {
            // no tooltip over the open card
            Some(printer) if !self.open => button::with_help(
                pressed,
                help(printer),
                cosmic::widget::tooltip::Position::Top,
            ),
            _ => pressed.into(),
        }
    }

    /// The button and, with `popup`, the open card floating under it.
    pub fn control(&self, popup: bool) -> Element<'_, Message> {
        let mut anchored = popover(self.button())
            .position(popover::Position::Bottom)
            .on_close(Message::Close);
        if popup && self.open {
            anchored = anchored.popup(self.card());
        }
        anchored.into()
    }

    /// The menu of how many filaments the chosen printer loads at once.
    pub fn slots_control(&self) -> Element<'_, Message> {
        let counts: Vec<String> = (1..=MAX_SLOTS).map(|count| count.to_string()).collect();
        picker::with_help(
            counts,
            Some(usize::from(self.slots) - 1),
            |index| Message::Slots(index as u8 + 1),
            self.slots_menu,
            Message::SlotsMenu,
            fl!("printer-filaments-help"),
        )
    }

    /// The printer row and, once one is chosen, the filaments row. With
    /// `popup` the card floats under the button; a host with its own place
    /// for [`PrinterChoice::card`] passes `false`.
    pub fn rows(&self, popup: bool) -> Element<'_, Message> {
        let anchored = self.control(popup);
        let mut rows = Column::new()
            .spacing(crate::ui::space().space_xxs)
            .push(labelled(fl!("printer-label"), anchored));
        if let Some(printer) = &self.printer {
            // the name can be cut in the middle, where two presets differ
            rows = rows.push(
                text(details(printer))
                    .size(typography::CAPTION)
                    .wrapping(Wrapping::None)
                    .width(Length::Fill)
                    .align_x(Alignment::End)
                    .class(Tone::Secondary.text(BACKDROP)),
            );
            let slots = container(self.slots_control())
                .width(Length::Fill)
                .align_x(Alignment::End);
            rows = rows.push(labelled(fl!("printer-filaments"), slots.into()));
        }
        rows.into()
    }

    /// The open card: the list, or the form for a typed printer.
    pub fn card(&self) -> Element<'_, Message> {
        container(self.content())
            .padding(crate::ui::space().space_xxs)
            .width(Length::Fixed(CARD_WIDTH))
            .class(surface::card(Corner::S, Shadow::Overlay { radius: 6.0 }))
            .into()
    }

    /// The card's content without its surface.
    pub fn content(&self) -> Element<'_, Message> {
        match &self.form {
            Some(form) => form_view(form),
            None => self.list_view(),
        }
    }

    /// Whether the content is the form, which has buttons of its own.
    pub fn is_typing(&self) -> bool {
        self.form.is_some()
    }

    fn list_view(&self) -> Element<'_, Message> {
        let mut column = Column::new().spacing(crate::ui::space().space_xxs);
        let total = self.list.as_ref().map_or(0, Vec::len);
        if total > FILTER_FROM {
            column = column.push(
                ui::form::sheet_field(fl!("printer-filter"), &self.filter, typography::BODY)
                    .on_input(Message::Filter)
                    .width(Length::Fill),
            );
        }
        let status = |label: String| {
            container(
                text(label)
                    .size(typography::CAPTION)
                    .class(Tone::Secondary.text(BACKDROP)),
            )
            .padding([crate::ui::space().space_xxxs, crate::ui::space().space_xxs])
        };
        match &self.list {
            Some(list) if !list.is_empty() => {
                let matching = self.matching();
                let unfit = (self.fitting)
                    .and_then(|count| matching.iter().copied().find(|index| *index >= count));
                let rows =
                    matching
                        .into_iter()
                        .fold(Column::new().spacing(1), |mut rows, index| {
                            if Some(index) == unfit {
                                rows = rows.push(status(fl!("printer-does-not-fit")));
                            }
                            let printer = &list[index];
                            let chosen = self.printer.as_ref().is_some_and(|mine| {
                                mine.source == printer.source && mine.name == printer.name
                            });
                            rows.push(list_row(printer, chosen))
                        });
                column = column.push(
                    container(
                        cosmic::widget::scrollable::scrollable(
                            // clear of the scroll bar
                            container(rows.width(Length::Fill)).padding([
                                0.0,
                                f32::from(crate::ui::space().space_xs),
                                0.0,
                                0.0,
                            ]),
                        )
                        .width(Length::Fill),
                    )
                    .max_height(LIST_HEIGHT),
                );
            }
            _ => {}
        }
        if let Some(label) = self.status() {
            column = column.push(status(label));
        }
        let action = |label: String, message: Message| {
            let label = text(label)
                .size(typography::BODY)
                .class(Tone::Primary.text(BACKDROP));
            cosmic::widget::button::custom(ui::min_height(label, ui::control_height()))
                .padding([0, ui::space().space_xxs])
                .width(Length::Fill)
                .class(button::hover_wash(false, Corner::Xs))
                .on_press(message)
        };
        column = column.push(surface::divider());
        if self.printer.is_some() || (self.scope == Scope::Default && self.wider.is_some()) {
            let label = match self.scope {
                Scope::Project => fl!("printer-default"),
                Scope::Plate => fl!("printer-use-projects"),
                Scope::Default => fl!("printer-no-default"),
            };
            column = column.push(action(label, Message::UseDefault));
        }
        column
            .push(action(fl!("printer-enter"), Message::Enter))
            .into()
    }
}

/// The choice as rows of a form: the printer and, once one is chosen, its
/// filaments.
pub fn form_rows(
    label: String,
    filaments: String,
    choice: &PrinterChoice,
) -> Vec<Element<'_, Message>> {
    let control = container(choice.control(true)).width(Length::Fixed(CARD_WIDTH));
    let mut rows = vec![ui::form::row(label, control)];
    if choice.printer.is_some() {
        rows.push(ui::form::row(filaments, choice.slots_control()));
    }
    rows
}

/// A control with its short label before it.
fn labelled<'a>(label: String, control: Element<'a, Message>) -> Element<'a, Message> {
    Row::new()
        .spacing(crate::ui::space().space_xxs)
        .align_y(Alignment::Center)
        .height(Length::Fixed(ui::control_height()))
        .push(
            text(label)
                .size(typography::BODY)
                .wrapping(Wrapping::None)
                .width(Length::Fixed(LABEL_WIDTH))
                .class(Tone::Primary.text(BACKDROP)),
        )
        .push(container(control).width(Length::Fill))
        .into()
}

/// A size without a needless decimal.
pub fn number(value: f64) -> String {
    ((value * 100.0).round() / 100.0).to_string()
}

/// A printer's second line: its slicer, its bed and its nozzles.
pub fn details(printer: &Printer) -> String {
    let mut parts = Vec::new();
    if let PrinterSource::Preset { slicer, .. } = &printer.source {
        parts.push(slicer_name(*slicer).to_string());
    }
    parts.push(format!(
        "{} × {} mm",
        number(printer.bed[0]),
        number(printer.bed[1])
    ));
    parts.extend(nozzles(&printer.nozzles));
    parts.join(" · ")
}

/// "0.4 mm", "4 × 0.4 mm" for several of one size, "0.4 + 0.6 mm" for sizes
/// that differ; `None` when no nozzle is known.
fn nozzles(sizes: &[f64]) -> Option<String> {
    let first = *sizes.first()?;
    Some(if sizes.iter().any(|size| *size != first) {
        let each: Vec<String> = sizes.iter().copied().map(number).collect();
        format!("{} mm", each.join(" + "))
    } else if sizes.len() > 1 {
        format!("{} × {} mm", sizes.len(), number(first))
    } else {
        format!("{} mm", number(first))
    })
}

/// The printer button's tooltip: the whole name over its details.
pub fn help(printer: &Printer) -> String {
    format!("{}\n{}", printer.name, details(printer))
}

pub fn slicer_name(slicer: Slicer) -> &'static str {
    match slicer {
        Slicer::BambuStudio => "Bambu Studio",
        Slicer::OrcaSlicer => "OrcaSlicer",
    }
}

fn list_row(printer: &Printer, chosen: bool) -> Element<'_, Message> {
    let line = |value: String, size: f32, tone: Tone| {
        text(value)
            .size(size)
            .width(Length::Fill)
            .wrapping(Wrapping::None)
            .ellipsize(Ellipsize::Middle(EllipsizeHeightLimit::Lines(1)))
            .class(tone.text(BACKDROP))
    };
    let label = Column::new()
        .push(line(printer.name.clone(), typography::BODY, Tone::Primary))
        .push(line(details(printer), typography::CAPTION, Tone::Secondary));
    cosmic::widget::button::custom(ui::min_height(label, ui::control_height()))
        .padding([ui::space().space_xxxs, ui::space().space_xxs])
        .width(Length::Fill)
        .class(button::held_wash(false, Corner::Xs, chosen))
        .on_press(Message::Pick(printer.clone()))
        .into()
}

fn form_view(form: &Form) -> Element<'_, Message> {
    let field = |label: String, value: &'_ str, which: Field| {
        let input = ui::form::sheet_field("", value.to_string(), typography::BODY)
            .on_input(move |value| Message::Field(which, value))
            .on_submit(|_| Message::Submit)
            .width(if which == Field::Name {
                Length::Fill
            } else {
                Length::Fixed(NUMBER_WIDTH)
            });
        let mut row = Row::new()
            .spacing(crate::ui::space().space_xxs)
            .align_y(Alignment::Center)
            .push(
                text(label)
                    .size(typography::BODY)
                    .wrapping(Wrapping::None)
                    .class(Tone::Primary.text(BACKDROP)),
            );
        if which != Field::Name {
            row = row.push(Space::new().width(Length::Fill));
        }
        row.push(input)
    };
    Column::new()
        .spacing(crate::ui::space().space_xxs)
        .push(field(fl!("printer-name"), &form.name, Field::Name))
        .push(field(fl!("printer-width"), &form.width, Field::Width))
        .push(field(fl!("printer-depth"), &form.depth, Field::Depth))
        .push(field(fl!("printer-height"), &form.height, Field::Height))
        .push(field(fl!("printer-nozzle"), &form.nozzle, Field::Nozzle))
        .push(
            Row::new()
                .spacing(ui::button::action_gap())
                .push(Space::new().width(Length::Fill))
                .push(ui::button::push(fl!("annulla"), Some(Message::Back)))
                .push(ui::button::push_as(
                    ui::button::PushRole::Default,
                    fl!("printer-use"),
                    form.printer().map(|_| Message::Submit),
                )),
        )
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset(name: &str, nozzles: &[f64]) -> Printer {
        Printer {
            source: PrinterSource::Preset {
                slicer: Slicer::OrcaSlicer,
                preset: name.to_string(),
            },
            name: name.to_string(),
            bed: [256.0, 256.5],
            height: Some(250.0),
            nozzles: nozzles.to_vec(),
            filaments: Vec::new(),
        }
    }

    fn listing(number: u64, printers: Vec<Printer>) -> Message {
        let unreadable = Vec::new();
        Message::Listed(
            number,
            Found {
                printers,
                unreadable,
            },
            None,
        )
    }

    fn send(choice: &mut PrinterChoice, message: Message) -> Outcome {
        choice.update(message, Settings::default)
    }

    #[test]
    fn a_pick_takes_the_printer_shown_whatever_the_list_holds_by_now() {
        let mut choice = PrinterChoice::default();
        send(&mut choice, listing(0, vec![preset("shown", &[0.4])]));
        let shown = choice.list.as_ref().unwrap()[0].clone();
        send(&mut choice, listing(0, vec![preset("other", &[0.4])]));
        send(&mut choice, Message::Pick(shown));
        assert_eq!(choice.printer.unwrap().name, "shown");
    }

    #[test]
    fn a_listing_brings_the_chosen_preset_up_to_date_and_keeps_the_filaments() {
        let mut choice = PrinterChoice::new(Some(preset("mine", &[0.4])), Some(5));
        let Outcome::List(number) = send(&mut choice, Message::Open) else {
            panic!("opening lists");
        };
        let listed = |printers| listing(number, printers);
        // unchanged, and then gone: the stored copy stays
        let same = vec![preset("other", &[0.6]), preset("mine", &[0.4])];
        assert_eq!(send(&mut choice, listed(same)), Outcome::Nothing);
        let gone = vec![preset("other", &[0.6])];
        assert_eq!(send(&mut choice, listed(gone)), Outcome::Nothing);
        assert_eq!(choice.printer, Some(preset("mine", &[0.4])));
        let changed = vec![preset("mine", &[0.6])];
        assert_eq!(send(&mut choice, listed(changed)), Outcome::Refreshed);
        assert_eq!(choice.printer, Some(preset("mine", &[0.6])));
        assert_eq!(choice.slots, 5);
        assert!(choice.is_open());
    }

    #[test]
    fn a_typed_printer_needs_a_name_and_every_size() {
        let full = Form {
            name: " Mine ".into(),
            width: "220,5".into(),
            depth: "220".into(),
            height: "250".into(),
            nozzle: "0.6".into(),
        };
        let printer = full.printer().unwrap();
        assert_eq!(printer.name, "Mine");
        assert_eq!(printer.bed, [220.5, 220.0]);
        assert_eq!(
            (printer.height, printer.nozzles.clone()),
            (Some(250.0), vec![0.6])
        );
        // and it comes back as entered, to be corrected
        assert_eq!(Form::of(Some(&printer)).width, "220.5");
        for spoil in [
            |form: &mut Form| form.name = "  ".into(),
            |form: &mut Form| form.width = "0".into(),
            |form: &mut Form| form.depth = "-3".into(),
            |form: &mut Form| form.height = String::new(),
            |form: &mut Form| form.nozzle = "inf".into(),
        ] {
            let mut form = full.clone();
            spoil(&mut form);
            assert_eq!(form.printer(), None, "{form:?}");
        }
    }
}
