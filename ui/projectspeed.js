// Whole-video speed curve editor: a graph of speed (vertical, 0.1x to 10x on a log scale) over the
// entire timeline (horizontal). Click empty space to add a point, drag a point to move it,
// double-click a point to remove it. The curve multiplies every clip's playback speed at that point
// on the timeline, so the whole video can be slowed down or sped up for cinematic slow motion.
import {
  S, mutate, normaliseCurve, SPEED_MIN, SPEED_MAX, clamp,
  beginGesture, endGesture, duration,
} from './state.js';
import { h } from './ui.js';

const LMIN = Math.log10(SPEED_MIN), LMAX = Math.log10(SPEED_MAX);
const toY = (s, H) => H - ((Math.log10(clamp(s, SPEED_MIN, SPEED_MAX)) - LMIN) / (LMAX - LMIN)) * H;
const fromY = (y, H) => Math.pow(10, LMIN + (1 - y / H) * (LMAX - LMIN));

export function projectSpeedCurveSection(doc, redraw) {
  const cv = h('canvas', { class: 'curve project-curve', height: 130, 'aria-label': 'Whole-video speed curve' });
  const info = h('div', { class: 'hint' });
  const live = () => (doc.speed_curve && doc.speed_curve.length >= 2 ? doc.speed_curve : null);
  let drag = -1;

  function draw() {
    const W = cv.clientWidth || 260, H = 130, dpr = window.devicePixelRatio || 1;
    if (cv.width !== Math.round(W * dpr)) { cv.width = Math.round(W * dpr); cv.height = Math.round(H * dpr); }
    const g = cv.getContext('2d');
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    const css = getComputedStyle(document.documentElement);
    const col = (n, d) => css.getPropertyValue(n).trim() || d;
    g.clearRect(0, 0, W, H);
    g.fillStyle = col('--c-surface-2', '#1d2026'); g.fillRect(0, 0, W, H);
    g.strokeStyle = col('--c-border', '#333'); g.fillStyle = col('--c-text-muted', '#999'); g.font = '10px sans-serif';
    const dTotal = duration();
    for (const v of [0.1, 0.5, 1, 2, 5, 10]) {
      const y = toY(v, H);
      g.globalAlpha = v === 1 ? 0.9 : 0.4;
      g.beginPath(); g.moveTo(0, y); g.lineTo(W, y); g.stroke();
      g.globalAlpha = 1; g.fillText(v + '×', 3, Math.min(H - 2, Math.max(10, y - 2)));
    }
    const k = live();
    if (k) {
      const acc = col('--c-accent', '#4cc2ff');
      g.strokeStyle = acc; g.lineWidth = 2; g.beginPath();
      k.forEach(([u, s], i) => { const x = u * W, y = toY(s, H); i ? g.lineTo(x, y) : g.moveTo(x, y); });
      g.stroke();
      for (const [u, s] of k) { g.fillStyle = acc; g.beginPath(); g.arc(u * W, toY(s, H), 5, 0, 7); g.fill(); }
    }
    // playhead position along the whole timeline
    if (dTotal > 0 && S.t >= 0 && S.t <= dTotal) {
      const x = (S.t / dTotal) * W;
      g.strokeStyle = col('--c-text', '#fff'); g.lineWidth = 1; g.globalAlpha = 0.6;
      g.beginPath(); g.moveTo(x, 0); g.lineTo(x, H); g.stroke(); g.globalAlpha = 1;
    }
    const avg = k ? k.reduce((m, [, s]) => m + s, 0) / k.length : 1;
    info.textContent = k
      ? `Average ${avg.toFixed(2)}× across the video. Click to add a point, drag to move, double-click to remove.`
      : 'Click the graph to add a speed point and change the speed of the whole video.';
  }

  const pos = (e) => { const r = cv.getBoundingClientRect(); return [(e.clientX - r.left) / r.width, (e.clientY - r.top)]; };
  const hit = (u, y, W, H) => (live() || []).findIndex(([pu, ps]) => Math.hypot(pu * W - u * W, toY(ps, H) - y) < 9);
  const edit = (label, fn, coalesce) => {
    mutate(label, () => { const k = fn((live() || []).map((p) => p.slice())); setProjectSpeedCurve(k); }, { coalesce, source: 'prop' });
    draw(); if (redraw) redraw();
  };

  cv.addEventListener('pointerdown', (e) => {
    const W = cv.clientWidth, H = 130, [u, y] = pos(e);
    let i = live() ? hit(u, y, W, H) : -1;
    cv.setPointerCapture(e.pointerId);
    if (i < 0) {
      const sp = fromY(y, H);
      const base = live() || []; const pts = base.map((p) => p.slice()); pts.push([clamp(u, 0, 1), sp]); pts.sort((a, b) => a[0] - b[0]);
      mutate('Add project speed point', () => setProjectSpeedCurve(pts), { source: 'prop' });
      i = (live() || []).findIndex(([pu]) => Math.abs(pu - clamp(u, 0, 1)) < 1e-6);
      if (redraw) redraw();
    }
    drag = i;
    beginGesture();
    draw();
  });
  cv.addEventListener('pointermove', (e) => {
    const W = cv.clientWidth, H = 130, [u, y] = pos(e);
    if (drag < 0) { cv.style.cursor = live() && hit(u, y, W, H) >= 0 ? 'grab' : 'crosshair'; return; }
    const sp = clamp(fromY(clamp(y, 0, H), H), SPEED_MIN, SPEED_MAX);
    const last = (live() || []).length - 1;
    edit('Move project speed point', (k) => {
      k[drag][1] = sp;
      if (drag > 0 && drag < last) k[drag][0] = clamp(u, k[drag - 1][0] + 0.01, k[drag + 1][0] - 0.01);
      return k;
    }, 'projectspeed');
  });
  const end = () => { if (drag >= 0) { drag = -1; endGesture(); } };
  cv.addEventListener('pointerup', end);
  cv.addEventListener('pointercancel', end);
  cv.addEventListener('dblclick', (e) => {
    const W = cv.clientWidth, H = 130, [u, y] = pos(e);
    const i = live() ? hit(u, y, W, H) : -1;
    if (i < 0 || (live() || []).length <= 2) return;
    edit('Remove project speed point', (k) => { k.splice(i, 1); return k; });
  });

  const box = h('div', {}, cv, info);
  requestAnimationFrame(draw);
  box.redraw = draw;
  return box;
}
