/* Loaded in the head of every page. The first part runs at once, so a saved
   theme is on before anything is drawn. */
(function () {
  'use strict';
  var root = document.documentElement;
  root.classList.add('js');
  try { var saved = localStorage.getItem('wks-theme'); if (saved === 'dark' || saved === 'light') root.dataset.theme = saved; } catch (e) { /* storage is off */ }

  document.addEventListener('DOMContentLoaded', function () {
    var toggle = document.querySelector('[data-theme-toggle]');
    if (toggle) toggle.addEventListener('click', function () {
      var now = root.dataset.theme || (matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark');
      root.dataset.theme = now === 'light' ? 'dark' : 'light';
      try { localStorage.setItem('wks-theme', root.dataset.theme); } catch (e) { /* storage is off */ }
      root.dispatchEvent(new CustomEvent('themechange'));
    });

    var side = document.querySelector('.docs .side');
    if (!side) return;

    // The reference pages: mark the section being read, in the sidebar and in the pill.
    var links = Array.from(side.querySelectorAll('#toc a[href^="#"]'));
    var here = document.querySelector('.docs .pill strong');
    var sections = Array.from(document.querySelectorAll('section.doc'));
    var current;
    function spy() {
      var at = sections[0];
      sections.forEach(function (s) { if (s.getBoundingClientRect().top < 160) at = s; });
      if (!at || at === current) return;
      current = at;
      links.forEach(function (l) {
        var on = l.getAttribute('href') === '#' + at.id;
        l.classList.toggle('active', on);
        if (on) { l.setAttribute('aria-current', 'true'); if (here) here.textContent = l.textContent; }
        else l.removeAttribute('aria-current');
        if (on && innerWidth > 899) {
          var toc = l.closest('#toc'), top = l.offsetTop - toc.offsetTop;
          if (top < toc.scrollTop + 40 || top > toc.scrollTop + toc.clientHeight - 60) toc.scrollTop = top - toc.clientHeight / 3;
        }
      });
    }
    addEventListener('scroll', spy, { passive: true });
    addEventListener('resize', spy);
    spy();

    var btn = side.querySelector('.toc-btn');
    function open(on) { side.classList.toggle('open', on); btn.setAttribute('aria-expanded', String(on)); }
    btn.addEventListener('click', function () { open(!side.classList.contains('open')); });
    side.addEventListener('click', function (e) { if (e.target.closest('#toc a')) open(false); });
    addEventListener('keydown', function (e) { if (e.key === 'Escape' && side.classList.contains('open')) { open(false); btn.focus(); } });
  });
})();
