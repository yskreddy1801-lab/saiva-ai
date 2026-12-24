use serde::{Deserialize, Serialize};

use crate::ProtocolError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDir {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuideShape {
    Circle { x: i32, y: i32, r: i32 },
    Box { x: i32, y: i32, w: i32, h: i32 },
    Arrow { x1: i32, y1: i32, x2: i32, y2: i32 },
    Label { x: i32, y: i32, text: String },
    Clear,
}

/// One planner command. Coordinates are virtual-screen pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    Click {
        x: i32,
        y: i32,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u8,
    },
    Double {
        x: i32,
        y: i32,
    },
    Move {
        x: i32,
        y: i32,
    },
    Hover {
        x: i32,
        y: i32,
    },
    Type {
        text: String,
    },
    Press {
        keys: Vec<String>,
    },
    Hold {
        key: String,
    },
    Release {
        key: String,
    },
    Scroll {
        x: Option<i32>,
        y: Option<i32>,
        dx: i32,
        dy: i32,
    },
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
    },
    Swipe {
        dir: ScrollDir,
        amount: i32,
    },
    ClickElement {
        id: u32,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u8,
    },
    PressElement {
        id: u32,
    },
    TypeElement {
        id: u32,
        text: String,
    },
    FocusElement {
        id: u32,
    },
    Open {
        target: String,
        /// When set, launch `target` in this browser instead of the OS default handler.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        browser: Option<String>,
    },
    Say {
        text: String,
    },
    Done {
        summary: Option<String>,
    },
    Wait {
        ms: u32,
    },
    Guide(GuideShape),
}

fn one() -> u8 {
    1
}

impl Command {
    pub fn is_guide_or_speech(&self) -> bool {
        matches!(
            self,
            Command::Say { .. } | Command::Done { .. } | Command::Wait { .. } | Command::Guide(_)
        )
    }

    pub fn acts_on_desktop(&self) -> bool {
        !self.is_guide_or_speech()
    }

    pub fn is_click_like(&self) -> bool {
        matches!(
            self,
            Command::Click { .. }
                | Command::Double { .. }
                | Command::ClickElement { .. }
                | Command::PressElement { .. }
        )
    }

    /// Target screen coordinates if this command addresses a specific point.
    pub fn target_coords(&self) -> Option<(i32, i32)> {
        match self {
            Command::Click { x, y, .. }
            | Command::Double { x, y }
            | Command::Move { x, y }
            | Command::Hover { x, y } => Some((*x, *y)),
            Command::Drag { x1, y1, .. } => Some((*x1, *y1)),
            Command::Scroll {
                x: Some(x),
                y: Some(y),
                ..
            } => Some((*x, *y)),
            _ => None,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Command::Click {
                x,
                y,
                button,
                count,
            } => {
                format!("click {x} {y} {button:?} x{count}")
            }
            Command::Double { x, y } => format!("double {x} {y}"),
            Command::Move { x, y } => format!("move {x} {y}"),
            Command::Hover { x, y } => format!("hover {x} {y}"),
            Command::Type { text } => format!("type {text:?}"),
            Command::Press { keys } => format!("press {}", keys.join("+")),
            Command::Hold { key } => format!("hold {key}"),
            Command::Release { key } => format!("release {key}"),
            Command::Scroll { dx, dy, .. } => format!("scroll {dx} {dy}"),
            Command::Drag { x1, y1, x2, y2 } => format!("drag {x1} {y1} {x2} {y2}"),
            Command::Swipe { dir, amount } => {
                let d = match dir {
                    ScrollDir::Up => "up",
                    ScrollDir::Down => "down",
                    ScrollDir::Left => "left",
                    ScrollDir::Right => "right",
                };
                format!("swipe {d} {amount}")
            }
            Command::ClickElement { id, button, count } => match (button, count) {
                (MouseButton::Left, 1) => format!("click #{id}"),
                (MouseButton::Left, 2) => format!("double_click #{id}"),
                (MouseButton::Right, 1) => format!("right_click #{id}"),
                _ => format!("click #{id} {button:?} x{count}"),
            },
            Command::PressElement { id } => format!("press #{id}"),
            Command::TypeElement { id, text } => format!("type #{id} {text:?}"),
            Command::FocusElement { id } => format!("focus #{id}"),
            Command::Open { target, browser } => match browser {
                Some(browser) => format!("open {target:?} in {browser:?}"),
                None => format!("open {target:?}"),
            },
            Command::Say { text } => format!("say {text:?}"),
            Command::Done { summary } => match summary {
                Some(s) => format!("done {s:?}"),
                None => "done".into(),
            },
            Command::Wait { ms } => format!("wait {ms}"),
            Command::Guide(shape) => format!("guide {shape:?}"),
        }
    }
}

/// Result of parsing a single complete line.
#[derive(Debug, Clone, PartialEq)]
pub enum ParseOutcome {
    /// A recognized command.
    Command(Command),
    /// Prose or comments the planner may emit; ignored by the dispatcher.
    Ignored,
    /// A command-like line that failed validation. Fed back to the model.
    Rejected { line: String, error: ProtocolError },
}

pub(crate) fn parse_element_id(token: &str) -> Result<u32, ProtocolError> {
    let rest = token
        .strip_prefix('#')
        .ok_or_else(|| ProtocolError::Malformed(format!("expected #N, got `{token}`")))?;
    rest.parse::<u32>()
        .map_err(|_| ProtocolError::Malformed(format!("invalid element id `{token}`")))
}
