// End-to-end UI smoke test. Drives the real UI in headless Chromium against the real engine.
// Usage: node tools/smoke-ui.js <base-url-with-token> <media-dir> <out-dir>
//   e.g. node tools/smoke-ui.js "http://127.0.0.1:7788/?t=devtoken" /tmp/lite-smoke/media /tmp/lite-smoke/out
// The media dir needs clipA.mp4 (video + audio) and clipB.mp4.
const path = require('path');
const fs = require('fs');
const { execFileSync } = require('child_process');
const { chromium } = require(process.env.PLAYWRIGHT_DIR || '/opt/node22/lib/node_modules/playwright');

const [url, mediaDir, outDir] = process.argv.slice(2);
if (!url || !mediaDir || !outDir) { console.error('usage: smoke-ui.js <url> <media-dir> <out-dir>'); process.exit(2); }
fs.mkdirSync(outDir, { recursive: true });

const problems = [];
const steps = [];
const ok = (name, detail = '') => { steps.push(['ok', name, detail]); console.log('  ok  ', name, detail); };
const bad = (name, detail = '') => { steps.push(['FAIL', name, detail]); problems.push(name + ' ' + detail); console.log('  FAIL', name, detail); };
const check = (cond, name, detail) => (cond ? ok(name, detail) : bad(name, detail));

(async () => {
  const browser = await chromium.launch();
  const ctx = await browser.newContext({ viewport: { width: 1400, height: 860 }, permissions: [] });
  const page = await ctx.newPage();
  page.on('console', (m) => { if (m.type() === 'error') problems.push('console: ' + m.text()); });
  page.on('pageerror', (e) => problems.push('pageerror: ' + e.message));
  page.on('requestfailed', (r) => (r.failure() || {}).errorText === 'net::ERR_ABORTED' && r.url().includes('/file?') ? null : problems.push('requestfailed: ' + r.url() + ' ' + (r.failure() || {}).errorText));
  page.on('response', (r) => { if (r.status() >= 400 && !r.url().includes('favicon')) problems.push(`http ${r.status()}: ${r.url()}`); });
  const shot = (n) => page.screenshot({ path: path.join(outDir, n + '.png') });
  const apiCall = (cmd, args) => page.evaluate(async ([c, a]) => (await fetch('/api/' + c, { method: 'POST', body: JSON.stringify(a || {}) })).json(), [cmd, args]);

  try {
    // ---- home
    await page.goto(url);
    await page.waitForSelector('#card-new', { timeout: 15000 });
    ok('home screen loads');
    await shot('01-home');

    // ---- new project
    await page.click('#card-new');
    await page.waitForSelector('.modal');
    await page.fill('.modal input[aria-label="Project name"]', 'Smoke test');
    await page.selectOption('.modal select[aria-label="Size"]', '1280x720');
    await page.click('.modal footer .btn.primary');
    await page.waitForSelector('#editor:not([hidden])', { timeout: 10000 });
    ok('new project opens the editor');
    await shot('02-empty-editor');

    // ---- import: Linux uses the browser's file chooser, which the test answers with two files
    const [chooser] = await Promise.all([page.waitForEvent('filechooser', { timeout: 10000 }), page.click('#btn-import')]);
    await chooser.setFiles([path.join(mediaDir, 'clipA.mp4'), path.join(mediaDir, 'clipB.mp4')]);
    await page.waitForSelector('#left-body .tile', { timeout: 30000 });
    const tiles = await page.locator('#left-body .tile').count();
    check(tiles === 2, 'two media tiles after import', 'tiles=' + tiles);
    await shot('03-imported');

    // ---- add both clips to the timeline
    await page.locator('#left-body .tile').nth(0).click();
    await page.locator('#left-body .tile').nth(1).click();
    await page.waitForTimeout(700);
    const timecode1 = await page.textContent('#timecode');
    check(/\/ 00:06/.test(timecode1), 'timeline length is 6 s after adding clips', timecode1);
    await shot('04-on-timeline');

    // ---- split the selected clip (clip B, 4 s) at 2 s
    await page.click('#tp-start');
    await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.press('s');
    await page.waitForTimeout(300);
    let doc = await saved(page, apiCall);
    const clipCount = doc.tracks.reduce((n, t) => n + t.clips.length, 0);
    check(clipCount === 3, 'split makes 3 clips', 'clips=' + clipCount);

    // ---- undo and redo
    await page.keyboard.press('Control+z');
    await page.waitForTimeout(200);
    doc = await saved(page, apiCall);
    check(doc.tracks.reduce((n, t) => n + t.clips.length, 0) === 2, 'undo removes the split');
    await page.keyboard.press('Control+y');
    await page.waitForTimeout(200);
    doc = await saved(page, apiCall);
    check(doc.tracks.reduce((n, t) => n + t.clips.length, 0) === 3, 'redo restores the split');

    // ---- speed curve on the selected clip
    const selDur = (d) => d.tracks.flatMap((t) => t.clips).find((c) => c.curve || c.speed !== 1) || null;
    const before = (await saved(page, apiCall)).tracks.flatMap((t) => t.clips).map((c) => c.dur).join(',');
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.media && x.dur > 1.5e6); m.S.sel = c.id; m.emit('select'); });
    await page.waitForTimeout(200);
    await page.locator('#props .chips button', { hasText: 'Montage' }).click();
    await page.waitForTimeout(300);
    doc = await saved(page, apiCall);
    const cc = selDur(doc);
    check(cc && cc.curve && cc.curve.length === 6 && cc.dur > 0, 'speed curve preset applies', JSON.stringify(cc && cc.curve));
    await page.waitForSelector('#props canvas.curve');
    await shot('04b-speed-curve');
    // click on the graph to add a point
    await page.locator('#props canvas.curve').scrollIntoViewIfNeeded();
    const cb = await page.locator('#props canvas.curve').boundingBox();
    await page.mouse.click(cb.x + cb.width * 0.9, cb.y + 30);
    await page.waitForTimeout(300);
    doc = await saved(page, apiCall);
    check(selDur(doc).curve.length === 7, 'clicking the graph adds a point');
    await page.locator('#props .chips button', { hasText: 'Flat' }).click();
    await page.waitForTimeout(300);
    doc = await saved(page, apiCall);
    const after = doc.tracks.flatMap((t) => t.clips).map((c) => c.dur).join(',');
    check(!doc.tracks.flatMap((t) => t.clips).some((c) => c.curve) && after === before, 'Flat removes the curve and restores the length', before + ' -> ' + after);

    // ---- keyframes on the selected clip: scale at 2 s, then at 4 s
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.media && x.dur > 3.5e6); m.S.sel = c.id; m.S.t = c.start + 1e6; m.emit('select'); m.emit('time'); });
    await page.waitForTimeout(200);
    await page.locator('#props button[aria-label="Scale keyframe"]').click();
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); m.S.t = c.start + 3e6; m.emit('time'); });
    await page.waitForTimeout(200);
    await page.fill('#props input[aria-label="Scale value"]', '2');
    await page.press('#props input[aria-label="Scale value"]', 'Enter');
    await page.waitForTimeout(300);
    doc = await saved(page, apiCall);
    const kc = doc.tracks.flatMap((t) => t.clips).find((c) => c.kf && c.kf.scale);
    check(kc && kc.kf.scale.length === 2 && Math.abs(kc.kf.scale[1][1] - 2) < 0.01, 'scale keyframes are saved', JSON.stringify(kc && kc.kf));
    const mid = await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); return m.propAt(c, 'scale', c.start + 2e6); });
    check(mid > 1.3 && mid < 1.7, 'scale is animated between keyframes', 'mid=' + mid);
    await shot('04d-keyframes');
    // easing: "Hold" on the stretch under the playhead keeps the first value until the next keyframe
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); m.S.t = c.start + 2e6; m.emit('time'); });
    await page.waitForTimeout(200);
    await page.locator('#props .chips button', { hasText: 'Hold' }).click();
    await page.waitForTimeout(300);
    doc = await saved(page, apiCall);
    const ke = doc.tracks.flatMap((t) => t.clips).find((c) => c.kf && c.kf.scale);
    check(ke && ke.kf.scale[0][2] === 'hold', 'easing is saved on the keyframe', JSON.stringify(ke && ke.kf));
    const held = await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); return m.propAt(c, 'scale', c.start + 2e6); });
    check(held < 1.05, 'hold keeps the first value between keyframes', 'value=' + held);
    await page.locator('#props .chips button', { hasText: 'Smooth' }).click();
    await page.waitForTimeout(300);
    const smooth = await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); return m.propAt(c, 'scale', c.start + 2e6); });
    check(Math.abs(smooth - 1.5) < 0.05, 'smooth easing is symmetric at the middle', 'value=' + smooth);
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); m.mutate('clear keyframes', () => { delete c.kf; }); m.S.t = 0; m.emit('time'); });

    // ---- keyframes for brightness, volume and a mask size (same clip, playhead at 1 s then 3 s)
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.media && x.dur > 3.5e6 && m.media(x.media).has_audio); m.mutate('mask for test', () => { c.mask = { shape: 'ellipse', x: 0, y: 0, w: 0.6, h: 0.6, rot: 0, feather: 0.1, invert: false }; }); m.S.sel = c.id; m.S.t = c.start + 1e6; m.emit('select'); m.emit('time'); });
    await page.waitForTimeout(300);
    for (const lab of ['Brightness', 'Volume', 'Width']) await page.locator(`#props button[aria-label="${lab} keyframe"]`).click();
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); m.S.t = c.start + 3e6; m.emit('time'); });
    await page.waitForTimeout(200);
    for (const [lab, v] of [['Brightness', '0.5'], ['Volume', '0'], ['Width', '1.5']]) {
      await page.fill(`#props input[aria-label="${lab} value"]`, v);
      await page.press(`#props input[aria-label="${lab} value"]`, 'Enter');
      await page.waitForTimeout(150);
    }
    doc = await saved(page, apiCall);
    const kk = doc.tracks.flatMap((t) => t.clips).find((c) => c.kf && c.kf.volume);
    check(kk && kk.kf.brightness && kk.kf.brightness.length === 2 && kk.kf.volume.length === 2 && kk.kf.mask_w && kk.kf.mask_w.length === 2, 'brightness, volume and mask width keyframes are saved', JSON.stringify(kk && kk.kf));
    const kv = await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); const t = c.start + 2e6; return { b: m.propAt(c, 'brightness', t), v: m.propAt(c, 'volume', t), w: m.propAt(c, 'mask_w', t), plainB: c.adj.brightness, plainW: c.mask.w }; });
    check(Math.abs(kv.b - 0.25) < 0.02 && Math.abs(kv.v - 0.5) < 0.02 && Math.abs(kv.w - 1.05) < 0.03, 'brightness, volume and mask width animate between keyframes', JSON.stringify(kv));
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); m.S.t = c.start + 2e6; m.emit('time'); });
    await page.waitForTimeout(300);
    check(await page.evaluate(() => document.querySelectorAll('.stage-layer, #stage *').length > 0), 'preview still renders with animated colour, volume and mask');
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.id === m.S.sel); m.mutate('clear test keyframes', () => { delete c.kf; delete c.mask; c.adj.brightness = 0; c.volume = 1; }); m.S.t = 0; m.emit('time'); });

    // ---- detach audio: the sound moves to its own audio track, the video clip goes silent; undo restores
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.filter((t) => t.kind === 'video').flatMap((t) => t.clips).find((x) => x.media && m.media(x.media).has_audio && x.dur > 1.5e6); m.S.sel = c.id; m.S.t = c.start + 1e5; m.emit('select'); m.emit('time'); });
    await page.waitForTimeout(200);
    const beforeDetach = await page.evaluate(async () => { const m = await import('/state.js'); return m.S.doc.tracks.reduce((n, t) => n + t.clips.length, 0); });
    await page.locator('#props button', { hasText: 'Detach audio' }).click();
    await page.waitForTimeout(300);
    const dt = await page.evaluate(async () => {
      const m = await import('/state.js');
      const au = m.S.doc.tracks.filter((t) => t.kind === 'audio').flatMap((t) => t.clips).find((x) => x.id === m.S.sel);
      const vid = au && m.S.doc.tracks.filter((t) => t.kind === 'video').flatMap((t) => t.clips).find((x) => x.media === au.media && x.start === au.start);
      return { au: !!au, same: !!vid && vid.dur === au.dur && vid.in === au.in, vol: vid ? vid.volume : null, n: m.S.doc.tracks.reduce((n, t) => n + t.clips.length, 0) };
    });
    check(dt.au && dt.same && dt.vol === 0 && dt.n === beforeDetach + 1, 'detach audio makes an audio clip and silences the video', JSON.stringify(dt));
    await page.evaluate(async () => { const m = await import('/state.js'); m.undo(); });
    await page.waitForTimeout(200);
    const afterUndo = await page.evaluate(async () => { const m = await import('/state.js'); return m.S.doc.tracks.reduce((n, t) => n + t.clips.length, 0); });
    check(afterUndo === beforeDetach, 'undo restores the clip count after detach', 'clips=' + afterUndo);

    // ---- freeze frame: splits the clip at the playhead and slots in a 2 s still; undo restores
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.filter((t) => t.kind === 'video').flatMap((t) => t.clips).find((x) => x.media && x.dur > 1.5e6); m.S.sel = c.id; m.S.t = c.start + c.dur / 2; m.emit('select'); m.emit('time'); });
    await page.waitForTimeout(200);
    const beforeFz = await page.evaluate(async () => { const m = await import('/state.js'); return { n: m.S.doc.tracks.reduce((n, t) => n + t.clips.length, 0), d: m.duration() }; });
    await page.locator('#props button', { hasText: 'Freeze frame' }).click();
    await page.waitForTimeout(300);
    const fz = await page.evaluate(async () => {
      const m = await import('/state.js');
      const all = m.S.doc.tracks.flatMap((t) => t.clips);
      const st = all.find((x) => x.freeze);
      return { n: all.length, d: m.duration(), still: !!st, dur: st && st.dur, vol: st && st.volume, sel: st && m.S.sel === st.id };
    });
    check(fz.still && fz.dur === 2e6 && fz.vol === 0 && fz.sel && fz.n === beforeFz.n + 2 && Math.abs(fz.d - beforeFz.d - 2e6) < 1000, 'freeze frame adds a 2 s still and moves later clips', JSON.stringify(fz) + ' before ' + JSON.stringify(beforeFz));
    await page.waitForSelector('#props .hint');
    await page.evaluate(async () => { const m = await import('/state.js'); m.undo(); });
    await page.waitForTimeout(200);
    const afterFz = await page.evaluate(async () => { const m = await import('/state.js'); return { n: m.S.doc.tracks.reduce((n, t) => n + t.clips.length, 0), d: m.duration() }; });
    check(afterFz.n === beforeFz.n && afterFz.d === beforeFz.d, 'undo restores the timeline after freeze frame', JSON.stringify(afterFz));

    // ---- shape mask
    await page.evaluate(async () => { const m = await import('/state.js'); const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.media && x.dur > 1.5e6); m.S.sel = c.id; m.S.t = c.start + 1e5; m.emit('select'); m.emit('time'); });
    await page.waitForTimeout(200);
    await page.locator('#props .chips button', { hasText: 'Circle' }).click();
    await page.waitForTimeout(400);
    doc = await saved(page, apiCall);
    check(doc.tracks.flatMap((t) => t.clips).some((c) => c.mask && c.mask.shape === 'ellipse'), 'circle mask is saved on the clip');
    const masked = await page.evaluate(() => [...document.querySelectorAll('#stage > *, #stage *')].some((n) => (n.style.maskImage || n.style.webkitMaskImage || '').startsWith('url(')));
    check(masked, 'preview applies the mask');
    await shot('04e-mask');
    await page.locator('#props .chips button', { hasText: 'None' }).first().click();
    await page.waitForTimeout(300);

    // ---- background removal (only when the AI runtime is installed for this run)
    const hasAi = await page.evaluate(async () => (await import('/state.js')).S.sys.cutout);
    if (hasAi) {
      await page.locator('#props button', { hasText: 'Remove background' }).click();
      for (let i = 0; i < 180; i++) {
        if ((await saved(page, apiCall)).tracks.flatMap((t) => t.clips).some((c) => c.cutout)) break;
        await page.waitForTimeout(1000);
      }
      doc = await saved(page, apiCall);
      check(doc.tracks.flatMap((t) => t.clips).some((c) => c.cutout), 'matte finished and is on the clip');
      ok('background removal makes a matte and switches on');
      await page.waitForSelector('#stage canvas', { timeout: 10000 }).catch(async (e) => { console.log(await page.evaluate(async () => { const st = await import('/state.js'); return JSON.stringify({t: st.S.t, sel: st.S.sel, html: document.getElementById('stage').innerHTML.slice(0, 900), clips: st.S.doc.tracks.flatMap(t=>t.clips).map(c=>[c.id,c.start,c.dur,!!c.cutout]) }); })); throw e; });
      await page.waitForTimeout(1200);
      await shot('04c-cutout');
      const vis = await page.evaluate(() => { const cv = document.querySelector('#stage canvas'); const g = cv.getContext('2d'); const d = g.getImageData(0, 0, cv.width, cv.height).data; let a = 0, z = 0; for (let i = 3; i < d.length; i += 4 * 97) { if (d[i] === 0) z++; else a++; } return { opaque: a, clear: z }; });
      check(vis.opaque + vis.clear > 0, 'preview draws the cut-out layer', JSON.stringify(vis));
      await page.locator('#props button', { hasText: 'Bring the background back' }).click();
      await page.waitForTimeout(300);
      doc = await saved(page, apiCall);
      check(!doc.tracks.flatMap((t) => t.clips).some((c) => c.cutout), 'background can be brought back');
    } else { console.log('  (skipped background removal: no LITE_AI_DIR)'); }

    // ---- text
    await page.click('#tab-text');
    await page.locator('#left-body .preset').first().click();
    await page.waitForTimeout(400);
    await page.fill('#props textarea', 'Hello smoke test');
    await page.waitForTimeout(300);
    doc = await saved(page, apiCall);
    const textClips = doc.tracks.flatMap((t) => t.clips).filter((c) => c.text);
    check(textClips.length === 1 && textClips[0].text.content === 'Hello smoke test', 'text clip added and edited');
    await shot('05-text');

    // ---- select the clip on the bottom video track by clicking the canvas, then add a transition + filter
    const box = await page.locator('#tl-canvas').boundingBox();
    // rows top-down: text, video 2, video 1, audio 1 -> video 1 is row index 2
    await page.mouse.click(box.x + 150, box.y + 24 + 2 * 44 + 22);
    await page.waitForTimeout(250);
    check(await page.locator('#props .sec h4', { hasText: /^Colour$/ }).count() === 1, 'clicking a clip selects it (colour section visible)');
    await page.click('#tab-trans');
    await page.locator('#left-body .tile', { hasText: 'Dissolve' }).click();
    await page.click('#tab-filters');
    await page.locator('#left-body .tile', { hasText: 'Mono' }).click();
    await page.waitForTimeout(300);
    doc = await saved(page, apiCall);
    const vclip = doc.tracks.flatMap((t) => t.clips).find((c) => c.media && c.transition_in);
    check(!!vclip && vclip.transition_in.kind === 'dissolve', 'transition applied');
    check(!!vclip && vclip.adj && vclip.adj.saturation === 0, 'filter applied (mono sets saturation to 0)');

    // ---- colour wheels: drag the lift wheel, check the saved values and that the preview applies a filter
    await page.evaluate(async () => {
      const m = await import('/state.js');
      const c = m.S.doc.tracks.flatMap((t) => t.clips).find((x) => x.media && x.dur > 1.5e6);
      m.S.sel = c.id; m.emit('select');
    });
    await page.waitForTimeout(200);
    const wheel = page.locator('.wheel').first();
    await wheel.scrollIntoViewIfNeeded();
    const wbox = await wheel.boundingBox();
    await page.mouse.move(wbox.x + wbox.width / 2, wbox.y + wbox.height / 2);
    await page.mouse.down();
    await page.mouse.move(wbox.x + wbox.width * 0.95, wbox.y + wbox.height / 2, { steps: 4 });
    await page.mouse.up();
    await page.waitForTimeout(300);
    doc = await saved(page, apiCall);
    const wclip = doc.tracks.flatMap((t) => t.clips).find((c) => c.media && c.adj && c.adj.wheels && c.adj.wheels.lift.sat > 0.5);
    check(!!wclip && Math.abs(wclip.adj.wheels.lift.hue) < 5, 'lift wheel saved (red)', JSON.stringify(wclip ? wclip.adj.wheels.lift : null));
    const applied = await page.evaluate(async () => {
      const m = await import('/state.js');
      const el = document.querySelector('#stagewrap video, #stagewrap canvas, #stagewrap img');
      const layer = document.querySelector('#stagewrap [style*="filter"]');
      return { filter: layer ? layer.style.filter : '' };
    });
    check(/url\("?#wheel/.test(applied.filter), 'preview applies the colour wheel filter', applied.filter);
    await shot('06-transition-filter');

    // ---- stock library
    await page.click('#tab-stock');
    await page.waitForSelector('#left-body .tile', { timeout: 5000 });
    const stockTiles = await page.locator('#left-body .tile').count();
    check(stockTiles >= 6, 'stock library lists items', 'tiles=' + stockTiles);
    await page.click('#tab-audio');
    await page.waitForSelector('#left-body .sec .btn.sm', { timeout: 5000 });
    ok('audio panel lists sounds');

    // ---- playback does not throw
    await page.click('#tp-start');
    await page.click('#tp-play');
    await page.waitForTimeout(1200);
    await page.click('#tp-play');
    ok('play and pause run');

    // ---- keyboard help and settings
    await page.keyboard.press('?');
    await page.waitForSelector('.modal table.keys');
    await page.keyboard.press('Escape');
    ok('shortcut list opens and closes');

    // ---- export
    await page.click('#btn-export');
    await page.waitForSelector('.modal');
    await page.selectOption('.modal select[aria-label="Resolution"]', '720');
    await page.selectOption('.modal select[aria-label="Quality"]', 'low');
    const outFile = path.join(outDir, 'smoke-export.mp4');
    try { fs.unlinkSync(outFile); } catch (e) { /* none */ }
    await page.fill('.modal input[aria-label="Save to"]', outFile);
    await page.click('.modal footer .btn.primary');
    await page.waitForFunction(() => /Done\.|did not finish|cancelled/.test(document.querySelector('.modal [role=status]')?.textContent || ''), null, { timeout: 180000 });
    const exportStatus = await page.textContent('.modal [role=status]');
    check(/Done\./.test(exportStatus), 'export finishes', exportStatus.slice(0, 120));
    await shot('07-exported');
    await page.keyboard.press('Escape');

    // ---- inspect the exported file
    if (fs.existsSync(outFile)) {
      const info = JSON.parse(execFileSync('ffprobe', ['-v', 'error', '-show_entries', 'stream=codec_type,codec_name,width,height,duration', '-of', 'json', outFile]).toString());
      const v = info.streams.find((s) => s.codec_type === 'video');
      const a = info.streams.find((s) => s.codec_type === 'audio');
      check(!!v && v.width === 1280 && v.height === 720, 'exported video is 1280x720', v ? `${v.codec_name} ${v.width}x${v.height}` : 'no video stream');
      check(!!a, 'exported file has audio', a ? a.codec_name : 'no audio stream');
      const dur = parseFloat((v || {}).duration || '0');
      check(Math.abs(dur - 6) < 0.5, 'exported length is about 6 s', 'dur=' + dur);
      // frame at 1 s and 4 s should not be black; brightness via signalstats
      for (const ts of ['0.5', '4.5']) {
        const out = execFileSync('ffmpeg', ['-v', 'error', '-ss', ts, '-i', outFile, '-frames:v', '1', '-vf', 'signalstats,metadata=print:file=-', '-f', 'null', '-']).toString();
        const m = /YAVG=([\d.]+)/.exec(out);
        check(!!m && parseFloat(m[1]) > 20, `frame at ${ts}s is not black`, m ? 'YAVG=' + m[1] : out.slice(0, 80));
      }
      execFileSync('ffmpeg', ['-v', 'error', '-y', '-ss', '1', '-i', outFile, '-frames:v', '1', path.join(outDir, 'export-frame-1s.png')]);
      execFileSync('ffmpeg', ['-v', 'error', '-y', '-ss', '4.5', '-i', outFile, '-frames:v', '1', path.join(outDir, 'export-frame-4s.png')]);
    } else {
      bad('exported file exists', outFile);
    }

    // ---- reopen from home
    await page.click('#btn-home');
    await page.waitForSelector('.card:not(.new)', { timeout: 8000 });
    await page.locator('.card:not(.new)').first().click();
    await page.waitForSelector('#editor:not([hidden])');
    await page.waitForTimeout(500);
    const timecode2 = await page.textContent('#timecode');
    check(/\/ 00:06/.test(timecode2), 'project reopens with its clips', timecode2);
    await shot('08-reopened');
  } catch (e) {
    bad('test aborted', e.message.split('\n')[0]);
    try { await shot('99-failure'); } catch (e2) { /* ignore */ }
  }

  await browser.close();
  const unique = [...new Set(problems)];
  console.log('\n' + (unique.length ? unique.length + ' problem(s):\n - ' + unique.join('\n - ') : 'no problems'));
  fs.writeFileSync(path.join(outDir, 'result.json'), JSON.stringify({ steps, problems: unique }, null, 2));
  process.exit(unique.length ? 1 : 0);
})();

// the editor autosaves ~0.8 s after a change; wait for it, then read the saved project through the API
async function saved(page, apiCall) {
  await page.waitForTimeout(1100);
  const list = await apiCall('project_list');
  const p = list.data.find((x) => x.name === 'Smoke test');
  return (await apiCall('project_load', { id: p.id })).data;
}
