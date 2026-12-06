# brightctl

[![CI](https://github.com/deaddynastydev/brightctl/actions/workflows/ci.yml/badge.svg)](https://github.com/deaddynastydev/brightctl/actions/workflows/ci.yml) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE) [![Release](https://img.shields.io/github/v/release/deaddynastydev/brightctl)](https://github.com/deaddynastydev/brightctl/releases/latest)

Monitor brightness control for Windows: a command-line tool, an interactive
terminal mode and a desktop GUI — all speaking DDC/CI to external monitors,
with an automatic WMI fallback for laptop panels that have no DDC/CI.

**English** below; русская версия — во второй половине файла.

---

## 1. English

### What it is

`brightctl` controls monitor brightness on Windows without vendor software.

- **brightctl** — a small CLI: list monitors, get or set brightness, step it
  up and down, plus an interactive terminal menu when started without
  arguments.
- **brightgui** — a dark, Windows-11-styled desktop app: a big percent
  readout, a slider, steppers and presets, multi-monitor selection, a tray
  icon with a popup slider, optional brightness restore on start and Windows
  autostart.

Brightness is written through **DDC/CI** (the standard monitor control
channel, `dxva2.dll`) when the monitor supports it; on laptops and panels
without DDC/CI the GUI falls back to **WMI** (`WmiMonitorBrightnessMethods`
via PowerShell), which is slower but works for built-in displays.

### Download

A ready installer ships with every release — no Rust toolchain required:

**[Download the latest installer →](https://github.com/deaddynastydev/brightctl/releases/latest)**

Run the downloaded `brightctl-<version>-setup.exe`: it installs per-user (no admin rights) into `%LOCALAPPDATA%\Programs\brightctl`, adds Start Menu shortcuts for both `brightctl.exe` and `brightgui.exe`, and can be removed any time via Windows Settings → Apps.

### Build

Requires Rust (see *Troubleshooting* for the toolchain note).

```powershell
cargo build --release
```

Artifacts:

| Binary | Path |
|---|---|
| CLI | `target\release\brightctl.exe` |
| GUI | `target\release\brightgui.exe` |

### Installer (build it yourself)

If you prefer building from source: after `cargo build --release`, compile the installer with Inno Setup (`packaging\brightctl.iss`) and run `packaging\output\brightctl-<version>-setup.exe`. The result installs exactly like the downloaded one — per-user, without admin rights.

### CLI usage

| Command | Example | Meaning |
|---|---|---|
| `list` | `brightctl list` | List monitors and their current brightness |
| `get [N]` | `brightctl get 0` | Read brightness of monitor `N` (from `list`) |
| `set <P> [N]` | `brightctl set 40 0` | Set brightness to `P` percent (0..100) |
| `inc <D> [N]` | `brightctl inc 5` | Increase brightness by `D` |
| `dec <D> [N]` | `brightctl dec 10` | Decrease brightness by `D` |

### Interactive terminal mode

Run `brightctl` with no arguments (e.g. by double-clicking the exe) and you
get a numbered menu: list, get, set, inc, dec — type `q` and press Enter to
exit. The same menu accepts the command names directly (`set 50`).

### GUI

- Big monospace percent readout that highlights briefly after a change.
- Full-width slider with sun icons; while dragging, hardware writes are
  throttled (80 ms for DDC/CI, 400 ms for the slower WMI path) and the final
  value is written on release.
- Steppers **−5 / −1 / +1 / +5** and preset chips **25 / 50 / 75 / 100**
  (the active preset is highlighted).
- Hotkeys: **← →** = ±1, **↑ ↓** = ±5 (skipped while the slider itself has
  keyboard focus).
- With several DDC/CI monitors: a dropdown to pick one monitor or
  **«Все мониторы»** (all at once); the background re-reads the selected
  monitor every 3 s so externally changed brightness (monitor buttons,
  other tools) is picked up.
- Dark Windows-11-style theme: rounded window corners, dark caption and
  border colors via DWM, pill-shaped buttons with hover and accent-tinted
  pressed states.
- The **✕ (Close) button hides the window into the tray** when the tray
  icon is available; use the tray menu to bring it back or quit.

### Tray icon and popup slider

`brightgui` places an amber sun icon in the notification area:

- **Left-click** opens a small popup near the tray: percent readout, a small
  sun and a slider that drives the same throttled write logic as the main
  window. It closes on **Esc**, the **✕** button, or another left-click on
  the tray icon.
- **Right-click** opens the menu: **«Открыть»** (show the main window),
  checkable **«Автозапуск»** (autostart with Windows), separator,
  **«Выход»** (quit).
- `--tray` / `--minimized` (e.g. for autostart): the GUI starts with the
  saved brightness applied and the main window hidden — only the tray icon
  is shown.
- Single-instance guard: a second `brightgui.exe` instance exits
  immediately (named mutex).

### Autostart and saved brightness

- The **«Автозапуск»** check item in the tray menu and the
  **«Автозапуск с Windows»** toggle in the GUI both write the real registry
  value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (value
  name `brightctl`, data `"<path to brightgui.exe>" --tray`).
- The **«Запоминать яркость и применять при запуске»** toggle stores every
  committed brightness change to `%APPDATA%\brightctl\config.json` and
  applies it at the next start. Turn the toggle off and nothing is restored
  (the config file itself stays harmless).

### DDC/CI vs WMI

- **DDC/CI** (external monitors over HDMI/DisplayPort/DVI with the feature
  enabled) — fast, per-monitor, allows selecting "all monitors".
- **WMI** (built-in laptop panels) — one display, each write spawns a
  PowerShell call (~1 s), so updates are throttled and committed on slider
  release.

### Troubleshooting

- **"Мониторы с DDC/CI не найдены"** — the monitor has no DDC/CI (or it is
  disabled in the monitor OSD): enable DDC/CI in the monitor's own menu,
  check the cable (some HDMI–VGA adapters swallow DDC/CI). Laptop panels
  automatically use the WMI fallback instead.
- **Nothing happens when setting brightness** — check the monitor OSD for a
  "DDC/CI" toggle, try another cable/port, and test with `brightctl set 50`.
- **GUI looks unstyled / build fails with linker errors** — this repo pins
  `stable-x86_64-pc-windows-msvc` via `rust-toolchain.toml` because the
  machine's `gnu` toolchain is broken; keep the pin or use another machine
  with the MSVC toolchain.
- **Config lost / ignored** — `%APPDATA%\brightctl\config.json` is
  recreated with defaults if it is missing or corrupt.

---

## 2. Русский

### Что это

`brightctl` управляет яркостью мониторов в Windows без фирменных утилит
производителя.

- **brightctl** — небольшая утилита командной строки: список мониторов,
  чтение и установка яркости, шаг вверх/вниз; без аргументов запускается
  интерактивное меню в терминале.
- **brightgui** — тёмное настольное приложение в стиле Windows 11: крупный
  процент, слайдер, степперы и пресеты, выбор монитора, значок в трее со
  всплывающим слайдером, запоминание яркости при запуске и автозапуск с
  Windows.

Яркость записывается через **DDC/CI** (стандартный канал управления
монитором, `dxva2.dll`), если монитор его поддерживает; на ноутбуках и
панелях без DDC/CI графическая оболочка переключается на **WMI**
(`WmiMonitorBrightnessMethods` через PowerShell) — медленнее, но работает
для встроенных экранов.

### Скачивание

К каждому релизу публикуется готовый установщик — тулчейн Rust не нужен:

**[Скачать последний установщик →](https://github.com/deaddynastydev/brightctl/releases/latest)**

Запустите скачанный `brightctl-<версия>-setup.exe`: установка выполняется для текущего пользователя (без прав администратора) в `%LOCALAPPDATA%\Programs\brightctl`, ярлыки обеих программ (`brightctl.exe` и `brightgui.exe`) попадают в меню «Пуск». Удалить можно в любой момент через «Параметры Windows» → «Приложения».

### Сборка

Нужен Rust (см. «Решение проблем» про тулчейн).

```powershell
cargo build --release
```

Результаты сборки:

| Программа | Путь |
|---|---|
| CLI | `target\release\brightctl.exe` |
| GUI | `target\release\brightgui.exe` |

### Установщик (сборка вручную)

Если хотите собрать всё самостоятельно: после `cargo build --release` скомпилируйте установщик с помощью Inno Setup (`packaging\brightctl.iss`) и запустите `packaging\output\brightctl-<версия>-setup.exe`. Ставится точно так же, как скачанный — для текущего пользователя, без прав администратора.

### Команды CLI

| Команда | Пример | Значение |
|---|---|---|
| `list` | `brightctl list` | Список мониторов и текущая яркость |
| `get [N]` | `brightctl get 0` | Текущая яркость монитора `N` (номер из `list`) |
| `set <P> [N]` | `brightctl set 40 0` | Установить яркость `P` процентов (0..100) |
| `inc <D> [N]` | `brightctl inc 5` | Увеличить яркость на `D` |
| `dec <D> [N]` | `brightctl dec 10` | Уменьшить яркость на `D` |

### Интерактивный режим терминала

Запустите `brightctl` без аргументов (например, двойным щелчком по exe) —
появится нумерованное меню: список, get, set, inc, dec. Введите `q` и
нажмите Enter, чтобы выйти. Меню понимает и названия команд напрямую
(`set 50`).

### Графический интерфейс

- Крупный моноширинный процент, который ненадолго подсвечивается после
  изменения.
- Слайдер на всю ширину с иконками-солнцами; во время перетаскивания записи
  в монитор сглаживаются троттлингом (80 мс для DDC/CI, 400 мс для медленного
  пути WMI), финальное значение записывается при отпускании.
- Степперы **−5 / −1 / +1 / +5** и пресеты **25 / 50 / 75 / 100** (активный
  пресет подсвечен).
- Горячие клавиши: **← →** = ±1, **↑ ↓** = ±5 (пока слайдер в фокусе — он
  сам обрабатывает стрелки).
- При нескольких мониторах с DDC/CI: выпадающий список выбора одного
  монитора или **«Все мониторы»** (запись во все сразу); раз в 3 секунды
  яркость перечитывается, чтобы подхватить внешние изменения (кнопки
  монитора, другие программы).
- Тёмная тема в стиле Windows 11: скруглённые углы окна, тёмные цвета
  заголовка и рамки через DWM, «pill»-кнопки с эффектами наведения и
  акцентной нажатием.
- Кнопка **✕ (закрыть) прячет окно в трей**, если значок в трее доступен;
  вернуть окно или выйти можно через меню трея.

### Значок в трее и всплывающий слайдер

`brightgui` помещает янтарное солнце в область уведомлений:

- **Левый клик** открывает маленькое окно возле трея: процент, маленькое
  солнце и слайдер, который использует ту же логику записи с троттлингом,
  что и главное окно. Закрывается по **Esc**, кнопке **✕** или повторному
  левому клику по значку.
- **Правый клик** открывает меню: **«Открыть»** (показать главное окно),
  пункт с галочкой **«Автозапуск»** (запуск вместе с Windows), разделитель
  и **«Выход»**.
- `--tray` / `--minimized` (например, для автозапуска): программа стартует,
  применяет сохранённую яркость и держит главное окно скрытым — виден только
  значок в трее.
- Защита от повторного запуска: второй экземпляр `brightgui.exe` немедленно
  завершается (именованный мьютекс).

### Автозапуск и запоминание яркости

- Галочка **«Автозапуск»** в меню трея и переключатель
  **«Автозапуск с Windows»** в окне программы пишут реальную запись в реестр
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (имя параметра
  `brightctl`, значение `"<путь к brightgui.exe>" --tray`).
- Переключатель **«Запоминать яркость и применять при запуске»** сохраняет
  каждое подтверждённое изменение яркости в
  `%APPDATA%\brightctl\config.json` и применяет его при следующем запуске.
  Если выключить переключатель, яркость не восстанавливается (сам файл
  конфигурации остаётся, но не мешает).

### DDC/CI и WMI

- **DDC/CI** (внешние мониторы по HDMI/DisplayPort/DVI с включённой
  функцией) — быстро, по каждому монитору отдельно, есть режим «все
  мониторы».
- **WMI** (встроенные экраны ноутбуков) — один дисплей, каждая запись
  запускает PowerShell (~1 с), поэтому изменения троттлятся и применяются
  при отпускании слайдера.

### Решение проблем

- **«Мониторы с DDC/CI не найдены»** — у монитора нет DDC/CI (или он
  отключён в собственном меню монитора): включите DDC/CI в OSD монитора,
  проверьте кабель (некоторые переходники HDMI–VGA не пропускают DDC/CI).
  Панели ноутбуков автоматически используют резервный путь через WMI.
- **Установка яркости ничего не меняет** — проверьте в меню монитора
  переключатель «DDC/CI», попробуйте другой кабель или порт и проверьте
  командой `brightctl set 50`.
- **У графического окна нет стиля / сборка падает с ошибками линковки** —
  в репозитории через `rust-toolchain.toml` закреплён
  `stable-x86_64-pc-windows-msvc`, потому что `gnu`-тулчейн на этой машине
  сломан; не снимайте закрепление или собирайте на машине с MSVC-тулчейном.
- **Конфиг потерян или игнорируется** — файл
  `%APPDATA%\brightctl\config.json` пересоздаётся с настройками по
  умолчанию, если он отсутствует или повреждён.
