//! Laptop internal-panel fallback via WMI (`root\wmi`).
//!
//! Reading uses the `wmi` crate; writing uses PowerShell's CIM cmdlets
//! (`WmiSetBrightness`), which keeps the method-invocation path simple and
//! reliable.

use serde::Deserialize;
use wmi::{COMLibrary, WMIConnection};

#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
struct WmiBrightness {
    current_brightness: u8,
}

/// Read the current brightness percent of the internal panel.
pub fn get_percent() -> Result<u8, String> {
    let com = COMLibrary::new().map_err(|e| format!("WMI: COM init failed: {e}"))?;
    let conn = WMIConnection::new(com).map_err(|e| format!("WMI: connection failed: {e}"))?;
    let rows: Vec<WmiBrightness> = conn
        .raw_query("SELECT CurrentBrightness FROM WmiMonitorBrightness")
        .map_err(|e| format!("WMI: query failed: {e}"))?;
    rows.first()
        .map(|row| row.current_brightness)
        .ok_or_else(|| "WMI: no brightness-capable internal panel found".to_string())
}

/// Set the internal panel brightness to `percent` (0..=100).
pub fn set_percent(percent: u8) -> Result<(), String> {
    if percent > 100 {
        return Err(format!(
            "WMI: brightness percent must be between 0 and 100, got {percent}"
        ));
    }
    let script = format!(
        "(Get-CimInstance -Namespace root/wmi -ClassName WmiMonitorBrightnessMethods).WmiSetBrightness(1, {percent})"
    );
    run_powershell(&script)
}

fn run_powershell(script: &str) -> Result<(), String> {
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| format!("failed to run PowerShell: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let code = output.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "WMI: PowerShell failed (exit code {code}): {}",
        stderr.trim()
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_out_of_range_percent() {
        let err = super::set_percent(101);
        // Should be rejected locally, before ever spawning PowerShell.
        assert!(err.is_err());
        assert!(err.unwrap_err().contains("between 0 and 100"));
    }
}
