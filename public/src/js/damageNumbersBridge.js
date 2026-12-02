// Damage Numbers' page (damage-numbers.html): a file, not an inline script,
// which the app's script policy (tauri.conf.json, hashes only) refused, so
// the page ran without its settings or skill icon table.
// The little of tauriBridge.js this page needs (i18n.js and
// skillIcons.js read through it): resources over XHR as there, and the
// settings damageNumbers.js loads into window.__dnSettings.
window.__dnSettings = {};
window.javaBridge = {
  getSetting: (key) => window.__dnSettings[key] ?? null,
  setSetting: () => {},
  readResource(path) {
    // Relative first: under OBS (stream_overlay) the page's base
    // carries the overlay's key.
    const relative = String(path).replace(/^\/+/, "");
    for (const url of [relative, path, "/src/data" + path, "/src" + path]) {
      try {
        const xhr = new XMLHttpRequest();
        xhr.open("GET", url, false);
        xhr.send();
        if (xhr.status === 200 && xhr.responseText) return xhr.responseText;
      } catch {
        // the next one
      }
    }
    return null;
  },
};
