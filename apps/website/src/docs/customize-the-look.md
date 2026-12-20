# Customize the look

Writer Computer's look is set in Preferences: choose **Writer → Preferences…** on a Mac, press ⌘, or run **Settings** from the command palette (⌘P); [shortcuts](/docs/keyboard-shortcuts/) says what changes on Linux. A setting you've changed shows a **Reset** button that puts it back.

<!-- Labels, ranges and defaults are from apps/desktop/shared/settings.schema.json. -->

## Light and dark

**Appearance → Schema** picks `system`, `light` or `dark`. With `system`, the default, Writer follows your system appearance (Mac or Linux desktop) and switches the moment it does.

To change it without opening Preferences, run **Toggle Dark Mode** from the command palette. It steps through system, light and dark.

## Theme colors

The **Light Theme** and **Dark Theme** sections each have their own five settings, so the two can look quite different:

| Setting     | What it changes                                                            | Light default | Dark default |
| ----------- | -------------------------------------------------------------------------- | ------------- | ------------ |
| Accent      | The highlight color, used across the app and in diagrams                   | `#FF6A00`     | `#FF6A00`    |
| Background  | The window's background color                                              | `#FFFFFF`     | `#111111`    |
| Foreground  | The text color                                                             | `#0D0D0D`     | `#FCFCFC`    |
| Translucent | How much of what's behind the window shows through, from 0 (solid) to 100  | 10            | 20           |
| Contrast    | How strongly borders, cards and hover backgrounds stand out, from 0 to 100 | 20            | 16           |

Pick a color with the system color picker or type a hex value. Changes apply as you make them, and Mermaid diagrams recolor with the theme ([Mermaid diagrams](/docs/mermaid/)).

## Fonts

**Typography** has three fonts, shared by both themes:

- **UI font**, for the app around your notes: sidebar, tabs, status bar. Default: SF Pro on Mac, the system font on Linux.
- **Editor font**, for the text of your notes. Default: SF Pro on Mac, the system font on Linux.
- **Code font**, for code blocks and inline code. Default: SF Mono on Mac, the system monospace font on Linux.

Each lists the fonts installed on your computer. A font you install while Writer is open appears in the list after you restart Writer.

## Text size, width and spacing

In the **Editor** section:

| Setting     | Range                        | Default  |
| ----------- | ---------------------------- | -------- |
| Font Size   | any size, in pixels          | 16       |
| Zoom        | 50 to 300%                   | 100%     |
| Line Height | any multiplier               | 1.875    |
| Line Width  | readable, wide, full, custom | readable |

**Zoom** scales the text of your notes on top of Font Size; the sidebar, tabs and status bar keep their size. ⌘= zooms in, ⌘- zooms out and ⌘0 goes back to 100%, stepping through 50, 60, 70, 80, 90, 100, 110, 125, 150, 175, 200, 250 and 300%. The command palette has **Zoom In**, **Zoom Out** and **Reset Zoom** too. Zoom applies to every window.

**Line Width** is how wide the column of text gets, in characters, so it grows with Font Size and Zoom: readable is about 80, wide about 120, full fills the window, and custom takes 40 to 240 characters. On a narrower window the column fits the window.

## Dates

**Appearance → Date Format** picks how dates and timestamps show in the properties panel, pinned chips and Bases cells: **System locale** (the default, following your computer's language), **ISO 8601** (`2026-12-18 14:42`), or **Custom** with a pattern such as `DD/MM/YYYY HH:mm` (default `YYYY-MM-DD HH:mm`). Tokens follow Moment's subset: `YYYY YY MMMM MMM MM Mo M DDDD DDD Do DD D dddd ddd dd d E Qo Q WW Wo W GGGG HH H hh h kk k mm m ss s SSS SS S A a ZZ Z X x`, with `[literal]` and `\` escapes.

With System locale and ISO 8601 the year appears only for dates outside the current year; a custom pattern shows what its tokens say. The stored text, tooltips, Bases/CLI query output and native date inputs do not change.

## Sidebar and status bar

- **Appearance → Sidebar File Label** shows each note's title or its filename in the sidebar. See [The sidebar](/docs/sidebar/) for the rest of its settings.
- **Status Bar** turns the **Words**, **Characters** and **Paragraphs** counts on or off. You can also right-click the status bar to choose.
