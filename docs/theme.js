// Set the page colors before the stylesheet loads.
const root = document.documentElement;
const systemTheme = matchMedia("(prefers-color-scheme: dark)");
let preference;
try {
  preference = localStorage.getItem("cr8-theme");
} catch {}

function updateTheme() {
  const dark = preference ? preference === "dark" : systemTheme.matches;
  root.dataset.theme = root.style.colorScheme = dark ? "dark" : "light";
  const toggle = document.querySelector("#theme");
  if (toggle) {
    toggle.textContent = dark ? "☀ Light" : "☾ Dark";
    toggle.setAttribute("aria-label", dark ? "Switch to light theme" : "Switch to dark theme");
  }
  const shot = document.querySelector("picture source");
  if (shot) shot.media = dark ? "all" : "not all";
}

updateTheme();
systemTheme.addEventListener("change", updateTheme);
document.addEventListener("DOMContentLoaded", () => {
  updateTheme();
  document.querySelector("#theme").onclick = () => {
    preference = root.dataset.theme = root.style.colorScheme === "dark" ? "light" : "dark";
    try {
      localStorage.setItem("cr8-theme", preference);
    } catch {}
    updateTheme();
  };
});
