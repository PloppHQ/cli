// Plopp's window runs this at the start of every document in every frame (an init script for all
// frames). A frame an app makes on its own origin (srcdoc, blob:) gets the store of the frame
// above it before its own scripts run; shim.js alone can give it the store only after that
// (see the store rule in shim.js). In Plopp's own page and in an app's top frame it does nothing: there the frame
// above is the frame itself or on another origin, and reading it throws.
(() => {
  try {
    const up = window.parent;
    if (up === window || !up.plopp || !up.localStorage) return;
    Object.defineProperty(window, 'localStorage', { value: up.localStorage, configurable: false, enumerable: true });
    Object.defineProperty(window, 'plopp', { value: up.plopp, configurable: false, enumerable: true });
  } catch (e) {
    // another origin
  }
})();
