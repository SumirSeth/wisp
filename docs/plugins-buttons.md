# Dock apps presenter

A dock apps presenter selects how Wisp displays its existing app groups. Wisp
keeps app identity, pin order, the live window z-order, and every interaction.
The first presenter, Separate buttons, uses a declarative contribution. It
has no executable and needs no pipe or subscription.

## Experimental manifest

Put the manifest at `%APPDATA%\wisp\plugins\separate-buttons\plugin.toml`
(`wisp-nightly` for Wisp Nightly).

```toml
id = "separate-buttons"
name = "Separate buttons"
api_version = "0.1"

[contributes.dock_apps]
presentation = "separate-labelled"
max_width = 160
```

Until the plugin host resolves the contribution, the dock's local adapter
reads this one package only when the top-level `dock_separate_buttons_plugin`
setting is `true`. The default is grouped. A missing, malformed, or
incompatible manifest leaves grouping in place. The adapter reads the manifest
when the dock is configured. Restart Wisp or reload its config after editing the
manifest.

When integrating the plugin host, replace the adapter with the host's validated,
enabled contribution and pass the resolved maximum width into the dock.
The launcher and keyboard hook need no access to the manifest or to window
button indexes.

## Defaults

- Wisp shows one button per window, with an app icon and a single-line title.
  A blank window title falls back to the app name.
- A running pinned app occupies its pin's position. A pin with no windows has
  one launcher button. Windows from the same app stay together in window-open
  order, including when their z-order changes. For windows already open when
  the presenter starts, Wisp uses the order in which it first sees them.
- Horizontal buttons use the configured maximum width (160 DIPs by default,
  clamped to 50–176) at the default icon size. They have 8 DIPs of horizontal
  padding and 8 DIPs between the icon and label. Wisp shrinks the row to fit
  before scrolling whole buttons with Shift+mouse wheel. Labels ellipsize or
  clip as space runs out. Vertical buttons fill the dock width.
- A click on a window button activates or minimizes that window. Hover titles
  and thumbnail previews use that window. Menus, Jump Lists, and pin drag
  continue to operate on the app. Win+number counts apps and keeps the
  existing multi-window cycling behavior.
