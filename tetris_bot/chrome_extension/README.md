# TETR.IO Bot Helper Chrome Extension

A Chrome extension that extracts game state from TETR.IO for use with the tetris_bot.

## Installation

1. Open Chrome and navigate to `chrome://extensions/`
2. Enable "Developer mode" (toggle in top-right)
3. Click "Load unpacked"
4. Select the `chrome_extension` folder

## Files

- `manifest.json` - Extension manifest (MV3)
- `content.js` - Injected script that extracts game state
- `background.js` - Background service worker
- `popup.html/js` - Extension popup UI

## Usage

1. Open TETR.IO in Chrome
2. Refresh the TETR.IO tab after loading or reloading the extension
3. Start the Rust bot so the local Cold Clear bridge is available at
   `http://127.0.0.1:17777`
4. The extension starts processing automatically while the TETR.IO tab is active
5. Click the extension icon only if you want to inspect the current state
6. The extension captures:
   - Board state (10x20 grid)
   - Current piece
   - Hold piece
   - Next queue
   - Score/level/lines

After reloading the unpacked extension in `chrome://extensions/`, refresh the
TETR.IO tab so Chrome injects the latest `content.js`.

If the popup says it failed to get game state, open DevTools on the TETR.IO tab
and run:

```javascript
await tetrBotDebugState()
```

The popup now also shows the last capture error reported by the background
reader, such as a missing content script, blocked screenshot capture, or missing
canvas.

Opening the popup makes TETR.IO lose focus, which causes TETR.IO to draw its
`OUT OF FOCUS` overlay. The extension therefore shows cached focused-game state
by default while the popup is open. Click back into TETR.IO for live capture and
for the Rust Cold Clear bridge to compute/show the optimal drop.

## API

The extension exposes an API for the Rust bot to query:

```javascript
// From the bot (via HTTP or messaging):
chrome.runtime.sendMessage({ action: 'pollState' });
chrome.runtime.sendMessage({ action: 'getImage' });
```

For recommendations, the flow is reversed: the extension posts the captured
state to the Rust bot's local Cold Clear endpoint:

```http
POST http://127.0.0.1:17777/suggest
```

## Permissions

- `activeTab` - Access current tab after direct user interaction
- `scripting` - Execute scripts
- `storage` - Store state
- `tabs` - Query TETR.IO tabs and capture the active tab
- Host permissions for `tetr.io`
- `<all_urls>` host permission - Allows `captureVisibleTab` to work without
  first clicking the extension; screenshot requests are rejected unless they
  come from the active TETR.IO tab

## Notes

- The extension first tries to read from the TETR.IO canvas directly, then falls
  back to Chrome's visible-tab screenshot capture for WebGL canvases
- The screenshot fallback works while the TETR.IO tab is the visible active tab
- Color classification may need calibration for different themes
- Works best with the default TETR.IO theme
