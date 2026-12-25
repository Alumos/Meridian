//! Finds out what this machine can transcode with.

use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use tokio::process::Command;

use super::args::{ENCODER_MODES, Gpu, encoder_test};

const TEST_TIMEOUT: Duration = Duration::from_secs(15);
const DRI_DIR: &str = "/dev/dri";

/// What detection found; shown on the settings page.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Capabilities {
    /// `ffmpeg` runs at all.
    pub available: bool,
    pub version: Option<String>,
    #[serde(skip)]
    pub gpu: Option<Gpu>,
    /// Render device in use.
    pub device: Option<String>,
    /// Driver description, such as `Intel iHD driver for Intel(R) Gen Graphics - 25.3.4`.
    pub driver: Option<String>,
    /// Why there is no hardware acceleration, for the user.
    pub reason: Option<String>,
}

/// Starts `ffmpeg`'s command line, after the words in `prefix`, without the allocator settings the
/// container makes for Meridian itself: they slow down `ffmpeg`'s large frame buffers.
#[must_use]
pub fn ffmpeg(prefix: &[&str]) -> Command {
    let bin = ffmpeg_bin();
    let words: Vec<&str> = prefix.iter().copied().chain([bin.as_str()]).collect();
    let mut command = Command::new(words[0]);
    command
        .args(&words[1..])
        .env_remove("LD_PRELOAD")
        .env_remove("MALLOC_MMAP_THRESHOLD_")
        .env_remove("MALLOC_TRIM_THRESHOLD_")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

/// A stand-in `ffmpeg` for tests.
#[cfg(test)]
pub static TEST_BIN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn ffmpeg_bin() -> String {
    #[cfg(test)]
    if let Some(bin) = TEST_BIN.get() {
        return bin.clone();
    }
    std::env::var("MERIDIAN_FFMPEG_BIN")
        .ok()
        .map(|bin| bin.trim().to_owned())
        .filter(|bin| !bin.is_empty())
        .unwrap_or_else(|| "ffmpeg".to_owned())
}

/// Runs `ffmpeg` and, unless `want_gpu` is off, tries every render device with each encoder mode.
pub async fn detect(want_gpu: bool) -> Capabilities {
    let Some(version) = version().await else {
        return Capabilities {
            reason: Some("未找到 ffmpeg".into()),
            ..Capabilities::default()
        };
    };
    let mut found = Capabilities {
        available: true,
        version: Some(version),
        ..Capabilities::default()
    };
    if !want_gpu {
        return found;
    }
    let devices = render_devices().await;
    if devices.is_empty() {
        found.reason = Some("容器里没有显卡设备，需要映射 /dev/dri".into());
        return found;
    }
    for device in devices {
        let opened = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&device)
            .await;
        if let Err(err) = opened {
            found.reason = Some(if err.kind() == std::io::ErrorKind::PermissionDenied {
                format!("没有权限使用 {device}")
            } else {
                format!("打不开 {device}：{err}")
            });
            continue;
        }
        for mode in ENCODER_MODES {
            let (ok, log) = run_test(&encoder_test(&device, mode)).await;
            found.driver = driver_name(&log).or(found.driver);
            if ok {
                found.device = Some(device.clone());
                found.gpu = Some(Gpu { device, mode });
                found.reason = None;
                return found;
            }
            found.reason = Some(match failure(&log) {
                Some(line) => format!("{device} 不能编码 H.264：{line}"),
                None => format!("{device} 不能编码 H.264"),
            });
        }
    }
    found
}

async fn version() -> Option<String> {
    let output = tokio::time::timeout(TEST_TIMEOUT, ffmpeg(&[]).arg("-version").output())
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.strip_prefix("ffmpeg version ")?;
    version.split_whitespace().next().map(str::to_owned)
}

/// `MERIDIAN_RENDER_DEVICE`, or every render node in order.
async fn render_devices() -> Vec<String> {
    if let Ok(device) = std::env::var("MERIDIAN_RENDER_DEVICE")
        && !device.trim().is_empty()
    {
        return vec![device.trim().to_owned()];
    }
    let mut devices = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(DRI_DIR).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("renderD") {
                devices.push(format!("{DRI_DIR}/{name}"));
            }
        }
    }
    devices.sort();
    devices
}

async fn run_test(args: &[String]) -> (bool, String) {
    let run = ffmpeg(&[]).args(args).output();
    match tokio::time::timeout(TEST_TIMEOUT, run).await {
        Ok(Ok(output)) => (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ),
        Ok(Err(err)) => (false, err.to_string()),
        Err(_) => (false, "检测超时".into()),
    }
}

fn driver_name(log: &str) -> Option<String> {
    let line = log.lines().find_map(|l| l.split("VAAPI driver: ").nth(1))?;
    Some(line.trim().trim_end_matches('.').to_owned())
}

/// The first line that says what went wrong.
fn failure(log: &str) -> Option<String> {
    let line = log.lines().find(|line| {
        let line = line.to_ascii_lowercase();
        ["failed", "no usable", "not supported", "error", "超时"]
            .iter()
            .any(|word| line.contains(word))
    })?;
    // Drop the `[AVHWDeviceContext @ 0x…]` prefix.
    let text = line.rsplit_once("] ").map_or(line, |(_, text)| text);
    Some(text.trim().chars().take(160).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_driver_and_failure_from_the_log() {
        let log = "[AVHWDeviceContext @ 0x55] libva: VA-API version 1.23.0\n\
                   [AVHWDeviceContext @ 0x55] VAAPI driver: Intel iHD driver for Intel(R) Gen Graphics - 25.3.4 ().\n\
                   [h264_vaapi @ 0x56] No usable encoding entrypoint found for profile VAProfileH264High (7).\n";
        assert_eq!(
            driver_name(log).as_deref(),
            Some("Intel iHD driver for Intel(R) Gen Graphics - 25.3.4 ()")
        );
        assert_eq!(
            failure(log).as_deref(),
            Some("No usable encoding entrypoint found for profile VAProfileH264High (7).")
        );
        assert_eq!(driver_name(""), None);
    }
}
