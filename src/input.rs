use crate::capture::MonitorGeometry;
use anyhow::{Context, Result};
use enigo::{Axis, Button, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use serde::Deserialize;
use std::thread;
use std::time::Duration;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    Click {
        geometry: u64,
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<String>,
        /// Number of clicks to perform (1..=3, default 1; useful for double-click).
        #[serde(default)]
        count: Option<u8>,
    },
    Drag {
        geometry: u64,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    MouseMove {
        geometry: u64,
        x: f64,
        y: f64,
    },
    Scroll {
        dy: f64,
    },
    Key {
        #[serde(deserialize_with = "deserialize_key")]
        key: Key,
        #[serde(default)]
        modifiers: Vec<String>,
    },
}

fn deserialize_key<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Key, D::Error> {
    let name = String::deserialize(deserializer)?;
    if let Some(key) = special_key(&name) {
        return Ok(key);
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if !ch.is_control() => Ok(Key::Unicode(ch)),
        _ => Err(serde::de::Error::custom("unsupported key")),
    }
}

fn backend() -> Result<Enigo> {
    Enigo::new(&Settings::default()).context("failed to initialize input backend")
}

// Enigo 0.6.1 normalizes absolute Windows coordinates against the primary display.
#[cfg(windows)]
fn move_to(_enigo: &mut Enigo, x: i32, y: i32) -> Result<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetPhysicalCursorPos;
    // SAFETY: the API takes only signed physical desktop coordinates, no pointers.
    if unsafe { SetPhysicalCursorPos(x, y) } == 0 {
        return Err(std::io::Error::last_os_error()).context("move mouse failed");
    }
    Ok(())
}

#[cfg(not(windows))]
fn move_to(enigo: &mut Enigo, x: i32, y: i32) -> Result<()> {
    enigo
        .move_mouse(x, y, enigo::Coordinate::Abs)
        .context("move mouse failed")
}

pub fn inject(event: &InputEvent, geometry: Option<MonitorGeometry>) -> Result<()> {
    match event {
        InputEvent::Click {
            x,
            y,
            button,
            count,
            ..
        } => {
            let (px, py) = to_pixels(*x, *y, geometry)?;
            let mut enigo = backend()?;
            move_to(&mut enigo, px, py)?;
            let button = match button.as_deref().unwrap_or("left") {
                "right" => Button::Right,
                "middle" => Button::Middle,
                _ => Button::Left,
            };
            let count = click_count(*count);
            for index in 0..count {
                enigo
                    .button(button, Direction::Click)
                    .context("mouse click failed")?;
                if index + 1 < count {
                    thread::sleep(Duration::from_millis(40));
                }
            }
        }
        InputEvent::Drag { x1, y1, x2, y2, .. } => {
            let (start_x, start_y) = to_pixels(*x1, *y1, geometry)?;
            let (end_x, end_y) = to_pixels(*x2, *y2, geometry)?;
            let mut enigo = backend()?;
            move_to(&mut enigo, start_x, start_y)?;
            enigo
                .button(Button::Left, Direction::Press)
                .context("mouse press failed")?;
            let moved = move_to(&mut enigo, end_x, end_y);
            let released = enigo.button(Button::Left, Direction::Release);
            moved.context("drag move failed")?;
            released.context("mouse release failed")?;
        }
        InputEvent::MouseMove { x, y, .. } => {
            let (px, py) = to_pixels(*x, *y, geometry)?;
            let mut enigo = backend()?;
            move_to(&mut enigo, px, py)?;
        }
        InputEvent::Scroll { dy } => {
            let amount = (*dy).round() as i32;
            if amount != 0 {
                backend()?
                    .scroll(amount, Axis::Vertical)
                    .context("scroll failed")?;
            }
        }
        InputEvent::Key { key, modifiers } => {
            let modifiers = parse_modifiers(modifiers)?;
            let mut enigo = backend()?;
            for modifier in &modifiers {
                enigo
                    .key(*modifier, Direction::Press)
                    .context("modifier press failed")?;
            }
            let result = enigo
                .key(*key, Direction::Click)
                .context("key injection failed");
            for modifier in modifiers.iter().rev() {
                let _ = enigo.key(*modifier, Direction::Release);
            }
            result?;
        }
    }
    Ok(())
}

/// Number of clicks to inject for a `click` event (1..=3, default 1).
fn click_count(count: Option<u8>) -> u8 {
    count.unwrap_or(1).clamp(1, 3)
}

/// Convert normalized [0..1] coordinates to absolute screen pixels.
fn to_pixels(x: f64, y: f64, geometry: Option<MonitorGeometry>) -> Result<(i32, i32)> {
    let g = geometry.context("no monitor geometry for this frame")?;
    let axis = |value: f64, origin: i32, size: u32| {
        let local = (value.clamp(0.0, 1.0) * f64::from(size)).round() as u32;
        origin.saturating_add_unsigned(local.min(size - 1))
    };
    Ok((axis(x, g.x, g.width), axis(y, g.y, g.height)))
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
    fn positions_without_a_frame_version_are_not_safe_to_replay() {
        for raw in [
            r#"{"type":"click","x":0.5,"y":0.25}"#,
            r#"{"type":"mouse_move","x":0.5,"y":0.25}"#,
            r#"{"type":"drag","x1":0.1,"y1":0.2,"x2":0.8,"y2":0.9}"#,
        ] {
            assert!(serde_json::from_str::<InputEvent>(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn parses_events_and_coordinates() {
        let click: InputEvent =
            serde_json::from_str(r#"{"type":"click","x":0.5,"y":0.25,"geometry":1}"#).unwrap();
        match click {
            InputEvent::Click {
                x,
                y,
                button,
                count,
                geometry,
            } => {
                assert_eq!(geometry, 1);
                assert_eq!(button, None);
                assert_eq!(count, None);
                assert_eq!(
                    to_pixels(x, y, MonitorGeometry::new(7, 0, 0, 1920, 1080)).unwrap(),
                    (960, 270)
                );
            }
            _ => panic!("wrong variant"),
        }
        let double: InputEvent = serde_json::from_str(
            r#"{"type":"click","x":0.5,"y":0.5,"button":"left","count":2,"geometry":1}"#,
        )
        .unwrap();
        match double {
            InputEvent::Click { count, .. } => assert_eq!(count, Some(2)),
            _ => panic!("wrong variant"),
        }
        let drag: InputEvent = serde_json::from_str(
            r#"{"type":"drag","x1":0.1,"y1":0.2,"x2":0.8,"y2":0.9,"geometry":1}"#,
        )
        .unwrap();
        match drag {
            InputEvent::Drag { x1, y1, x2, y2, .. } => {
                assert_eq!(x1, 0.1);
                assert_eq!(y1, 0.2);
                assert_eq!(x2, 0.8);
                assert_eq!(y2, 0.9);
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
                assert_eq!(key, Key::Unicode('c'));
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
        let monitor = MonitorGeometry::new(7, 0, 0, 100, 50);
        assert_eq!(to_pixels(-1.0, 2.0, monitor).unwrap(), (0, 49));
        assert_eq!(to_pixels(0.9999, 1.0, monitor).unwrap(), (99, 49));
        assert_eq!(
            to_pixels(1.0, 1.0, MonitorGeometry::new(7, 0, 0, 1, 1)).unwrap(),
            (0, 0)
        );
    }

    #[test]
    fn key_events_accept_one_character_or_a_supported_key_only() {
        for key in [
            "Control", "Shift", "Alt", "Meta", "AltGraph", "Dead", "F13", "Unknown", "ab", "", "\n",
        ] {
            let raw = serde_json::json!({"type":"key", "key":key, "modifiers":["ctrl"]});
            assert!(
                serde_json::from_value::<InputEvent>(raw).is_err(),
                "{key:?}"
            );
        }
        for key in ["Й", "\u{1d11e}", " ", "Space", "Enter", "ArrowRight", "F12"] {
            let raw = serde_json::json!({"type":"key", "key":key});
            assert!(serde_json::from_value::<InputEvent>(raw).is_ok(), "{key:?}");
        }
    }

    #[test]
    fn positions_require_geometry_and_include_the_signed_origin() {
        let left = MonitorGeometry::new(7, -1920, -100, 1920, 1080);
        assert_eq!(to_pixels(0.0, 0.0, left).unwrap(), (-1920, -100));
        assert_eq!(to_pixels(0.5, 0.5, left).unwrap(), (-960, 440));
        assert_eq!(to_pixels(1.0, 1.0, left).unwrap(), (-1, 979));
        assert!(to_pixels(0.5, 0.5, None).is_err());
        assert!(MonitorGeometry::new(7, 0, 0, 0, 10).is_none());
        assert!(MonitorGeometry::new(7, 0, 0, 10, 0).is_none());
        assert!(MonitorGeometry::new(7, i32::MAX, 0, 2, 1).is_none());
    }

    #[test]
    fn click_count_is_bounded() {
        assert_eq!(click_count(None), 1);
        assert_eq!(click_count(Some(0)), 1);
        assert_eq!(click_count(Some(1)), 1);
        assert_eq!(click_count(Some(2)), 2);
        assert_eq!(click_count(Some(3)), 3);
        assert_eq!(click_count(Some(255)), 3);
    }

    #[test]
    fn rejects_malformed_events() {
        for raw in [
            r#"{"type":"click","x":0.5,"geometry":1}"#,
            r#"{"type":"click","x":0.5,"y":0.5,"count":"two","geometry":1}"#,
            r#"{"type":"drag","x1":0.1,"y1":0.2,"x2":0.8,"geometry":1}"#,
            r#"{"type":"unknown"}"#,
        ] {
            assert!(serde_json::from_str::<InputEvent>(raw).is_err(), "{raw}");
        }
    }
}
