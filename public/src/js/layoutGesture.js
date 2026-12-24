// In Edit layout, give a stationary press time to become a click before
// handing a moving press to the platform's native drag.
window.bindLayoutGesture = (matches, drag) => {
  let press = null;
  let firstClick = false;
  const reset = () => {
    press = null;
    firstClick = false;
  };
  const moved = (event) =>
    Math.abs(event.screenX - press.x) + Math.abs(event.screenY - press.y) >= 4;
  const enabled = (event) =>
    event.button === 0 && document.body.classList.contains("layoutEditing") && matches(event);

  document.addEventListener("mousedown", (event) => {
    const eligible = enabled(event);
    if (event.detail !== 2 || !eligible) reset();
    if (eligible) press = { x: event.screenX, y: event.screenY };
  }, true);
  document.addEventListener("mousemove", (event) => {
    if (!press) return;
    if (!(event.buttons & 1) || !document.body.classList.contains("layoutEditing")) {
      reset();
    } else if (moved(event)) {
      reset();
      drag();
    }
  }, true);
  document.addEventListener("mouseup", (event) => {
    if (!press || !enabled(event) || moved(event)) {
      reset();
      return;
    }
    press = null;
    if (event.detail === 2 && firstClick) {
      reset();
      window.__TAURI__.core.invoke("layout_open_piece_settings").catch(() => {});
    } else {
      firstClick = event.detail === 1;
    }
  }, true);
  window.addEventListener("blur", reset);
};
