use anyhow::{Context, Result};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<String>,
    },
    MouseMove {
        x: f64,
        y: f64,
    },
    Scroll {
        dy: f64,
    },
    Key {
        key: String,
    },
}

pub fn inject(event: &InputEvent, width: u32, height: u32) -> Result<()> {
    let width = width.max(1) as f64;
    let height = height.max(1) as f64;
    let mut enigo =
        Enigo::new(&Settings::default()).context("failed to initialize input backend")?;
    match event {
        InputEvent::Click { x, y, button } => {
            let (px, py) = to_pixels(*x, *y, width, height);
            enigo
                .move_mouse(px, py, Coordinate::Abs)
                .context("move mouse failed")?;
            let button = match button.as_deref().unwrap_or("left") {
                "right" => Button::Right,
                "middle" => Button::Middle,
                _ => Button::Left,
            };
            enigo
                .button(button, Direction::Click)
                .context("mouse click failed")?;
        }
        InputEvent::MouseMove { x, y } => {
            let (px, py) = to_pixels(*x, *y, width, height);
            enigo
                .move_mouse(px, py, Coordinate::Abs)
                .context("move mouse failed")?;
        }
        InputEvent::Scroll { dy } => {
            let amount = (*dy).round() as i32;
            if amount != 0 {
                enigo
                    .scroll(amount, Axis::Vertical)
                    .context("scroll failed")?;
            }
        }
        InputEvent::Key { key } => {
            for ch in key.chars() {
                enigo
                    .key(Key::Unicode(ch), Direction::Click)
                    .context("key injection failed")?;
            }
        }
    }
    Ok(())
}

/// Convert normalized [0..1] coordinates to absolute screen pixels.
pub fn to_pixels(x: f64, y: f64, width: f64, height: f64) -> (i32, i32) {
    let x = (x.clamp(0.0, 1.0) * width).round() as i32;
    let y = (y.clamp(0.0, 1.0) * height).round() as i32;
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_events_and_coordinates() {
        let click: InputEvent =
            serde_json::from_str(r#"{"type":"click","x":0.5,"y":0.25}"#).unwrap();
        match click {
            InputEvent::Click { x, y, button } => {
                assert_eq!(button, None);
                assert_eq!(to_pixels(x, y, 1920.0, 1080.0), (960, 270));
            }
            _ => panic!("wrong variant"),
        }
        let key: InputEvent = serde_json::from_str(r#"{"type":"key","key":"a"}"#).unwrap();
        assert!(matches!(key, InputEvent::Key { .. }));
        let scroll: InputEvent = serde_json::from_str(r#"{"type":"scroll","dy":-3}"#).unwrap();
        assert!(matches!(scroll, InputEvent::Scroll { .. }));
    }

    #[test]
    fn coordinates_are_clamped() {
        assert_eq!(to_pixels(-1.0, 2.0, 100.0, 50.0), (0, 50));
    }
}
