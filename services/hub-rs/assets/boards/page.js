// What every board can do without a script of its own: click a picture to
// see it whole (arrow keys go through them), open links in a new tab, draw
// charts from their tables, and show where a table or code goes on.
addEventListener('DOMContentLoaded', () => {
  for (const link of document.querySelectorAll('a[href^="http"]')) {
    link.target = '_blank';
    link.rel = 'noopener noreferrer';
  }
  // A prototype draws its own page.
  if (document.documentElement.dataset.kind !== 'prototype') {
    document.querySelectorAll('figure.chart').forEach(chart);
    for (const table of document.querySelectorAll('table')) {
      if (table.parentElement.closest('table, .scroll')) continue;
      const box = document.createElement('div');
      box.className = 'scroll';
      table.replaceWith(box);
      box.append(table);
    }
    document.querySelectorAll('.scroll, pre').forEach(fade);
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

function fade(box) {
  const look = () => box.toggleAttribute('data-more', box.scrollWidth - box.clientWidth - box.scrollLeft > 4);
  box.addEventListener('scroll', look, { passive: true });
  new ResizeObserver(look).observe(box);
}

// <figure class="chart" data-unit=" s" data-mark="7 Dec"> with a table: its
// first column is the time, each other one a line. Point at it to read a day.
// A table that is not that, or has a cell that is no plain number, stays one.
function chart(figure) {
  const table = figure.querySelector('table');
  if (table?.tHead?.rows.length !== 1 || table.tBodies.length !== 1) return;
  const rows = [...table.tBodies[0].rows];
  const names = [...table.tHead.rows[0].cells];
  if (rows.length < 2 || names.length < 2 || names.length > 5) return;
  if (rows.some((row) => row.cells.length !== names.length)) return;
  if ([...table.querySelectorAll('th, td')].some((cell) => cell.colSpan > 1 || cell.rowSpan > 1)) return;
  let { unit = '', mark } = figure.dataset;
  const read = (cell) => {
    let text = cell.textContent.trim().replace(/^[\u2212\u2013]/, '-');
    if (/^([-\u2014]|n\/a)?$/i.test(text)) return null;
    if (unit.trim() && text.endsWith(unit.trim())) text = text.slice(0, -unit.trim().length).trim();
    const [, sign, digits, percent] = text.match(/^(-?)[$€£]?((?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?|\.\d+)(%?)$/) ?? [];
    if (percent && !unit) unit = '%';
    return digits && (!percent || unit === '%') ? +(sign + digits.replaceAll(',', '')) : NaN;
  };
  const times = rows.map((row) => row.cells[0].textContent.trim());
  const lines = names.slice(1).map((cell, i) => ({
    name: cell.textContent.trim(),
    tone: ['good', 'warn', 'bad'].find((tone) => cell.classList.contains(tone)) ?? ['', 'plain', 'third'][i] ?? 'plain',
    values: rows.map((row) => read(row.cells[i + 1])),
  })).filter((line) => line.values.some((value) => value !== null));
  if (!lines.length || lines.some((line) => line.values.some(Number.isNaN))) return;

  const all = lines.flatMap((line) => line.values).filter((value) => value !== null);
  const high = Math.max(0, ...all);
  const low = Math.min(0, ...all);
  const rough = (high - low || 1) / 3;
  const ten = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 2.5, 5, 10].map((n) => n * ten).find((n) => n >= rough * .999);
  const from = Math.floor(low / step + 1e-9) * step;
  const to = Math.max(from + step, Math.ceil(high / step - 1e-9) * step);
  // "$" goes before the number, what follows it ("$k") after.
  const [, money, after] = unit.match(/^([$€£]?)([^]*)$/);
  const number = new Intl.NumberFormat('en-US', { maximumSignificantDigits: 12 });
  const show = (value, after) => `${value < 0 ? '\u2212' : ''}${money}${number.format(Math.abs(value))}${after}`;
  const say = (value) => show(value, after);
  // A long unit stands at the lines' ends alone.
  const short = (value) => show(value, after.trim().length > 3 ? '' : after);
  const ticks = [];
  for (let n = 0; from + n * step <= to + step / 1e6; n++) ticks.push(from + n * step);

  const make = (tag, set, text) => {
    const made = document.createElementNS('http://www.w3.org/2000/svg', tag);
    for (const [key, value] of Object.entries(set)) made.setAttribute(key, value);
    if (text !== undefined) made.textContent = text;
    return made;
  };
  const plot = make('svg', { class: 'plot', role: 'img', tabindex: 0 });
  plot.setAttribute('aria-label', lines.map((line) => {
    const known = line.values.filter((value) => value !== null);
    return `${line.name}: from ${say(known[0])} to ${say(known.at(-1))}`;
  }).join(', '));
  const wide = (text) => text.length * 7.4;
  const left = Math.max(...ticks.map((tick) => wide(short(tick)))) + 10;
  const figures = Math.max(...lines.flatMap((line) => line.values.map((v) => (v === null ? 0 : wide(say(v)))))) + 14;
  const room = Math.max(figures, ...lines.map((line) => wide(line.name) + 14));
  let width = 0;
  let right = 0;
  let at = null;
  const x = (i) => left + (i / (rows.length - 1)) * (width - left - right);
  const draw = () => {
    // A name too long for its room is cut, and whole when pointed at.
    right = Math.min(room, Math.max(80, figures, width * .3));
    const fits = (text) => (wide(text) <= right - 12 ? text : `${text.slice(0, Math.floor((right - 12) / 7.4) - 1).trimEnd()}\u2026`);
    const height = Math.round(Math.min(280, Math.max(180, width * .46)));
    const base = height - 26;
    const y = (value) => base - ((value - from) / (to - from)) * (base - 12);
    plot.setAttribute('viewBox', `0 0 ${width} ${height}`);
    plot.replaceChildren();
    for (const tick of ticks) {
      plot.append(make('line', { class: 'rule', x1: left, x2: width - right, y1: y(tick), y2: y(tick) }));
      plot.append(make('text', { x: 0, y: y(tick) + 4 }, short(tick)));
    }
    const marked = mark ? times.indexOf(mark) : -1;
    for (const i of [marked, at]) {
      if (i >= 0 && i !== null) plot.append(make('line', { class: 'mark', x1: x(i), x2: x(i), y1: 6, y2: base }));
    }
    // The first and last time, then those between that have room.
    const shown = [];
    const time = (i, anchor) => {
      const size = wide(times[i]);
      const start = x(i) - { start: 0, middle: size / 2, end: size }[anchor];
      if (shown.some(([a, b]) => start < b + 12 && start + size > a - 12)) return;
      shown.push([start, start + size]);
      plot.append(make('text', { x: x(i), y: height - 4, 'text-anchor': anchor }, times[i]));
    };
    if (at !== null) time(at, at === 0 ? 'start' : at === rows.length - 1 ? 'end' : 'middle');
    if (marked > 0 && marked < rows.length - 1) time(marked, 'middle');
    time(0, 'start');
    time(rows.length - 1, 'end');
    if (rows.length <= 12) for (let i = 1; i < rows.length - 1; i++) time(i, 'middle');

    const labels = [];
    for (const line of lines) {
      const group = make('g', { class: line.tone });
      let run = [];
      const flush = () => {
        const [x, y] = run[0]?.split(',') ?? [];
        if (run.length === 1) group.append(make('circle', { cx: x, cy: y, r: 3 }));
        else if (run.length) group.append(make('polyline', { points: run.join(' ') }));
        run = [];
      };
      line.values.forEach((value, i) => (value === null ? flush() : run.push(`${x(i).toFixed(1)},${y(value).toFixed(1)}`)));
      flush();
      const i = at ?? line.values.findLastIndex((value) => value !== null);
      const value = line.values[i];
      if (value !== null) {
        group.append(make('circle', { cx: x(i), cy: y(value), r: 4.5 }));
        labels.push({ line, value, y: y(value) });
      }
      plot.append(group);
    }
    // Names stand at the end of their lines, moved apart where these meet.
    labels.sort((a, b) => a.y - b.y);
    labels.forEach((label, i) => { label.y = Math.max(label.y, 12, i ? labels[i - 1].y + 36 : 0); });
    for (let i = labels.length - 1, floor = base - 14; i >= 0; i--, floor -= 36) labels[i].y = Math.min(labels[i].y, floor);
    for (const { line, value, y: top } of labels) {
      plot.append(make('text', { class: 'name', x: width - right + 12, y: top }, fits(line.name)));
      plot.lastChild.append(make('title', {}, line.name));
      plot.append(make('text', { x: width - right + 12, y: top + 17 }, say(value)));
    }
  };
  const point = (i) => { if (i !== at) { at = i; draw(); } };
  plot.addEventListener('pointermove', (e) => {
    const box = plot.getBoundingClientRect();
    const share = ((e.clientX - box.left) / box.width * width - left) / (width - left - right);
    point(Math.round(Math.min(1, Math.max(0, share)) * (rows.length - 1)));
  });
  plot.addEventListener('pointerleave', () => point(null));
  plot.addEventListener('blur', () => point(null));
  plot.addEventListener('keydown', (e) => {
    const go = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
    if (go) point(Math.min(rows.length - 1, Math.max(0, (at ?? rows.length - 1) + go)));
  });

  const numbers = document.createElement('details');
  numbers.appendChild(document.createElement('summary')).textContent = 'Show the numbers';
  table.replaceWith(plot);
  numbers.append(table);
  figure.append(numbers);
  new ResizeObserver(([{ contentRect }]) => {
    if (Math.abs(contentRect.width - width) < 1) return;
    width = contentRect.width;
    draw();
  }).observe(plot);
}
