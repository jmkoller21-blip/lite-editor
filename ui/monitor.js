// Detached monitor window: shows the same preview as the editor, following its project and playhead.
import { S, on, fmtTime } from './state.js';
import { initPreview, layoutStage, render, seek, play, pause, togglePlay } from './preview.js';

const ch = new BroadcastChannel('lite-monitor');
const $ = (id) => document.getElementById(id);
let lastRev = -1;
let lastSeen = 0;

function send(cmd, extra = {}) { ch.postMessage({ type: 'cmd', cmd, ...extra }); }

ch.onmessage = (e) => {
  const m = e.data || {};
  lastSeen = Date.now();
  if (m.type !== 'state') return;
  if (m.doc && m.rev !== lastRev) {
    lastRev = m.rev;
    S.doc = m.doc;
    layoutStage();
    render(true);
  }
  if (!S.doc) return;
  if (m.playing) {
    if (!S.playing) { S.t = m.t; play(); }
    else if (Math.abs(S.t - m.t) > 150000) seek(m.t);
  } else {
    if (S.playing) pause();
    if (S.t !== m.t) { S.t = m.t; render(); }
  }
  updateBar();
};

function updateBar() {
  $('mon-time').textContent = fmtTime(S.t);
  $('mon-play').textContent = S.playing ? 'Pause' : 'Play';
}

on('playstate', updateBar);

initPreview();
$('mon-play').addEventListener('click', () => send('toggle'));
$('mon-back').addEventListener('click', () => send('frame', { n: -1 }));
$('mon-fwd').addEventListener('click', () => send('frame', { n: 1 }));
$('mon-start').addEventListener('click', () => send('start'));
$('mon-end').addEventListener('click', () => send('end'));
window.addEventListener('keydown', (e) => {
  if (e.target && /INPUT|TEXTAREA|SELECT/.test(e.target.tagName)) return;
  if (e.key === ' ') { e.preventDefault(); send('toggle'); }
  else if (e.key === 'ArrowLeft') send('frame', { n: -1 });
  else if (e.key === 'ArrowRight') send('frame', { n: 1 });
  else if (e.key === 'Home') send('start');
  else if (e.key === 'End') send('end');
});

// Status: connected while the editor's heartbeat keeps arriving.
setInterval(() => {
  const gone = Date.now() - lastSeen > 3000;
  $('mon-status').textContent = !lastSeen ? 'Connecting to the editor…' : gone ? 'Editor window is closed or busy' : 'Following the editor';
  if (S.doc && !S.playing) updateBar();
}, 500);

ch.postMessage({ type: 'hello' });
