# dterm

A translucent, tabbed terminal for macOS with a Frutiger Aero look. Written in
Rust directly against AppKit: no GUI toolkit, and the terminal emulator, tab
bar and settings panel are all its own code.

## Features

- Glass window with adjustable tint and background blur, dark or light shade
- Tabs on the top or the left; drag to reorder, double-click to rename
- Tabs, their folders and recent output are restored after a restart
- Mouse and keyboard copy and paste, optional copy on select
- Command-click to open links, including ones wrapped over several rows

## Build

Needs Rust and the Xcode command line tools.

```sh
./bundle.sh        # builds dterm.app in this folder
cargo run          # or run it straight from the terminal
./dmg.sh           # packs dterm.app into a disk image
```

## Shortcuts

| Keys | Action |
| --- | --- |
| ⌘T / ⌘W | New tab / close tab |
| ⌘1–9, ⌘⇧[ / ⌘⇧] | Switch tabs |
| ⌘C / ⌘V / ⌘A | Copy / paste / select all |
| ⌘K | Clear |
| ⌘+ / ⌘- / ⌘0 | Text size |
| ⌘, | Settings |

Settings and saved tabs live in `~/Library/Application Support/dterm`.

## Limits

- No dead keys or input methods yet
- Text does not re-wrap when the window is resized
- Background blur uses a private macOS call
