//! DDC/CI monitor enumeration and brightness control via the dxva2
//! (physical monitor) API.

use windows::core::{Error, Result};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, SetMonitorBrightness, PHYSICAL_MONITOR,
};
use windows::Win32::Foundation::{HANDLE, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};

/// A set of physical monitors together with their raw handles.
///
/// The handles are destroyed in `Drop`, even when enumeration fails partway.
pub struct MonitorSet {
    raw: Vec<PHYSICAL_MONITOR>,
    /// Cached `(min, max)` range per monitor, read during enumeration so a
    /// percent write needs only the single set IOCTL instead of a
    /// read-then-write pair.
    ranges: Vec<Option<(u32, u32)>>,
}

unsafe extern "system" fn enum_callback(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> windows::Win32::Foundation::BOOL {
    let list = &mut *(lparam.0 as *mut Vec<HMONITOR>);
    list.push(hmonitor);
    TRUE
}

impl MonitorSet {
    /// Enumerate every physical monitor attached to the desktop.
    pub fn enumerate() -> Result<Self> {
        let mut hmonitors: Vec<HMONITOR> = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                None,
                None,
                Some(enum_callback),
                LPARAM(&mut hmonitors as *mut Vec<HMONITOR> as isize),
            )
            .ok()?;
        }

        let mut raw: Vec<PHYSICAL_MONITOR> = Vec::new();
        for hmonitor in hmonitors {
            let mut count: u32 = 0;
            unsafe {
                GetNumberOfPhysicalMonitorsFromHMONITOR(hmonitor, &mut count)?;
            }
            if count == 0 {
                continue;
            }
            let mut monitors = vec![PHYSICAL_MONITOR::default(); count as usize];
            unsafe {
                GetPhysicalMonitorsFromHMONITOR(hmonitor, &mut monitors)?;
            }
            raw.extend(monitors);
        }

        // Read every monitor's (min, max) range once up front: with the
        // range cached, set_percent becomes a single write IOCTL.
        let ranges = (0..raw.len())
            .map(|i| {
                get_brightness(raw[i].hPhysicalMonitor)
                    .ok()
                    .map(|(min, _, max)| (min, max))
            })
            .collect();

        Ok(Self { raw, ranges })
    }

    pub fn len(&self) -> usize {
        self.raw.len()
    }

    pub fn description(&self, index: usize) -> String {
        // PHYSICAL_MONITOR is a packed struct, so copy it by value instead of
        // taking a reference to a field.
        let monitor = self.raw[index];
        let wide = monitor.szPhysicalMonitorDescription;
        String::from_utf16_lossy(&wide)
            .split('\0')
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    }

    pub fn handle(&self, index: usize) -> HANDLE {
        self.raw[index].hPhysicalMonitor
    }

    /// Re-read the cached `(min, max)` range for every monitor (the handles
    /// are kept; call this when the monitors may have changed capabilities).
    pub fn refresh(&mut self) {
        self.ranges = (0..self.raw.len())
            .map(|i| {
                get_brightness(self.raw[i].hPhysicalMonitor)
                    .ok()
                    .map(|(min, _, max)| (min, max))
            })
            .collect();
    }

    /// Read (min, current, max) brightness levels for one monitor.
    pub fn get_brightness(&self, index: usize) -> Result<(u32, u32, u32)> {
        get_brightness(self.handle(index))
    }

    /// Set brightness of one monitor by percent (0..=100).
    ///
    /// Uses the range cached at enumeration time, so the hot path is a
    /// single write IOCTL. Falls back to the old read-then-write behavior
    /// when the cached range is unavailable (the initial read failed).
    pub fn set_percent(&self, index: usize, percent: u8) -> Result<()> {
        if let Some((min, max)) = self.ranges.get(index).copied().flatten() {
            let level = level_for_percent(min, max, u32::from(percent));
            return set_brightness(self.handle(index), level);
        }
        let (min, _, max) = self.get_brightness(index)?;
        let level = level_for_percent(min, max, u32::from(percent));
        set_brightness(self.handle(index), level)
    }
}

impl Drop for MonitorSet {
    fn drop(&mut self) {
        if !self.raw.is_empty() {
            unsafe {
                // Destroying may fail, but there is nothing useful to do about
                // it during unwind; ignore the result.
                let _ = DestroyPhysicalMonitors(&self.raw);
            }
        }
    }
}

/// Read (min, current, max) brightness levels from a physical monitor handle.
pub fn get_brightness(handle: HANDLE) -> Result<(u32, u32, u32)> {
    let (mut min, mut current, mut max) = (0u32, 0u32, 0u32);
    // The dxva2 functions return a raw BOOL (i32) in windows 0.58.
    let succeeded = unsafe { GetMonitorBrightness(handle, &mut min, &mut current, &mut max) };
    if succeeded == 0 {
        return Err(Error::from_win32());
    }
    Ok((min, current, max))
}

/// Write a raw brightness level to a physical monitor handle.
pub fn set_brightness(handle: HANDLE, level: u32) -> Result<()> {
    let succeeded = unsafe { SetMonitorBrightness(handle, level) };
    if succeeded == 0 {
        return Err(Error::from_win32());
    }
    Ok(())
}

/// Map a percent (0..=100) to a raw brightness level in [min, max].
pub fn level_for_percent(min: u32, max: u32, percent: u32) -> u32 {
    if max <= min {
        return min;
    }
    let percent = percent.min(100) as u64;
    let range = (max - min) as u64;
    min + ((range * percent) / 100) as u32
}

/// Map a raw brightness level back to a percent (0..=100).
///
/// Returns `None` when the monitor reports a degenerate range (max <= min).
pub fn percent_for_level(min: u32, current: u32, max: u32) -> Option<u32> {
    if max <= min {
        return None;
    }
    let range = (max - min) as u64;
    let current = current.clamp(min, max) as u64;
    let percent = ((current - (min as u64)) * 100 + range / 2) / range;
    Some(percent.min(100) as u32)
}

/// Clamp any integer percent expression into the valid 0..=100 range.
pub fn clamp_percent(value: i64) -> u8 {
    value.clamp(0, 100) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_mapping_basic() {
        assert_eq!(level_for_percent(0, 100, 0), 0);
        assert_eq!(level_for_percent(0, 100, 50), 50);
        assert_eq!(level_for_percent(0, 100, 100), 100);
        assert_eq!(level_for_percent(0, 255, 50), 127);
        assert_eq!(level_for_percent(10, 110, 0), 10);
        assert_eq!(level_for_percent(10, 110, 100), 110);
        assert_eq!(level_for_percent(0, 101, 50), 50);
        assert_eq!(level_for_percent(0, 3, 100), 3);
        assert_eq!(level_for_percent(0, 2, 33), 0);
    }

    #[test]
    fn level_mapping_extremes() {
        assert_eq!(level_for_percent(0, u32::MAX, 100), u32::MAX);
        assert_eq!(level_for_percent(0, u32::MAX, 0), 0);
        assert_eq!(level_for_percent(u32::MAX - 10, u32::MAX, 0), u32::MAX - 10);
        assert_eq!(level_for_percent(5, 5, 100), 5); // degenerate range
    }

    #[test]
    fn percent_mapping() {
        assert_eq!(percent_for_level(0, 50, 100), Some(50));
        assert_eq!(percent_for_level(0, 0, 100), Some(0));
        assert_eq!(percent_for_level(0, 100, 100), Some(100));
        assert_eq!(percent_for_level(10, 110, 110), Some(100));
        assert_eq!(percent_for_level(0, 0, 0), None);
        assert_eq!(percent_for_level(0, 255, 0), None);
        assert_eq!(percent_for_level(5, 3, 10), Some(0)); // current clamped into range
        assert_eq!(percent_for_level(5, 200, 10), Some(100));
    }

    #[test]
    fn percent_roundtrip() {
        for (min, max) in [(0u32, 100u32), (10, 210), (0, 255), (1, 101)] {
            for pct in 0..=100u32 {
                let level = level_for_percent(min, max, pct);
                let back = percent_for_level(min, level, max).expect("non-degenerate range");
                assert!(
                    (i64::from(back) - i64::from(pct)).abs() <= 1,
                    "min {min} max {max} pct {pct}: level {level} maps back to {back}"
                );
            }
        }
    }

    #[test]
    fn clamp_percent_tests() {
        assert_eq!(clamp_percent(-5), 0);
        assert_eq!(clamp_percent(0), 0);
        assert_eq!(clamp_percent(42), 42);
        assert_eq!(clamp_percent(100), 100);
        assert_eq!(clamp_percent(150), 100);
    }
}
