# Plugin icons and versions

Set `version = "1.2.3"` in `plugin.toml` to display the installed package's own version in Settings. Use one to three unsigned numbers separated by dots. Missing parts count as zero during comparison, so `1.2` and `1.2.0` are equal. Prerelease suffixes and build metadata are unsupported.

When an installed package declares a version, the store offers an update only for a greater version. The downloaded manifest must match that listing's version. For an installed package without a version, Settings uses the listing's version when available and checks for updates by comparing the installed files to the index.

## Icons

Add `icon = "icon.png"` to the top level of `plugin.toml`. Use a plain filename in the package folder, with the same filename rules as `executable`. The image must be a square PNG, 16–256 pixels per side, and at most 64 KiB. Settings uses the first grapheme of the plugin name when the file is missing or invalid.

To show an icon in Browse, add an optional `[plugin.icon]` table to the plugin's store listing.

```toml
[plugin.icon]
url = "https://example.org/releases/v1.0/icon.png"
sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
```

Use the SHA-256 of the PNG file. Settings checks the hash and the same image limits. To include the icon in the installed package, list it in `[[plugin.file]]` alongside the manifest and other package files.
