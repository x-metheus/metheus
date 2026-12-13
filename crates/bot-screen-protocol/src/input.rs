use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Input {
    Text { text: String },
    Event { event: InputEvent },
}

impl Input {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Text { text } => valid_text(text),
            Self::Event { event } => event.valid(),
        }
    }
}

pub fn valid_text(text: &str) -> bool {
    (1..=4096).contains(&text.len()) && !text.contains('\0')
}

/// Coordinates are native Bot Screen pixels. Wheel deltas are signed steps.
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    rename = "ScreenInputEvent",
    tag = "kind",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum InputEvent {
    Move {
        x: u16,
        y: u16,
    },
    Button {
        x: u16,
        y: u16,
        button: u8,
        pressed: bool,
    },
    Wheel {
        x: u16,
        y: u16,
        dx: i8,
        dy: i8,
    },
    Key {
        code: String,
        pressed: bool,
    },
}

impl InputEvent {
    pub fn valid(&self) -> bool {
        let on_screen = |x: u16, y: u16| x < 1280 && y < 800;
        match *self {
            Self::Move { x, y } => on_screen(x, y),
            Self::Button { x, y, button, .. } => on_screen(x, y) && (1..=3).contains(&button),
            Self::Wheel { x, y, dx, dy } => {
                on_screen(x, y)
                    && (dx != 0 || dy != 0)
                    && dx.unsigned_abs() <= 4
                    && dy.unsigned_abs() <= 4
            }
            Self::Key { ref code, .. } => {
                (1..=32).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric())
            }
        }
    }
}
