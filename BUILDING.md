# Building Wisp plugins

Executable plugins use the [`wisp-plugin-api` crate](crates/wisp-plugin-api/src/lib.rs) to talk to Wisp.

## Plugin files

Wisp starts your executable with `--pipe "<name>" --data "<absolute path>"`.
Use the pipe for protocol messages. Write plugin-owned files to the directory
passed in `--data`. Wisp creates it at `plugin-data/<plugin id>` next to `config.toml`.
It survives disable and update. Uninstall attempts to delete it.

User settings are read-only to the plugin. Phase 3 AppContainer sandboxing will
grant access only to this directory for plugin-owned files.

## Launcher keywords

Declare a keyword in the package manifest.

```toml
[launcher]
name = "Quick Notes"
keyword = "note"
```

Typing `note` sends an empty `Query` and keeps normal search results. Typing
`note ` (with a space) opens keyword mode and shows only Quick Notes results.
The plugin receives the text after the first space, up to `MAX_QUERY` UTF-8 bytes.
For example, `note ` sends empty text and `note note` sends `note`. Deleting the
space returns to normal search. If several enabled plugins claim a keyword,
the first plugin ID in alphabetical order handles it.

After initialization, publish a view such as `plugin.view(None)` if your plugin
has no dock content. Send a `Results` batch for the query ID. Wisp waits up to 250 ms for the first
batch when the user presses Enter or clicks while results are loading. If the
batch has a row, Wisp opens the first one with `OpenResult`.

Update existing companions to accept `--data` and decode queries with the
current protocol crate, which allows empty `QueryText`.
