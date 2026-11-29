use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

use color_eyre::eyre::bail;
use crossterm::event::{
    Event as CrosstermEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use indexmap::IndexSet;
use ratatui::layout::{Constraint, HorizontalAlignment, Layout};
use ratatui::style::{Color, Styled, Stylize};
use ratatui::symbols::merge::MergeStrategy;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Tabs};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Position, Rect},
    style::Style,
};
use ratatui_textarea::{CursorMove, DataCursor, Input, Key, TextArea};

use crate::dictionary::TMFDSDictionary;
use crate::transmission::Signal;

use super::dictionary::Dictionary;
use super::event::{EventHandler, RecievedEvent, SentEvent};
use super::message::DSCRMessage;
use super::transmission::{CallSign, Transmission};

const LEAVE_SIGNAL: Signal = Signal::Word(-65533);
const JOIN_SIGNAL: Signal = Signal::Word(-65534);
const ENCRYPT_SIGNAL: Signal = Signal::Word(-65535);
const ALL_CHANNELS_SIGNAL: Signal = Signal::Word(-65536);

const MAX_LINE_AMOUNT: usize = 5;

#[derive(Debug, Clone)]
enum StatusBar {
    Nothing,
    Ok(String),
    Error(String),
}

#[derive(Debug, Clone, Copy)]
enum Selected {
    InputBox,
    ChatBox,
    CallSignBox,
    DictionaryBox,
}

#[derive(Debug, Clone, Copy)]
enum DictinarySelection {
    Signal,
    Name,
}

#[derive(Default, Debug, Clone)]
struct Channels<T: Default> {
    channels: HashMap<Option<Signal>, T>,
}

impl<T: Default> Channels<T> {
    fn new() -> Self {
        Self {
            channels: HashMap::from([(None, Default::default())]),
        }
    }

    fn at(&mut self, key: Option<Signal>) -> &T {
        self.channels.entry(key).or_default()
    }

    fn at_mut(&mut self, key: Option<Signal>) -> &mut T {
        self.channels.entry(key).or_default()
    }

    fn set(&mut self, key: Option<Signal>, to: T) {
        self.channels.insert(key, to);
    }
}

#[derive(Debug)]
pub struct App {
    _url: String,
    running: bool,
    text_area: TextArea<'static>,
    input_box_area: Rect,
    dictionary: Dictionary,
    dictionary_path: PathBuf,
    dictionary_scroll: usize,
    dictionary_selection: Option<(DictinarySelection, TextArea<'static>, TextArea<'static>)>,
    dictionary_scroll_max: usize,
    status_bar: StatusBar,
    active_channels: IndexSet<Option<Signal>>,
    transmissions: Channels<Vec<Transmission>>,
    message_scroll_y: Channels<usize>,
    message_scroll_y_max: Channels<usize>,
    message_scroll_x: Channels<usize>,
    expand_messages: Channels<bool>,
    channel_index: usize,
    channel: Option<Signal>,
    currently_selected: Selected,
    call_sign: CallSign,
    call_sign_usable: bool,
    call_sign_text_area: TextArea<'static>,
    call_sign_box_area: Rect,
    active_call_signs: Vec<CallSign>,
    event_handler: EventHandler,
}

impl App {
    pub fn new(
        _url: String,
        call_sign: CallSign,
        dictionary: Dictionary,
        dictionary_path: PathBuf,
        event_handler: EventHandler,
    ) -> Self {
        Self {
            _url,
            running: true,
            text_area: TextArea::new(Vec::new()),
            dictionary,
            dictionary_path,
            dictionary_scroll: 0,
            dictionary_selection: None,
            status_bar: StatusBar::Nothing,
            active_channels: IndexSet::from([None]),
            transmissions: Channels::new(),
            message_scroll_x: Channels::new(),
            message_scroll_y_max: Channels::new(),
            message_scroll_y: Channels::new(),
            expand_messages: Channels::new(),
            dictionary_scroll_max: 0,
            channel: None,
            channel_index: 0,
            currently_selected: Selected::InputBox,
            input_box_area: Rect::default(),
            call_sign,
            call_sign_usable: false,
            call_sign_text_area: TextArea::new(vec![call_sign.to_string()]),
            call_sign_box_area: Rect::default(),
            active_call_signs: Vec::new(),
            event_handler,
        }
    }

    pub fn save_dictionary(self) -> color_eyre::Result<()> {
        if self.dictionary_path.is_empty() {
            // TODO: ask the user to provide a path
            return Ok(());
        }

        let mut dictionary_file = File::create(&self.dictionary_path)?;

        let string_dictionary =
            serde_json::to_string_pretty(&TMFDSDictionary::from(self.dictionary))?;
        dictionary_file.write_all(string_dictionary.as_bytes())?;

        Ok(())
    }

    pub fn quit(&mut self) {
        self.running = false;
    }

    pub async fn start(&mut self) -> color_eyre::Result<()> {
        self.event_handler
            .send(SentEvent::SelectCallSign(self.call_sign, false))?;

        Ok(())
    }

    pub async fn run(&mut self, terminal: &mut DefaultTerminal) -> color_eyre::Result<()> {
        self.start().await?;

        loop {
            self.render(terminal)?;

            let event = self.event_handler.next().await?;
            self.handle_event(event)?;

            if !self.running {
                break;
            }
        }
        Ok(())
    }

    fn leave_channel(&mut self, channel: Signal) {
        self.active_channels.shift_remove(&Some(channel));
        self.channel_index = self
            .active_channels
            .get_index_of(&self.channel)
            .unwrap_or_default();
        self.channel = self.active_channels[self.channel_index];
    }

    fn join_channel(&mut self, channel: Signal) {
        self.active_channels.insert(Some(channel));
    }

    fn set_channel(&mut self, channel: Signal) {
        self.channel = Some(channel);
        self.channel_index = self.active_channels.get_index_of(&Some(channel)).unwrap();
    }

    pub fn render(&mut self, terminal: &mut DefaultTerminal) -> color_eyre::Result<()> {
        self.update_message_scroll_max();
        terminal.draw(|frame| {
            self.draw(frame);
        })?;
        Ok(())
    }

    pub fn handle_event(&mut self, event: RecievedEvent) -> color_eyre::Result<()> {
        match event {
            RecievedEvent::CrosstermEvent(event) => self.handle_crossterm_event(event),
            RecievedEvent::DSCREvent(event) => self.handle_message(event),
            RecievedEvent::SocketClosed => {
                todo!("socket closed");
            }
            RecievedEvent::Error => bail!("error"),
        }
    }

    pub fn handle_message(&mut self, message: DSCRMessage) -> color_eyre::Result<()> {
        match message {
            DSCRMessage::CallSignInUse => {
                let CallSign::Valid(call_sign) = self.call_sign else {
                    unreachable!();
                };
                self.call_sign_usable = false;
                self.status_bar =
                    StatusBar::Error(format!("Call sign {} is already in use", self.call_sign));
                self.call_sign = CallSign::Valid(call_sign + 1);
                self.event_handler
                    .send(SentEvent::SelectCallSign(self.call_sign, false))?;
            }
            DSCRMessage::CallSignOk(call_sign) => {
                self.status_bar = StatusBar::Ok(format!("Logged in as {call_sign}"));
                self.call_sign_usable = true;
                self.call_sign = call_sign;
                self.call_sign_text_area = TextArea::new(vec![call_sign.to_string()]);
            }
            DSCRMessage::ReconnectionOk => todo!(),
            DSCRMessage::ReceivedMessage(transmission) => {
                let message = transmission.message();
                if message.len() >= 2 && message[0] == ENCRYPT_SIGNAL {
                    let (id, sender, raw_message) = transmission.parts();
                    let channel = raw_message[1];
                    let message = Box::from(&raw_message[2..]);
                    self.transmissions
                        .at_mut(Some(channel))
                        .push(Transmission::new(id, sender, message));

                    if self.active_channels.contains(&Some(ALL_CHANNELS_SIGNAL)) {
                        self.join_channel(channel);
                    }
                } else {
                    self.transmissions.at_mut(None).push(transmission);
                }
            }
            DSCRMessage::ActiveCallSigns(call_signs) => self.active_call_signs = call_signs,
        }
        Ok(())
    }

    fn handle_event_input_box(&mut self, event: CrosstermEvent) -> color_eyre::Result<()> {
        match event {
            CrosstermEvent::Mouse(mouse_event) => {
                handle_mouse(&mut self.text_area, self.input_box_area, mouse_event)
            }
            CrosstermEvent::Paste(pasted) => {
                self.text_area.set_yank_text(pasted);
                self.text_area.paste();
            }
            CrosstermEvent::Key(key_event) if key_event.is_press() || key_event.is_repeat() => {
                let input: Input = key_event.into();
                match input {
                    Input { key: Key::Esc, .. } => self.currently_selected = Selected::ChatBox,
                    Input {
                        key: Key::Enter,
                        shift: true,
                        ..
                    }
                    | Input {
                        key: Key::Enter,
                        ctrl: true,
                        ..
                    }
                    | Input {
                        key: Key::Char('j'),
                        ctrl: true,
                        ..
                    } => {
                        self.text_area.insert_newline();
                    }
                    Input {
                        key: Key::Enter, ..
                    } => {
                        let lines = self.text_area.lines().join("\n");
                        let message = self.dictionary.parse_signals(&lines);
                        match message {
                            Ok(mut message) => {
                                if message.len() >= 2
                                    && [ENCRYPT_SIGNAL, LEAVE_SIGNAL, JOIN_SIGNAL]
                                        .contains(&message[0])
                                {
                                    let head = message[0];
                                    let channel = message[1];
                                    match head {
                                        ENCRYPT_SIGNAL => {
                                            self.join_channel(channel);
                                            self.event_handler
                                                .send(SentEvent::SendMessage(message))?;
                                        }
                                        LEAVE_SIGNAL => self.leave_channel(channel),
                                        JOIN_SIGNAL => {
                                            self.join_channel(channel);
                                            self.set_channel(channel);
                                            if channel == ALL_CHANNELS_SIGNAL {
                                                let channels_to_join: Vec<_> = self
                                                    .transmissions
                                                    .channels
                                                    .keys()
                                                    .copied()
                                                    .flatten()
                                                    .collect();

                                                for channel in channels_to_join {
                                                    self.join_channel(channel);
                                                }
                                            }
                                        }
                                        _ => unreachable!(),
                                    }
                                } else {
                                    if let Some(channel) = self.channel {
                                        message.insert(0, channel);
                                        message.insert(0, ENCRYPT_SIGNAL);
                                    }
                                    self.event_handler.send(SentEvent::SendMessage(message))?;
                                }
                                self.status_bar = StatusBar::Nothing;
                                self.text_area = TextArea::new(Vec::new());
                                self.update_message_scroll_max();
                            }
                            Err(error) => {
                                self.status_bar = StatusBar::Error(format!(
                                    "Error while trying to send message: {error}"
                                ))
                            }
                        }
                    }
                    Input {
                        key: Key::Char(c),
                        shift: false,
                        ..
                    } => {
                        self.text_area.input(Input {
                            key: Key::Char(c.to_ascii_uppercase()),
                            ..input
                        });
                    }
                    input => {
                        self.text_area.input(input);
                    }
                };
            }
            _ => (),
        }
        Ok(())
    }

    fn handle_event_call_sign_box(&mut self, event: CrosstermEvent) -> color_eyre::Result<()> {
        match event {
            CrosstermEvent::Mouse(mouse_event) => handle_mouse(
                &mut self.call_sign_text_area,
                self.call_sign_box_area,
                mouse_event,
            ),
            CrosstermEvent::Paste(pasted) => {
                let [line] = self.call_sign_text_area.lines() else {
                    unreachable!()
                };

                let can_paste_amount = 4usize.saturating_sub(line.len());

                let pasted = pasted
                    .chars()
                    .filter(|&c| c.is_ascii_digit() && c != '8' && c != '9')
                    .collect::<String>();

                self.call_sign_text_area
                    .set_yank_text(&pasted[0..can_paste_amount.min(pasted.len())]);
                self.call_sign_text_area.paste();
            }
            CrosstermEvent::Key(key_event) if key_event.is_press() || key_event.is_repeat() => {
                let input: Input = key_event.into();
                match input {
                    Input { key: Key::Esc, .. } => self.currently_selected = Selected::ChatBox,
                    Input {
                        key: Key::Enter, ..
                    } => {
                        let [line] = self.call_sign_text_area.lines() else {
                            unreachable!()
                        };
                        let call_sign = u16::from_str_radix(line, 8)?;
                        self.event_handler
                            .send(SentEvent::SelectCallSign(CallSign::new(call_sign), false))?;
                        self.currently_selected = Selected::InputBox;
                    }
                    Input {
                        key: Key::Char(c), ..
                    } if c.is_ascii_digit() && c != '8' && c != '9' => {
                        let [line] = self.call_sign_text_area.lines() else {
                            unreachable!()
                        };
                        if line.len() < 4 {
                            self.call_sign_text_area.input(input);
                        }
                    }
                    Input {
                        key: Key::Char(_), ..
                    } => (),
                    input => {
                        self.call_sign_text_area.input(input);
                    }
                };
            }
            _ => (),
        }
        Ok(())
    }

    fn handle_event_chat_box(&mut self, event: CrosstermEvent) -> color_eyre::Result<()> {
        let message_scroll = *self.message_scroll_y.at(self.channel);
        let message_scroll_max = *self.message_scroll_y_max.at(self.channel);
        match event {
            CrosstermEvent::Key(key) if key.is_press() || key.is_repeat() => match key.code {
                KeyCode::Up => {
                    self.message_scroll_y
                        .set(self.channel, message_scroll.saturating_sub(1));
                }
                KeyCode::Down => {
                    self.message_scroll_y
                        .set(self.channel, message_scroll_max.min(message_scroll + 1));
                }
                KeyCode::Left if key.modifiers.contains(KeyModifiers::SHIFT) => {
                    self.channel_index = self.channel_index.saturating_sub(1);
                    self.channel = *(self.active_channels.get_index(self.channel_index).unwrap());
                }
                KeyCode::Right if key.modifiers.contains(KeyModifiers::SHIFT) => {
                    self.channel_index =
                        (self.active_channels.len() - 1).min(self.channel_index + 1);
                    self.channel = *(self.active_channels.get_index(self.channel_index).unwrap());
                }
                KeyCode::Left => {
                    *self.message_scroll_x.at_mut(self.channel) =
                        self.message_scroll_x.at(self.channel).saturating_sub(1);
                }
                KeyCode::Right => {
                    *self.message_scroll_x.at_mut(self.channel) += 1;
                }
                KeyCode::Char('e') => {
                    *self.expand_messages.at_mut(self.channel) =
                        !self.expand_messages.at(self.channel);
                    self.update_message_scroll_max();

                    if *self.expand_messages.at(self.channel) {
                        self.status_bar = StatusBar::Ok("Expanding messages on!".to_owned());
                    } else {
                        self.status_bar = StatusBar::Ok("Expanding messages off!".to_owned());
                    }
                }
                KeyCode::Char('i') => self.currently_selected = Selected::InputBox,
                KeyCode::Char('c') => self.currently_selected = Selected::CallSignBox,
                KeyCode::Char('d') => self.currently_selected = Selected::DictionaryBox,
                _ => (),
            },
            _ => (),
        }
        Ok(())
    }

    fn set_dictionary_selection(&mut self, selection: DictinarySelection) {
        if let Some((sel, _, _)) = self.dictionary_selection.as_mut() {
            *sel = selection;
        } else {
            unreachable!()
        };
    }

    fn handle_event_dictionary_box(&mut self, event: CrosstermEvent) -> color_eyre::Result<()> {
        match self.dictionary_selection {
            Some((selection, ref mut signal, ref mut name)) => {
                let input: Input = event.into();
                match input {
                    Input { key: Key::Esc, .. } => {
                        self.dictionary_selection = None;
                    }
                    Input {
                        key: Key::Enter, ..
                    } => match selection {
                        DictinarySelection::Name => {
                            let Ok(signal_id) = signal.lines()[0].parse() else {
                                self.set_dictionary_selection(DictinarySelection::Signal);
                                return Ok(());
                            };
                            if signal_id >= 0 {
                                self.set_dictionary_selection(DictinarySelection::Signal);
                                return Ok(());
                            }
                            let signal = Signal::from_number(signal_id);
                            let name = &name.lines()[0];
                            if self.dictionary.insert_signal(
                                signal,
                                String::from(name),
                                self.dictionary
                                    .descriptions
                                    .get(&signal)
                                    .cloned()
                                    .unwrap_or_default(),
                            ) {
                                self.dictionary_selection = None;
                                let mut signals: Vec<_> =
                                    self.dictionary.signals.left_values().copied().collect();
                                signals.sort_by(|a, b| b.cmp(a));
                                let value = signals
                                    .iter()
                                    .enumerate()
                                    .find(|(_, sig)| sig.as_number() == signal_id)
                                    .map(|(i, _)| i);
                                if let Some(value) = value {
                                    self.dictionary_scroll = { self.dictionary.signals.len() }
                                        .saturating_sub(self.dictionary_scroll_max)
                                        .min(value);
                                }
                            }
                        }
                        DictinarySelection::Signal => {
                            self.set_dictionary_selection(DictinarySelection::Name);
                        }
                    },
                    Input {
                        key: Key::Char(k), ..
                    } => {
                        let editing = match selection {
                            DictinarySelection::Signal => signal,
                            DictinarySelection::Name => name,
                        };
                        editing.input(Input {
                            key: Key::Char(k.to_ascii_uppercase()),
                            ..input
                        });
                    }
                    input => {
                        let editing = match selection {
                            DictinarySelection::Signal => signal,
                            DictinarySelection::Name => name,
                        };
                        editing.input(input);
                    }
                }
            }
            None => match event {
                CrosstermEvent::Key(key) if key.is_press() || key.is_repeat() => match key.code {
                    KeyCode::Up => {
                        self.dictionary_scroll = self.dictionary_scroll.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        self.dictionary_scroll = { self.dictionary.signals.len() }
                            .saturating_sub(self.dictionary_scroll_max)
                            .min(self.dictionary_scroll + 1);
                    }
                    KeyCode::Char('e') => {
                        self.dictionary_selection = Some((
                            DictinarySelection::Signal,
                            TextArea::new(Vec::new()),
                            TextArea::new(Vec::new()),
                        ));
                    }
                    KeyCode::Char('i') => self.currently_selected = Selected::InputBox,
                    KeyCode::Char('c') => self.currently_selected = Selected::CallSignBox,
                    KeyCode::Esc => self.currently_selected = Selected::ChatBox,
                    _ => (),
                },
                _ => (),
            },
        }
        Ok(())
    }

    fn update_message_scroll_max(&mut self) {
        self.message_scroll_y_max.set(
            self.channel,
            self.transmissions
                .at(self.channel)
                .iter()
                .map(|t| {
                    let lines = self.dictionary.format_signals(t.message()).lines().count();
                    if *self.expand_messages.at(self.channel) {
                        lines
                    } else {
                        lines.min(MAX_LINE_AMOUNT)
                    }
                })
                .sum(),
        );
    }

    fn handle_crossterm_event(&mut self, event: CrosstermEvent) -> color_eyre::Result<()> {
        if let CrosstermEvent::Key(KeyEvent {
            code: KeyCode::Char('q'),
            modifiers,
            ..
        }) = event
            && modifiers.contains(KeyModifiers::CONTROL)
        {
            self.quit();
            return Ok(());
        };
        match self.currently_selected {
            Selected::InputBox => self.handle_event_input_box(event)?,
            Selected::ChatBox => self.handle_event_chat_box(event)?,
            Selected::CallSignBox => self.handle_event_call_sign_box(event)?,
            Selected::DictionaryBox => self.handle_event_dictionary_box(event)?,
        }
        Ok(())
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();

        let default_style = Style::new().dark_gray();
        let selected_style = Style::new().white();

        let message_scroll = *self.message_scroll_y.at(self.channel);
        let message_scroll_max = *self.message_scroll_y_max.at(self.channel);

        let mut signals: Vec<_> = self.dictionary.signals.left_values().copied().collect();
        signals.sort_by(|a, b| b.cmp(a));
        let relevant_signals = &signals[{
            self.dictionary_scroll
                ..usize::min(signals.len(), self.dictionary_scroll + area.height as usize)
        }];
        self.dictionary_scroll_max = relevant_signals.len();

        const MARGIN: usize = 1;
        let layout = Layout::horizontal([
            Constraint::Length(8),
            Constraint::Fill(6),
            Constraint::Min(
                signals
                    .iter()
                    .map(|sig| {
                        sig.as_number().to_string().len()
                            + self.dictionary.signals.get_by_left(sig).unwrap().len()
                            + MARGIN
                    })
                    .max()
                    .unwrap_or(0) as u16,
            ),
        ])
        .spacing(2);
        let [active_call_signs_area, main_area, dictionary_area] = area.layout(&layout);

        let dictionary_layout = Layout::vertical(std::iter::repeat_n(
            Constraint::Length(1),
            relevant_signals.len(),
        ));

        for (i, (rect, signal)) in dictionary_area
            .layout_vec(&dictionary_layout)
            .into_iter()
            .zip(relevant_signals)
            .enumerate()
        {
            if let Some((selection, signal, name)) = &mut self.dictionary_selection
                && i == 0
            {
                signal.set_alignment(HorizontalAlignment::Left);
                name.set_alignment(HorizontalAlignment::Right);
                match selection {
                    DictinarySelection::Signal => {
                        signal.set_style(selected_style);
                        signal.set_cursor_style(Style::new().on_white());
                        name.set_style(default_style);
                        name.set_cursor_style(Style::new());
                    }
                    DictinarySelection::Name => {
                        signal.set_style(default_style);
                        signal.set_cursor_style(Style::new());
                        name.set_style(selected_style);
                        name.set_cursor_style(Style::new().on_white());
                    }
                }
                frame.render_widget(&*signal, rect);
                frame.render_widget(&*name, rect);
                continue;
            }

            let signal_style = if let Selected::DictionaryBox = self.currently_selected {
                selected_style
            } else {
                default_style
            };

            let name_line = Line::raw(self.dictionary.signals.get_by_left(&signal).unwrap())
                .alignment(HorizontalAlignment::Right)
                .style(signal_style);
            let number_line = Line::raw(signal.as_number().to_string())
                .alignment(HorizontalAlignment::Left)
                .style(signal_style);

            frame.render_widget(name_line, rect);
            frame.render_widget(number_line, rect);
        }

        let active_call_signs_block = Block::bordered()
            .border_type(BorderType::Plain)
            .border_style(default_style)
            .title("ACTIVE".white());

        let active_call_signs = Paragraph::new(
            self.active_call_signs
                .iter()
                .map(|call_sign| {
                    Line::from(
                        call_sign
                            .to_string()
                            .set_style(Style::new().fg(call_sign.color())),
                    )
                })
                .collect::<Vec<_>>(),
        )
        .block(active_call_signs_block)
        .centered();

        frame.render_widget(active_call_signs, active_call_signs_area);

        let input_box_height = { self.text_area.lines().len() + 2 }
            .try_into()
            .unwrap_or(area.height);

        let central_layout = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Max(input_box_height),
        ]);

        let [chat_main_area, status_bar_area, bottom_area] = main_area.layout(&central_layout);

        let chat_layout =
            Layout::vertical([Constraint::Length(2), Constraint::Fill(1)]).spacing(-1);
        let [tab_area, chat_area] = chat_main_area.layout(&chat_layout);

        let bottom_layout = Layout::horizontal([
            Constraint::Length(7),
            Constraint::Length(1),
            Constraint::Fill(1),
        ]);
        let [call_sign_area, _, input_area] = bottom_area.layout(&bottom_layout);

        self.input_box_area = input_area;
        self.call_sign_box_area = call_sign_area;

        let message_area = chat_area;

        let messages: Vec<_> = self
            .transmissions
            .at(self.channel)
            .iter()
            .map(|t| self.dictionary.format_signals(t.message()))
            .collect();

        let message_layout = Layout::vertical(messages.iter().map(|s| {
            Constraint::Max({
                let lines = s.lines().count();
                if *self.expand_messages.at(self.channel) {
                    lines as u16
                } else {
                    lines.min(MAX_LINE_AMOUNT) as u16
                }
            })
        }));

        let messages_area = Rect {
            y: message_area.y + 1,
            height: message_scroll_max as u16 + 1,
            ..message_area
        };
        for ((rect, transmission), message) in messages_area
            .layout_vec(&message_layout)
            .into_iter()
            .zip(self.transmissions.at(self.channel).iter())
            .zip(messages.iter())
        {
            let y = rect.y.checked_sub(message_scroll as u16);

            let scroll_amount = if y.is_none() {
                message_scroll as u16 - rect.y
            } else {
                0
            };

            let rect = Rect {
                y: y.unwrap_or_default(),
                height: rect.height.saturating_sub(scroll_amount),
                ..rect
            };

            let color = transmission.sender().color();

            let layout = Layout::horizontal([
                Constraint::Length(2),
                Constraint::Max(4),
                Constraint::Max(5),
                Constraint::Fill(1),
            ]);
            let [_, id_area, sender_area, content_area] = rect.layout(&layout);

            let message_lines = if !*self.expand_messages.at(self.channel)
                && message.lines().count() > MAX_LINE_AMOUNT
            {
                let mut msg = message
                    .lines()
                    .take(MAX_LINE_AMOUNT)
                    .collect::<Vec<_>>()
                    .join("\n");
                msg.push_str(" |...");
                Cow::Owned(msg)
            } else {
                Cow::Borrowed(message)
            };
            let message = Paragraph::new(message_lines.as_str()).white().scroll((
                scroll_amount,
                (*self.message_scroll_x.at(self.channel)) as u16,
            ));

            frame.render_widget(message, content_area);

            let id = Line::raw(format!("{:03}", transmission.id())).dark_gray();
            frame.render_widget(id, id_area);

            let sender =
                Line::raw(transmission.sender().to_string()).set_style(Style::new().fg(color));
            frame.render_widget(sender, sender_area);
        }

        let clear = Clear::default();
        frame.render_widget(clear, tab_area);

        let tabs = Tabs::new(self.active_channels.iter().map(|&signal| {
            signal.map_or("MAIN CHAT".to_owned(), |signal| {
                self.dictionary.format_signals(&[signal])
            })
        }))
        .select(self.channel_index)
        .highlight_style(selected_style)
        .style(default_style);
        frame.render_widget(tabs, tab_area);

        let clear = Clear::default();
        frame.render_widget(clear, status_bar_area.union(input_area));

        let chat_block = Block::bordered()
            .border_type(BorderType::Plain)
            .border_style(if let Selected::ChatBox = self.currently_selected {
                selected_style
            } else {
                default_style
            })
            .merge_borders(MergeStrategy::Replace);
        frame.render_widget(chat_block, chat_area);

        let input_block = Block::bordered()
            .border_type(BorderType::Plain)
            .border_style(if let Selected::InputBox = self.currently_selected {
                selected_style
            } else {
                default_style
            })
            .merge_borders(MergeStrategy::Fuzzy);

        self.text_area.set_block(input_block);
        self.text_area.set_style(Style::new().white());
        self.text_area.set_cursor_line_style(Style::new());

        if let Selected::InputBox = self.currently_selected {
            self.text_area.set_cursor_style(Style::new().on_white());
        } else {
            self.text_area.set_cursor_style(Style::new());
        }

        frame.render_widget(&self.text_area, input_area);

        let call_sign_block = Block::bordered()
            .border_type(BorderType::Plain)
            .border_style(if let Selected::CallSignBox = self.currently_selected {
                selected_style
            } else {
                default_style
            })
            .merge_borders(MergeStrategy::Fuzzy);

        let call_sign_id = u16::from_str_radix(&self.call_sign_text_area.lines()[0], 8);
        let color = call_sign_id
            .map(|id| CallSign::new(id).color())
            .unwrap_or(Color::White);
        self.call_sign_text_area.set_style(Style::new().fg(color));
        self.call_sign_text_area.set_cursor_line_style(Style::new());

        if let Selected::CallSignBox = self.currently_selected {
            self.call_sign_text_area
                .set_cursor_style(Style::new().on_white());
        } else {
            self.call_sign_text_area.set_cursor_style(Style::new());
        }

        self.call_sign_text_area.set_block(call_sign_block);
        frame.render_widget(&self.call_sign_text_area, call_sign_area);

        let status_bar_content = match &self.status_bar {
            StatusBar::Nothing => Span::default(),
            StatusBar::Error(err) => err.as_str().red(),
            StatusBar::Ok(ok) => ok.as_str().green(),
        };

        let status_bar = Paragraph::new(status_bar_content);
        frame.render_widget(status_bar, status_bar_area);
    }
}

fn clicked_cursor(textarea: &TextArea<'_>, area: Rect, event: &MouseEvent) -> Option<CursorMove> {
    let inner = textarea.block().map_or(area, |block| block.inner(area));
    if !inner.contains(Position::new(event.column, event.row)) {
        return None;
    }

    let (top_row, top_col) = textarea.scroll_offset();
    let row = event.row - inner.y + top_row;
    let col = (event.column - inner.x).saturating_sub(textarea.line_number_width()) + top_col;

    let DataCursor(row, col) = textarea.screen_to_data(usize::from(row), usize::from(col));
    Some(CursorMove::Jump(row as u16, col as u16))
}

fn handle_mouse(textarea: &mut TextArea<'_>, area: Rect, event: MouseEvent) {
    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(cursor) = clicked_cursor(textarea, area, &event) {
                textarea.cancel_selection();
                textarea.move_cursor(cursor);
                textarea.start_selection();
            }
        }
        MouseEventKind::Drag(MouseButton::Left)
            if let Some(cursor) = clicked_cursor(textarea, area, &event) =>
        {
            textarea.move_cursor(cursor);
        }
        MouseEventKind::Drag(MouseButton::Left) => {}
        MouseEventKind::Up(MouseButton::Left) => {
            if textarea
                .selection_range()
                .is_some_and(|(from, to)| from == to)
            {
                textarea.cancel_selection();
            }
        }
        _ => {
            textarea.input(event);
        }
    }
}
