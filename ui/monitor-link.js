// Editor side of the detached monitor. The editor sends its project and playhead to the monitor
// window over a BroadcastChannel, and runs the transport commands the monitor sends back.
import { S, on, duration } from './state.js';
import { togglePlay, stepFrames, seek, pause } from './preview.js';

const ch = new BroadcastChannel('lite-monitor');
let rev = 0;          // bumped on every project change
let lastDoc = null;   // the project object the monitor last received
let lastRev = -1;
let pending = false;

function post(force) {
  if (!S.doc) return;
  const msg = { type: 'state', t: S.t, playing: S.playing };
  if (force || S.doc !== lastDoc || rev !== lastRev) {
    msg.doc = S.doc;
    msg.rev = rev;
    lastDoc = S.doc;
    lastRev = rev;
  }
  ch.postMessage(msg);
}

// Project changes can come in bursts while dragging, so send them at most every 50 ms.
function schedule() {
  if (pending) return;
  pending = true;
  setTimeout(() => { pending = false; post(); }, 50);
}

export function initMonitorLink() {
  on('change', () => { rev++; schedule(); });
  on('time', () => post());
  on('playstate', () => post());

  ch.onmessage = (e) => {
    const m = e.data || {};
    if (m.type === 'hello') { post(true); return; }
    if (m.type !== 'cmd') return;
    if (m.cmd === 'toggle') togglePlay();
    else if (m.cmd === 'frame') stepFrames(m.n);
    else if (m.cmd === 'start') { pause(); seek(0); }
    else if (m.cmd === 'end') { pause(); seek(duration()); }
  };

  // Heartbeat so the monitor can tell when the editor window has gone.
  setInterval(() => ch.postMessage({ type: 'hb' }), 1000);

  const btn = document.getElementById('btn-monitor');
  if (btn) btn.addEventListener('click', () => {
    window.open('/monitor.html', 'lite-monitor', 'popup,width=960,height=600');
    setTimeout(() => post(true), 400);
  });
}
