use anyhow::{anyhow, Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, RgbaImage};
use serde::Serialize;
#[cfg(target_os = "linux")]
use x11rb::protocol::randr::MonitorInfo as RandrMonitor;
#[cfg(all(test, not(target_os = "linux")))]
use x11rb_protocol::protocol::randr::MonitorInfo as RandrMonitor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorGeometry {
    output: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl MonitorGeometry {
    pub fn new(output: u32, x: i32, y: i32, width: u32, height: u32) -> Option<Self> {
        x.checked_add_unsigned(width.checked_sub(1)?)?;
        y.checked_add_unsigned(height.checked_sub(1)?)?;
        Some(Self {
            output,
            x,
            y,
            width,
            height,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn from_monitor(monitor: &xcap::Monitor) -> Option<Self> {
        Self::new(
            monitor.id().ok()?,
            monitor.x().ok()?,
            monitor.y().ok()?,
            monitor.width().ok()?,
            monitor.height().ok()?,
        )
    }

    #[cfg(target_os = "linux")]
    fn from_monitor(monitor: &xcap::Monitor) -> Option<Self> {
        use x11rb::{connection::Connection, protocol::randr::ConnectionExt};
        // XWayland and independent roots do not establish a single XTest coordinate space.
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|s| !s.is_empty())
            || std::env::var_os("WAYLAND_SOCKET").is_some()
            || std::env::var("XDG_SESSION_TYPE").is_ok_and(|s| s.eq_ignore_ascii_case("wayland"))
        {
            return None;
        }
        let (conn, screen) = x11rb::connect(None).ok()?;
        let roots = &conn.setup().roots;
        if roots.len() != 1 {
            return None;
        }
        let reply = conn
            .randr_get_monitors(roots.get(screen)?.root, true)
            .ok()?
            .reply()
            .ok()?;
        Self::from_randr(monitor.id().ok()?, &reply.monitors)
    }

    // xcap 0.10.2 exposes the XRandR output ID, but divides the rectangle by
    // Xft.dpi/96 and truncates it. Use the raw rectangle used for capture instead.
    #[cfg(any(target_os = "linux", test))]
    fn from_randr(output: u32, monitors: &[RandrMonitor]) -> Option<Self> {
        let mut matches = monitors.iter().filter(|m| m.outputs.contains(&output));
        let m = matches.next()?;
        if output == 0 || matches.next().is_some() {
            return None;
        }
        // XTest takes signed 16-bit root coordinates, including the last pixel.
        m.x.checked_add_unsigned(m.width.checked_sub(1)?)?;
        m.y.checked_add_unsigned(m.height.checked_sub(1)?)?;
        Self::new(
            output,
            m.x.into(),
            m.y.into(),
            m.width.into(),
            m.height.into(),
        )
    }
}

fn verified_mapping(
    before: Option<MonitorGeometry>,
    after: Option<MonitorGeometry>,
    pixels: (u32, u32),
) -> Option<MonitorGeometry> {
    let rect = before?;
    (after == Some(rect) && pixels == (rect.width, rect.height)).then_some(rect)
}

pub struct Frame {
    /// A JPEG can still be viewed if the desktop mapping is unavailable.
    pub geometry: Option<MonitorGeometry>,
    pub jpeg: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// Enumerate available monitors. Individual property errors fall back to safe defaults.
pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    let monitors = xcap::Monitor::all().context("failed to enumerate monitors")?;
    Ok(monitors
        .iter()
        .enumerate()
        .map(|(index, monitor)| {
            let geometry = MonitorGeometry::from_monitor(monitor);
            MonitorInfo {
                index,
                name: monitor
                    .name()
                    .unwrap_or_else(|_| format!("Monitor {}", index + 1)),
                x: geometry.map(|rect| rect.x),
                y: geometry.map(|rect| rect.y),
                width: geometry.map_or(0, |rect| rect.width),
                height: geometry.map_or(0, |rect| rect.height),
                primary: monitor.is_primary().unwrap_or(false),
            }
        })
        .collect())
}

/// Capture the selected monitor and encode it as JPEG.
pub fn capture_jpeg(monitor_index: usize, quality: u8) -> Result<Frame> {
    let monitors = xcap::Monitor::all().context("failed to enumerate monitors")?;
    let monitor = monitors.get(monitor_index).ok_or_else(|| {
        anyhow!(
            "monitor index {monitor_index} not found (have {})",
            monitors.len()
        )
    })?;
    let before = MonitorGeometry::from_monitor(monitor);
    let image = monitor
        .capture_image()
        .context("failed to capture screen")?;
    let geometry = verified_mapping(
        before,
        MonitorGeometry::from_monitor(monitor),
        image.dimensions(),
    );
    let jpeg = encode_jpeg(image, quality)?;
    Ok(Frame { geometry, jpeg })
}

pub fn encode_jpeg(image: RgbaImage, quality: u8) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    {
        let mut encoder = JpegEncoder::new_with_quality(&mut output, quality.clamp(1, 100));
        encoder
            .encode_image(&DynamicImage::ImageRgba8(image))
            .context("failed to encode JPEG")?;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn x11_uses_the_exact_output_rect_even_at_double_dpi() {
        use x11rb_protocol::protocol::randr::MonitorInfo;
        let primary = MonitorInfo {
            outputs: vec![1],
            width: 1921,
            height: 1080,
            ..Default::default()
        };
        let second = MonitorInfo {
            outputs: vec![2, 3],
            x: 1921,
            y: 240,
            width: 1920,
            height: 1080,
            ..Default::default()
        };
        let monitors = [primary, second];
        let rect = MonitorGeometry::from_randr(3, &monitors).unwrap();
        // xcap's truncated logical x at Xft.dpi=192 is 960, not invertible to 1921.
        assert_eq!(rect.x / 2, 960);
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (1921, 240, 1920, 1080)
        );
        assert!(MonitorGeometry::from_randr(4, &monitors).is_none());
        let duplicate = [monitors[1].clone(), monitors[1].clone()];
        assert!(MonitorGeometry::from_randr(3, &duplicate).is_none());
    }

    #[test]
    fn x11_rejects_logical_or_changing_rectangles_for_a_physical_frame() {
        let scale = 2;
        let logical = MonitorGeometry::new(7, 1921 / scale, 240 / scale, 960, 540);
        let physical = MonitorGeometry::new(7, 1921, 240, 1920, 1080);
        let moved = MonitorGeometry::new(7, 1920, 240, 1920, 1080);
        let pixels = (1920, 1080);
        assert!(verified_mapping(logical, logical, pixels).is_none());
        assert!(verified_mapping(physical, moved, pixels).is_none());
        assert!(verified_mapping(None, physical, pixels).is_none());
        assert!(verified_mapping(physical, None, pixels).is_none());
        assert_eq!(verified_mapping(physical, physical, pixels), physical);
    }

    #[test]
    fn encodes_synthetic_frame_as_jpeg() {
        let image = RgbaImage::from_pixel(32, 24, Rgba([10, 20, 30, 255]));
        let jpeg = encode_jpeg(image, 70).unwrap();
        assert!(jpeg.len() > 4);
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    }
}
