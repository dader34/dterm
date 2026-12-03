# dterm

A translucent, tabbed terminal for macOS with a Frutiger Aero look. Written in
Rust directly against AppKit: no GUI toolkit, and the terminal emulator, tab
bar and settings panel are all its own code.

## Features

- Glass window with adjustable tint and background blur, dark or light shade
- Tabs on the top or the left; drag to reorder, double-click to rename
- Tabs, their folders and recent output are restored after a restart
- Mouse and keyboard copy and paste, optional copy on select
- Pasting a picture saves it as a PNG and pastes its path, which Claude Code
  attaches as an image; files copied in Finder paste as their paths
- Command-click to open links, including ones wrapped over several rows
- Command-click a file or folder path to show it in Finder
- The title strip shows the tab's folder and how long its program has been running
- Tabs show a ring while they print in the background and a dot once they
  finish unwatched; the Dock icon counts them and bounces
- Find in a tab's history, reopen a closed tab, click the folder to copy it
- Buttons open the tab's folder in Finder or Visual Studio Code
- Reloads into a newer build without closing tabs or stopping what runs in them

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
| ⌘T / ⌘W / ⌘⇧T | New tab / close tab / reopen closed tab |
| ⌘F, then Return / ⇧Return | Find; older / newer match |
| ⌘1–9, ⌘⇧[ / ⌘⇧] | Switch tabs |
| ⌘C / ⌘V / ⌘A | Copy / paste / select all |
| ⌘K | Clear |
| ⌘⇧R | Reload dterm |
| ⌘+ / ⌘- / ⌘0 | Text size |
| ⌘, | Settings |

## Updating

Replace the app with the new build, then press ⌘⇧R (or right-click, Reload
dterm). The new build takes over every tab with its shell and programs still
running. If it fails to start, the old one carries on.

A program can report the folder it is working in with the OSC 7 escape; the
title strip and buttons then follow it instead of the shell's folder. One that
only reports changes can keep its last folder in `/tmp/dterm-cwd-<pid>`, which
dterm clears when it starts.

A restored tab runs the one line in `tab-<id>.run`, if that file exists in the
settings folder, once its shell is ready, then deletes the file.

Settings and saved tabs live in `~/Library/Application Support/dterm`.

## Limits

- No dead keys or input methods yet
- Text does not re-wrap when the window is resized
- Background blur uses a private macOS call
