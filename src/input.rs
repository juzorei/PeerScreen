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
        #[serde(default)]
        modifiers: Vec<String>,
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
        InputEvent::Key { key, modifiers } => {
            let modifiers = parse_modifiers(modifiers)?;
            for modifier in &modifiers {
                enigo
                    .key(*modifier, Direction::Press)
                    .context("modifier press failed")?;
            }
            let result = if let Some(special) = special_key(key) {
                enigo
                    .key(special, Direction::Click)
                    .context("special key injection failed")
            } else {
                let mut result = Ok(());
                for ch in key.chars() {
                    if let Err(err) = enigo
                        .key(Key::Unicode(ch), Direction::Click)
                        .context("key injection failed")
                    {
                        result = Err(err);
                        break;
                    }
                }
                result
            };
            for modifier in modifiers.iter().rev() {
                let _ = enigo.key(*modifier, Direction::Release);
            }
            result?;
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

fn parse_modifiers(names: &[String]) -> Result<Vec<Key>> {
    let mut modifiers = Vec::with_capacity(names.len());
    for name in names {
        let key = match name.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Key::Control,
            "shift" => Key::Shift,
            "alt" | "option" => Key::Alt,
            "meta" | "cmd" | "command" | "super" => Key::Meta,
            other => anyhow::bail!("unsupported modifier {other:?}"),
        };
        modifiers.push(key);
    }
    Ok(modifiers)
}

fn special_key(name: &str) -> Option<Key> {
    Some(match name {
        "Enter" | "Return" => Key::Return,
        "Backspace" => Key::Backspace,
        "Tab" => Key::Tab,
        "Escape" | "Esc" => Key::Escape,
        "Delete" | "Del" => Key::Delete,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "ArrowUp" | "Up" => Key::UpArrow,
        "ArrowDown" | "Down" => Key::DownArrow,
        "ArrowLeft" | "Left" => Key::LeftArrow,
        "ArrowRight" | "Right" => Key::RightArrow,
        "Space" | " " => Key::Space,
        "F1" => Key::F1,
        "F2" => Key::F2,
        "F3" => Key::F3,
        "F4" => Key::F4,
        "F5" => Key::F5,
        "F6" => Key::F6,
        "F7" => Key::F7,
        "F8" => Key::F8,
        "F9" => Key::F9,
        "F10" => Key::F10,
        "F11" => Key::F11,
        "F12" => Key::F12,
        _ => return None,
    })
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
    fn parses_modifiers_and_special_keys() {
        let event: InputEvent =
            serde_json::from_str(r#"{"type":"key","key":"c","modifiers":["ctrl","shift"]}"#)
                .unwrap();
        match event {
            InputEvent::Key { key, modifiers } => {
                assert_eq!(key, "c");
                assert_eq!(parse_modifiers(&modifiers).unwrap().len(), 2);
            }
            _ => panic!("wrong variant"),
        }
        assert!(special_key("Enter").is_some());
        assert!(special_key("ArrowUp").is_some());
        assert!(special_key("F12").is_some());
        assert!(special_key("a").is_none());
        assert!(parse_modifiers(&["hyper".into()]).is_err());
    }

    #[test]
    fn coordinates_are_clamped() {
        assert_eq!(to_pixels(-1.0, 2.0, 100.0, 50.0), (0, 50));
    }
}
