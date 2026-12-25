# Rename RX 0.2.3

A lightweight, fast batch file renamer for Linux, written in Rust and inspired
by the workflow of **Rename X** for macOS.

## Downloads

- `Rename_RX-x86_64.AppImage` — Intel/AMD 64-bit
- `Rename_RX-aarch64.AppImage` — ARM 64-bit
- Matching `.zsync` files for delta updates

The AppImages are built on Debian 12 and require glibc **2.35 or newer**.

## What's new in 0.2.3

- **Interface size:** Settings → Appearance now includes an interface size
  selector (90%, 100%, 110%, 125% and 150%). It scales the entire interface and
  is remembered between launches.
- **Native zoom shortcuts:** `Ctrl++`, `Ctrl+=`, `Ctrl+-` and `Ctrl+0` use
  egui's native zoom and now update the interface size setting and save it
  automatically.
- **Duplicate rule order:** pressing `+` appends the new duplicate after the
  last existing instance of that rule, so repeated additions keep the order you
  entered.

## Highlights

- Live preview, validity report, transactional rename and undo.
- Rules: New Name, Replace, Regular Expression, Insert, Keep, Remove, Move,
  Serialize, Prefix, Suffix, Extension, Case and Sort.
- **Duplicate rule rows:** press `+` on a rule to add another instance after
  its existing duplicates, keeping the order shown. Duplicates show `−` and
  can be removed independently. The source rule is enabled when a duplicate is
  added.
- **Toggle from the name:** double-click any rule name to enable or disable it.
- **Rename summary:** after renaming, a dialog reports the result and offers
  **Undo Rename** directly.
- **Automatic Serialize padding:** the width follows the batch and respects a
  configurable minimum, keeping conventions such as `s01e08`.
- Editing a rule's controls or settings enables the rule automatically.
- Per-rule options for Replace, Regular Expression and Serialize.
- Saved presets.
- Adwaita light/dark/system theme, a rounded custom headerbar and a persisted
  interface size selector.
- Desktop integration for GNOME.
- Context-menu actions for Nemo, Nautilus, Thunar and Dolphin.

## Updating

Each AppImage embeds its zsync update information. Tools compatible with
AppImageUpdate can update to a newer release without downloading the whole
image. Rename RX does not include an in-app updater yet.

## Notes

- Date/Time and Part rules are not implemented yet.
- Please report issues on GitHub.
- Licensed under the MIT License.
