# CWTools VS Code extension reference docs

This reference documents the extension manifest and runtime behavior. The build copies only the user guide into the VSIX.

## Commands

Source: `extension/package/package.json` `contributes.commands`.

- `genlocall` (`Generate missing loc for all files`)
  - Generates missing localisation keys across supported scripts.

- `reloadrulesconfig` (`Reload config rules`)
  - Reloads the rule configuration from disk.

- `cacheVanilla` (`Regenerate game vanilla cache file`)
  - Rebuilds vanilla cache data.

- `cwtools.selectBaseGame` (`Select base game installation`)
  - Lists the active game's Steam installs from every library in
    `libraryfolders.vdf`, or browses for a folder, and saves the choice to
    `cwtools.cache.<game>`. The usual reload prompt applies it. A folder that is
    not the game's own gets a warning and is not saved.

- `clearAllCaches` (`Clear all caches and reindex`)
  - Clears internal caches and triggers a full reindex.

- `reindexWorkspace` (`Re-index workspace`)
  - Re-parses and reindexes the current workspace.

- `validateWorkspace` (`Validate workspace`)
  - Runs a workspace validation scan and reports file and diagnostic totals.
    The command is hidden from the palette unless the running server advertises
    it. The result offers **Show Problems** to open VS Code's Problems panel.

- `cwtools.fixAllWorkspace` (`Fix all auto-fixable problems in workspace`)
  - Applies fixes that need no decision in batches of up to 50 files.
    You choose each "Did you mean" suggestion yourself. Neither **Fix all**
    nor a quick fix deletes a block containing a comment.
  - VS Code saves a batch that changes more than one file when
    `files.refactoring.autoSave` is on. **Cancel** stops before the next
    batch and keeps earlier edits. The command is hidden from the palette
    unless the running server advertises it.

- `cwtools.formatWorkspace` (`Format workspace`)
  - Formats every file in the workspace, in edits like those of **Fix all**. A
    file that does not parse stays as it is. Hidden from the palette unless the
    running server advertises it.

- `cwtools.writeDiagnosticsBaseline` (`Write Diagnostics Baseline`)
  - Writes the current diagnostics to the file named by
    `cwtools.diagnostics.baselineFile`, or asks where to save it. See
    [Diagnostics baseline](../DIAGNOSTICS_BASELINE.md).

- `cwtools.restartServer` (`Restart Server`)
  - Restarts the language server, or starts it again after it stopped.

- `cwtools.showOutput` (`Show Output`)
  - Opens the CWTools output channel.

- `cwtools.exportProfilingLog` (`Export profiling log`)
  - Exports the language server profiling buffer to a chosen file, followed by separate sections of extension-host timings and graph webview timings when there are any.

- `cwtools.showSetupReport` (`Show Setup Report`)
  - Opens a read-only document describing the setup: detected game, rules
    directory and git HEAD, base-game directory and cache state, index sizes,
    last scan, server binary and version, and ignore lists. It also opens when
    the server is stopped, with the server's part marked unavailable. Where
    CWTools did not start (`cwtools.enable` is false, or no folder has a root
    `descriptor.mod`), it says why and starts no server.

- `cwtools.copySetupReport` (`Copy Setup Report`)
  - Copies the open setup report to the clipboard. It is a button in the
    report's title bar and is hidden everywhere else.

- `cwtools.showGraph` (`Show graph`)
  - Opens the dependency graph panel for the current file. Needs the server's
    `getGraphData` command, so the command is hidden from the palette unless the
    running server advertises it.

- `cwtools.showGraphFromHere` (`Show graph from here`)
  - Opens the graph rooted at the definition under the cursor. It is in the
    editor's context menu for Paradox script, and is hidden unless the running
    server can name the entity at a position.

- `cwtools.setGraphDepth` (`Set graph depth`)
  - Sets how many link hops from its start the graph includes, and redraws the
    graph in the panel. Hidden alongside `cwtools.showGraph`, for the same reason.

- `cwtools.graphFromJson` (`Recreate graph from json`)
  - Loads graph data from a JSON export and renders it.

- `cwtools.saveGraphImage` (`Save graph as image`)
  - Saves the current graph as a PNG file.

- `cwtools.saveGraphJson` (`Save graph as json`)
  - Exports the current graph data as JSON.

- `cwtools-files.revealActiveFile` (`Reveal active file in loaded-files tree`)
  - Selects the active editor's file in the CWTools loaded-files view. It is a
    button in that view's title bar.

## Settings

Source: `extension/package/package.json` `contributes.configuration`.

- `cwtools.rules_folder` (string)
  - Default: empty
  - A folder containing custom rules to use. A valid change applies without a
    window restart; an invalid path keeps the existing fallback behavior.
  - The Problems panel lists mistakes in these rules. Mistakes in the rules that
    the extension downloads only go to the log.

- `cwtools.rules.autoReload` (boolean)
  - Default: `true`
  - Automatically reload rules after `.cwt` files in the selected rules folder
    change. Changes are debounced; set to `false` to reload rules manually.

- `cwtools.localisation.languages` (array)
  - Default: `["English"]`
  - Languages validated for localisation. Only these languages are checked.

- `cwtools.localisation.hoverShowAllLanguages` (boolean)
  - Default: `false`
  - Show hover localisation in every configured language instead of the first one.

- `cwtools.errors.ignore` (array)
  - Default: empty
  - Error/warning codes to suppress globally.

- `cwtools.errors.ignorefiles` (array)
  - Default: `["README.txt", "credits.txt", "credits_l_simp_chinese.txt", "reference.txt", "startup_info.txt"]`
  - File names excluded from workspace loading.

- `cwtools.diagnostics.workspaceWide` (boolean)
  - Default: `true`
  - Publish diagnostics for every closed file during workspace scans. Set to
    `false` to keep Problems scoped to open files; workspace indexing and
    validation summaries still include all files. Applies live without a
    window reload.

- `cwtools.diagnostics.baselineFile` (string)
  - Default: empty
  - Workspace-relative [diagnostics baseline](../DIAGNOSTICS_BASELINE.md) file.
    Diagnostics listed in it are hidden. Leave empty to disable suppression.

- `cwtools.ignore_patterns` (array)
  - Default: `["**/99_README**.txt"]`
  - Glob patterns for files to ignore.

- `cwtools.hover.debug` (boolean)
  - Default: `false`
  - Show raw rule classification in hover tooltips. For extension developers only.

- `cwtools.hover.scopeDisplay` (string)
  - Default: `"context"`
  - Enum: `context`, `resolved`
  - Controls hover scope display.

- `cwtools.inlayHints.locTitles` (boolean)
  - Default: `true`
  - Show the localised title inline after a value that names a known entity.
    Read at server start, so a change needs a window reload.

- `cwtools.inlayHints.scopes` (boolean)
  - Default: `false`
  - Show the resolved scope at the start of a block when the active game rules
    identify a scope change. For `owner = {`, the hint appears just before `{`.
    Read at server start, so a change needs a window reload.

- `cwtools.cache.eu4` (string)
  - Path to vanilla EU4 install.

- `cwtools.cache.hoi4` (string)
  - Path to vanilla HoI4 install.

- `cwtools.cache.stellaris` (string)
  - Path to vanilla Stellaris install.

  A folder without the game's `common` folder in it gets a warning. The server
  then goes on with an install that it finds through Steam, or without the base
  game.

- `cwtools.parentMods` (array of strings)
  - Default: `[]`
  - Parent mods of a submod workspace, in load order, as absolute paths (a
    relative path resolves against the workspace root). Indexed between the
    base game and the workspace; a workspace file at the same path, or under a
    `replace_path` in the workspace's `descriptor.mod`, replaces the parent's
    copy. Parent files are never validated. When empty, the server falls back
    to the `dependencies` in the workspace's `descriptor.mod`. Read at server
    start, so a change needs a reload.

- `cwtools.formatting.indentStyle` (string)
  - Default: `"auto"`
  - Enum: `auto`, `space`, `tab`
  - How **Format workspace** indents. `auto` keeps the indentation of each file
    and uses tabs in a file that has none. Format Document uses the editor's
    `insertSpaces` and `tabSize` instead.

- `cwtools.formatting.indentSize` (number)
  - Default: `4`
  - Spaces per indent level when `indentStyle` is `space`, from 1 to 16.
    Format Document uses the editor's `tabSize` instead.

- `cwtools.formatting.maxLineWidth` (number)
  - Default: `120`
  - Widest line the formatter keeps a list of bare values or a one-line block
    on.

- `cwtools.formatting.trimTrailingWhitespace` (boolean)
  - Default: `true`
  - Strip trailing whitespace from each line when formatting.

- `cwtools.formatting.insertFinalNewline` (boolean)
  - Default: `true`
  - End the file with a newline when formatting. When off, the end of the file
    stays as it is.

- `cwtools.graph.zoomSensitivity` (number)
  - Default: `1`
  - Control factor for scroll-wheel zoom in the graph.

- `cwtools.trace.server` (string)
  - Default: `"off"`
  - Enum: `off`, `messages`, `verbose`
  - How much of the communication between VS Code and the language server to
    write to the **CWTools** output channel. Nothing is written until the log
    level of that channel is Trace: run **Developer: Set Log Level...**.
    `verbose` adds the parameters and results. `off` is the same as `messages`.

- `cwtools.profiling` (boolean)
  - Default: `false`
  - Enables server profiling and keeps a buffer for export. Also times how long the extension host takes to handle each file-list update, and how long each graph takes from receipt to layout completion in the graph view. Server and file-list timing take effect after a reload; graph timing starts with the next graph you open.

- `cwtools.backgroundReindex.intervalMinutes` (number)
  - Default: `30`
  - Background re-index interval in minutes. `0` disables.

- `cwtools.backgroundReindex.idleSeconds` (number)
  - Default: `15`
  - Seconds of inactivity before a background re-index pass may start. `0` lets
    a pass start immediately.

## Graph view

The graph panel shows definitions as nodes and references as edges.

- `cwtools.showGraph` starts from every definition in the open file, the primary nodes. It follows what uses them, and what they use where that is of a type the file defines or of one that the rules relate to it (`## graph_related_types`).
- `cwtools.showGraphFromHere` starts from the definition under the cursor and follows what uses it.

A graph has at most 500 nodes. A notice above it says when something is left out.

Building a graph live needs the server-side `getGraphData` command. The engine
has implemented it, but an installed extension is only as new as the server it
shipped with, so `cwtools.showGraph` and `cwtools.setGraphDepth` stay hidden
until the server the user is actually running advertises it.
`cwtools.graphFromJson` reads a saved export and never touches the server, so it
always works. The client checks the server's `executeCommandProvider` at startup
and sets the `cwtoolsGraphAvailable` context from it, so the commands appear on
their own once the bundled engine carries the command.

- Double-click a node in the graph to put the cursor on its definition.
- Use `cwtools.setGraphDepth` to redraw the graph with another hop distance.
- Export the rendered graph from the panel with:
  - `cwtools.saveGraphImage`
  - `cwtools.saveGraphJson`
- Restore a graph from a previous export with `cwtools.graphFromJson`.
- After a window reload the panel draws its graph again as soon as the first scan is done.

Graph actions above are in the command palette. Image/JSON export actions are tied to the graph view context.
