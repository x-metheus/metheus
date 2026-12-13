use super::{Display, Result};
use metheus_bot_screen_protocol::{Input, InputEvent};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
            MOTION_NOTIFY_EVENT,
        },
        xtest::ConnectionExt,
    },
};
use x11rb::{
    protocol::{
        Event,
        xproto::{
            AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
            SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, WindowClass, WindowWrapper,
        },
    },
    wrapper::ConnectionExt as _,
};

// KeyboardEvent.code identifies a physical key. Xtigervnc uses evdev keycodes
// (Linux input code + 8), independent of the active layout and modifiers.
fn keycode(code: &str) -> Option<u8> {
    match code.as_bytes() {
        [b'K', b'e', b'y', key @ b'A'..=b'Z'] => Some(
            [
                38, 56, 54, 40, 26, 41, 42, 43, 31, 44, 45, 46, 58, 57, 32, 33, 24, 27, 39, 28, 30,
                55, 25, 53, 29, 52,
            ][usize::from(key - b'A')],
        ),
        [b'D', b'i', b'g', b'i', b't', b'0'] => Some(19),
        [b'D', b'i', b'g', b'i', b't', n @ b'1'..=b'9'] => Some(10 + (n - b'1')),
        [b'F', n @ b'1'..=b'9'] => Some(67 + (n - b'1')),
        _ => Some(match code {
            "Escape" => 9,
            "Minus" => 20,
            "Equal" => 21,
            "Backspace" => 22,
            "Tab" => 23,
            "BracketLeft" => 34,
            "BracketRight" => 35,
            "Enter" => 36,
            "ControlLeft" => 37,
            "Semicolon" => 47,
            "Quote" => 48,
            "Backquote" => 49,
            "ShiftLeft" => 50,
            "Backslash" => 51,
            "Comma" => 59,
            "Period" => 60,
            "Slash" => 61,
            "ShiftRight" => 62,
            "AltLeft" => 64,
            "Space" => 65,
            "F10" => 76,
            "F11" => 95,
            "F12" => 96,
            "NumpadEnter" => 104,
            "ControlRight" => 105,
            "AltRight" => 108,
            "Home" => 110,
            "ArrowUp" => 111,
            "PageUp" => 112,
            "ArrowLeft" => 113,
            "ArrowRight" => 114,
            "End" => 115,
            "ArrowDown" => 116,
            "PageDown" => 117,
            "Insert" => 118,
            "Delete" => 119,
            "MetaLeft" => 133,
            "MetaRight" => 134,
            _ => return None,
        }),
    }
}

impl Display {
    fn inject(&self, event: u8, detail: u8) -> Result<()> {
        self.connection
            .xtest_fake_input(event, detail, 0, 0, 0, 0, 0)?
            .check()?;
        Ok(())
    }

    // A per-display, one-shot selection commits IME text without translating
    // through the keyboard layout or exposing it on a command line. A shortcut
    // alone isn't delivery. Wait for a client to actually request UTF-8.
    fn paste(&self, focused: u32, text: &str, cancelled: &AtomicBool) -> Result<()> {
        if !self.held()?.is_empty() {
            return Err("input held during paste".into());
        }
        let conn = &self.connection;
        let selection = conn.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
        let owner = WindowWrapper::create_window(
            conn,
            0,
            conn.setup().roots[0].root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )?;
        conn.set_selection_owner(owner.window(), selection, x11rb::CURRENT_TIME)?
            .check()?;
        let result = self.send_selection(focused, owner.window(), selection, text, cancelled);
        drop(owner);
        // Synchronize destruction before acknowledging input or handing back.
        conn.get_input_focus()?.reply()?;
        result
    }

    fn send_selection(
        &self,
        focused: u32,
        owner: u32,
        selection: u32,
        text: &str,
        cancelled: &AtomicBool,
    ) -> Result<()> {
        let conn = &self.connection;
        let targets = conn.intern_atom(false, b"TARGETS")?.reply()?.atom;
        let utf8 = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
        let plain = conn
            .intern_atom(false, b"text/plain;charset=utf-8")?
            .reply()?
            .atom;
        if conn.get_selection_owner(selection)?.reply()?.owner != owner
            || self.foreground()? != focused
            || cancelled.load(Ordering::Acquire)
        {
            return Err("paste target changed".into());
        }
        self.inject(KEY_PRESS_EVENT, 37)?;
        let press = self.inject(KEY_PRESS_EVENT, 55);
        let release = self.inject(KEY_RELEASE_EVENT, 55);
        self.inject(KEY_RELEASE_EVENT, 37)?;
        press?;
        release?;
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && !cancelled.load(Ordering::Acquire) {
            let Some(event) = conn.poll_for_event()? else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            let Event::SelectionRequest(req) = event else {
                continue;
            };
            if req.owner != owner || req.selection != selection {
                continue;
            }
            if self.foreground()? != focused
                || conn.get_selection_owner(selection)?.reply()?.owner != owner
                || cancelled.load(Ordering::Acquire)
            {
                return Err("paste target changed".into());
            }
            let mut property = if req.property == x11rb::NONE {
                req.target
            } else {
                req.property
            };
            let delivered = req.target == utf8 || req.target == plain;
            if delivered {
                conn.change_property8(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    req.target,
                    text.as_bytes(),
                )?
                .check()?;
            } else if req.target == targets {
                conn.change_property32(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    AtomEnum::ATOM,
                    &[targets, utf8, plain],
                )?
                .check()?;
            } else {
                property = x11rb::NONE;
            }
            conn.send_event(
                false,
                req.requestor,
                EventMask::NO_EVENT,
                SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection,
                    target: req.target,
                    property,
                },
            )?
            .check()?;
            if delivered {
                return Ok(());
            }
        }
        Err("no UTF-8 paste request".into())
    }

    fn motion(&self, x: u16, y: u16) -> Result<()> {
        self.connection
            .xtest_fake_input(
                MOTION_NOTIFY_EVENT,
                0,
                0,
                self.connection.setup().roots[0].root,
                x as i16,
                y as i16,
                0,
            )?
            .check()?;
        Ok(())
    }

    pub(super) fn input(&self, input: &Input, cancelled: &AtomicBool) -> Result<()> {
        let focused = self.foreground()?;
        if cancelled.load(Ordering::Acquire) {
            return Err("input cancelled".into());
        }
        let event = match input {
            Input::Text { text } => return self.paste(focused, text, cancelled),
            Input::Event { event } => event,
        };
        match *event {
            InputEvent::Key { ref code, pressed } => self.inject(
                if pressed {
                    KEY_PRESS_EVENT
                } else {
                    KEY_RELEASE_EVENT
                },
                keycode(code).ok_or("unknown key")?,
            ),
            InputEvent::Move { x, y } => self.motion(x, y),
            InputEvent::Button {
                x,
                y,
                button,
                pressed,
            } => {
                self.motion(x, y)?;
                self.inject(
                    if pressed {
                        BUTTON_PRESS_EVENT
                    } else {
                        BUTTON_RELEASE_EVENT
                    },
                    button,
                )
            }
            InputEvent::Wheel { x, y, dx, dy } => {
                self.motion(x, y)?;
                for (delta, negative) in [(dx, 6), (dy, 4)] {
                    let button = negative + u8::from(delta > 0);
                    for _ in 0..delta.unsigned_abs() {
                        self.inject(BUTTON_PRESS_EVENT, button)?;
                        self.inject(BUTTON_RELEASE_EVENT, button)?;
                    }
                }
                Ok(())
            }
        }
    }
}
