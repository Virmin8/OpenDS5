// SPDX-License-Identifier: AGPL-3.0-only
// Moves the window by its title bar. WebKitGTK does not know
// `-webkit-app-region`, so styles.css says the same in `--app-region`.

import { getCurrentWindow } from '@tauri-apps/api/window';

window.addEventListener('mousedown', (event) => {
  const { target } = event;
  if (event.button !== 0 || !(target instanceof Element)) return;
  if (getComputedStyle(target).getPropertyValue('--app-region').trim() !== 'drag') return;
  event.preventDefault();
  if (event.detail === 2) {
    void window.bridge.toggleMaximizeWindow();
  } else {
    void getCurrentWindow().startDragging();
  }
});
