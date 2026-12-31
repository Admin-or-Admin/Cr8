// Set the page colors before the stylesheet loads.
const root = document.documentElement;
// User-agent labels are a presentation hint, never a trust or access check.
const readerAgents = /OAI-SearchBot|ChatGPT-User|GPTBot|Claude(?:Bot|-User|-SearchBot)|Googlebot|GoogleOther|Google-CloudVertexBot|bingbot|meta-external(?:agent|fetcher)|facebookexternalhit|Perplexity(?:Bot|-User)|Applebot/i;
const requestedView = new URLSearchParams(location.search).get("view");
if (requestedView === "reader" || (!requestedView && readerAgents.test(navigator.userAgent))) {
  root.classList.add("reader");
}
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
    preference = root.style.colorScheme === "dark" ? "light" : "dark";
    try {
      localStorage.setItem("cr8-theme", preference);
    } catch {}
    updateTheme();
  };
});
