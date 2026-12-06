//! Interactive menu mode, used when brightctl is started without
//! command-line arguments (for example, by double-clicking the exe in
//! Explorer), so the console window stays open until the user quits.

use std::io::{BufRead, Write};

use crate::Command;

/// UTF-8 console code page, so Cyrillic text renders correctly in conhost.
const CP_UTF8: u32 = 65001;

const MENU: &str = "\
brightctl — управление яркостью монитора
Команды:
  list             список мониторов и яркость
  get [N]          текущая яркость (N — номер монитора из list)
  set <P> [N]      установить яркость P (0..100)
  inc <D> [N]      увеличить яркость на D
  dec <D> [N]      уменьшить яркость на D
  q                выход";

/// Best-effort switch of the console code page to UTF-8.
///
/// Failures (e.g. no console attached) are silently ignored.
fn set_console_utf8() {
    use windows::Win32::System::Console::{SetConsoleCP, SetConsoleOutputCP};
    unsafe {
        let _ = SetConsoleOutputCP(CP_UTF8);
        let _ = SetConsoleCP(CP_UTF8);
    }
}

/// Entry point for the no-argument interactive mode.
pub fn run_interactive() -> i32 {
    set_console_utf8();
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut out = stdout.lock();
    run_loop(&mut input, &mut out)
}

/// The interactive loop. Input and output are generic so tests can drive it
/// with in-memory buffers. Never panics on I/O errors: any read failure is
/// treated as EOF and any write failure is ignored.
fn run_loop<R: BufRead, W: Write>(input: &mut R, out: &mut W) -> i32 {
    let _ = writeln!(out, "{MENU}");
    let _ = writeln!(out);
    loop {
        let _ = write!(out, "> ");
        let _ = out.flush();

        let mut line = String::new();
        match input.read_line(&mut line) {
            // EOF (closed stdin): leave at once instead of spinning forever.
            Ok(0) | Err(_) => return 0,
            Ok(_) => {}
        }

        // Strip a leading BOM if the caller's pipe emitted one (some
        // pipelines prepend U+FEFF to the first line), then trim whitespace.
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            // Empty line: just re-prompt.
            continue;
        }

        // `help` reprints the menu; it is not a Command.
        let first = trimmed
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if first == "h" || first == "help" {
            let _ = writeln!(out, "{MENU}");
            let _ = writeln!(out);
            continue;
        }

        match parse_line(trimmed) {
            Ok(Some(command)) => {
                // Errors (and the exit code) are handled inside `run`; the
                // loop always continues.
                crate::run(command);
            }
            Ok(None) => {
                let _ = writeln!(out, "Выход.");
                return 0;
            }
            Err(msg) => {
                let _ = writeln!(out, "Ошибка: {msg}");
            }
        }
    }
}

/// Parse one trimmed input line.
///
/// * `Ok(Some(command))` — a valid command to execute,
/// * `Ok(None)` — quit (`q`, `quit`, `exit`),
/// * `Err(msg)` — invalid input; `msg` is a user-facing message.
fn parse_line(line: &str) -> Result<Option<Command>, String> {
    let line = line.trim();
    let mut parts = line.split_whitespace();
    let cmd = match parts.next() {
        Some(cmd) => cmd,
        None => {
            return Err("введите команду (help — список команд)".to_string());
        }
    };
    let args: Vec<&str> = parts.collect();

    match cmd.to_ascii_lowercase().as_str() {
        "q" | "quit" | "exit" => Ok(None),
        "l" | "list" => {
            expect_no_args(&args, "list")?;
            Ok(Some(Command::List))
        }
        "g" | "get" => {
            let monitor_index = optional_index(&args)?;
            Ok(Some(Command::Get { monitor_index }))
        }
        "s" | "set" => {
            if args.is_empty() {
                return Err("использование: set <P> [N] — укажите яркость P (0..100)".to_string());
            }
            let percent = parse_percent(args[0])?;
            let monitor_index = optional_index(&args[1..])?;
            Ok(Some(Command::Set {
                percent,
                monitor_index,
            }))
        }
        "+" | "inc" => {
            if args.is_empty() {
                return Err("использование: inc <D> [N] — укажите шаг D".to_string());
            }
            let delta = parse_delta(args[0])?;
            let monitor_index = optional_index(&args[1..])?;
            Ok(Some(Command::Inc {
                delta,
                monitor_index,
            }))
        }
        "-" | "dec" => {
            if args.is_empty() {
                return Err("использование: dec <D> [N] — укажите шаг D".to_string());
            }
            let delta = parse_delta(args[0])?;
            let monitor_index = optional_index(&args[1..])?;
            Ok(Some(Command::Dec {
                delta,
                monitor_index,
            }))
        }
        other => Err(format!("неизвестная команда: {other} (help — список команд)")),
    }
}

/// Reject any extra arguments after a command that takes none.
fn expect_no_args(args: &[&str], cmd: &str) -> Result<(), String> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(format!("команда {cmd} не принимает аргументов"))
    }
}

/// Parse the optional monitor index (the only allowed extra argument).
fn optional_index(args: &[&str]) -> Result<Option<usize>, String> {
    match args.len() {
        0 => Ok(None),
        1 => args[0]
            .parse::<usize>()
            .map(Some)
            .map_err(|_| format!("номер монитора должен быть целым числом, получено: {}", args[0])),
        _ => Err("слишком много аргументов".to_string()),
    }
}

/// Parse a brightness percent: must be a u8 in 0..=100 (the same range the
/// CLI accepts before clamping).
fn parse_percent(arg: &str) -> Result<u8, String> {
    let percent = arg
        .parse::<u8>()
        .map_err(|_| format!("яркость должна быть числом 0..100, получено: {arg}"))?;
    if percent > 100 {
        return Err(format!("яркость должна быть в диапазоне 0..100, получено {percent}"));
    }
    Ok(percent)
}

/// Parse an inc/dec delta: u32, as in the CLI.
fn parse_delta(arg: &str) -> Result<u32, String> {
    arg.parse::<u32>()
        .map_err(|_| format!("шаг должен быть целым неотрицательным числом, получено: {arg}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parse_list_and_aliases() {
        assert!(matches!(parse_line("list"), Ok(Some(Command::List))));
        assert!(matches!(parse_line("l"), Ok(Some(Command::List))));
        assert!(matches!(parse_line("  list  "), Ok(Some(Command::List))));
        assert!(parse_line("list 0").is_err());
    }

    #[test]
    fn parse_get() {
        assert!(matches!(
            parse_line("get 1"),
            Ok(Some(Command::Get {
                monitor_index: Some(1)
            }))
        ));
        assert!(matches!(
            parse_line("g"),
            Ok(Some(Command::Get { monitor_index: None }))
        ));
        assert!(parse_line("get -1").is_err());
    }

    #[test]
    fn parse_set() {
        assert!(matches!(
            parse_line("set 50"),
            Ok(Some(Command::Set {
                percent: 50,
                monitor_index: None
            }))
        ));
        assert!(matches!(
            parse_line("s 100 0"),
            Ok(Some(Command::Set {
                percent: 100,
                monitor_index: Some(0)
            }))
        ));
    }

    #[test]
    fn parse_set_rejects_bad_percent() {
        assert!(parse_line("set 150").is_err());
        assert!(parse_line("set abc").is_err());
        assert!(parse_line("set -5").is_err());
        assert!(parse_line("set").is_err());
        assert!(parse_line("set 50 1 2").is_err());
    }

    #[test]
    fn parse_inc_dec() {
        assert!(matches!(
            parse_line("+ 10"),
            Ok(Some(Command::Inc {
                delta: 10,
                monitor_index: None
            }))
        ));
        assert!(matches!(
            parse_line("inc 5 0"),
            Ok(Some(Command::Inc {
                delta: 5,
                monitor_index: Some(0)
            }))
        ));
        assert!(matches!(
            parse_line("- 5"),
            Ok(Some(Command::Dec {
                delta: 5,
                monitor_index: None
            }))
        ));
        assert!(matches!(
            parse_line("dec 0"),
            Ok(Some(Command::Dec {
                delta: 0,
                monitor_index: None
            }))
        ));
        assert!(parse_line("inc").is_err());
        assert!(parse_line("dec abc").is_err());
        assert!(parse_line("- -5").is_err());
    }

    #[test]
    fn parse_quit_and_unknown() {
        assert!(matches!(parse_line("q"), Ok(None)));
        assert!(matches!(parse_line("quit"), Ok(None)));
        assert!(matches!(parse_line("exit"), Ok(None)));
        assert!(parse_line("bogus").is_err());
        assert!(parse_line("").is_err());
        assert!(parse_line("   ").is_err());
    }

    #[test]
    fn eof_returns_zero_without_looping() {
        let mut input = Cursor::new(String::new());
        let mut out: Vec<u8> = Vec::new();
        let code = run_loop(&mut input, &mut out);
        assert_eq!(code, 0);
        let text = String::from_utf8(out).expect("utf-8 output");
        assert_eq!(
            text.matches("Команды:").count(),
            1,
            "menu must be printed exactly once: {text}"
        );
    }

    #[test]
    fn quit_line_exits_with_zero() {
        let mut input = Cursor::new("q\n".to_string());
        let mut out: Vec<u8> = Vec::new();
        let code = run_loop(&mut input, &mut out);
        assert_eq!(code, 0);
        let text = String::from_utf8(out).expect("utf-8 output");
        assert!(text.contains("Выход."), "got: {text}");
        assert_eq!(text.matches("Команды:").count(), 1, "menu printed once");
    }

    #[test]
    fn empty_lines_and_errors_keep_looping() {
        let mut input = Cursor::new("\n   \nbogus\nq\n".to_string());
        let mut out: Vec<u8> = Vec::new();
        let code = run_loop(&mut input, &mut out);
        assert_eq!(code, 0);
        let text = String::from_utf8(out).expect("utf-8 output");
        assert!(text.contains("Ошибка: неизвестная команда: bogus"), "got: {text}");
        assert!(text.contains("Выход."), "got: {text}");
    }

    #[test]
    fn help_reprints_menu() {
        let mut input = Cursor::new("h\nhelp\nq\n".to_string());
        let mut out: Vec<u8> = Vec::new();
        let code = run_loop(&mut input, &mut out);
        assert_eq!(code, 0);
        let text = String::from_utf8(out).expect("utf-8 output");
        // Initial menu + two reprints.
        assert_eq!(text.matches("Команды:").count(), 3, "got: {text}");
    }

    #[test]
    fn bom_prefixed_first_line_is_handled() {
        // Some pipelines (e.g. PowerShell) prepend U+FEFF to the first line.
        let mut input = Cursor::new("\u{feff}q\n".to_string());
        let mut out: Vec<u8> = Vec::new();
        let code = run_loop(&mut input, &mut out);
        assert_eq!(code, 0);
        let text = String::from_utf8(out).expect("utf-8 output");
        assert!(text.contains("Выход."), "got: {text}");
        assert!(!text.contains("Ошибка"), "got: {text}");
    }
}
