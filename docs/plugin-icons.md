# Plugin icons

Add `icon = "icon.png"` to the top level of `plugin.toml`. Use a plain filename in the package folder, with the same filename rules as `executable`. The image must be a square PNG, 16–256 pixels per side, and at most 64 KiB. Settings uses the first grapheme of the plugin name when the file is missing or invalid.

To show an icon in Browse, add an optional `[plugin.icon]` table to the plugin's store listing.

```toml
[plugin.icon]
url = "https://example.org/releases/v1.0/icon.png"
sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
```

Use the SHA-256 of the PNG file. Settings checks the hash and the same image limits. To include the icon in the installed package, list it in `[[plugin.file]]` alongside the manifest and other package files.
