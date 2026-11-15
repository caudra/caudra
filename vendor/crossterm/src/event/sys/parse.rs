use std::collections::VecDeque;
#[cfg(unix)]
use std::mem;
use std::time::{Duration, Instant};
use std::{io, iter};

use crate::event::{
    ColorScheme, Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers,
    KeyboardEnhancementFlags, MediaKeyCode, ModifierKeyCode, MouseButton, MouseEvent,
    MouseEventKind,
};

use crate::event::internal::InternalEvent;

const OSC_SEQUENCE_LIMIT: usize = 4096;
const CSI_SEQUENCE_LIMIT: usize = OSC_SEQUENCE_LIMIT;
const PROGRAM_STATUS_REPLY_PREFIX: &[u8] = b"\x1b]7501;?";
const PROGRAM_STATUS_KEY_LIMIT: usize = 16;
const KITTY_GRAPHICS_REPLY_PREFIX: &[u8] = b"\x1b_G";
const KITTY_GRAPHICS_OK: &[u8] = b"OK";
const HOST_MESSAGE_PREFIX: &[u8] = b"\x1b]9999;";
const GRAPHICS_QUERY_BYTE_LIMIT: usize = 64 * 1024;
const APC_RECOVERY_TIMEOUT: Duration = Duration::from_millis(250);
const TERMINAL_STRING_PREFIXES: &[&[u8]] = &[b"\x1b]11;", b"\x1bP0$r", b"\x1bP1$r"];

// Event parsing
//
// This code (& previous one) are kind of ugly. We have to think about this,
// because it's really not maintainable, no tests, etc.
//
// Every fn returns Result<Option<InputEvent>>
//
// Ok(None) -> wait for more bytes
// Err(_) -> failed to parse event, clear the buffer
// Ok(Some(event)) -> we have event, clear the buffer
//

fn could_not_parse_event_error() -> io::Error {
    io::Error::other("Could not parse an event.")
}

pub(crate) fn parse_event(
    buffer: &[u8],
    input_available: bool,
) -> io::Result<Option<InternalEvent>> {
    if buffer.is_empty() {
        return Ok(None);
    }

    match buffer[0] {
        b'\x1B' => {
            if buffer.len() == 1 {
                if input_available {
                    // Possible Esc sequence
                    Ok(None)
                } else {
                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Esc.into()))))
                }
            } else {
                match buffer[1] {
                    b'O' => {
                        if buffer.len() == 2 {
                            Ok(None)
                        } else {
                            match buffer[2] {
                                b'D' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Left.into()))))
                                }
                                b'C' => Ok(Some(InternalEvent::Event(Event::Key(
                                    KeyCode::Right.into(),
                                )))),
                                b'A' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Up.into()))))
                                }
                                b'B' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Down.into()))))
                                }
                                b'H' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Home.into()))))
                                }
                                b'F' => {
                                    Ok(Some(InternalEvent::Event(Event::Key(KeyCode::End.into()))))
                                }
                                // F1-F4
                                val @ b'P'..=b'S' => Ok(Some(InternalEvent::Event(Event::Key(
                                    KeyCode::F(1 + val - b'P').into(),
                                )))),
                                _ => Err(could_not_parse_event_error()),
                            }
                        }
                    }
                    b'[' => parse_csi(buffer),
                    b'\x1B' => Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Esc.into())))),
                    _ => parse_event(&buffer[1..], input_available).map(|event_option| {
                        event_option.map(|event| {
                            if let InternalEvent::Event(Event::Key(key_event)) = event {
                                let mut alt_key_event = key_event;
                                alt_key_event.modifiers |= KeyModifiers::ALT;
                                InternalEvent::Event(Event::Key(alt_key_event))
                            } else {
                                event
                            }
                        })
                    }),
                }
            }
        }
        b'\r' => Ok(Some(InternalEvent::Event(Event::Key(
            KeyCode::Enter.into(),
        )))),
        // Issue #371: \n = 0xA, which is also the keycode for Ctrl+J. The only reason we get
        // newlines as input is because the terminal converts \r into \n for us. When we
        // enter raw mode, we disable that, so \n no longer has any meaning - it's better to
        // use Ctrl+J. Waiting to handle it here means it gets picked up later
        // unwrap_or(false): if the console mode query fails (possible on Windows),
        // assume raw mode is enabled so \n is treated as Ctrl+J rather than Enter.
        b'\n' if !crate::terminal::is_raw_mode_enabled().unwrap_or(false) => Ok(Some(
            InternalEvent::Event(Event::Key(KeyCode::Enter.into())),
        )),
        b'\t' => Ok(Some(InternalEvent::Event(Event::Key(KeyCode::Tab.into())))),
        b'\x7F' => Ok(Some(InternalEvent::Event(Event::Key(
            KeyCode::Backspace.into(),
        )))),
        c @ b'\x01'..=b'\x1A' => Ok(Some(InternalEvent::Event(Event::Key(KeyEvent::new(
            KeyCode::Char((c - 0x1 + b'a') as char),
            KeyModifiers::CONTROL,
        ))))),
        c @ b'\x1C'..=b'\x1F' => Ok(Some(InternalEvent::Event(Event::Key(KeyEvent::new(
            KeyCode::Char((c - 0x1C + b'4') as char),
            KeyModifiers::CONTROL,
        ))))),
        b'\0' => Ok(Some(InternalEvent::Event(Event::Key(KeyEvent::new(
            KeyCode::Char(' '),
            KeyModifiers::CONTROL,
        ))))),
        _ => parse_utf8_char(buffer).map(|maybe_char| {
            maybe_char
                .map(KeyCode::Char)
                .map(char_code_to_event)
                .map(Event::Key)
                .map(InternalEvent::Event)
        }),
    }
}

fn osc_terminated(buffer: &[u8]) -> bool {
    buffer.ends_with(b"\x1b\\") || buffer.ends_with(b"\x07")
}

/// `OSC 9999 ; <text>` from the host. Text that is not UTF-8 or carries a
/// control byte is dropped rather than typed.
fn parse_host_message(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    if !osc_terminated(buffer) {
        return Ok(None);
    }
    let text = buffer
        .strip_suffix(b"\x1b\\")
        .or_else(|| buffer.strip_suffix(b"\x07"))
        .and_then(|payload| payload.strip_prefix(HOST_MESSAGE_PREFIX))
        .and_then(|text| std::str::from_utf8(text).ok())
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or_else(could_not_parse_event_error)?;
    Ok(Some(InternalEvent::Event(Event::HostMessage(
        text.to_owned(),
    ))))
}

/// Whether the buffer may still grow into a host message, so its first bytes
/// must not be read as Alt+`]` while more input is on the way.
fn host_message_pending(buffer: &[u8], more: bool) -> bool {
    more && buffer.len() >= 2
        && buffer.len() < HOST_MESSAGE_PREFIX.len()
        && HOST_MESSAGE_PREFIX.starts_with(buffer)
}

fn parse_osc(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    if buffer.len() > OSC_SEQUENCE_LIMIT {
        return Err(could_not_parse_event_error());
    }
    if !osc_terminated(buffer) {
        return Ok(None);
    }
    let payload = buffer
        .strip_suffix(b"\x1b\\")
        .or_else(|| buffer.strip_suffix(b"\x07"));
    let fields = payload.and_then(|payload| payload.strip_prefix(PROGRAM_STATUS_REPLY_PREFIX));
    if fields.is_some_and(valid_program_status_fields) {
        Ok(Some(InternalEvent::ProgramStatusSupported))
    } else {
        Err(could_not_parse_event_error())
    }
}

/// A Kitty graphics reply, `ESC _ G <keys> ; <message> ESC \`. The message is
/// `OK` on success and an error code otherwise.
fn parse_apc(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    if buffer.len() > OSC_SEQUENCE_LIMIT {
        return Err(could_not_parse_event_error());
    }
    let Some(payload) = buffer.strip_suffix(b"\x1b\\") else {
        return Ok(None);
    };
    let reply = payload
        .strip_prefix(KITTY_GRAPHICS_REPLY_PREFIX)
        .filter(|fields| !fields.contains(&b'\x1b'))
        .and_then(|fields| {
            let separator = fields.iter().position(|byte| *byte == b';')?;
            let keys = std::str::from_utf8(&fields[..separator]).ok()?;
            let mut id = None;
            let mut placement = None;
            for key in keys.split(',') {
                let (name, value) = key.split_once('=')?;
                let slot = match name {
                    "i" => &mut id,
                    "p" => &mut placement,
                    _ => return None,
                };
                if slot.is_some() {
                    return None;
                }
                *slot = Some(parse_decimal(value).ok()?);
            }
            let message = &fields[separator + 1..];
            if message.is_empty()
                || !message
                    .iter()
                    .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
            {
                return None;
            }
            Some((id.filter(|id| *id != 0)?, message == KITTY_GRAPHICS_OK))
        });
    match reply {
        Some((id, ok)) => Ok(Some(InternalEvent::KittyGraphicsReply(id, ok))),
        None => Err(could_not_parse_event_error()),
    }
}

fn valid_program_status_fields(fields: &[u8]) -> bool {
    if fields.is_empty() {
        return true;
    }
    let Some(fields) = fields.strip_prefix(b":") else {
        return false;
    };
    fields.split(|byte| *byte == b':').all(|field| {
        let Some(equals) = field.iter().position(|byte| *byte == b'=') else {
            return false;
        };
        let key = field[..equals].trim_ascii();
        let value = field[equals + 1..].trim_ascii();
        !key.is_empty()
            && key.len() <= PROGRAM_STATUS_KEY_LIMIT
            && key.iter().all(u8::is_ascii_lowercase)
            && value.iter().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
            })
    })
}

// converts KeyCode to KeyEvent (adds shift modifier in case of uppercase characters)
fn char_code_to_event(code: KeyCode) -> KeyEvent {
    let modifiers = match code {
        KeyCode::Char(c) if c.is_uppercase() => KeyModifiers::SHIFT,
        _ => KeyModifiers::empty(),
    };
    KeyEvent::new(code, modifiers)
}

fn csi_has_associated_text(buffer: &[u8]) -> bool {
    let Some(parameters) = buffer.strip_prefix(b"\x1b[") else {
        return false;
    };
    if !parameters.first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    let mut separators = 0;
    for byte in parameters {
        match byte {
            b';' => {
                separators += 1;
                if separators == 2 {
                    return true;
                }
            }
            b'0'..=b'9' | b':' => {}
            _ => return false,
        }
    }
    false
}

pub(crate) fn parse_csi(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    assert!(buffer.starts_with(b"\x1B[")); // ESC [

    if buffer.len() > CSI_SEQUENCE_LIMIT && !buffer.starts_with(b"\x1b[200~") {
        return Err(could_not_parse_event_error());
    }

    if buffer.len() == 2 {
        return Ok(None);
    }

    let input_event = match buffer[2] {
        b'[' => {
            if buffer.len() == 3 {
                None
            } else {
                match buffer[3] {
                    // NOTE (@imdaveho): cannot find when this occurs;
                    // having another '[' after ESC[ not a likely scenario
                    val @ b'A'..=b'E' => Some(Event::Key(KeyCode::F(1 + val - b'A').into())),
                    _ => return Err(could_not_parse_event_error()),
                }
            }
        }
        b'D' => Some(Event::Key(KeyCode::Left.into())),
        b'C' => Some(Event::Key(KeyCode::Right.into())),
        b'A' => Some(Event::Key(KeyCode::Up.into())),
        b'B' => Some(Event::Key(KeyCode::Down.into())),
        b'H' => Some(Event::Key(KeyCode::Home.into())),
        b'F' => Some(Event::Key(KeyCode::End.into())),
        b'Z' => Some(Event::Key(KeyEvent::new_with_kind(
            KeyCode::BackTab,
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
        ))),
        b'M' => return parse_csi_normal_mouse(buffer),
        b'<' => return parse_csi_sgr_mouse(buffer),
        b'I' => Some(Event::FocusGained),
        b'O' => Some(Event::FocusLost),
        b';' => return parse_csi_modifier_key_code(buffer),
        // P, Q, and S for compatibility with Kitty keyboard protocol,
        // as the 1 in 'CSI 1 P' etc. must be omitted if there are no
        // modifiers pressed:
        // https://sw.kovidgoyal.net/kitty/keyboard-protocol/#legacy-functional-keys
        b'P' => Some(Event::Key(KeyCode::F(1).into())),
        b'Q' => Some(Event::Key(KeyCode::F(2).into())),
        b'S' => Some(Event::Key(KeyCode::F(4).into())),
        b'?' => match buffer[buffer.len() - 1] {
            b'u' => return parse_csi_keyboard_enhancement_flags(buffer),
            b'c' => return parse_csi_primary_device_attributes(buffer),
            b'n' => match buffer {
                b"\x1B[?997;1n" => Some(Event::ColorSchemeChanged(ColorScheme::Dark)),
                b"\x1B[?997;2n" => Some(Event::ColorSchemeChanged(ColorScheme::Light)),
                _ => return Err(could_not_parse_event_error()),
            },
            b'@'..=b'~' => return Err(could_not_parse_event_error()),
            _ => None,
        },
        b'0'..=b'9' => {
            // Numbered escape code.
            if buffer.len() == 3 {
                None
            } else {
                // The final byte of a CSI sequence can be in the range 64-126, so
                // let's keep reading anything else.
                let last_byte = buffer[buffer.len() - 1];
                if !(64..=126).contains(&last_byte) {
                    None
                } else {
                    #[cfg(feature = "bracketed-paste")]
                    if buffer.starts_with(b"\x1B[200~") {
                        return parse_csi_bracketed_paste(buffer);
                    }
                    match last_byte {
                        b'M' => return parse_csi_rxvt_mouse(buffer),
                        b'~' => return parse_csi_special_key_code(buffer),
                        b'u' => return parse_csi_u_encoded_key_code(buffer),
                        b'R' => return parse_csi_cursor_position(buffer),
                        b't' => return parse_cell_size(buffer),
                        _ => return parse_csi_modifier_key_code(buffer),
                    }
                }
            }
        }
        _ => return Err(could_not_parse_event_error()),
    };

    Ok(input_event.map(InternalEvent::Event))
}

fn parse_cell_size(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    let fields = buffer
        .strip_prefix(b"\x1b[6;")
        .and_then(|value| value.strip_suffix(b"t"))
        .and_then(|value| std::str::from_utf8(value).ok())
        .ok_or_else(could_not_parse_event_error)?;
    let (height, width) = fields
        .split_once(';')
        .ok_or_else(could_not_parse_event_error)?;
    let dimension = |value: &str| {
        u16::try_from(parse_decimal(value)?)
            .ok()
            .filter(|value| *value > 0)
            .ok_or_else(could_not_parse_event_error)
    };
    Ok(Some(InternalEvent::CellSize(
        dimension(width)?,
        dimension(height)?,
    )))
}

pub(crate) fn next_parsed<T>(iter: &mut dyn Iterator<Item = &str>) -> io::Result<T>
where
    T: std::str::FromStr,
{
    iter.next()
        .ok_or_else(could_not_parse_event_error)?
        .parse::<T>()
        .map_err(|_| could_not_parse_event_error())
}

fn modifier_and_kind_parsed(iter: &mut dyn Iterator<Item = &str>) -> io::Result<(u8, u8)> {
    let mut sub_split = iter
        .next()
        .ok_or_else(could_not_parse_event_error)?
        .split(':');

    let modifier_mask = next_parsed::<u8>(&mut sub_split)?;

    if let Ok(kind_code) = next_parsed::<u8>(&mut sub_split) {
        Ok((modifier_mask, kind_code))
    } else {
        Ok((modifier_mask, 1))
    }
}

pub(crate) fn parse_csi_cursor_position(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ Cy ; Cx R
    //   Cy - cursor row number (starting from 1)
    //   Cx - cursor column number (starting from 1)
    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    assert!(buffer.ends_with(b"R"));

    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;

    let mut split = s.split(';');

    let y = next_parsed::<u16>(&mut split)?.saturating_sub(1);
    let x = next_parsed::<u16>(&mut split)?.saturating_sub(1);

    Ok(Some(InternalEvent::CursorPosition(x, y)))
}

fn parse_csi_keyboard_enhancement_flags(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ ? flags u
    assert!(buffer.starts_with(b"\x1B[?")); // ESC [ ?
    assert!(buffer.ends_with(b"u"));

    let field = std::str::from_utf8(&buffer[3..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let bits = u8::try_from(parse_decimal(field)?).map_err(|_| could_not_parse_event_error())?;
    let flags = KeyboardEnhancementFlags::from_bits_truncate(bits);

    Ok(Some(InternalEvent::KeyboardEnhancementFlags(flags)))
}

fn parse_csi_primary_device_attributes(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ 64 ; attr1 ; attr2 ; ... ; attrn ; c
    assert!(buffer.starts_with(b"\x1B[?"));
    assert!(buffer.ends_with(b"c"));

    // This is a stub for parsing the primary device attributes. This response is not
    // exposed in the crossterm API so we don't need to parse the individual attributes yet.
    // See <https://vt100.net/docs/vt510-rm/DA1.html>

    Ok(Some(InternalEvent::PrimaryDeviceAttributes))
}

fn parse_modifiers(mask: u16) -> KeyModifiers {
    let modifier_mask = mask.saturating_sub(1);
    let mut modifiers = KeyModifiers::empty();
    if modifier_mask & 1 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if modifier_mask & 2 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if modifier_mask & 4 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if modifier_mask & 8 != 0 {
        modifiers |= KeyModifiers::SUPER;
    }
    if modifier_mask & 16 != 0 {
        modifiers |= KeyModifiers::HYPER;
    }
    if modifier_mask & 32 != 0 {
        modifiers |= KeyModifiers::META;
    }
    modifiers
}

fn parse_modifiers_to_state(mask: u16) -> KeyEventState {
    let modifier_mask = mask.saturating_sub(1);
    let mut state = KeyEventState::empty();
    if modifier_mask & 64 != 0 {
        state |= KeyEventState::CAPS_LOCK;
    }
    if modifier_mask & 128 != 0 {
        state |= KeyEventState::NUM_LOCK;
    }
    state
}

fn parse_key_event_kind(kind: u8) -> KeyEventKind {
    match kind {
        1 => KeyEventKind::Press,
        2 => KeyEventKind::Repeat,
        3 => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    }
}

pub(crate) fn parse_csi_modifier_key_code(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    split.next();

    let (modifiers, kind) =
        if let Ok((modifier_mask, kind_code)) = modifier_and_kind_parsed(&mut split) {
            (
                parse_modifiers(modifier_mask.into()),
                parse_key_event_kind(kind_code),
            )
        } else if buffer.len() > 3 {
            (
                parse_modifiers(
                    (buffer[buffer.len() - 2] as char)
                        .to_digit(10)
                        .ok_or_else(could_not_parse_event_error)? as u16,
                ),
                KeyEventKind::Press,
            )
        } else {
            (KeyModifiers::NONE, KeyEventKind::Press)
        };
    let key = buffer[buffer.len() - 1];

    let keycode = match key {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'F' => KeyCode::End,
        b'H' => KeyCode::Home,
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'R' => KeyCode::F(3),
        b'S' => KeyCode::F(4),
        _ => return Err(could_not_parse_event_error()),
    };

    let input_event = Event::Key(KeyEvent::new_with_kind(keycode, modifiers, kind));

    Ok(Some(InternalEvent::Event(input_event)))
}

fn translate_functional_key_code(codepoint: u32) -> Option<(KeyCode, KeyEventState)> {
    if let Some(keycode) = match codepoint {
        57399 => Some(KeyCode::Char('0')),
        57400 => Some(KeyCode::Char('1')),
        57401 => Some(KeyCode::Char('2')),
        57402 => Some(KeyCode::Char('3')),
        57403 => Some(KeyCode::Char('4')),
        57404 => Some(KeyCode::Char('5')),
        57405 => Some(KeyCode::Char('6')),
        57406 => Some(KeyCode::Char('7')),
        57407 => Some(KeyCode::Char('8')),
        57408 => Some(KeyCode::Char('9')),
        57409 => Some(KeyCode::Char('.')),
        57410 => Some(KeyCode::Char('/')),
        57411 => Some(KeyCode::Char('*')),
        57412 => Some(KeyCode::Char('-')),
        57413 => Some(KeyCode::Char('+')),
        57414 => Some(KeyCode::Enter),
        57415 => Some(KeyCode::Char('=')),
        57416 => Some(KeyCode::Char(',')),
        57417 => Some(KeyCode::Left),
        57418 => Some(KeyCode::Right),
        57419 => Some(KeyCode::Up),
        57420 => Some(KeyCode::Down),
        57421 => Some(KeyCode::PageUp),
        57422 => Some(KeyCode::PageDown),
        57423 => Some(KeyCode::Home),
        57424 => Some(KeyCode::End),
        57425 => Some(KeyCode::Insert),
        57426 => Some(KeyCode::Delete),
        57427 => Some(KeyCode::KeypadBegin),
        _ => None,
    } {
        return Some((keycode, KeyEventState::KEYPAD));
    }

    if let Some(keycode) = match codepoint {
        57358 => Some(KeyCode::CapsLock),
        57359 => Some(KeyCode::ScrollLock),
        57360 => Some(KeyCode::NumLock),
        57361 => Some(KeyCode::PrintScreen),
        57362 => Some(KeyCode::Pause),
        57363 => Some(KeyCode::Menu),
        57376 => Some(KeyCode::F(13)),
        57377 => Some(KeyCode::F(14)),
        57378 => Some(KeyCode::F(15)),
        57379 => Some(KeyCode::F(16)),
        57380 => Some(KeyCode::F(17)),
        57381 => Some(KeyCode::F(18)),
        57382 => Some(KeyCode::F(19)),
        57383 => Some(KeyCode::F(20)),
        57384 => Some(KeyCode::F(21)),
        57385 => Some(KeyCode::F(22)),
        57386 => Some(KeyCode::F(23)),
        57387 => Some(KeyCode::F(24)),
        57388 => Some(KeyCode::F(25)),
        57389 => Some(KeyCode::F(26)),
        57390 => Some(KeyCode::F(27)),
        57391 => Some(KeyCode::F(28)),
        57392 => Some(KeyCode::F(29)),
        57393 => Some(KeyCode::F(30)),
        57394 => Some(KeyCode::F(31)),
        57395 => Some(KeyCode::F(32)),
        57396 => Some(KeyCode::F(33)),
        57397 => Some(KeyCode::F(34)),
        57398 => Some(KeyCode::F(35)),
        57428 => Some(KeyCode::Media(MediaKeyCode::Play)),
        57429 => Some(KeyCode::Media(MediaKeyCode::Pause)),
        57430 => Some(KeyCode::Media(MediaKeyCode::PlayPause)),
        57431 => Some(KeyCode::Media(MediaKeyCode::Reverse)),
        57432 => Some(KeyCode::Media(MediaKeyCode::Stop)),
        57433 => Some(KeyCode::Media(MediaKeyCode::FastForward)),
        57434 => Some(KeyCode::Media(MediaKeyCode::Rewind)),
        57435 => Some(KeyCode::Media(MediaKeyCode::TrackNext)),
        57436 => Some(KeyCode::Media(MediaKeyCode::TrackPrevious)),
        57437 => Some(KeyCode::Media(MediaKeyCode::Record)),
        57438 => Some(KeyCode::Media(MediaKeyCode::LowerVolume)),
        57439 => Some(KeyCode::Media(MediaKeyCode::RaiseVolume)),
        57440 => Some(KeyCode::Media(MediaKeyCode::MuteVolume)),
        57441 => Some(KeyCode::Modifier(ModifierKeyCode::LeftShift)),
        57442 => Some(KeyCode::Modifier(ModifierKeyCode::LeftControl)),
        57443 => Some(KeyCode::Modifier(ModifierKeyCode::LeftAlt)),
        57444 => Some(KeyCode::Modifier(ModifierKeyCode::LeftSuper)),
        57445 => Some(KeyCode::Modifier(ModifierKeyCode::LeftHyper)),
        57446 => Some(KeyCode::Modifier(ModifierKeyCode::LeftMeta)),
        57447 => Some(KeyCode::Modifier(ModifierKeyCode::RightShift)),
        57448 => Some(KeyCode::Modifier(ModifierKeyCode::RightControl)),
        57449 => Some(KeyCode::Modifier(ModifierKeyCode::RightAlt)),
        57450 => Some(KeyCode::Modifier(ModifierKeyCode::RightSuper)),
        57451 => Some(KeyCode::Modifier(ModifierKeyCode::RightHyper)),
        57452 => Some(KeyCode::Modifier(ModifierKeyCode::RightMeta)),
        57453 => Some(KeyCode::Modifier(ModifierKeyCode::IsoLevel3Shift)),
        57454 => Some(KeyCode::Modifier(ModifierKeyCode::IsoLevel5Shift)),
        _ => None,
    } {
        return Some((keycode, KeyEventState::empty()));
    }

    None
}

fn parse_decimal(field: &str) -> io::Result<u32> {
    if field.is_empty() || !field.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(could_not_parse_event_error());
    }
    field.parse().map_err(|_| could_not_parse_event_error())
}

pub(crate) fn parse_csi_u_encoded_key_code(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    assert!(buffer.ends_with(b"u"));

    if buffer.len() > CSI_SEQUENCE_LIMIT {
        return Err(could_not_parse_event_error());
    }

    // This function parses `CSI … u` sequences. These are sequences defined in either
    // the `CSI u` (a.k.a. "Fix Keyboard Input on Terminals - Please", https://www.leonerd.org.uk/hacks/fixterms/)
    // or Kitty Keyboard Protocol (https://sw.kovidgoyal.net/kitty/keyboard-protocol/) specifications.
    // This CSI sequence is a tuple of semicolon-separated numbers.
    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    // In `CSI u`, this is parsed as:
    //
    //     CSI codepoint ; modifiers u
    //     codepoint: ASCII Dec value
    //
    // The Kitty Keyboard Protocol extends this with optional components that can be
    // enabled progressively. The full sequence is parsed as:
    //
    //     CSI unicode-key-code:alternate-key-codes ; modifiers:event-type ; text-as-codepoints u
    let mut codepoints = split
        .next()
        .ok_or_else(could_not_parse_event_error)?
        .split(':');

    let codepoint = parse_decimal(codepoints.next().ok_or_else(could_not_parse_event_error)?)?;
    for (index, alternate) in codepoints.enumerate() {
        if index >= 2 {
            return Err(could_not_parse_event_error());
        }
        if !alternate.is_empty() {
            char::from_u32(parse_decimal(alternate)?).ok_or_else(could_not_parse_event_error)?;
        }
    }

    let mut modifier_fields = split.next().unwrap_or_default().split(':');
    let modifier_mask = match modifier_fields.next() {
        None | Some("") => 1,
        Some(field) => parse_decimal(field)?,
    };
    if !(1..=256).contains(&modifier_mask) {
        return Err(could_not_parse_event_error());
    }
    let kind_code = match modifier_fields.next() {
        None | Some("") => 1,
        Some(field) => parse_decimal(field)?,
    };
    let kind = match kind_code {
        1 => KeyEventKind::Press,
        2 => KeyEventKind::Repeat,
        3 => KeyEventKind::Release,
        _ => return Err(could_not_parse_event_error()),
    };
    if modifier_fields.next().is_some() {
        return Err(could_not_parse_event_error());
    }
    let mut modifiers = parse_modifiers(modifier_mask as u16);
    let state_from_modifiers = parse_modifiers_to_state(modifier_mask as u16);
    let text = split
        .next()
        .map(|field| {
            field
                .split(':')
                .map(|scalar| {
                    char::from_u32(parse_decimal(scalar)?)
                        .filter(|character| !character.is_control())
                        .ok_or_else(could_not_parse_event_error)
                })
                .collect::<io::Result<String>>()
        })
        .transpose()?;
    if split.next().is_some() {
        return Err(could_not_parse_event_error());
    }

    let (keycode, state_from_keycode) = {
        if let Some((special_key_code, state)) = translate_functional_key_code(codepoint) {
            (special_key_code, state)
        } else if let Some(c) = char::from_u32(codepoint) {
            (
                match c {
                    '\0' => KeyCode::Null,
                    '\x1B' => KeyCode::Esc,
                    '\r' => KeyCode::Enter,
                    // Issue #371: \n = 0xA, which is also the keycode for Ctrl+J. The only reason we get
                    // newlines as input is because the terminal converts \r into \n for us. When we
                    // enter raw mode, we disable that, so \n no longer has any meaning - it's better to
                    // use Ctrl+J. Waiting to handle it here means it gets picked up later
                    // unwrap_or(false): see comment in parse_event for rationale
                    '\n' if !crate::terminal::is_raw_mode_enabled().unwrap_or(false) => {
                        KeyCode::Enter
                    }
                    '\t' => KeyCode::Tab,
                    '\x7F' => KeyCode::Backspace,
                    _ => KeyCode::Char(c),
                },
                KeyEventState::empty(),
            )
        } else {
            return Err(could_not_parse_event_error());
        }
    };

    if let KeyCode::Modifier(modifier_keycode) = keycode {
        match modifier_keycode {
            ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt => {
                modifiers.set(KeyModifiers::ALT, true)
            }
            ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl => {
                modifiers.set(KeyModifiers::CONTROL, true)
            }
            ModifierKeyCode::LeftShift | ModifierKeyCode::RightShift => {
                modifiers.set(KeyModifiers::SHIFT, true)
            }
            ModifierKeyCode::LeftSuper | ModifierKeyCode::RightSuper => {
                modifiers.set(KeyModifiers::SUPER, true)
            }
            ModifierKeyCode::LeftHyper | ModifierKeyCode::RightHyper => {
                modifiers.set(KeyModifiers::HYPER, true)
            }
            ModifierKeyCode::LeftMeta | ModifierKeyCode::RightMeta => {
                modifiers.set(KeyModifiers::META, true)
            }
            _ => {}
        }
    }

    let input_event = Event::KeyWithText {
        key: KeyEvent::new_with_kind_and_state(
            keycode,
            modifiers,
            kind,
            state_from_keycode | state_from_modifiers,
        ),
        text,
    };

    Ok(Some(InternalEvent::Event(input_event)))
}

pub(crate) fn parse_csi_special_key_code(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    assert!(buffer.ends_with(b"~"));

    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    // This CSI sequence can be a list of semicolon-separated numbers.
    let first = next_parsed::<u8>(&mut split)?;

    let (modifiers, kind, state) =
        if let Ok((modifier_mask, kind_code)) = modifier_and_kind_parsed(&mut split) {
            (
                parse_modifiers(modifier_mask.into()),
                parse_key_event_kind(kind_code),
                parse_modifiers_to_state(modifier_mask.into()),
            )
        } else {
            (KeyModifiers::NONE, KeyEventKind::Press, KeyEventState::NONE)
        };

    let keycode = match first {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        v @ 11..=15 => KeyCode::F(v - 10),
        v @ 17..=21 => KeyCode::F(v - 11),
        v @ 23..=26 => KeyCode::F(v - 12),
        v @ 28..=29 => KeyCode::F(v - 15),
        v @ 31..=34 => KeyCode::F(v - 17),
        _ => return Err(could_not_parse_event_error()),
    };

    let input_event = Event::Key(KeyEvent::new_with_kind_and_state(
        keycode, modifiers, kind, state,
    ));

    Ok(Some(InternalEvent::Event(input_event)))
}

pub(crate) fn parse_csi_rxvt_mouse(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // rxvt mouse encoding:
    // ESC [ Cb ; Cx ; Cy ; M

    assert!(buffer.starts_with(b"\x1B[")); // ESC [
    assert!(buffer.ends_with(b"M"));

    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    let cb = next_parsed::<u8>(&mut split)?
        .checked_sub(32)
        .ok_or_else(could_not_parse_event_error)?;
    let (kind, modifiers) = parse_cb(cb)?;

    let cx = next_parsed::<u16>(&mut split)?.saturating_sub(1);
    let cy = next_parsed::<u16>(&mut split)?.saturating_sub(1);
    if !matches!(split.next(), None | Some("")) || split.next().is_some() {
        return Err(could_not_parse_event_error());
    }

    Ok(Some(InternalEvent::Event(Event::Mouse(MouseEvent {
        kind,
        column: cx,
        row: cy,
        modifiers,
    }))))
}

pub(crate) fn parse_csi_normal_mouse(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // Normal mouse encoding: ESC [ M CB Cx Cy (6 characters only).

    assert!(buffer.starts_with(b"\x1B[M")); // ESC [ M

    if buffer.len() < 6 {
        return Ok(None);
    }

    let cb = buffer[3]
        .checked_sub(32)
        .ok_or_else(could_not_parse_event_error)?;
    let (kind, modifiers) = parse_cb(cb)?;

    // See http://www.xfree86.org/current/ctlseqs.html#Mouse%20Tracking
    // The upper left character position on the terminal is denoted as 1,1.
    // Subtract 1 to keep it synced with cursor. Folded with the +32 protocol
    // offset into a single saturating op so coord byte 32 (1-indexed origin)
    // clamps to 0 rather than underflowing.
    let cx = u16::from(buffer[4].saturating_sub(33));
    let cy = u16::from(buffer[5].saturating_sub(33));

    Ok(Some(InternalEvent::Event(Event::Mouse(MouseEvent {
        kind,
        column: cx,
        row: cy,
        modifiers,
    }))))
}

pub(crate) fn parse_csi_sgr_mouse(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ < Cb ; Cx ; Cy (;) (M or m)

    assert!(buffer.starts_with(b"\x1B[<")); // ESC [ <

    if !buffer.ends_with(b"m") && !buffer.ends_with(b"M") {
        return Ok(None);
    }

    let s = std::str::from_utf8(&buffer[3..buffer.len() - 1])
        .map_err(|_| could_not_parse_event_error())?;
    let mut split = s.split(';');

    let cb = next_parsed::<u8>(&mut split)?;
    let (kind, modifiers) = parse_cb(cb)?;

    // See http://www.xfree86.org/current/ctlseqs.html#Mouse%20Tracking
    // The upper left character position on the terminal is denoted as 1,1.
    // Subtract 1 to keep it synced with cursor
    let cx = next_parsed::<u16>(&mut split)?.saturating_sub(1);
    let cy = next_parsed::<u16>(&mut split)?.saturating_sub(1);

    // When button 3 in Cb is used to represent mouse release, you can't tell which button was
    // released. SGR mode solves this by having the sequence end with a lowercase m if it's a
    // button release and an uppercase M if it's a button press.
    //
    // We've already checked that the last character is a lowercase or uppercase M at the start of
    // this function, so we just need one if.
    let kind = if buffer.last() == Some(&b'm') {
        match kind {
            MouseEventKind::Down(button) => MouseEventKind::Up(button),
            other => other,
        }
    } else {
        kind
    };

    Ok(Some(InternalEvent::Event(Event::Mouse(MouseEvent {
        kind,
        column: cx,
        row: cy,
        modifiers,
    }))))
}

/// Cb is the byte of a mouse input that contains the button being used, the key modifiers being
/// held and whether the mouse is dragging or not.
///
/// Bit layout of cb, from low to high:
///
/// - button number
/// - button number
/// - shift
/// - meta (alt)
/// - control
/// - mouse is dragging
/// - button number
/// - button number
fn parse_cb(cb: u8) -> io::Result<(MouseEventKind, KeyModifiers)> {
    let button_number = (cb & 0b0000_0011) | ((cb & 0b1100_0000) >> 4);
    let dragging = cb & 0b0010_0000 == 0b0010_0000;

    let kind = match (button_number, dragging) {
        (0, false) => MouseEventKind::Down(MouseButton::Left),
        (1, false) => MouseEventKind::Down(MouseButton::Middle),
        (2, false) => MouseEventKind::Down(MouseButton::Right),
        (0, true) => MouseEventKind::Drag(MouseButton::Left),
        (1, true) => MouseEventKind::Drag(MouseButton::Middle),
        (2, true) => MouseEventKind::Drag(MouseButton::Right),
        (3, false) => MouseEventKind::Up(MouseButton::Left),
        (3, true) | (4, true) | (5, true) => MouseEventKind::Moved,
        (4, false) => MouseEventKind::ScrollUp,
        (5, false) => MouseEventKind::ScrollDown,
        (6, false) => MouseEventKind::ScrollLeft,
        (7, false) => MouseEventKind::ScrollRight,
        // We do not support other buttons.
        _ => return Err(could_not_parse_event_error()),
    };

    let mut modifiers = KeyModifiers::empty();

    if cb & 0b0000_0100 == 0b0000_0100 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if cb & 0b0000_1000 == 0b0000_1000 {
        modifiers |= KeyModifiers::ALT;
    }
    if cb & 0b0001_0000 == 0b0001_0000 {
        modifiers |= KeyModifiers::CONTROL;
    }

    Ok((kind, modifiers))
}

#[cfg(feature = "bracketed-paste")]
pub(crate) fn parse_csi_bracketed_paste(buffer: &[u8]) -> io::Result<Option<InternalEvent>> {
    // ESC [ 2 0 0 ~ pasted text ESC 2 0 1 ~
    assert!(buffer.starts_with(b"\x1B[200~"));

    if !buffer.ends_with(b"\x1b[201~") {
        Ok(None)
    } else {
        let paste = String::from_utf8_lossy(&buffer[6..buffer.len() - 6]).to_string();
        Ok(Some(InternalEvent::Event(Event::Paste(paste))))
    }
}

pub(crate) fn parse_utf8_char(buffer: &[u8]) -> io::Result<Option<char>> {
    match std::str::from_utf8(buffer) {
        Ok(s) => {
            let ch = s.chars().next().ok_or_else(could_not_parse_event_error)?;

            Ok(Some(ch))
        }
        Err(_) => {
            // from_utf8 failed, but we have to check if we need more bytes for code point
            // and if all the bytes we have no are valid

            let required_bytes = match buffer[0] {
                // https://en.wikipedia.org/wiki/UTF-8#Description
                (0x00..=0x7F) => 1, // 0xxxxxxx
                (0xC0..=0xDF) => 2, // 110xxxxx 10xxxxxx
                (0xE0..=0xEF) => 3, // 1110xxxx 10xxxxxx 10xxxxxx
                (0xF0..=0xF7) => 4, // 11110xxx 10xxxxxx 10xxxxxx 10xxxxxx
                (0x80..=0xBF) | (0xF8..=0xFF) => return Err(could_not_parse_event_error()),
            };

            // More than 1 byte, check them for 10xxxxxx pattern
            if required_bytes > 1 && buffer.len() > 1 {
                for byte in &buffer[1..] {
                    if byte & !0b0011_1111 != 0b1000_0000 {
                        return Err(could_not_parse_event_error());
                    }
                }
            }

            if buffer.len() < required_bytes {
                // All bytes looks good so far, but we need more of them
                Ok(None)
            } else {
                Err(could_not_parse_event_error())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::event::{KeyEventState, KeyModifiers, MouseButton, MouseEvent};
    use std::iter::repeat_n;
    use test_case::test_case;

    use super::*;

    fn key_without_text(key: KeyEvent) -> Event {
        Event::KeyWithText { key, text: None }
    }

    #[test_case(b"\x1b[13u", KeyEventKind::Press; "enter_press")]
    #[test_case(b"\x1b[13;1:1u", KeyEventKind::Press; "enter_explicit_press")]
    #[test_case(b"\x1b[13;1:2u", KeyEventKind::Repeat; "enter_repeat")]
    #[test_case(b"\x1b[13;1:3u", KeyEventKind::Release; "enter_release")]
    #[test_case(b"\x1b[13;:2u", KeyEventKind::Repeat; "enter_default_modifiers")]
    #[test_case(b"\x1b[13;01:02u", KeyEventKind::Repeat; "enter_decimal_leading_zeroes")]
    fn csi_u_enter(bytes: &[u8], kind: KeyEventKind) {
        assert_eq!(
            parse_event(bytes, false).unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, kind,)
            ))),
        );
    }

    #[test_case(b"\x1b[97;2;65u", KeyCode::Char('a'), KeyModifiers::SHIFT, KeyEventState::NONE, Some("A"); "shift")]
    #[test_case(b"\x1b[57:40;2;40u", KeyCode::Char('9'), KeyModifiers::SHIFT, KeyEventState::NONE, Some("("); "shift_punctuation")]
    #[test_case(b"\x1b[45:95;2;95u", KeyCode::Char('-'), KeyModifiers::SHIFT, KeyEventState::NONE, Some("_"); "shift_underscore")]
    #[test_case(b"\x1b[97;65;65u", KeyCode::Char('a'), KeyModifiers::NONE, KeyEventState::CAPS_LOCK, Some("A"); "caps_lock")]
    #[test_case(b"\x1b[97;66;97u", KeyCode::Char('a'), KeyModifiers::SHIFT, KeyEventState::CAPS_LOCK, Some("a"); "shift_caps_lock")]
    #[test_case(b"\x1b[113;7;64u", KeyCode::Char('q'), KeyModifiers::CONTROL | KeyModifiers::ALT, KeyEventState::NONE, Some("@"); "alt_gr")]
    #[test_case(b"\x1b[101;7;8364u", KeyCode::Char('e'), KeyModifiers::CONTROL | KeyModifiers::ALT, KeyEventState::NONE, Some("€"); "alt_gr_unicode")]
    #[test_case(b"\x1b[0;;20320:22909u", KeyCode::Null, KeyModifiers::NONE, KeyEventState::NONE, Some("你好"); "ime")]
    #[test_case(b"\x1b[0;1;101:769u", KeyCode::Null, KeyModifiers::NONE, KeyEventState::NONE, Some("e\u{301}"); "combining")]
    #[test_case(b"\x1b[0;1;128105:8205:128187u", KeyCode::Null, KeyModifiers::NONE, KeyEventState::NONE, Some("👩\u{200d}💻"); "emoji_sequence")]
    #[test_case(b"\x1b[97;;32:97:32u", KeyCode::Char('a'), KeyModifiers::NONE, KeyEventState::NONE, Some(" a "); "preserve_spaces")]
    #[test_case(b"\x1b[39u", KeyCode::Char('\''), KeyModifiers::NONE, KeyEventState::NONE, None; "dead_key")]
    #[test_case(b"\x1b[97;1u", KeyCode::Char('a'), KeyModifiers::NONE, KeyEventState::NONE, None; "no_text")]
    #[test_case(b"\x1b[0u", KeyCode::Null, KeyModifiers::NONE, KeyEventState::NONE, None; "no_identity_or_text")]
    #[test_case(b"\x1b[97:65:113;2;65u", KeyCode::Char('a'), KeyModifiers::SHIFT, KeyEventState::NONE, Some("A"); "alternate_identity")]
    #[test_case(b"\x1b[97::113;;97u", KeyCode::Char('a'), KeyModifiers::NONE, KeyEventState::NONE, Some("a"); "omitted_shifted_alternate")]
    #[test_case(b"\x1b[9;2u", KeyCode::Tab, KeyModifiers::SHIFT, KeyEventState::NONE, None; "shift_tab_identity")]
    #[test_case(b"\x1b[97;256;97u", KeyCode::Char('a'), KeyModifiers::all(), KeyEventState::CAPS_LOCK | KeyEventState::NUM_LOCK, Some("a"); "all_modifier_bits")]
    fn csi_u_associated_text(
        bytes: &[u8],
        code: KeyCode,
        modifiers: KeyModifiers,
        state: KeyEventState,
        expected_text: Option<&str>,
    ) {
        let Some(InternalEvent::Event(Event::KeyWithText { key, text })) =
            parse_event(bytes, false).unwrap()
        else {
            panic!("expected an atomic CSI-u key event");
        };
        assert_eq!(key.code, code);
        assert_eq!(key.modifiers, modifiers);
        assert_eq!(key.state, state);
        assert_eq!(key.kind, KeyEventKind::Press);
        assert_eq!(text.as_deref(), expected_text);
    }

    #[test_case(b"\x1b[97;1:1;97u", KeyEventKind::Press; "press")]
    #[test_case(b"\x1b[97;1:2;97u", KeyEventKind::Repeat; "repeat")]
    #[test_case(b"\x1b[97;1:3;97u", KeyEventKind::Release; "release")]
    fn csi_u_associated_text_preserves_kind(bytes: &[u8], kind: KeyEventKind) {
        assert_eq!(
            parse_event(bytes, false).unwrap(),
            Some(InternalEvent::Event(Event::KeyWithText {
                key: KeyEvent::new_with_kind(KeyCode::Char('a'), KeyModifiers::NONE, kind),
                text: Some("a".to_owned()),
            })),
        );
    }

    #[test_case(b"\x1b[97;1;u"; "empty_text")]
    #[test_case(b"\x1b[97;1;97:u"; "trailing_empty_scalar")]
    #[test_case(b"\x1b[97;1;:97u"; "leading_empty_scalar")]
    #[test_case(b"\x1b[97;1;97::98u"; "interior_empty_scalar")]
    #[test_case(b"\x1b[97;1;97:55296u"; "high_surrogate")]
    #[test_case(b"\x1b[97;1;97:57343u"; "low_surrogate")]
    #[test_case(b"\x1b[97;1;97:1114112u"; "out_of_unicode_range")]
    #[test_case(b"\x1b[97;1;97:4294967296u"; "integer_overflow")]
    #[test_case(b"\x1b[97;1;97:-1u"; "negative_scalar")]
    #[test_case(b"\x1b[97;1;97:+98u"; "signed_scalar")]
    #[test_case(b"\x1b[97;1;97: 98u"; "whitespace_scalar")]
    #[test_case(b"\x1b[97;1;97:xu"; "nonnumeric_scalar")]
    #[test_case(b"\x1b[97;1;97:\xffu"; "non_utf8_scalar")]
    #[test_case(b"\x1b[97;0;97u"; "zero_modifiers")]
    #[test_case(b"\x1b[97;257;97u"; "modifier_overflow")]
    #[test_case(b"\x1b[97;bad;97u"; "nonnumeric_modifiers")]
    #[test_case(b"\x1b[97;1:0;97u"; "zero_kind")]
    #[test_case(b"\x1b[97;1:4;97u"; "unknown_kind")]
    #[test_case(b"\x1b[97;1:bad;97u"; "nonnumeric_kind")]
    #[test_case(b"\x1b[97;1:1:2;97u"; "extra_modifier_subfield")]
    #[test_case(b"\x1b[97;1;97;98u"; "extra_field")]
    #[test_case(b"\x1b[97:55296;1;97u"; "invalid_shifted_scalar")]
    #[test_case(b"\x1b[97::1114112;1;97u"; "invalid_layout_scalar")]
    #[test_case(b"\x1b[97:65:113:114;1;97u"; "extra_alternate")]
    #[test_case(b"\x1b[55296;1;97u"; "invalid_primary_scalar")]
    fn csi_u_rejects_invalid_fields(bytes: &[u8]) {
        assert!(parse_event(bytes, false).is_err());
    }

    #[test]
    fn csi_u_rejects_all_control_scalars_atomically() {
        for scalar in (0..=31).chain(127..=159) {
            let bytes = format!("\x1b[97;1;97:{scalar}:98u");
            assert!(parse_event(bytes.as_bytes(), false).is_err());
            let mut parser = Parser::default();
            parser.advance(bytes.as_bytes(), false);
            assert!(parser.next().is_none());
            parser.advance(b"z", false);
            assert_eq!(
                parser.collect::<Vec<_>>(),
                vec![InternalEvent::Event(Event::Key(KeyCode::Char('z').into()))],
            );
        }
    }

    #[test_case(1; "single_bytes")]
    #[test_case(2; "pairs")]
    #[test_case(7; "chunks")]
    #[test_case(usize::MAX; "coalesced")]
    fn csi_u_stream_is_atomic(chunk_size: usize) {
        let bytes = b"\x1b[0;1;101:769u\x1b[39u\x1b[97;1;97:55296u\x1b[13;1:3uz";
        let mut parser = Parser::default();
        for (index, chunk) in bytes.chunks(chunk_size).enumerate() {
            parser.advance(chunk, (index + 1) * chunk_size < bytes.len());
        }
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![
                InternalEvent::Event(Event::KeyWithText {
                    key: KeyCode::Null.into(),
                    text: Some("e\u{301}".to_owned()),
                }),
                InternalEvent::Event(key_without_text(KeyCode::Char('\'').into())),
                InternalEvent::Event(key_without_text(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                ))),
                InternalEvent::Event(Event::Key(KeyCode::Char('z').into())),
            ],
        );
    }

    #[test_case(b"\x1b[97;1;", 0, b"xy\r"; "short_ascii_tail")]
    #[test_case(b"\x1b[97;1;", 0, b"txy\r"; "window_final_is_not_a_cell_report")]
    #[test_case(b"\x1b[0;;", CSI_SEQUENCE_LIMIT, b"txy\r"; "oversize_window_final")]
    #[test_case(b"\x1b[0;;", CSI_SEQUENCE_LIMIT, b"xy\r"; "oversize_ascii_tail")]
    #[test_case(b"\x1b[97;1;", 0, b"97Dy\r"; "short_legacy_key_final")]
    #[test_case(b"\x1b[0;;", CSI_SEQUENCE_LIMIT, b"97Dy\r"; "oversize_legacy_key_final")]
    #[test_case(b"\x1b[97;1;", 0, b"My\r"; "short_invalid_mouse_final")]
    #[test_case(b"\x1b[97;1;", 0, b"97;7My\r"; "extra_fields_cannot_escape_as_mouse")]
    #[test_case(b"\x1b[97;1;", 0, b"97;;My\r"; "extra_separators_cannot_escape_as_mouse")]
    #[test_case(b"\x1b[0;;", CSI_SEQUENCE_LIMIT, b"My\r"; "oversize_mouse_final")]
    #[test_case(b"\x1b[97;1;", 0, b"\ry\r"; "short_control_tail")]
    #[test_case(b"\x1b[0;;", CSI_SEQUENCE_LIMIT, b"\ry\r"; "oversize_control_tail")]
    #[test_case(b"\x1b[97;1;", 0, b"xy\r\x1b[Ay\r"; "short_no_escape_resync")]
    #[test_case(b"\x1b[0;;", CSI_SEQUENCE_LIMIT, b"xy\r\x1b[Ay\r"; "oversize_no_escape_resync")]
    fn malformed_associated_text_stays_quarantined_until_u(
        prefix: &[u8],
        padding: usize,
        malformed: &[u8],
    ) {
        let mut bytes = prefix.to_vec();
        bytes.extend(repeat_n(b'0', padding));
        for chunk_size in [1, 7, usize::MAX] {
            let mut parser = Parser::default();
            for chunk in bytes.chunks(chunk_size) {
                parser.advance(chunk, true);
                assert!(parser.next().is_none());
                assert!(parser.buffer.len() <= CSI_SEQUENCE_LIMIT);
            }
            for chunk in malformed.chunks(chunk_size) {
                parser.advance(chunk, false);
                parser.flush();
                assert!(parser.next().is_none());
                assert!(parser.buffer.len() <= CSI_SEQUENCE_LIMIT);
            }
            assert!(matches!(
                parser.discarding_csi,
                Some(CsiDiscard::AssociatedText)
            ));
            assert!(parser.buffer.is_empty());
            parser.advance(b"u", false);
            assert!(parser.next().is_none());
            assert!(parser.discarding_csi.is_none());
            parser.advance(b"z", false);
            assert_eq!(
                parser.collect::<Vec<_>>(),
                vec![InternalEvent::Event(Event::Key(KeyCode::Char('z').into()))],
            );
        }
    }

    #[test_case(b"\x1b[32;30;40M"; "rxvt_mouse")]
    #[test_case(b"\x1b[32;30;40;M"; "rxvt_mouse_trailing_separator")]
    #[test_case(b"\x1b[<0;20;10M"; "sgr_mouse")]
    #[test_case(b"\x1b[M0xy"; "normal_mouse")]
    #[test_case(b"\x1b[20;10R"; "cursor_position")]
    #[test_case(b"\x1b[1;2D"; "modified_arrow")]
    #[test_case(b"\x1b[5;1:3~"; "page_up_release")]
    fn associated_text_quarantine_preserves_other_csi(bytes: &[u8]) {
        let expected = parse_event(bytes, false).unwrap().unwrap();
        for chunk_size in [1, 7, usize::MAX] {
            let mut parser = Parser::default();
            for (index, chunk) in bytes.chunks(chunk_size).enumerate() {
                parser.advance(chunk, (index + 1) * chunk_size < bytes.len());
            }
            assert_eq!(parser.next(), Some(expected.clone()));
            parser.advance(b"z", false);
            assert_eq!(
                parser.collect::<Vec<_>>(),
                vec![InternalEvent::Event(Event::Key(KeyCode::Char('z').into()))],
            );
        }
    }

    #[cfg(feature = "bracketed-paste")]
    #[test_case(1; "single_bytes")]
    #[test_case(7; "chunks")]
    #[test_case(usize::MAX; "coalesced")]
    fn associated_text_quarantine_preserves_bracketed_paste(chunk_size: usize) {
        let text = "97;1;xy\r";
        let bytes = format!("\x1b[200~{text}\x1b[201~");
        let mut parser = Parser::default();
        for (index, chunk) in bytes.as_bytes().chunks(chunk_size).enumerate() {
            parser.advance(chunk, (index + 1) * chunk_size < bytes.len());
        }
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(Event::Paste(text.to_owned()))],
        );
    }

    #[test_case(0; "zero")]
    #[test_case(1; "disambiguate")]
    #[test_case(8; "all_keys")]
    #[test_case(16; "associated_text")]
    #[test_case(27; "requested_flags")]
    #[test_case(31; "all_flags")]
    fn keyboard_enhancement_flags_are_decimal(bits: u8) {
        let bytes = format!("\x1b[?{bits}u");
        assert_eq!(
            parse_event(bytes.as_bytes(), false).unwrap(),
            Some(InternalEvent::KeyboardEnhancementFlags(
                KeyboardEnhancementFlags::from_bits(bits).unwrap(),
            )),
        );
    }

    #[test_case(b"\x1b[?u"; "empty")]
    #[test_case(b"\x1b[?27;1u"; "extra_field")]
    #[test_case(b"\x1b[?27:1u"; "extra_subfield")]
    #[test_case(b"\x1b[?+27u"; "signed")]
    #[test_case(b"\x1b[?256u"; "overflow")]
    #[test_case(b"\x1b[?bad u"; "nonnumeric")]
    fn keyboard_enhancement_flags_reject_invalid_fields(bytes: &[u8]) {
        assert!(parse_event(bytes, false).is_err());
    }

    #[test_case(0, true; "at_limit")]
    #[test_case(1, false; "over_limit")]
    #[test_case(CSI_SEQUENCE_LIMIT, false; "oversize")]
    fn csi_u_size_limit(extra: usize, accepted: bool) {
        let mut bytes = b"\x1b[0;;".to_vec();
        let scalar_count = (CSI_SEQUENCE_LIMIT - bytes.len()) / 3;
        let padding = CSI_SEQUENCE_LIMIT - bytes.len() - scalar_count * 3 + extra;
        bytes.extend(repeat_n(b'0', padding));
        bytes.extend_from_slice(b"97");
        for _ in 1..scalar_count {
            bytes.extend_from_slice(b":97");
        }
        bytes.push(b'u');
        assert_eq!(bytes.len(), CSI_SEQUENCE_LIMIT + extra);
        assert_eq!(parse_event(&bytes, false).is_ok(), accepted);
        let mut parser = Parser::default();
        for byte in &bytes {
            parser.advance(&[*byte], true);
            assert!(parser.buffer.len() <= CSI_SEQUENCE_LIMIT);
        }
        if accepted {
            assert_eq!(
                parser.next(),
                Some(InternalEvent::Event(Event::KeyWithText {
                    key: KeyCode::Null.into(),
                    text: Some("a".repeat(scalar_count)),
                })),
            );
        }
        assert!(parser.next().is_none());
        parser.advance(b"z", false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(Event::Key(KeyCode::Char('z').into()))],
        );
    }

    #[cfg(feature = "bracketed-paste")]
    #[test]
    fn csi_limit_does_not_limit_bracketed_paste() {
        let text = "a".repeat(CSI_SEQUENCE_LIMIT * 2);
        let bytes = format!("\x1b[200~{text}\x1b[201~");
        let mut parser = Parser::default();
        parser.advance(bytes.as_bytes(), false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(Event::Paste(text))],
        );
    }

    #[test]
    fn test_esc_key() {
        assert_eq!(
            parse_event(b"\x1B", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Esc.into()))),
        );
    }

    #[test]
    fn test_possible_esc_sequence() {
        assert_eq!(parse_event(b"\x1B", true).unwrap(), None,);
    }

    #[test]
    fn test_alt_key() {
        assert_eq!(
            parse_event(b"\x1Bc", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::ALT
            )))),
        );
    }

    #[test]
    fn test_alt_shift() {
        assert_eq!(
            parse_event(b"\x1BH", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('H'),
                KeyModifiers::ALT | KeyModifiers::SHIFT
            )))),
        );
    }

    #[test]
    fn test_alt_ctrl() {
        assert_eq!(
            parse_event(b"\x1B\x14", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('t'),
                KeyModifiers::ALT | KeyModifiers::CONTROL
            )))),
        );
    }

    #[test]
    fn test_parse_event_subsequent_calls() {
        // The main purpose of this test is to check if we're passing
        // correct slice to other parse_ functions.

        // parse_csi_cursor_position
        assert_eq!(
            parse_event(b"\x1B[20;10R", false).unwrap(),
            Some(InternalEvent::CursorPosition(9, 19))
        );

        // parse_csi
        assert_eq!(
            parse_event(b"\x1B[D", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Left.into()))),
        );

        // parse_csi_modifier_key_code
        assert_eq!(
            parse_event(b"\x1B[2D", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::SHIFT
            ))))
        );

        // parse_csi_special_key_code
        assert_eq!(
            parse_event(b"\x1B[3~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Delete.into()))),
        );

        // parse_csi_bracketed_paste
        #[cfg(feature = "bracketed-paste")]
        assert_eq!(
            parse_event(b"\x1B[200~on and on and on\x1B[201~", false).unwrap(),
            Some(InternalEvent::Event(Event::Paste(
                "on and on and on".to_string()
            ))),
        );

        // parse_csi_rxvt_mouse
        assert_eq!(
            parse_event(b"\x1B[32;30;40;M", false).unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 29,
                row: 39,
                modifiers: KeyModifiers::empty(),
            })))
        );

        // parse_csi_normal_mouse
        assert_eq!(
            parse_event(b"\x1B[M0\x60\x70", false).unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 63,
                row: 79,
                modifiers: KeyModifiers::CONTROL,
            })))
        );

        // parse_csi_sgr_mouse
        assert_eq!(
            parse_event(b"\x1B[<0;20;10;M", false).unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );

        // parse_utf8_char
        assert_eq!(
            parse_event("Ž".as_bytes(), false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('Ž'),
                KeyModifiers::SHIFT
            )))),
        );
    }

    #[test]
    fn test_parse_event() {
        assert_eq!(
            parse_event(b"\t", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Tab.into()))),
        );
    }

    #[test]
    fn test_parse_csi_cursor_position() {
        assert_eq!(
            parse_csi_cursor_position(b"\x1B[20;10R").unwrap(),
            Some(InternalEvent::CursorPosition(9, 19))
        );
    }

    #[test]
    fn test_parse_csi() {
        assert_eq!(
            parse_csi(b"\x1B[D").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Left.into()))),
        );
    }

    #[test]
    fn test_parse_csi_modifier_key_code() {
        assert_eq!(
            parse_csi_modifier_key_code(b"\x1B[2D").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::SHIFT
            )))),
        );
    }

    #[test]
    fn test_parse_csi_special_key_code() {
        assert_eq!(
            parse_csi_special_key_code(b"\x1B[3~").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Delete.into()))),
        );
    }

    #[test]
    fn test_parse_csi_special_key_code_multiple_values_not_supported() {
        assert_eq!(
            parse_csi_special_key_code(b"\x1B[3;2~").unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Delete,
                KeyModifiers::SHIFT
            )))),
        );
    }

    #[cfg(feature = "bracketed-paste")]
    #[test]
    fn test_parse_csi_bracketed_paste() {
        //
        assert_eq!(
            parse_event(b"\x1B[200~o", false).unwrap(),
            None,
            "A partial bracketed paste isn't parsed"
        );
        assert_eq!(
            parse_event(b"\x1B[200~o\x1B[2D", false).unwrap(),
            None,
            "A partial bracketed paste containing another escape code isn't parsed"
        );
        assert_eq!(
            parse_event(b"\x1B[200~o\x1B[2D\x1B[201~", false).unwrap(),
            Some(InternalEvent::Event(Event::Paste("o\x1B[2D".to_string())))
        );
    }

    #[test]
    fn test_parse_csi_focus() {
        assert_eq!(
            parse_csi(b"\x1B[O").unwrap(),
            Some(InternalEvent::Event(Event::FocusLost))
        );
    }

    #[test]
    fn test_parse_csi_rxvt_mouse() {
        assert_eq!(
            parse_csi_rxvt_mouse(b"\x1B[32;30;40;M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 29,
                row: 39,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    #[test]
    fn test_parse_csi_normal_mouse() {
        assert_eq!(
            parse_csi_normal_mouse(b"\x1B[M0\x60\x70").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 63,
                row: 79,
                modifiers: KeyModifiers::CONTROL,
            })))
        );
    }

    // Regression: coord byte 32 (the protocol-encoded origin) used
    // to panic in debug (wrap to 65535 in release) because the
    // parser did `saturating_sub(32)` then `- 1`. Folded into a
    // single `saturating_sub(33)`; see the comment on the parser.
    #[test]
    fn test_parse_csi_normal_mouse_zero_coords_clamp() {
        assert_eq!(
            parse_csi_normal_mouse(b"\x1B[M\x20\x20\x20").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    // Pins the 1-indexed → 0-indexed mapping: byte 33 = column 1
    // on the wire → column 0 in the event; byte 34 on the row
    // axis → row 1.
    #[test]
    fn test_parse_csi_normal_mouse_one_is_zero_indexed() {
        assert_eq!(
            parse_csi_normal_mouse(b"\x1B[M\x20\x21\x22").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 1,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    // ESC [ M reaches this parser purely by byte pattern, so coord
    // bytes below the protocol floor (< 32) can arrive from pastes
    // containing terminal escape data, subprocess output emitting
    // VT100 DL (CSI M = Delete Line), or a garbled SGR-enable.
    // Must clamp to 0 rather than wrap or panic.
    #[test]
    fn test_parse_csi_normal_mouse_sub_protocol_bytes_clamp() {
        assert_eq!(
            parse_csi_normal_mouse(b"\x1B[M\x20\x10\x05").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    #[test]
    fn test_parse_csi_sgr_mouse() {
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;20;10;M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;20;10M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;20;10;m").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;20;10m").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 19,
                row: 9,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    // Regression: column or row of 0 in an SGR mouse sequence used
    // to panic in debug (wrap to 65535 in release) because the
    // parser unconditionally subtracted 1 from the wire value.
    #[test]
    fn test_parse_csi_sgr_mouse_zero_coords_clamp() {
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;0;0M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    // Pins the 1-indexed → 0-indexed mapping for the SGR parser:
    // wire value 1 lands at coordinate 0.
    #[test]
    fn test_parse_csi_sgr_mouse_one_is_zero_indexed() {
        assert_eq!(
            parse_csi_sgr_mouse(b"\x1B[<0;1;2M").unwrap(),
            Some(InternalEvent::Event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 1,
                modifiers: KeyModifiers::empty(),
            })))
        );
    }

    #[test]
    fn test_utf8() {
        // https://www.php.net/manual/en/reference.pcre.pattern.modifiers.php#54805

        // 'Valid ASCII' => "a",
        assert_eq!(parse_utf8_char(b"a").unwrap(), Some('a'),);

        // 'Valid 2 Octet Sequence' => "\xc3\xb1",
        assert_eq!(parse_utf8_char(&[0xC3, 0xB1]).unwrap(), Some('ñ'),);

        // 'Invalid 2 Octet Sequence' => "\xc3\x28",
        assert!(parse_utf8_char(&[0xC3, 0x28]).is_err());

        // 'Invalid Sequence Identifier' => "\xa0\xa1",
        assert!(parse_utf8_char(&[0xA0, 0xA1]).is_err());

        // 'Valid 3 Octet Sequence' => "\xe2\x82\xa1",
        assert_eq!(
            parse_utf8_char(&[0xE2, 0x81, 0xA1]).unwrap(),
            Some('\u{2061}'),
        );

        // 'Invalid 3 Octet Sequence (in 2nd Octet)' => "\xe2\x28\xa1",
        assert!(parse_utf8_char(&[0xE2, 0x28, 0xA1]).is_err());

        // 'Invalid 3 Octet Sequence (in 3rd Octet)' => "\xe2\x82\x28",
        assert!(parse_utf8_char(&[0xE2, 0x82, 0x28]).is_err());

        // 'Valid 4 Octet Sequence' => "\xf0\x90\x8c\xbc",
        assert_eq!(
            parse_utf8_char(&[0xF0, 0x90, 0x8C, 0xBC]).unwrap(),
            Some('𐌼'),
        );

        // 'Invalid 4 Octet Sequence (in 2nd Octet)' => "\xf0\x28\x8c\xbc",
        assert!(parse_utf8_char(&[0xF0, 0x28, 0x8C, 0xBC]).is_err());

        // 'Invalid 4 Octet Sequence (in 3rd Octet)' => "\xf0\x90\x28\xbc",
        assert!(parse_utf8_char(&[0xF0, 0x90, 0x28, 0xBC]).is_err());

        // 'Invalid 4 Octet Sequence (in 4th Octet)' => "\xf0\x28\x8c\x28",
        assert!(parse_utf8_char(&[0xF0, 0x28, 0x8C, 0x28]).is_err());
    }

    #[test]
    fn test_parse_char_event_lowercase() {
        assert_eq!(
            parse_event(b"c", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::empty()
            )))),
        );
    }

    #[test]
    fn test_parse_char_event_uppercase() {
        assert_eq!(
            parse_event(b"C", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('C'),
                KeyModifiers::SHIFT
            )))),
        );
    }

    #[test]
    fn test_parse_basic_csi_u_encoded_key_code() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::empty()
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;2u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::SHIFT
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;7u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::ALT | KeyModifiers::CONTROL
            )))),
        );
    }

    #[test]
    fn test_parse_basic_csi_u_encoded_key_code_special_keys() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[13u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::empty()
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[27u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::empty()
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57358u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::CapsLock,
                KeyModifiers::empty()
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57376u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::F(13),
                KeyModifiers::empty()
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57428u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Media(MediaKeyCode::Play),
                KeyModifiers::empty()
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57441u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Modifier(ModifierKeyCode::LeftShift),
                KeyModifiers::SHIFT,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_keypad_code() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57399u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Char('0'),
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                    KeyEventState::KEYPAD,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57419u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Up,
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                    KeyEventState::KEYPAD,
                )
            ))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_key_code_with_types() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;1u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind(
                    KeyCode::Char('a'),
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;1:1u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind(
                    KeyCode::Char('a'),
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;5:1u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind(
                    KeyCode::Char('a'),
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;1:2u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind(
                    KeyCode::Char('a'),
                    KeyModifiers::empty(),
                    KeyEventKind::Repeat,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;1:3u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind(
                    KeyCode::Char('a'),
                    KeyModifiers::empty(),
                    KeyEventKind::Release,
                )
            ))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_key_code_has_modifier_on_modifier_press() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57449u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind(
                    KeyCode::Modifier(ModifierKeyCode::RightAlt),
                    KeyModifiers::ALT,
                    KeyEventKind::Press,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57449;3:3u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind(
                    KeyCode::Modifier(ModifierKeyCode::RightAlt),
                    KeyModifiers::ALT,
                    KeyEventKind::Release,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57450u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Modifier(ModifierKeyCode::RightSuper),
                KeyModifiers::SUPER,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57451u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Modifier(ModifierKeyCode::RightHyper),
                KeyModifiers::HYPER,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[57452u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Modifier(ModifierKeyCode::RightMeta),
                KeyModifiers::META,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_key_code_with_extra_modifiers() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;9u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::SUPER
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;17u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::HYPER,
            )))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;33u").unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::META,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_u_encoded_key_code_with_extra_state() {
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[97;65u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Char('a'),
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                    KeyEventState::CAPS_LOCK,
                )
            ))),
        );
        assert_eq!(
            parse_csi_u_encoded_key_code(b"\x1B[49;129u").unwrap(),
            Some(InternalEvent::Event(key_without_text(
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Char('1'),
                    KeyModifiers::empty(),
                    KeyEventKind::Press,
                    KeyEventState::NUM_LOCK,
                )
            ))),
        );
    }

    #[test]
    fn test_parse_csi_u_with_shifted_keycode() {
        assert_eq!(
            parse_event(b"\x1B[57:40;4u", false).unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Char('9'),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
            )))),
        );
        assert_eq!(
            parse_event(b"\x1B[45:95;4u", false).unwrap(),
            Some(InternalEvent::Event(key_without_text(KeyEvent::new(
                KeyCode::Char('-'),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_special_key_code_with_types() {
        assert_eq!(
            parse_event(b"\x1B[;1:3B", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Down,
                KeyModifiers::empty(),
                KeyEventKind::Release,
            )))),
        );
        assert_eq!(
            parse_event(b"\x1B[1;1:3B", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Down,
                KeyModifiers::empty(),
                KeyEventKind::Release,
            )))),
        );
    }

    #[test]
    fn test_parse_csi_numbered_escape_code_with_types() {
        assert_eq!(
            parse_event(b"\x1B[5;1:3~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::PageUp,
                KeyModifiers::empty(),
                KeyEventKind::Release,
            )))),
        );
        assert_eq!(
            parse_event(b"\x1B[6;5:3~", false).unwrap(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::PageDown,
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            )))),
        );
    }

    #[test]
    fn test_decode_utf16_bmp_char() {
        let mut buf = None;
        // ASCII 'a'
        assert_eq!(decode_utf16_char(&mut buf, 0x0061), Some('a'));
        assert_eq!(buf, None);
        // CJK character U+4E16 '世'
        assert_eq!(decode_utf16_char(&mut buf, 0x4E16), Some('世'));
        assert_eq!(buf, None);
    }

    #[test]
    fn test_decode_utf16_surrogate_pair() {
        let mut buf = None;
        // U+1F600 '😀' = D83D DE00 in UTF-16
        assert_eq!(decode_utf16_char(&mut buf, 0xD83D), None);
        assert_eq!(buf, Some(0xD83D));
        assert_eq!(decode_utf16_char(&mut buf, 0xDE00), Some('😀'));
        assert_eq!(buf, None);
    }

    #[test]
    fn test_decode_utf16_orphaned_high_surrogate() {
        let mut buf = None;
        // High surrogate followed by another high surrogate
        assert_eq!(decode_utf16_char(&mut buf, 0xD800), None);
        assert_eq!(buf, Some(0xD800));
        // Another high replaces the buffered one
        assert_eq!(decode_utf16_char(&mut buf, 0xD801), None);
        assert_eq!(buf, Some(0xD801));
        // BMP char clears the orphaned high surrogate
        assert_eq!(decode_utf16_char(&mut buf, 0x0041), Some('A'));
        assert_eq!(buf, None);
    }

    #[test]
    fn test_decode_utf16_orphaned_low_surrogate() {
        let mut buf = None;
        // Low surrogate without preceding high
        assert_eq!(decode_utf16_char(&mut buf, 0xDC00), None);
        assert_eq!(buf, None);
    }
}

//
// Following `Parser` structure exists for two reasons:
//
//  * mimic anes Parser interface
//  * move the advancing, parsing, ... stuff out of the `try_read` method
//
#[derive(Debug)]
enum CsiDiscard {
    FinalByte,
    AssociatedText,
}

impl CsiDiscard {
    fn terminated(&self, byte: u8) -> bool {
        match self {
            Self::FinalByte => (b'@'..=b'~').contains(&byte),
            Self::AssociatedText => byte == b'u',
        }
    }
}

#[derive(Debug)]
pub(crate) struct Parser {
    buffer: Vec<u8>,
    internal_events: VecDeque<InternalEvent>,
    discarding_osc: bool,
    discarding_csi: Option<CsiDiscard>,
    program_status_query: bool,
    terminal_query: bool,
    graphics_query: bool,
    graphics_query_bytes: usize,
    apc_deadline: Option<Instant>,
}

impl Default for Parser {
    fn default() -> Self {
        Parser {
            // This buffer is used for -> 1 <- ANSI escape sequence. Are we
            // aware of any ANSI escape sequence that is bigger? Can we make
            // it smaller?
            //
            // Probably not worth spending more time on this as "there's a plan"
            // to use the anes crate parser.
            buffer: Vec::with_capacity(256),
            // TTY_BUFFER_SIZE is 1_024 bytes. How many ANSI escape sequences can
            // fit? What is an average sequence length? Let's guess here
            // and say that the average ANSI escape sequence length is 8 bytes. Thus
            // the buffer size should be 1024/8=128 to avoid additional allocations
            // when processing large amounts of data.
            //
            // There's no need to make it bigger, because when you look at the `try_read`
            // method implementation, all events are consumed before the next TTY_BUFFER
            // is processed -> events pushed.
            internal_events: VecDeque::with_capacity(128),
            discarding_osc: false,
            discarding_csi: None,
            program_status_query: false,
            terminal_query: false,
            graphics_query: false,
            graphics_query_bytes: 0,
            apc_deadline: None,
        }
    }
}

impl Parser {
    #[cfg(unix)]
    pub(crate) fn set_terminal_query(&mut self, enabled: bool) {
        self.terminal_query = enabled;
        if !enabled {
            if TERMINAL_STRING_PREFIXES
                .iter()
                .any(|prefix| self.buffer.starts_with(prefix))
            {
                self.buffer.clear();
                self.discarding_osc = false;
            } else if self.buffer.starts_with(b"\x1b]") || self.buffer.starts_with(b"\x1bP") {
                let buffered = mem::take(&mut self.buffer);
                self.advance(&buffered, false);
            }
            if let Some(event) = self.flush_buffer() {
                self.internal_events.push_back(event);
            }
        }
    }

    #[cfg(unix)]
    pub(crate) fn set_program_status_query(&mut self, enabled: bool) {
        self.program_status_query = enabled;
        if !enabled {
            if self.buffer.starts_with(b"\x1b]") && self.buffer.len() > 2 {
                self.buffer.clear();
            }
            if self.apc_deadline.is_none() {
                self.discarding_osc = false;
            }
            self.flush();
        }
    }

    #[cfg(unix)]
    pub(crate) fn set_graphics_query(&mut self, enabled: bool) {
        self.graphics_query = enabled;
        self.graphics_query_bytes = 0;
        if !enabled {
            self.internal_events.retain(|event| {
                !matches!(
                    event,
                    InternalEvent::KittyGraphicsReply(..)
                        | InternalEvent::CellSize(..)
                        | InternalEvent::GraphicsQueryLimit
                )
            });
            self.flush();
        }
    }

    /// Bytes held as the start of a terminal string that the latest byte turned
    /// into something else were typed: the Alt key, then the held text. The latest
    /// byte stays buffered to parse on its own.
    fn release_diverged_string_prefix(&mut self) {
        let Some((latest, held)) = self.buffer.split_last() else {
            return;
        };
        let prefixes = iter::once(&HOST_MESSAGE_PREFIX).chain(
            TERMINAL_STRING_PREFIXES
                .iter()
                .filter(|_| self.terminal_query),
        );
        if held.len() < 2
            || !prefixes
                .clone()
                .any(|prefix| held.len() < prefix.len() && prefix.starts_with(held))
            || prefixes
                .clone()
                .any(|prefix| prefix.starts_with(&self.buffer))
        {
            return;
        }
        let latest = *latest;
        if let Ok(Some(event)) = parse_event(&held[..2], false) {
            self.internal_events.push_back(event);
        }
        for digit in &held[2..] {
            self.internal_events
                .push_back(InternalEvent::Event(Event::Key(
                    KeyCode::Char(char::from(*digit)).into(),
                )));
        }
        self.buffer.clear();
        self.buffer.push(latest);
    }

    pub(crate) fn advance(&mut self, buffer: &[u8], more: bool) {
        self.advance_at(buffer, more, Instant::now());
    }

    pub(crate) fn poll_timeout(&self, timeout: Option<Duration>) -> Option<Duration> {
        match self.apc_deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                Some(timeout.map_or(remaining, |timeout| timeout.min(remaining)))
            }
            None => timeout,
        }
    }

    fn expire_apc(&mut self, now: Instant) {
        // The fixed deadline also covers discard mode: a missing ST must not
        // capture subsequent typing forever, even if bytes keep arriving.
        if self.apc_deadline.is_some_and(|deadline| now >= deadline) {
            if self.buffer == b"\x1b_" {
                self.internal_events
                    .push_back(InternalEvent::Event(Event::Key(KeyEvent::new(
                        KeyCode::Char('_'),
                        KeyModifiers::ALT,
                    ))));
            }
            self.buffer.clear();
            self.discarding_osc = false;
            self.apc_deadline = None;
        }
    }

    fn advance_at(&mut self, buffer: &[u8], more: bool, now: Instant) {
        self.expire_apc(now);
        for (idx, byte) in buffer.iter().enumerate() {
            let more = idx + 1 < buffer.len() || more;

            if self.graphics_query {
                self.graphics_query_bytes = self.graphics_query_bytes.saturating_add(1);
                if self.graphics_query_bytes == GRAPHICS_QUERY_BYTE_LIMIT {
                    self.internal_events
                        .push_back(InternalEvent::GraphicsQueryLimit);
                }
            }

            if let Some(discard) = &self.discarding_csi {
                if discard.terminated(*byte) {
                    self.discarding_csi = None;
                }
                continue;
            }

            self.buffer.push(*byte);

            if self.buffer.starts_with(b"\x1b[")
                && self.buffer.len() > CSI_SEQUENCE_LIMIT
                && !self.buffer.starts_with(b"\x1b[200~")
            {
                let discard = if csi_has_associated_text(&self.buffer) {
                    CsiDiscard::AssociatedText
                } else {
                    CsiDiscard::FinalByte
                };
                self.discarding_csi = (!discard.terminated(*byte)).then_some(discard);
                self.buffer.clear();
                continue;
            }

            if !self.program_status_query {
                self.release_diverged_string_prefix();
            }
            if self.terminal_query
                && self.buffer.len() >= 2
                && TERMINAL_STRING_PREFIXES.iter().any(|prefix| {
                    self.buffer.len() < prefix.len() && prefix.starts_with(&self.buffer)
                })
            {
                continue;
            }
            if !self.graphics_query
                && self.buffer.len() == KITTY_GRAPHICS_REPLY_PREFIX.len()
                && self.buffer.starts_with(b"\x1b_")
                && *byte != b'G'
            {
                self.internal_events
                    .push_back(InternalEvent::Event(Event::Key(KeyEvent::new(
                        KeyCode::Char('_'),
                        KeyModifiers::ALT,
                    ))));
                self.buffer.clear();
                self.buffer.push(*byte);
                self.apc_deadline = None;
            }
            let host_message = self.buffer.starts_with(HOST_MESSAGE_PREFIX);
            if !host_message && host_message_pending(&self.buffer, more) {
                continue;
            }
            let osc_reply =
                !host_message && self.program_status_query && self.buffer.starts_with(b"\x1b]");
            let terminal_prefix = TERMINAL_STRING_PREFIXES
                .iter()
                .find(|prefix| self.terminal_query && self.buffer.starts_with(prefix));
            if self.buffer == b"\x1b_" {
                self.apc_deadline.get_or_insert(now + APC_RECOVERY_TIMEOUT);
                continue;
            }
            let apc_reply = (self.graphics_query && self.buffer.starts_with(b"\x1b_"))
                || self.buffer.starts_with(KITTY_GRAPHICS_REPLY_PREFIX);
            if (host_message || osc_reply || apc_reply || terminal_prefix.is_some())
                && (self.discarding_osc || self.buffer.len() > OSC_SEQUENCE_LIMIT)
            {
                self.discarding_osc = if apc_reply || self.buffer.starts_with(b"\x1bP") {
                    !self.buffer.ends_with(b"\x1b\\")
                } else {
                    !osc_terminated(&self.buffer)
                };
                if self.discarding_osc {
                    self.buffer.truncate(if host_message {
                        HOST_MESSAGE_PREFIX.len()
                    } else if let Some(prefix) = terminal_prefix {
                        prefix.len()
                    } else if apc_reply {
                        KITTY_GRAPHICS_REPLY_PREFIX.len()
                    } else {
                        2
                    });
                    self.buffer.push(*byte);
                } else {
                    self.buffer.clear();
                    if apc_reply {
                        self.apc_deadline = None;
                    }
                }
                continue;
            }

            let event = if host_message {
                parse_host_message(&self.buffer)
            } else if terminal_prefix.is_some() {
                let ended = if self.buffer.starts_with(b"\x1b]") {
                    osc_terminated(&self.buffer)
                } else {
                    self.buffer.ends_with(b"\x1b\\")
                };
                Ok(ended.then(|| InternalEvent::TerminalReply(self.buffer.clone())))
            } else if self.terminal_query
                && self.buffer.ends_with(b"t")
                && (self.buffer.starts_with(b"\x1b[4;") || self.buffer.starts_with(b"\x1b[6;"))
            {
                Ok(Some(InternalEvent::TerminalReply(self.buffer.clone())))
            } else if osc_reply {
                parse_osc(&self.buffer)
            } else if apc_reply {
                parse_apc(&self.buffer)
            } else {
                parse_event(
                    &self.buffer,
                    more || self.program_status_query || self.graphics_query || self.terminal_query,
                )
            };
            match event {
                Ok(None) => {}
                _ if *byte != b'u'
                    && csi_has_associated_text(&self.buffer)
                    && !matches!(
                        &event,
                        Ok(Some(
                            InternalEvent::Event(Event::Mouse(_))
                                | InternalEvent::CellSize(..)
                                | InternalEvent::TerminalReply(_)
                        ))
                    ) =>
                {
                    self.discarding_csi = Some(CsiDiscard::AssociatedText);
                    self.buffer.clear();
                }
                Ok(Some(mut ie)) => {
                    if self.terminal_query
                        && matches!(ie, InternalEvent::Event(Event::ColorSchemeChanged(_)))
                    {
                        ie = InternalEvent::TerminalReply(self.buffer.clone());
                    }
                    if self.graphics_query
                        || !matches!(
                            ie,
                            InternalEvent::KittyGraphicsReply(..) | InternalEvent::CellSize(..)
                        )
                    {
                        self.internal_events.push_back(ie);
                    }
                    self.buffer.clear();
                    self.apc_deadline = None;
                }
                Err(_) => {
                    // Event can't be parsed (not enough parameters, parameter is not a number, ...).
                    // Clear the buffer and continue with another sequence.
                    self.buffer.clear();
                    self.apc_deadline = None;
                }
            }
        }
    }

    /// Push a non-ANSI event directly into the event queue.
    /// Used by the Windows hybrid source for events that bypass ANSI parsing.
    #[allow(dead_code)]
    pub(crate) fn push_event(&mut self, event: InternalEvent) {
        self.internal_events.push_back(event);
    }

    /// Attempt to emit any buffered bytes as a complete event with `more=false`.
    ///
    /// Call this after processing a batch that contained no VT key bytes to prevent
    /// a lone ESC from being held indefinitely when the only pending console records
    /// are non-key events (mouse, focus, resize).  The emitted event is prepended to
    /// the queue so that temporal ordering is preserved: the ESC key press happened
    /// before the interleaved mouse/focus events that caused the delay.
    ///
    /// If `parse_event` still returns `Ok(None)` with `more=false` (genuinely
    /// incomplete multi-byte sequence such as `ESC [`), the buffer is left intact so
    /// the remaining bytes can be completed by subsequent input.
    #[allow(dead_code)]
    pub(crate) fn flush(&mut self) {
        if let Some(event) = self.flush_buffer() {
            self.internal_events.push_front(event);
        }
    }

    fn flush_buffer(&mut self) -> Option<InternalEvent> {
        if self.apc_deadline.is_some() {
            return None;
        }
        if self.buffer.is_empty() || self.buffer.starts_with(HOST_MESSAGE_PREFIX) {
            return None;
        }
        match parse_event(&self.buffer, false) {
            Ok(Some(ie)) => {
                self.buffer.clear();
                Some(ie)
            }
            Ok(None) => {
                // The sequence is genuinely incomplete even without more input (e.g.
                // ESC + [ mid-CSI).  Leave the buffer alone; the next VT advance
                // will continue accumulating bytes.
                None
            }
            Err(_) => {
                self.buffer.clear();
                None
            }
        }
    }
}

impl Iterator for Parser {
    type Item = InternalEvent;

    fn next(&mut self) -> Option<Self::Item> {
        if self.apc_deadline.is_some() {
            self.expire_apc(Instant::now());
        }
        self.internal_events.pop_front()
    }
}

/// Decode a UTF-16 code unit, handling surrogate pairs via `surrogate_buffer`.
///
/// Returns `Some(char)` for BMP characters and completed surrogate pairs.
/// Returns `None` when a high surrogate is buffered (waiting for its low half)
/// or when an orphaned low surrogate is encountered.
#[allow(dead_code)]
pub(crate) fn decode_utf16_char(surrogate_buffer: &mut Option<u16>, utf16: u16) -> Option<char> {
    if (0xD800..=0xDBFF).contains(&utf16) {
        // High surrogate — store and wait for low surrogate
        *surrogate_buffer = Some(utf16);
        None
    } else if (0xDC00..=0xDFFF).contains(&utf16) {
        // Low surrogate — combine with stored high surrogate
        if let Some(high) = surrogate_buffer.take() {
            std::char::decode_utf16([high, utf16]).next()?.ok()
        } else {
            None
        }
    } else {
        *surrogate_buffer = None;
        std::char::from_u32(utf16 as u32)
    }
}

#[cfg(test)]
mod color_scheme_tests {
    use super::{Parser, parse_csi};
    use crate::event::{ColorScheme, Event, KeyCode, internal::InternalEvent};
    use test_case::test_case;

    const DARK_REPORT: &[u8] = b"\x1b[?997;1n";
    const LIGHT_REPORT: &[u8] = b"\x1b[?997;2n";

    #[cfg(unix)]
    #[test]
    fn terminal_query_keeps_trailing_escape_after_queued_input() {
        let mut parser = Parser::default();
        parser.set_terminal_query(true);
        parser.advance(b"a\x1b", false);
        parser.set_terminal_query(false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![
                InternalEvent::Event(Event::Key(KeyCode::Char('a').into())),
                InternalEvent::Event(Event::Key(KeyCode::Esc.into())),
            ]
        );
    }

    #[cfg(unix)]
    #[test_case(b"\xe7", b"\x95\x8c", Event::Key(KeyCode::Char('界').into()); "utf8")]
    #[test_case(b"\x1b[", b"D", Event::Key(KeyCode::Left.into()); "arrow")]
    fn terminal_query_keeps_partial_keys(before: &[u8], after: &[u8], expected: Event) {
        let mut parser = Parser::default();
        parser.set_terminal_query(true);
        parser.advance(before, false);
        parser.set_terminal_query(false);
        parser.advance(after, false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(expected)]
        );
    }

    #[cfg(all(unix, feature = "bracketed-paste"))]
    #[test]
    fn terminal_query_keeps_an_unfinished_paste() {
        let mut parser = Parser::default();
        parser.set_terminal_query(true);
        parser.advance(b"\x1b[200~first", false);
        parser.set_terminal_query(false);
        parser.advance(b" second\x1b[201~", false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(Event::Paste("first second".into()))]
        );
    }

    #[cfg(unix)]
    #[test_case(b"\x1b]11x"; "diverged_osc")]
    #[test_case(b"\x1bP1$x"; "diverged_dcs")]
    #[test_case(b"\x1b]1"; "incomplete_osc_prefix")]
    #[test_case(b"\x1bP1$"; "incomplete_dcs_prefix")]
    fn terminal_query_releases_non_reply_prefixes(input: &[u8]) {
        let mut ordinary = Parser::default();
        ordinary.advance(input, false);
        let mut probing = Parser::default();
        probing.set_terminal_query(true);
        for byte in input {
            probing.advance(&[*byte], false);
        }
        probing.set_terminal_query(false);
        assert_eq!(probing.collect::<Vec<_>>(), ordinary.collect::<Vec<_>>());
    }

    #[test_case(DARK_REPORT, ColorScheme::Dark; "dark")]
    #[test_case(LIGHT_REPORT, ColorScheme::Light; "light")]
    fn color_scheme_report(report: &[u8], scheme: ColorScheme) {
        let expected = Some(InternalEvent::Event(Event::ColorSchemeChanged(scheme)));
        assert_eq!(parse_csi(report).unwrap(), expected);
        for split in 1..report.len() {
            let mut parser = Parser::default();
            parser.advance(&report[..split], split == 1);
            assert_eq!(parser.next(), None);
            if split > 1 {
                parser.flush();
                assert_eq!(parser.next(), None);
            }
            parser.advance(&report[split..], false);
            assert_eq!(parser.next(), expected);
            assert_eq!(parser.next(), None);
        }
    }

    #[test_case(b"\x1b[?997;0n"; "unknown_scheme")]
    #[test_case(b"\x1b[?997;3n"; "unsupported_scheme")]
    #[test_case(b"\x1b[?997n"; "missing_separator")]
    #[test_case(b"\x1b[?997;n"; "missing_scheme")]
    #[test_case(b"\x1b[?997;1;2n"; "extra_parameter")]
    #[test_case(b"\x1b[?997;01n"; "leading_zero")]
    #[test_case(b"\x1b[?997;-1n"; "negative_scheme")]
    #[test_case(b"\x1b[?997;1$n"; "intermediate_byte")]
    #[test_case(b"\x1b[?996;1n"; "unknown_report")]
    #[test_case(b"\x1b[?997;1~"; "unknown_final_byte")]
    fn invalid_report_preserves_following_input(report: &[u8]) {
        assert!(parse_csi(report).is_err());
        let input = [report, b"a", LIGHT_REPORT, b"\x1b[D"].concat();
        let expected = vec![
            InternalEvent::Event(Event::Key(KeyCode::Char('a').into())),
            InternalEvent::Event(Event::ColorSchemeChanged(ColorScheme::Light)),
            InternalEvent::Event(Event::Key(KeyCode::Left.into())),
        ];
        for split in 0..=input.len() {
            let mut parser = Parser::default();
            parser.advance(&input[..split], true);
            parser.advance(&input[split..], false);
            assert_eq!(parser.collect::<Vec<_>>(), expected);
        }
    }

    #[cfg(feature = "bracketed-paste")]
    #[test_case(1; "byte_at_a_time")]
    #[test_case(4; "fragmented")]
    #[test_case(usize::MAX; "coalesced")]
    fn reports_with_keyboard_and_paste(chunk_size: usize) {
        let input = [
            b"a".as_slice(),
            DARK_REPORT,
            b"\x1b[D\x1b[200~pasted\n",
            LIGHT_REPORT,
            b"\x1b[201~",
            LIGHT_REPORT,
            b"z",
        ]
        .concat();
        let mut parser = Parser::default();
        for chunk in input.chunks(chunk_size) {
            parser.advance(chunk, true);
        }
        parser.flush();
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![
                InternalEvent::Event(Event::Key(KeyCode::Char('a').into())),
                InternalEvent::Event(Event::ColorSchemeChanged(ColorScheme::Dark)),
                InternalEvent::Event(Event::Key(KeyCode::Left.into())),
                InternalEvent::Event(Event::Paste("pasted\n\x1b[?997;2n".into())),
                InternalEvent::Event(Event::ColorSchemeChanged(ColorScheme::Light)),
                InternalEvent::Event(Event::Key(KeyCode::Char('z').into())),
            ]
        );
    }
}

#[cfg(test)]
mod parser_flush_tests {
    use super::*;
    use crate::event::{Event, KeyCode};

    fn esc_event() -> InternalEvent {
        InternalEvent::Event(Event::Key(KeyCode::Esc.into()))
    }

    fn focus_gained_event() -> InternalEvent {
        InternalEvent::Event(Event::FocusGained)
    }

    // Case 1: lone ESC held with more=true is emitted by flush().
    #[test]
    fn test_flush_emits_lone_esc() {
        let mut p = Parser::default();
        p.advance(b"\x1B", true); // held: more=true
        assert!(p.next().is_none(), "ESC must not be emitted before flush");
        p.flush();
        assert_eq!(p.next(), Some(esc_event()));
    }

    // Case 2: ESC + non-VT event (same batch) — flush puts ESC before the non-VT event.
    #[test]
    fn test_flush_esc_before_non_vt_event() {
        let mut p = Parser::default();
        p.advance(b"\x1B", true); // held
        p.push_event(focus_gained_event()); // simulates a non-VT record processed later
        p.flush(); // should prepend ESC
        assert_eq!(
            p.next(),
            Some(esc_event()),
            "ESC must appear before FocusGained"
        );
        assert_eq!(p.next(), Some(focus_gained_event()));
        assert!(p.next().is_none());
    }

    // Case 3: ESC + '[' (partial CSI) must NOT be flushed — it's genuinely incomplete.
    #[test]
    fn test_flush_preserves_incomplete_csi() {
        let mut p = Parser::default();
        p.advance(b"\x1B[", true); // CSI intro, incomplete
        p.flush(); // must not emit anything
        assert!(
            p.next().is_none(),
            "incomplete CSI must stay buffered after flush"
        );
    }

    // flush() on empty buffer is a no-op (must not panic).
    #[test]
    fn test_flush_empty_buffer_is_noop() {
        let mut p = Parser::default();
        p.flush();
        assert!(p.next().is_none());
    }
}

#[cfg(all(test, unix))]
mod kitty_graphics_tests {
    use super::{
        APC_RECOVERY_TIMEOUT, GRAPHICS_QUERY_BYTE_LIMIT, OSC_SEQUENCE_LIMIT, Parser, parse_apc,
    };
    use crate::event::{Event, KeyCode, KeyEvent, KeyModifiers, internal::InternalEvent};
    use std::time::Instant;
    use test_case::test_case;

    const OK: &[u8] = b"\x1b_Gi=31;OK\x1b\\";

    #[test_case(OK, true; "ok")]
    #[test_case(b"\x1b_Gi=31,p=2;OK\x1b\\", true; "extra_keys")]
    #[test_case(b"\x1b_Gi=31;ENOENT:no such image\x1b\\", false; "error")]
    fn complete_reply_survives_every_split(reply: &[u8], ok: bool) {
        let expected = Some(InternalEvent::KittyGraphicsReply(31, ok));
        assert_eq!(parse_apc(reply).unwrap(), expected);
        for split in 1..reply.len() {
            let mut parser = Parser::default();
            parser.set_graphics_query(true);
            parser.advance(&reply[..split], false);
            assert_eq!(parser.next(), None);
            parser.advance(&reply[split..], false);
            assert_eq!(parser.next(), expected);
            assert_eq!(parser.next(), None);
        }
    }

    #[test_case(b"\x1b_Gi=31\x1b\\"; "missing_message")]
    #[test_case(b"\x1b_Xi=31;OK\x1b\\"; "not_graphics")]
    #[test_case(b"\x1b_Gi=31;\x1b[31mOK\x1b\\"; "embedded_escape")]
    #[test_case(b"\x1b_G;OK\x1b\\"; "missing_id")]
    #[test_case(b"\x1b_Gi=0;OK\x1b\\"; "zero_id")]
    #[test_case(b"\x1b_Gi=31,i=32;OK\x1b\\"; "duplicate_id")]
    #[test_case(b"\x1b_Gi=+31;OK\x1b\\"; "signed_id")]
    #[test_case(b"\x1b_Gi=4294967296;OK\x1b\\"; "overflow_id")]
    #[test_case(b"\x1b_Gi=31;\x07OK\x1b\\"; "control_in_message")]
    fn malformed_reply_never_becomes_input(reply: &[u8]) {
        assert!(parse_apc(reply).is_err());
        let mut parser = Parser::default();
        parser.set_graphics_query(true);
        parser.advance(&[reply, b"a", OK].concat(), false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![
                InternalEvent::Event(Event::Key(KeyCode::Char('a').into())),
                InternalEvent::KittyGraphicsReply(31, true),
            ]
        );
    }

    #[test_case(false; "partial_reply")]
    #[test_case(true; "oversized_reply")]
    fn unterminated_reply_has_a_fixed_recovery_deadline(oversized: bool) {
        let mut parser = Parser::default();
        let now = Instant::now();
        parser.set_graphics_query(true);
        parser.advance_at(b"\x1b_Gi=31;O", false, now);
        if oversized {
            parser.advance_at(&vec![b'x'; OSC_SEQUENCE_LIMIT], false, now);
        }
        parser.set_graphics_query(false);
        parser.advance_at(b"more", false, now + APC_RECOVERY_TIMEOUT / 2);
        assert_eq!(parser.next(), None);
        assert!(parser.buffer.len() <= OSC_SEQUENCE_LIMIT);
        parser.advance_at(b"a", false, now + APC_RECOVERY_TIMEOUT);
        assert_eq!(
            parser.next(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Char('a').into())))
        );
    }

    #[test]
    fn oversized_reply_is_discarded_without_leaking_tail() {
        let mut parser = Parser::default();
        parser.set_graphics_query(true);
        parser.advance(b"\x1b_Gi=31;", false);
        parser.advance(&vec![b'x'; OSC_SEQUENCE_LIMIT], false);
        parser.advance(b"\x1b\\z", false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(Event::Key(KeyCode::Char('z').into()))]
        );
    }

    #[test]
    fn bare_alt_underscore_is_released_after_prefix_grace() {
        let mut parser = Parser::default();
        let now = Instant::now();
        parser.advance_at(b"\x1b_", false, now);
        assert_eq!(parser.next(), None);
        parser.advance_at(b"", false, now + APC_RECOVERY_TIMEOUT);
        assert_eq!(
            parser.next(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('_'),
                KeyModifiers::ALT
            ))))
        );
    }

    #[test_case(false; "query_disabled")]
    #[test_case(true; "timeout_between_chunks")]
    fn late_replies_preserve_every_prefix_split(timeout_between: bool) {
        for split in 2..OK.len() {
            let now = Instant::now();
            let mut parser = Parser::default();
            if timeout_between {
                parser.set_graphics_query(true);
            }
            parser.advance_at(&OK[..split], false, now);
            if timeout_between {
                parser.set_graphics_query(false);
            }
            parser.flush();
            assert_eq!(parser.next(), None, "split {split}");
            parser.advance_at(&OK[split..], false, now);
            parser.advance_at(b"z", false, now);
            assert_eq!(
                parser.collect::<Vec<_>>(),
                vec![InternalEvent::Event(Event::Key(KeyCode::Char('z').into()))],
                "split {split}"
            );
        }
    }

    #[test]
    fn late_reply_split_after_escape_uses_pending_input_contract() {
        let mut parser = Parser::default();
        parser.advance(&OK[..1], true);
        parser.advance(&OK[1..], false);
        assert_eq!(parser.next(), None);
    }

    #[test]
    fn oversized_reply_discard_survives_query_timeout() {
        let mut parser = Parser::default();
        parser.set_graphics_query(true);
        parser.advance(b"\x1b_Gi=31;", false);
        parser.advance(&vec![b'x'; OSC_SEQUENCE_LIMIT], false);
        parser.set_graphics_query(false);
        parser.advance(b"tail\x1b", false);
        parser.advance(b"\\z", false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(Event::Key(KeyCode::Char('z').into()))]
        );
    }

    #[test]
    fn alt_underscore_followed_by_typing_is_preserved() {
        let mut parser = Parser::default();
        parser.advance(b"\x1b_x", false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![
                InternalEvent::Event(Event::Key(KeyEvent::new(
                    KeyCode::Char('_'),
                    KeyModifiers::ALT
                ))),
                InternalEvent::Event(Event::Key(KeyCode::Char('x').into())),
            ]
        );
    }

    #[test_case(b"\x1b[6;20;10t", Some((10, 20)); "cell_size")]
    #[test_case(b"\x1b[6;0;10t", None; "zero_height")]
    #[test_case(b"\x1b[6;20;0t", None; "zero_width")]
    #[test_case(b"\x1b[6;20;65536t", None; "overflow")]
    #[test_case(b"\x1b[6;20;10;1t", None; "extra_field")]
    #[test_case(b"\x1b[4;800;600t", None; "window_is_not_cell")]
    fn cell_size_reports_are_strict(reply: &[u8], expected: Option<(u16, u16)>) {
        for split in 1..reply.len() {
            let mut parser = Parser::default();
            parser.set_graphics_query(true);
            parser.advance(&reply[..split], false);
            parser.advance(&reply[split..], false);
            assert_eq!(
                parser.next(),
                expected.map(|(width, height)| InternalEvent::CellSize(width, height))
            );
            assert_eq!(parser.next(), None);
        }
    }

    #[test]
    fn late_coalesced_graphics_and_size_reports_are_not_keys() {
        let mut parser = Parser::default();
        parser.advance(&[OK, b"\x1b[6;20;10tz"].concat(), false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(Event::Key(KeyCode::Char('z').into()))]
        );
    }

    #[cfg(feature = "bracketed-paste")]
    #[test]
    fn query_byte_budget_preserves_incomplete_paste() {
        let mut parser = Parser::default();
        parser.set_graphics_query(true);
        parser.advance(b"\x1b[200~", false);
        let text = vec![b'a'; GRAPHICS_QUERY_BYTE_LIMIT];
        parser.advance(&text, false);
        assert_eq!(parser.next(), Some(InternalEvent::GraphicsQueryLimit));
        parser.set_graphics_query(false);
        parser.advance(b"\x1b[201~", false);
        assert_eq!(
            parser.next(),
            Some(InternalEvent::Event(Event::Paste(
                String::from_utf8(text).unwrap()
            )))
        );
        assert_eq!(parser.next(), None);
    }
}

#[cfg(test)]
mod host_message_tests {
    use super::{HOST_MESSAGE_PREFIX, OSC_SEQUENCE_LIMIT, Parser};
    use crate::event::{Event, KeyCode, KeyEvent, KeyModifiers, internal::InternalEvent};
    use test_case::test_case;

    const TEXT: &str = r#"{"openSubagent":"toolu_01"}"#;

    fn message() -> InternalEvent {
        InternalEvent::Event(Event::HostMessage(TEXT.to_owned()))
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> InternalEvent {
        InternalEvent::Event(Event::Key(KeyEvent::new(code, modifiers)))
    }

    fn typed(text: &str) -> Vec<InternalEvent> {
        text.chars()
            .map(|char| key(KeyCode::Char(char), KeyModifiers::NONE))
            .collect()
    }

    fn parsed(chunks: &[&[u8]]) -> Vec<InternalEvent> {
        let mut parser = Parser::default();
        for chunk in chunks {
            parser.advance(chunk, false);
        }
        parser.collect()
    }

    #[test_case(b"\x07"; "bel")]
    #[test_case(b"\x1b\\"; "st")]
    fn a_message_between_keys_is_one_event(terminator: &[u8]) {
        let input = [b"a", HOST_MESSAGE_PREFIX, TEXT.as_bytes(), terminator, b"b"].concat();

        assert_eq!(
            parsed(&[&input]),
            [typed("a"), vec![message()], typed("b")].concat()
        );
    }

    #[test]
    fn a_message_survives_every_split_after_its_prefix() {
        let input = [HOST_MESSAGE_PREFIX, TEXT.as_bytes(), b"\x07"].concat();
        for split in HOST_MESSAGE_PREFIX.len()..input.len() {
            assert_eq!(
                parsed(&[&input[..split], &input[split..]]),
                vec![message()],
                "split at {split}"
            );
        }
    }

    #[test_case(b"\x1b]"; "alone")]
    #[test_case(b"\x1b]9"; "with_a_digit")]
    fn alt_bracket_followed_by_typing_stays_typing(start: &[u8]) {
        let input = [start, b"x"].concat();

        assert_eq!(
            parsed(&[&input]),
            [
                vec![key(KeyCode::Char(']'), KeyModifiers::ALT)],
                typed(&String::from_utf8_lossy(&start[2..])),
                typed("x"),
            ]
            .concat()
        );
    }

    #[test]
    fn a_lone_alt_bracket_is_a_key() {
        assert_eq!(
            parsed(&[b"\x1b]"]),
            vec![key(KeyCode::Char(']'), KeyModifiers::ALT)]
        );
    }

    #[test_case(b"\xff\xfe"; "not_utf8")]
    #[test_case(b"a\x1bb"; "control_byte")]
    fn a_malformed_message_is_dropped(text: &[u8]) {
        let input = [HOST_MESSAGE_PREFIX, text, b"\x07z"].concat();

        assert_eq!(parsed(&[&input]), typed("z"));
    }

    #[test]
    fn an_oversized_message_is_dropped_without_leaking_its_tail() {
        let input = [
            HOST_MESSAGE_PREFIX,
            &vec![b'x'; OSC_SEQUENCE_LIMIT],
            b"\x07z",
        ]
        .concat();

        assert_eq!(parsed(&[&input]), typed("z"));
    }
}

#[cfg(all(test, unix))]
mod program_status_tests {
    use super::{OSC_SEQUENCE_LIMIT, Parser, parse_osc};
    use crate::event::{Event, KeyCode, KeyEvent, KeyModifiers, internal::InternalEvent};
    use test_case::test_case;

    const SUPPORTED: &[u8] = b"\x1b]7501;?\x1b\\";

    #[test_case(SUPPORTED; "st")]
    #[test_case(b"\x1b]7501;?\x07"; "bel")]
    #[test_case(b"\x1b]7501;?:version=2:features=one,two\x1b\\"; "future_fields_st")]
    #[test_case(b"\x1b]7501;?:version=2:future=\x07"; "future_fields_bel")]
    #[test_case(b"\x1b]7501;?: version = 2 \x07"; "field_whitespace")]
    fn complete_program_status_reply_survives_every_split(reply: &[u8]) {
        assert_eq!(
            parse_osc(reply).unwrap(),
            Some(InternalEvent::ProgramStatusSupported)
        );
        for split in 1..reply.len() {
            let mut parser = Parser::default();
            parser.set_program_status_query(true);
            parser.advance(&reply[..split], false);
            assert_eq!(parser.next(), None);
            parser.advance(&reply[split..], false);
            assert_eq!(parser.next(), Some(InternalEvent::ProgramStatusSupported));
            assert_eq!(parser.next(), None);
        }
    }

    #[test_case(b"\x1b]75010;?\x07"; "wrong_osc")]
    #[test_case(b"\x1b]7501;?suffix\x07"; "prefix_match")]
    #[test_case(b"\x1b]7501;state=idle\x07"; "report_not_reply")]
    #[test_case(b"\x1b]7501;?:\x07"; "empty_field")]
    #[test_case(b"\x1b]7501;?:version\x07"; "missing_equals")]
    #[test_case(b"\x1b]7501;?:=2\x07"; "empty_key")]
    #[test_case(b"\x1b]7501;?:version=2;other=3\x07"; "invalid_value")]
    #[test_case(b"\x1b]7501;?:future=bad\x00value\x07"; "control_in_value")]
    #[test_case(b"\x1b]7501;?\x1b[31m\x07"; "embedded_escape")]
    #[test_case(b"\x1b]2;\x1b]7501;?\x07"; "nested_osc")]
    fn malformed_program_status_reply_never_becomes_input(reply: &[u8]) {
        assert!(parse_osc(reply).is_err());
        let input = [reply, b"a", SUPPORTED].concat();
        for split in 0..=input.len() {
            let mut parser = Parser::default();
            parser.set_program_status_query(true);
            parser.advance(&input[..split], false);
            parser.advance(&input[split..], false);
            assert_eq!(
                parser.collect::<Vec<_>>(),
                vec![
                    InternalEvent::Event(Event::Key(KeyCode::Char('a').into())),
                    InternalEvent::ProgramStatusSupported,
                ]
            );
        }
    }

    #[test_case(b"\x1b]7501;?"; "unterminated")]
    #[test_case(b"\x1b]7501;?\x1b"; "partial_st")]
    fn incomplete_program_status_reply_does_not_capture_input_after_query(reply: &[u8]) {
        let mut parser = Parser::default();
        parser.set_program_status_query(true);
        parser.advance(reply, false);
        parser.set_program_status_query(false);
        parser.flush();
        assert_eq!(parser.next(), None);
        assert!(parser.buffer.is_empty());
        parser.advance(b"a", false);
        assert_eq!(
            parser.next(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Char('a').into())))
        );
    }

    #[test_case(false; "without_probe")]
    #[test_case(true; "after_probe")]
    fn alt_close_bracket_retains_normal_input_behavior(probe: bool) {
        let mut parser = Parser::default();
        if probe {
            parser.set_program_status_query(true);
            parser.advance(SUPPORTED, false);
            assert_eq!(parser.next(), Some(InternalEvent::ProgramStatusSupported));
            parser.set_program_status_query(false);
        }
        parser.advance(b"\x1b]a", false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![
                InternalEvent::Event(Event::Key(KeyEvent::new(
                    KeyCode::Char(']'),
                    KeyModifiers::ALT
                ))),
                InternalEvent::Event(Event::Key(KeyCode::Char('a').into())),
            ]
        );
    }

    #[test]
    fn oversized_unterminated_reply_does_not_poison_input_after_probe() {
        let mut parser = Parser::default();
        parser.set_program_status_query(true);
        parser.advance(b"\x1b]7501;?:future=", false);
        parser.advance(&vec![b'x'; OSC_SEQUENCE_LIMIT], false);
        assert!(parser.discarding_osc);
        parser.set_program_status_query(false);
        parser.advance(b"a", false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(Event::Key(KeyCode::Char('a').into()))]
        );
    }

    #[test_case(OSC_SEQUENCE_LIMIT, true; "at_limit")]
    #[test_case(OSC_SEQUENCE_LIMIT + 1, false; "over_limit")]
    #[test_case(OSC_SEQUENCE_LIMIT * 2, false; "oversize")]
    fn program_status_reply_is_bounded_without_leaking_tail(length: usize, supported: bool) {
        const PREFIX: &[u8] = b"\x1b]7501;?:future=";
        const ST: &[u8] = b"\x1b\\";
        let reply = [PREFIX, &vec![b'x'; length - PREFIX.len() - ST.len()], ST].concat();
        let mut parser = Parser::default();
        parser.set_program_status_query(true);
        for byte in reply {
            parser.advance(&[byte], false);
            assert!(parser.buffer.len() <= OSC_SEQUENCE_LIMIT);
        }
        if supported {
            assert_eq!(parser.next(), Some(InternalEvent::ProgramStatusSupported));
        }
        parser.advance(b"z", false);
        assert_eq!(
            parser.collect::<Vec<_>>(),
            vec![InternalEvent::Event(Event::Key(KeyCode::Char('z').into()))]
        );
    }
}
