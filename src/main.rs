mod interactive;

use brightctl::monitors::{self, MonitorSet};
use brightctl::wmi;
use clap::{Parser, Subcommand};

/// Control monitor brightness on Windows.
///
/// External monitors use DDC/CI (dxva2 physical monitor API). When no
/// monitor supports DDC/CI, the WMI fallback for laptop internal panels is
/// used automatically.
#[derive(Parser)]
#[command(
    name = "brightctl",
    version,
    about = "Control monitor brightness on Windows (DDC/CI, with WMI fallback)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List monitors with their brightness support and current values
    List,
    /// Get the current brightness percent of one monitor, or all monitors
    Get {
        /// Zero-based monitor index (see `list`)
        #[arg(value_name = "MONITOR_INDEX")]
        monitor_index: Option<usize>,
    },
    /// Set brightness to PERCENT (0-100)
    Set {
        /// Target brightness in percent
        percent: u8,
        /// Zero-based monitor index (see `list`)
        #[arg(value_name = "MONITOR_INDEX")]
        monitor_index: Option<usize>,
    },
    /// Increase brightness by DELTA percent (clamped at 100)
    Inc {
        /// Percent increase
        delta: u32,
        /// Zero-based monitor index (see `list`)
        #[arg(value_name = "MONITOR_INDEX")]
        monitor_index: Option<usize>,
    },
    /// Decrease brightness by DELTA percent (clamped at 0)
    Dec {
        /// Percent decrease
        delta: u32,
        /// Zero-based monitor index (see `list`)
        #[arg(value_name = "MONITOR_INDEX")]
        monitor_index: Option<usize>,
    },
}

fn main() {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    };

    let code = match cli.command {
        Some(command) => run(command),
        // No subcommand: run the interactive menu loop so the console window
        // stays open (e.g. when the exe is double-clicked in Explorer).
        None => interactive::run_interactive(),
    };
    std::process::exit(code);
}

fn run(command: Command) -> i32 {
    match command {
        Command::List => list(),
        Command::Get { monitor_index } => get(monitor_index),
        Command::Set {
            percent,
            monitor_index,
        } => {
            if percent > 100 {
                eprintln!(
                    "error: PERCENT must be between 0 and 100, got {percent}"
                );
                return 1;
            }
            set_percent(percent, monitor_index)
        }
        Command::Inc {
            delta,
            monitor_index,
        } => adjust(i64::from(delta), monitor_index, "inc"),
        Command::Dec {
            delta,
            monitor_index,
        } => adjust(-i64::from(delta), monitor_index, "dec"),
    }
}

/// Resolve an optional monitor index into the list of targeted indexes.
fn resolve_targets(count: usize, index: Option<usize>) -> Result<Vec<usize>, String> {
    match index {
        None => Ok((0..count).collect()),
        Some(i) if i < count => Ok(vec![i]),
        Some(i) => Err(format!(
            "monitor index {i} out of range (0..{})",
            count.saturating_sub(1)
        )),
    }
}

fn enumerate_or_exit() -> Option<MonitorSet> {
    match MonitorSet::enumerate() {
        Ok(set) => Some(set),
        Err(e) => {
            eprintln!("error: failed to enumerate monitors: {e}");
            None
        }
    }
}

fn any_ddc_supported(set: &MonitorSet) -> bool {
    (0..set.len()).any(|i| set.get_brightness(i).is_ok())
}

fn list() -> i32 {
    let set = match enumerate_or_exit() {
        Some(set) => set,
        None => return 1,
    };

    let mut supported = 0usize;
    for i in 0..set.len() {
        let description = set.description(i);
        match set.get_brightness(i) {
            Ok((min, current, max)) => {
                supported += 1;
                let percent = monitors::percent_for_level(min, current, max).unwrap_or(0);
                println!(
                    "[{i}] {description}: brightness {percent}% (level {current}, min {min}, max {max})"
                );
            }
            Err(_) => {
                println!("[{i}] {description}: brightness unsupported (DDC/CI not available)");
            }
        }
    }

    if supported == 0 {
        // No DDC/CI anywhere: try the laptop internal-panel fallback.
        return wmi_list();
    }
    0
}

fn get(monitor_index: Option<usize>) -> i32 {
    let set = match enumerate_or_exit() {
        Some(set) => set,
        None => return 1,
    };

    if !any_ddc_supported(&set) {
        return wmi_get(monitor_index);
    }

    let targets = match resolve_targets(set.len(), monitor_index) {
        Ok(targets) => targets,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    for i in targets {
        let description = set.description(i);
        match set.get_brightness(i) {
            Ok((min, current, max)) => {
                let percent = monitors::percent_for_level(min, current, max).unwrap_or(0);
                println!("[{i}] {description}: {percent}%");
            }
            Err(_) => {
                println!("[{i}] {description}: brightness unsupported (DDC/CI not available)");
            }
        }
    }
    0
}

fn set_percent(percent: u8, monitor_index: Option<usize>) -> i32 {
    let set = match enumerate_or_exit() {
        Some(set) => set,
        None => return 1,
    };

    if !any_ddc_supported(&set) {
        return wmi_set(percent, monitor_index);
    }

    let targets = match resolve_targets(set.len(), monitor_index) {
        Ok(targets) => targets,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    for i in targets {
        match set.set_percent(i, percent) {
            Ok(()) => println!("set monitor {i} brightness to {percent}%"),
            Err(e) => {
                eprintln!("error: monitor {i}: {e}");
                return 1;
            }
        }
    }
    0
}

fn adjust(delta: i64, monitor_index: Option<usize>, verb: &str) -> i32 {
    let set = match enumerate_or_exit() {
        Some(set) => set,
        None => return 1,
    };

    if !any_ddc_supported(&set) {
        return wmi_adjust(delta, monitor_index, verb);
    }

    let targets = match resolve_targets(set.len(), monitor_index) {
        Ok(targets) => targets,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    for i in targets {
        let (min, current_level, max) = match set.get_brightness(i) {
            Ok(levels) => levels,
            Err(e) => {
                eprintln!("error: monitor {i}: {e}");
                return 1;
            }
        };
        let current = monitors::percent_for_level(min, current_level, max).unwrap_or(0) as i64;
        let new = monitors::clamp_percent(current + delta);
        match set.set_percent(i, new) {
            Ok(()) => println!("{verb} monitor {i}: {current}% -> {new}%"),
            Err(e) => {
                eprintln!("error: monitor {i}: {e}");
                return 1;
            }
        }
    }
    0
}

// ---------------------------------------------------------------------------
// WMI fallback (internal laptop panels)
// ---------------------------------------------------------------------------

/// Validate the monitor index in WMI mode (only the single internal panel
/// exists, so only index 0 is meaningful).
fn check_wmi_index(monitor_index: Option<usize>) -> bool {
    match monitor_index {
        None | Some(0) => true,
        Some(i) => {
            eprintln!("error: monitor index {i} out of range (WMI mode has a single internal panel)");
            false
        }
    }
}

fn wmi_list() -> i32 {
    match wmi::get_percent() {
        Ok(percent) => {
            println!("[0] brightness {percent}% (WMI, internal panel)");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn wmi_get(monitor_index: Option<usize>) -> i32 {
    if !check_wmi_index(monitor_index) {
        return 1;
    }
    match wmi::get_percent() {
        Ok(percent) => {
            println!("{percent}%");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn wmi_set(percent: u8, monitor_index: Option<usize>) -> i32 {
    if !check_wmi_index(monitor_index) {
        return 1;
    }
    match wmi::set_percent(percent) {
        Ok(()) => {
            println!("set internal panel brightness to {percent}%");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn wmi_adjust(delta: i64, monitor_index: Option<usize>, verb: &str) -> i32 {
    if !check_wmi_index(monitor_index) {
        return 1;
    }
    let current = match wmi::get_percent() {
        Ok(percent) => i64::from(percent),
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let new = monitors::clamp_percent(current + delta);
    match wmi::set_percent(new) {
        Ok(()) => {
            println!("{verb} internal panel: {current}% -> {new}%");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}
