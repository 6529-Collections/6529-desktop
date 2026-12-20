# Window controls

Desktop uses the system title bar until the website requests an overlay.
Linux keeps its system title bar. Windows and macOS can place the controls
in the website’s title strip while the operating system manages the frame.

## Request an overlay

The server includes `<meta name="6529-desktop-titlebar" content="1">` in
the document head. A declaration added after the page loads can arrive too
late for the initial layout. Keep the declaration on every full page load.

[The initialization script](../src-tauri/src/window_chrome/window-chrome.js)
reads the declaration in the top document and signals that the page is ready.
The [host](../src-tauri/src/window_chrome/mod.rs) checks the main document
before changing modes. The page must reserve space for the controls and
leave interactive elements outside the draggable area.

## Platform behavior

On [macOS](../src-tauri/src/window_chrome/macos.rs), the operating system
draws the window controls. Check their position after entering and leaving
full screen. Double-click behavior follows the user’s system preference.

On [Windows](../src-tauri/src/window_chrome/windows.rs), the host draws the
buttons. Check dragging, resizing, the system menu and Snap Layouts. Restore
the window and check that its controls stay on screen.

Use the [sample page](../dev/fake-web/titlebar.html) to compare native and
overlay modes. [The JavaScript tests](../tests/bridge/window-chrome.test.mjs)
cover the page behavior. Check the appearance and hit targets on each system.
