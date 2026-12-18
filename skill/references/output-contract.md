# Output Contract

## One machine envelope

Every machine-readable command returns the same envelope:

### Success
```json
{
  "ok": true,
  "data": { /* command-specific */ },
  "meta": {}
}
```

### Error
```json
{
  "ok": false,
  "error": { "code": "TAB_NOT_FOUND", "message": "no tab with id 99" },
  "meta": {}
}
```

`meta` carries focus/profile/version diagnostics when available (see below). It is
always an object; local commands that have no extra metadata return `{}`.

### Selection flags

| Flag | Behavior |
| --- | --- |
| (default) | JSON envelope when stdout is piped; human rendering on a TTY |
| `--json` | Force the JSON envelope even on a TTY; wins over `--human`/`--raw` |
| `--human` | Human-readable output instead of JSON |
| `--raw` | For `eval`/`cdp` success responses with `data.result`: print only that value (strings verbatim, other values compact JSON). Failures still print the full envelope |
| `--format ndjson` | Adapter streaming only: print `data` records one per line instead of the envelope. Never enabled implicitly — pass it explicitly for pipes |

Examples:

```bash
# Canonical envelope on a TTY
ap-browser --json google-docs status

# Adapter business payload directly (streaming composition)
ap-browser hackernews top --limit 5 --format ndjson | jq -r '.title'

# Full envelope for a single adapter call
ap-browser --json google-docs read --max_chars 200 | jq '.data.content'

# Human-friendly form
ap-browser status --human
```

## Command data shapes

All command families use the envelope above. `data` is command-specific:

| Command | `data` shape |
| --- | --- |
| Browser/extension RPC commands (`click`, `eval`, `tabs ...`, ...) | Command-specific fields, same as before inside `data` |
| `tabs list` (1 profile or `--profile`) | `{ "tabs": [...] }` |
| `tabs list` (multiple online profiles, no `--profile`) | `{ "profiles": [ { "instance_id", "label", "current", "tabs": [...], "windows"?: {...} } ], "partial"?: true, "errors"?: [...] }` with `meta.profile_count` |
| Site adapters (`<site> <cmd>`) | Adapter-declared object/array; `google-docs read/status` fields live under `data` |
| `sites list` / `sites search` | Lists/counts for adapters/sites |
| `sites doc <site>` | Plain markdown text by default; with `--json`, `{ "site", "path", "content" }` (or `{ "site", "found": false, "hint" }`) |
| `profiles` | `{ "profiles": [ { "instance_id", "label", "active_tab_url", "active_tab_title", "windows"?, "current" } ] }` |
| `status` | See below |
| `current` | `{ "current": "<id>" \| null }` |
| `use <id\|label>` | `{ "current": "<id>", "label": "<label>" }` |
| `doctor --json` | `{ "healthy": bool, "summary": {...}, "checks": [...] }`; exit code 1 still signals critical failures |

### `status` data

`status` keeps extension-online, default-profile and window-capability facts separate:

```json
{
  "online": [
    {
      "instance_id": "a1b2c3d4-…",
      "label": "",
      "active_tab_url": "https://docs.google.com/…",
      "windows": { "count": 1, "has_window": true },
      "current": false
    }
  ],
  "default_profile": {
    "id": "d5e6f7a8-…",
    "online": false,
    "reason": "not_online",
    "hint": "the saved default profile is not online; inspect `ap-browser status` / `ap-browser profiles` and switch explicitly with `ap-browser use <id|label>`"
  },
  "summary": {
    "extension_online": true,
    "online_profiles": 1,
    "profiles_with_window": 1,
    "usable_window": true
  }
}
```

- `default_profile.reason` is `not_selected`, `not_online` (saved id is offline),
  or absent when the default is online.
- When the profile's extension answers `info`, each profile carries
  `windows: {count, has_window}`. Older extensions omit `windows`.
- `partial` + `errors` are added if any profile probe failed.
- `ap-browser` never auto-switches profiles. Use `ap-browser use <id|label>`
  explicitly.

### Windowless Chrome

If a Chrome profile has the extension online but zero normal windows, tab-targeting
commands fail with `NO_WINDOW` (exit 4) and a hint to create one explicitly:

```json
{
  "ok": false,
  "error": {
    "code": "NO_WINDOW",
    "message": "Chrome has no open window for this profile. Reopen Chrome or create a window explicitly with `ap-browser tabs new --new-window [url]`; profiles are never switched automatically.",
    "data": { "hint": "…" }
  }
}
```

`ap-browser tabs new --new-window [url]` is the explicit create-window path.

## Exit codes

| Code | Error code | Meaning | Agent action |
|------|-----------|---------|--------------|
| 0 | — | success | proceed |
| 1 | `USAGE_ERROR` / `CLI_ERROR` | bad CLI arguments or local error | fix args |
| 2 | `EXTENSION_NOT_CONNECTED` | socket dial failed | ask user to open Chrome / reload extension |
| 3 | `TAB_NOT_FOUND` | tab ID doesn't exist | re-list tabs, use correct ID |
| 4 | `CDP_ERROR` / `JS_EXCEPTION` / `SELECTOR_NO_MATCH` / `STALE_REF` / `TEXT_MISMATCH` / `NOT_VISIBLE` / `NOT_INTERACTABLE` / `ELEMENT_OBSCURED` / `INVALID_SELECTOR` / `NO_WINDOW` / `INTERNAL` | page/target-level error | inspect fresh state; for `NO_WINDOW` use `tabs new --new-window` |
| 5 | `TIMEOUT` | response deadline exceeded | inspect state before retrying an interaction; it may already have executed |
| 6 | `MULTIPLE_PROFILES` | multiple profiles online, none selected | run `profiles` + `use` |
| 7 | `OFFLINE` | no online instance/default profile matches | check `status`; do not assume all profiles are offline |

## `meta.focus` interpretation

`meta.focus` is a real-time snapshot of the user's Chrome attention at response time.

### Key field: `matched_operated_target`

- **`true`** → user is looking at the tab you just operated on. They can see your work.
- **`false`** → you operated on tab X, but user is on tab Y. Your command still executed successfully. Don't panic.

### Behavioral rules

1. **Never abort** a command because `matched_operated_target` is false. Always run to completion.
2. **Never hijack focus.** Do NOT run `tabs activate` to "bring them back." They may have switched deliberately.
3. If `matched_operated_target: false` persists for **3+ consecutive commands**, surface it once: *"I've been working on [tab X], you're on [tab Y]. Want me to continue or pause?"* Then proceed regardless.
4. `window_state: "minimized"` or `window_focused: false` → user stepped away. Finish quietly, don't ask mid-task.

## Truncation

`text` and `html` default to 50000 characters.

| Flag | Behavior |
|------|----------|
| (none) | First 50000 chars, `truncated: true` if more exists |
| `--full` | No limit (may be slow on huge pages) |
| `--range <start:end>` | Byte-offset slice, e.g. `--range 50000:100000` |

Response fields: `truncated`, `total_chars`, `returned_chars`, `range: [start, end]`.

## Tab resolution

When `--tab` is not passed:

1. Call `chrome.windows.getLastFocused()` → get the focused window
2. Call `chrome.tabs.query({active: true, windowId: <focused>})` → get active tab of that window
3. Operate on that tab

If no normal Chrome window exists, tab-targeting commands return `NO_WINDOW`
instead of leaking Chrome's raw "No current window" as `INTERNAL`.

This means the **user's current tab** — which is usually what you want. If the user switches tabs between your commands, subsequent commands target the new active tab.

To lock to a specific tab across multiple commands, pass `--tab <ID>` explicitly.
