for (const pre of document.querySelectorAll("pre")) {
  const box = document.createElement("div"),
    copy = document.createElement("button");
  box.className = "code";
  copy.textContent = "Copy";
  copy.onclick = async () => {
    try {
      await navigator.clipboard.writeText(pre.textContent.trimEnd().replace(/ +# .*$/gm, ""));
      copy.textContent = "Copied";
    } catch {
      getSelection().selectAllChildren(pre);
      copy.textContent = "Selected, now copy it";
    }
    setTimeout(() => (copy.textContent = "Copy"), 2000);
  };
  pre.replaceWith(box);
  box.append(pre, copy);
}
for (const table of document.querySelectorAll("table")) {
  const box = document.createElement("div");
  box.className = "table";
  table.replaceWith(box);
  box.append(table);
}
const race = document.querySelector(".race");
if (race && !document.documentElement.classList.contains("reader")) {
  const run = () =>
    race.querySelectorAll("span").forEach((bar) =>
      bar.getAnimations().forEach((a) => {
        a.cancel();
        a.play();
      }),
    );
  document.querySelector("#again").onclick = run;
  new IntersectionObserver(
    ([e], seen) => {
      if (e.isIntersecting) (run(), seen.disconnect());
    },
    { threshold: 1 },
  ).observe(race);
}
const motion = document.querySelector("#motion");
if (motion && !document.documentElement.classList.contains("reader")) {
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");
  const journey = motion.closest(".journey");
  function setMotion(paused) {
    journey.dataset.paused = paused;
    motion.textContent = paused ? "Play train" : "Pause train";
  }
  setMotion(reduced.matches);
  reduced.addEventListener("change", () => setMotion(reduced.matches));
  try {
    if (sessionStorage.getItem("cr8-paused") === "yes") setMotion(true);
  } catch {}
  motion.onclick = () => {
    const paused = journey.dataset.paused !== "true";
    setMotion(paused);
    try {
      sessionStorage.setItem("cr8-paused", paused ? "yes" : "no");
    } catch {}
  };
}

const menu = document.querySelector("#menu");
const navigation = document.querySelector("#navigation");
function setMenu(open) {
  navigation.classList.toggle("open", open);
  menu.setAttribute("aria-expanded", open);
  menu.textContent = open ? "Close" : "Menu";
}
menu.onclick = () => setMenu(!navigation.classList.contains("open"));
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && navigation.classList.contains("open")) {
    setMenu(false);
    menu.focus();
  }
});
if (document.documentElement.classList.contains("reader")) {
  for (const section of document.querySelectorAll("details")) section.open = true;
} else {
  document.documentElement.classList.add("enhanced");
}

const toc = document.querySelector("#markdown-toc");
if (toc && !document.documentElement.classList.contains("reader")) {
  const panel = document.createElement("details");
  const label = document.createElement("summary");
  label.textContent = "On this page";
  panel.className = "contents";
  document.querySelector(".reading").prepend(panel);
  panel.append(label, toc);
  const desktop = matchMedia("(min-width: 1051px)");
  panel.open = desktop.matches;
  desktop.addEventListener("change", () => (panel.open = desktop.matches));
  const links = [...toc.querySelectorAll("a")];
  const headings = links.map((a) => document.getElementById(decodeURIComponent(a.hash.slice(1))));
  let current;
  function highlightHeading() {
    const active = headings.findLastIndex((h) => h && h.getBoundingClientRect().top <= 90);
    const link = links[Math.max(0, active)];
    if (!link || link === current) return;
    current?.removeAttribute("aria-current");
    current = link;
    link.setAttribute("aria-current", "location");
    if (desktop.matches && panel.open) {
      const area = panel.getBoundingClientRect();
      const bounds = link.getBoundingClientRect();
      if (bounds.top < area.top || bounds.bottom > area.bottom) panel.scrollTop += bounds.top - area.top - 50;
    }
  }
  window.addEventListener("scroll", highlightHeading, { passive: true });
  highlightHeading();
}
