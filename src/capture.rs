use anyhow::{anyhow, Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, RgbaImage};
use serde::Serialize;

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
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
        .map(|(index, monitor)| MonitorInfo {
            index,
            name: monitor
                .name()
                .unwrap_or_else(|_| format!("Monitor {}", index + 1)),
            width: monitor.width().unwrap_or(0),
            height: monitor.height().unwrap_or(0),
            primary: monitor.is_primary().unwrap_or(false),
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
    let image = monitor
        .capture_image()
        .context("failed to capture screen")?;
    let width = image.width();
    let height = image.height();
    let jpeg = encode_jpeg(image, quality)?;
    Ok(Frame {
        width,
        height,
        jpeg,
    })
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
    fn encodes_synthetic_frame_as_jpeg() {
        let image = RgbaImage::from_pixel(32, 24, Rgba([10, 20, 30, 255]));
        let jpeg = encode_jpeg(image, 70).unwrap();
        assert!(jpeg.len() > 4);
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    }
}
