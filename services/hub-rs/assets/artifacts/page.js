// What every artifact can do without a script of its own: click a picture to
// see it whole (arrow keys go through them), and open links in a new tab.
addEventListener('DOMContentLoaded', () => {
  for (const link of document.querySelectorAll('a[href^="http"]')) {
    link.target = '_blank';
    link.rel = 'noopener noreferrer';
  }
  const pictures = [...document.querySelectorAll('figure img')];
  if (!pictures.length) return;
  const viewer = document.createElement('dialog');
  viewer.className = 'viewer';
  viewer.setAttribute('aria-label', 'Picture');
  const image = viewer.appendChild(new Image());
  const caption = viewer.appendChild(document.createElement('p'));
  document.body.append(viewer);
  let at = 0;
  const show = (index) => {
    at = (index + pictures.length) % pictures.length;
    const from = pictures[at];
    image.src = from.src;
    image.alt = from.alt;
    caption.textContent = from.closest('figure').querySelector('figcaption')?.textContent.trim() ?? '';
    caption.hidden = !caption.textContent;
    viewer.scrollTop = 0;
    if (!viewer.open) viewer.showModal();
  };
  pictures.forEach((picture, index) => {
    picture.classList.add('zooms');
    picture.tabIndex = 0;
    picture.addEventListener('click', () => show(index));
    picture.addEventListener('keydown', (e) => { if (e.key === 'Enter') show(index); });
  });
  viewer.addEventListener('click', () => viewer.close());
  viewer.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowRight') show(at + 1);
    if (e.key === 'ArrowLeft') show(at - 1);
  });
});
