for (const pre of document.querySelectorAll('pre')) {
  const box = document.createElement('div'), copy = document.createElement('button');
  box.className = 'code';
  copy.textContent = 'Copy';
  copy.onclick = async () => {
    try { await navigator.clipboard.writeText(pre.textContent.trimEnd().replace(/ +# .*$/gm, '')); copy.textContent = 'Copied'; }
    catch { getSelection().selectAllChildren(pre); copy.textContent = 'Selected, now copy it'; }
    setTimeout(() => copy.textContent = 'Copy', 2000);
  };
  pre.replaceWith(box);
  box.append(pre, copy);
}
for (const table of document.querySelectorAll('table')) {
  const box = document.createElement('div');
  box.className = 'table';
  table.replaceWith(box);
  box.append(table);
}
const race = document.querySelector('.race');
if (race) {
  const run = () => race.querySelectorAll('span').forEach(bar => bar.getAnimations().forEach(a => { a.cancel(); a.play(); }));
  document.querySelector('#again').onclick = run;
  new IntersectionObserver(([e], seen) => { if (e.isIntersecting) run(), seen.disconnect(); }, {threshold: 1}).observe(race);
}
