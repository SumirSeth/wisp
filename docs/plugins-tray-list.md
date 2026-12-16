# Tray flyout presenter

Wisp draws the notification flyout and owns its geometry and input forwarding. A declarative plugin can select the list presenter with no executable.

```toml
id = "tray-list"
name = "Tray List"
api_version = "0.1"

[contributes]
tray_flyout = "list"
```

The standalone loader recognizes `plugins/tray-list/plugin.toml` under Wisp's data directory. It reads that manifest only when the data directory's `plugins.toml` contains `"tray-list"` in its `enabled` array. Set `enabled = ["tray-list"]` for a fresh file. Selection takes effect when the dock is created. Missing, disabled, malformed, and incompatible manifests leave the grid selected.

When the shared plugin host takes over discovery and enablement, replace the startup call to `flyout_presenter::load` with the host's selected contribution. Pass `dock::TrayFlyoutPresenter::List` or `Grid` to `Dock::set_tray_flyout_presenter` on the dock thread. The setter also handles changes while the flyout is open. The standalone manifest reader and enablement file are provisional.

The list follows the tray's existing order. Each row's text comes from the indexed app that matches the owner executable, then the tray tooltip, then ?Application.? Known shared owners prefer the tooltip. Rows beyond the viewport use the existing chevron fallback for app rectangle queries.
