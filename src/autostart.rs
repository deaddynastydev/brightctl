//! Windows autostart via the per-user `HKCU\...\Run` registry key.
//!
//! The registry itself is never touched by unit tests; only the pure
//! data-formatting helper is tested.

use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};
use winreg::RegKey;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "brightctl";

/// Format the registry data string for `exe`: a quoted path plus `--tray`,
/// so paths with spaces survive and the GUI starts into the tray.
fn format_run_value(exe: &str) -> String {
    format!("\"{exe}\" --tray")
}

/// Is the `brightctl` autostart value present in the current user's Run key?
pub fn is_enabled() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu.open_subkey_with_flags(RUN_KEY, KEY_QUERY_VALUE) {
        Ok(key) => key.get_raw_value(VALUE_NAME).is_ok(),
        Err(_) => false,
    }
}

/// Enable or disable autostart for the currently running executable.
///
/// Disabling deletes the value; a missing value or missing key counts as
/// success (already disabled).
pub fn set_enabled(enable: bool) -> Result<(), String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if enable {
        let exe = std::env::current_exe()
            .map_err(|e| format!("не удалось определить путь к программе: {e}"))?;
        let (key, _) = hkcu
            .create_subkey(RUN_KEY)
            .map_err(|e| format!("не удалось открыть ключ автозапуска: {e}"))?;
        key.set_value(VALUE_NAME, &format_run_value(&exe.to_string_lossy()))
            .map_err(|e| format!("не удалось записать автозапуск: {e}"))
    } else {
        match hkcu.open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE) {
            Ok(key) => match key.delete_value(VALUE_NAME) {
                Ok(()) => Ok(()),
                // Value already absent: that is the state we wanted.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("не удалось удалить автозапуск: {e}")),
            },
            // Key itself absent: autostart is already disabled.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("не удалось открыть ключ автозапуска: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_value_is_quoted_and_has_tray_flag() {
        assert_eq!(
            format_run_value(r"C:\Program Files\brightctl\brightgui.exe"),
            r#""C:\Program Files\brightctl\brightgui.exe" --tray"#
        );
    }

    #[test]
    fn run_value_quotes_plain_paths_too() {
        assert_eq!(
            format_run_value(r"C:\tools\brightgui.exe"),
            r#""C:\tools\brightgui.exe" --tray"#
        );
    }

    #[test]
    fn run_value_keeps_inner_text_verbatim() {
        let exe = r"D:\Мои программы\brightctl\brightgui.exe";
        assert_eq!(format_run_value(exe), format!("\"{exe}\" --tray"));
    }
}
