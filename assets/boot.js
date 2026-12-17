// Runs before the page paints, so a hidden sidebar never flashes.
(() => {
  try {
    if (localStorage.getItem("layers:side") === "hidden") document.documentElement.classList.add("side-hidden");
    if (localStorage.getItem("layers:connect") === "hidden") document.documentElement.classList.add("connect-hidden");
  } catch { /* storage is blocked: use the defaults */ }
  document.documentElement.classList.add("js");
})();
