use std::mem;
use std::sync::{Arc, Mutex, PoisonError};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::term::ClipboardType;
use alacritty_terminal::term::color::COUNT;

use crate::State;

pub(crate) type ClipboardReply = Arc<dyn Fn(&str) -> String + Sync + Send + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ClipboardTarget {
    Clipboard,
    Selection,
}

impl From<ClipboardType> for ClipboardTarget {
    fn from(clipboard: ClipboardType) -> Self {
        match clipboard {
            ClipboardType::Clipboard => ClipboardTarget::Clipboard,
            ClipboardType::Selection => ClipboardTarget::Selection,
        }
    }
}

/// What the remote program's output asked of the app, in the order it asked.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum TerminalEvent {
    /// Bytes to send back to the remote program, such as the answer to a cursor position query.
    Reply {
        bytes: Vec<u8>,
    },
    /// The window title changed, or was reset when None.
    Title {
        title: Option<String>,
    },
    Bell,
    /// The program copied text (OSC 52).
    ClipboardStore {
        target: ClipboardTarget,
        text: String,
    },
    /// The program asked to read the clipboard (OSC 52). Answer with `answer_clipboard_load` if the user agrees.
    ClipboardLoad {
        target: ClipboardTarget,
    },
    CursorBlinkingChanged,
}

#[derive(Clone, Default)]
pub(crate) struct EventQueue(Arc<Mutex<Vec<Event>>>);

impl EventQueue {
    fn drain(&self) -> Vec<Event> {
        mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl EventListener for EventQueue {
    fn send_event(&self, event: Event) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
    }
}

impl State {
    pub(crate) fn take_events(&mut self) -> Vec<TerminalEvent> {
        self.events
            .drain()
            .into_iter()
            .filter_map(|event| self.translate(event))
            .collect()
    }

    fn translate(&mut self, event: Event) -> Option<TerminalEvent> {
        match event {
            Event::PtyWrite(text) => Some(TerminalEvent::Reply {
                bytes: text.into_bytes(),
            }),
            Event::Title(title) => {
                self.title = Some(title.clone());
                Some(TerminalEvent::Title { title: Some(title) })
            }
            Event::ResetTitle => {
                self.title = None;
                Some(TerminalEvent::Title { title: None })
            }
            Event::Bell => Some(TerminalEvent::Bell),
            Event::ClipboardStore(target, text) => Some(TerminalEvent::ClipboardStore {
                target: target.into(),
                text,
            }),
            Event::ClipboardLoad(target, reply) => {
                self.pending_clipboard_load = Some(reply);
                Some(TerminalEvent::ClipboardLoad {
                    target: target.into(),
                })
            }
            Event::ColorRequest(index, reply) if index < COUNT => {
                let color = self.palette.color(self.term.colors(), index);
                Some(TerminalEvent::Reply {
                    bytes: reply(color).into_bytes(),
                })
            }
            Event::TextAreaSizeRequest(_) => Some(TerminalEvent::Reply {
                bytes: self.text_area_size_report(),
            }),
            Event::CursorBlinkingChange => Some(TerminalEvent::CursorBlinkingChanged),
            Event::ColorRequest(..)
            | Event::MouseCursorDirty
            | Event::Wakeup
            | Event::Exit
            | Event::ChildExit(_) => None,
        }
    }

    /// The CSI 4 t report, formatted here because Alacritty's multiplies in u16 and would wrap.
    fn text_area_size_report(&self) -> Vec<u8> {
        let height = u32::from(self.size.rows) * u32::from(self.size.cell_height_px);
        let width = u32::from(self.size.columns) * u32::from(self.size.cell_width_px);
        format!("\x1b[4;{height};{width}t").into_bytes()
    }
}
