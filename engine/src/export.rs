//! Export: turns a Project into one FFmpeg filter graph and runs it.
//!
//! Compositing model (must match the UI preview):
//!   * a black canvas of the export size
//!   * video tracks bottom to top; each clip is fitted inside the canvas ("contain"),
//!     multiplied by its scale, mirrored, colour-adjusted, rotated, faded, then overlaid
//!     centred at (x, y) offset from the canvas centre. x, y are in project pixels.
//!   * a clip with a transition-in animates over its first `dur`, on top of the previous clip's
//!     last frame (held), so the transition needs no overlap on the timeline.
//!   * text tracks are drawn last with drawtext.
//!   * audio: every clip with sound is trimmed, speed-changed, faded, delayed and mixed.

use crate::ff::Ff;
use crate::model::*;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Settings {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub quality: String, // low | medium | high
    pub encoder: String, // auto or a specific encoder name
    pub audio_only: bool,
    pub font_regular: String, // font files for drawtext
    pub font_bold: String,
    pub work_dir: PathBuf,
}

pub struct Plan {
    pub input_args: Vec<String>,
    pub script: String,
    pub out_args: Vec<String>,
    pub total_us: i64,
    pub files: Vec<PathBuf>, // temp files to delete afterwards
}

static UNIQUE: AtomicU64 = AtomicU64::new(1);

/// A name that no other export in this process (or another instance) will pick.
pub fn unique() -> String {
    format!("{}_{}", std::process::id(), UNIQUE.fetch_add(1, Ordering::Relaxed))
}

fn secs(us: i64) -> String {
    format!("{:.6}", us as f64 / 1_000_000.0)
}

/// Escape a file path for use inside a filter option value (wrapped in single quotes).
fn esc_path(p: &str) -> String {
    p.replace('\\', "/").replace(':', "\\:").replace('\'', "\\'")
}

/// Piecewise-linear FFmpeg expression of a keyframe track. `tvar` is an expression for seconds
/// since the start of the window; `skip_s` shifts it to seconds since the clip start. Keyframe times
/// in `pts` are already in seconds from the clip start (CapCut basis: absolute time, not 0..1).
fn kf_expr(pts: &[crate::model::KfPt], tvar: &str, skip_s: f64) -> String {
    if pts.len() == 1 {
        return format!("({:.5})", pts[0].1);
    }
    let tau = format!("({}+{:.6})", tvar, skip_s);
    let last = pts[pts.len() - 1];
    let mut e = format!("{:.5}", last.1);
    for i in (0..pts.len() - 1).rev() {
        let (t0, v0, ease) = pts[i];
        let (t1, v1, _) = pts[i + 1];
        let seg = if t1 - t0 < 1e-6 {
            format!("{:.5}", v1)
        } else {
            let p = format!("(({}-{:.6})/{:.6})", tau, t0, t1 - t0);
            let f = match ease {
                1 => format!("{p}*{p}*(3-2*{p})", p = p),
                2 => format!("{p}*{p}", p = p),
                3 => format!("{p}*(2-{p})", p = p),
                4 => "0".to_string(),
                _ => p,
            };
            format!("{:.5}+({:.5})*({})", v0, v1 - v0, f)
        };
        e = format!("if(lt({},{:.6}),{},{})", tau, t1, seg, e);
    }
    // before the first keyframe the value stays at the first one
    format!("if(lt({},{:.6}),{:.5},{})", tau, pts[0].0, pts[0].1, e)
}

const CURVE_SEGS: i64 = 24;

/// Value of a piecewise-linear speed curve at a normalized position `u` along the timeline (0..1).
fn curve_value_at(k: &[(f64, f64)], mut u: f64) -> f64 {
    u = u.clamp(0.0, 1.0);
    if k.len() < 2 {
        return 1.0;
    }
    for i in 1..k.len() {
        if u <= k[i].0 {
            let (u0, s0) = k[i - 1];
            let (u1, s1) = k[i];
            return if u1 == u0 { s1 } else { s0 + (s1 - s0) * ((u - u0) / (u1 - u0)) };
        }
    }
    k[k.len() - 1].1
}

/// Effective playback speed for one clip under the whole-video speed curve. Samples the curve at the
/// clip's start, middle and end so a clip straddling a speed change still gets a sensible speed.
fn project_speed(p: &Project, c: &Clip) -> f64 {
    let total = p.duration().max(1);
    let k = match &p.speed_curve {
        Some(k) if !k.is_empty() => k,
        _ => return 1.0,
    };
    let mid = ((c.start + c.end()) / 2).max(c.start);
    let s0 = curve_value_at(k, c.start as f64 / total as f64);
    let s1 = curve_value_at(k, mid as f64 / total as f64);
    let s2 = curve_value_at(k, c.end() as f64 / total as f64);
    ((s0 + s1 + s2) / 3.0).clamp(0.1, 10.0)
}

/// A speed-curved clip cut into short pieces of constant speed: (source start, source end,
/// timeline start, timeline length), all in seconds, source times relative to the input's start.
/// `gspeed` is the whole-video speed multiplier applied at this clip, stretching or shrinking the
/// source time consumed per output second.
fn curve_segs(c: &Clip, wn: &Win, gspeed: f64) -> Option<Vec<(f64, f64, f64, f64)>> {
    c.curve.as_ref()?;
    let base = c.src_off(wn.skip) as f64 / 1e6;
    let mut v = Vec::new();
    for i in 0..CURVE_SEGS {
        let ta = wn.skip + wn.dur * i / CURVE_SEGS;
        let tb = wn.skip + wn.dur * (i + 1) / CURVE_SEGS;
        let mut a = (c.src_off(ta) as f64 / 1e6 - base) / gspeed;
        let mut b = ((c.src_off(tb) as f64 / 1e6 - base) / gspeed).max(a + 1e-6);
        v.push((a, b, (ta - wn.skip) as f64 / 1e6, (tb - ta) as f64 / 1e6));
    }
    Some(v)
}

/// `setpts` expression that maps source time to output time for those pieces.
fn curve_setpts(segs: &[(f64, f64, f64, f64)]) -> String {
    let piece = |s: &(f64, f64, f64, f64)| format!("{:.6}+(T-{:.6})*{:.8}", s.2, s.0, s.3 / (s.1 - s.0));
    let mut e = piece(&segs[segs.len() - 1]);
    for s in segs[..segs.len() - 1].iter().rev() {
        e = format!("if(lt(T,{:.6}),{},{})", s.1, piece(s), e);
    }
    format!("setpts='({})/TB'", e.replace('T', "(PTS*TB)"))
}

pub fn tempo_chain(speed: f64) -> String {
    let mut s = speed;
    let mut parts = Vec::new();
    while s < 0.5 {
        parts.push("atempo=0.5".to_string());
        s /= 0.5;
    }
    while s > 2.0 {
        parts.push("atempo=2.0".to_string());
        s /= 2.0;
    }
    parts.push(format!("atempo={:.6}", s));
    parts.join(",")
}

fn color_hex(c: &str) -> String {
    let h = c.trim().trim_start_matches('#');
    if h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("0x{}", h)
    } else {
        "white".to_string()
    }
}

/// A clip cut down to the export window [t0, t1).
#[derive(Clone)]
struct Win<'a> {
    start: i64, // relative to window start
    dur: i64,
    src_in: i64,
    src_len: i64,     // source time this window consumes
    skip: i64,        // time into the clip where the window starts
    tail: i64,        // held-frame extension (video only)
    trans: Option<&'a Transition>,
}

fn window<'a>(c: &'a Clip, tail: i64, t0: i64, t1: i64, gspeed: f64) -> Option<Win<'a>> {
    let vis_end = c.end() + tail;
    let s = c.start.max(t0);
    let e = vis_end.min(t1);
    if e <= s {
        return None;
    }
    let skip = (s - c.start).max(0);
    let content_end = c.end().min(t1);
    let dur = (content_end - s).max(0);
    let tail_left = (e - content_end.max(s)).max(0);
    // `gspeed` stretches/shrinks the source time consumed per output second: a slower whole-video
    // speed consumes more source per second of output.
    let src_off = |tl: i64| -> i64 { (c.src_off(tl) as f64 / gspeed).round() as i64 };
    Some(Win {
        start: s - t0,
        dur,
        src_in: c.src_in + src_off(skip),
        src_len: src_off(skip + dur) - src_off(skip),
        skip,
        tail: tail_left,
        trans: if skip == 0 { c.transition_in.as_ref() } else { None },
    })
}

pub fn plan(p: &Project, s: &Settings, t0: i64, t1: i64) -> Result<Plan, String> {
    let (w, h) = (s.width.max(16) & !1, s.height.max(16) & !1);
    let total = (t1 - t0).max(0);
    if total <= 0 {
        return Err("the timeline is empty".into());
    }
    let k = w as f64 / p.width as f64; // project px -> export px
    let fps = s.fps;
    let mut inputs: Vec<String> = Vec::new();
    let mut n_inputs = 0usize;
    let mut g = String::new();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut audio_labels: Vec<String> = Vec::new();

    // Missing files are reported up front, all at once.
    let mut missing = Vec::new();
    for t in &p.tracks {
        for c in &t.clips {
            if let Some(m) = c.media_id.as_ref().and_then(|id| p.media.get(id)) {
                if !Path::new(&m.path).exists() && !missing.contains(&m.path) {
                    missing.push(m.path.clone());
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err(format!("these files are missing: {}", missing.join(", ")));
    }

    let mut cur = "base".to_string();
    if !s.audio_only {
        let _ = write!(g, "color=c=black:s={}x{}:r={:.4}:d={}[base];\n", w, h, fps, secs(total));
    }
    let mut stage = 0usize;

    for track in &p.tracks {
        match track.kind {
            TrackKind::Video => {
                for (ci, c) in track.clips.iter().enumerate() {
                    let m = match c.media_id.as_ref().and_then(|id| p.media.get(id)) {
                        Some(m) => m,
                        None => continue,
                    };
                    // whole-video speed multiplier applied at this clip
                    let gspeed = project_speed(p, c);
                    // held-frame tail when the next adjacent clip has a transition-in
                    let tail = match track.clips.get(ci + 1) {
                        Some(n) if (n.start - c.end()).abs() < 2000 => {
                            n.transition_in.as_ref().map(|t| t.dur.min(n.dur)).unwrap_or(0)
                        }
                        _ => 0,
                    };
                    let tail = if m.kind == MediaKind::Audio { 0 } else { tail };
                    let wn = match window(c, tail, t0, t1, gspeed) {
                        Some(x) => x,
                        None => continue,
                    };
                    let idx = n_inputs;

                    // ---- input
                    let src_len = wn.src_len;
                    match m.kind {
                        MediaKind::Image => {
                            if s.audio_only {
                                continue;
                            }
                            inputs.extend([
                                "-loop".into(), "1".into(), "-framerate".into(), format!("{:.4}", fps),
                                "-t".into(), secs(wn.dur + wn.tail), "-i".into(), m.path.clone(),
                            ]);
                        }
                        _ => {
                            inputs.extend([
                                "-ss".into(), secs(wn.src_in), "-t".into(), secs(src_len + 100_000),
                                "-i".into(), m.path.clone(),
                            ]);
                        }
                    }
                    n_inputs += 1;
                    // background removal: the matte video is a second input, cut exactly like the footage
                    let mut mask_idx: Option<usize> = None;
                    if let (Some(mp), MediaKind::Video, false) = (c.cutout.as_ref(), m.kind, s.audio_only) {
                        if !std::path::Path::new(mp).exists() {
                            return Err("A background-removal file is missing. Click \"Bring the background back\" on that clip and remove the background again.".to_string());
                        }
                        inputs.extend([
                            "-ss".into(), secs(wn.src_in), "-t".into(), secs(src_len + 100_000),
                            "-i".into(), mp.clone(),
                        ]);
                        mask_idx = Some(n_inputs);
                        n_inputs += 1;
                    }

                    // ---- video chain
                    if m.kind != MediaKind::Audio && !s.audio_only && !track.hidden {
                        let mut f = String::new();
                        let retime = if c.freeze {
                            // one source frame, held for the whole clip
                            format!("setpts=PTS-STARTPTS,trim=end_frame=1,tpad=stop_mode=clone:stop_duration={}", secs(wn.dur))
                        } else {
                            match curve_segs(c, &wn, gspeed) {
                                Some(segs) => format!("setpts=PTS-STARTPTS,{}", curve_setpts(&segs)),
                                None => format!("setpts=(PTS-STARTPTS)/{:.6}", c.speed * gspeed),
                            }
                        };
                        let shape = if m.kind == MediaKind::Video || m.kind == MediaKind::Image { c.mask.as_ref() } else { None };
                        let shape_on = shape.is_some();
                        if mask_idx.is_some() || shape.is_some() {
                            // alpha from the AI matte and/or the shape mask, both sized to the footage
                            let mut cur_v = format!("cv{}", idx);
                            if m.kind == MediaKind::Image {
                                let _ = write!(g, "[{}:v]{},fps={:.4}[cv{}];\n", idx, retime, fps, idx);
                            } else {
                                let _ = write!(g, "[{}:v]{},fps={:.4}[cv{}];\n", idx, retime, fps, idx);
                            }
                            let mut alpha_labels: Vec<String> = Vec::new();
                            if let Some(mi) = mask_idx {
                                let mut edge = String::new();
                                if c.cutout_soft > 0.01 {
                                    let _ = write!(edge, ",gblur=sigma={:.2}", c.cutout_soft * 5.0 + 0.1);
                                }
                                if c.cutout_grow.abs() > 0.01 {
                                    let _ = write!(edge, ",lutyuv=y='clip((val-128+{:.1})*3+128,0,255)'", c.cutout_grow * 50.0);
                                }
                                let _ = write!(
                                    g,
                                    "[{m}:v]{r},fps={fps:.4},format=gray{edge}[cm{i}];\n[cm{i}][{cur}]scale2ref=flags=bilinear[cs{i}][cr{i}];\n",
                                    i = idx, m = mi, r = retime, fps = fps, edge = edge, cur = cur_v
                                );
                                cur_v = format!("cr{}", idx);
                                alpha_labels.push(format!("cs{}", idx));
                            }
                            if let Some(sm) = shape {
                                // an animated mask works its position and size out per frame from the keyframes
                                let sk = wn.skip as f64 / 1e6;
                                let ke = |p: &Vec<crate::model::KfPt>| if p.is_empty() { None } else { Some(kf_expr(p, "T", sk)) };
                                let animated = !(c.kf.mask_x.is_empty() && c.kf.mask_y.is_empty() && c.kf.mask_w.is_empty() && c.kf.mask_h.is_empty());
                                // the shape is evaluated per pixel; a smaller picture keeps the animated case fast
                                let size = if animated { "320x180" } else { "640x360" };
                                let e = sm.geq_expr_with(ke(&c.kf.mask_x), ke(&c.kf.mask_y), ke(&c.kf.mask_w), ke(&c.kf.mask_h));
                                let _ = write!(
                                    g,
                                    "color=c=black:s={size}:r={fps:.4}:d={d:.3},format=gray,geq=lum='{e}'[sh{i}];\n[sh{i}][{cur}]scale2ref=flags=bilinear[ss{i}][cq{i}];\n",
                                    size = size, fps = fps, d = wn.dur as f64 / 1e6 + 0.5, e = e, i = idx, cur = cur_v
                                );
                                cur_v = format!("cq{}", idx);
                                alpha_labels.push(format!("ss{}", idx));
                            }
                            let am = if alpha_labels.len() == 2 {
                                let _ = write!(g, "[{}][{}]blend=all_mode=multiply[am{}];\n", alpha_labels[0], alpha_labels[1], idx);
                                format!("am{}", idx)
                            } else {
                                alpha_labels[0].clone()
                            };
                            let _ = write!(g, "[{}][{}]alphamerge[cx{}];\n", cur_v, am, idx);
                            let _ = write!(f, "[cx{}]", idx);
                        } else {
                            let _ = write!(f, "[{}:v]{},fps={:.4},", idx, retime, fps);
                        }
                        let (yuv_fmt, gbr_fmt) = if mask_idx.is_some() || shape_on { ("yuva420p", "gbrap") } else { ("yuv420p", "gbrp") };
                        let _ = write!(f, "scale={}:{}:force_original_aspect_ratio=decrease:flags=bilinear,", w, h);
                        // zoom-in transition scales per frame; otherwise the static user scale
                        let user_scale = c.scale;
                        let zoom = wn.trans.filter(|t| t.kind == "zoom");
                        let mut zoom_scale = String::new();
                        if let Some(t) = zoom {
                            // applied last in the chain: newer FFmpeg refuses a size change before fade/tpad
                            let d = t.dur.min(c.dur) as f64 / 1e6;
                            let _ = write!(
                                zoom_scale,
                                "scale=w='max(2,trunc(iw*{:.5}*(0.5+0.5*min(1,t/{:.4}))/2)*2)':h='max(2,trunc(ih*{:.5}*(0.5+0.5*min(1,t/{:.4}))/2)*2)':eval=frame,",
                                user_scale, d, user_scale, d
                            );
                        } else if !c.kf.scale.is_empty() {
                            // animated scale: per-frame resize, applied last (see zoom note above)
                            let ex = kf_expr(&c.kf.scale, "t", wn.skip as f64 / 1e6);
                            let _ = write!(
                                zoom_scale,
                                "scale=w='max(2,trunc(iw*({e})/2)*2)':h='max(2,trunc(ih*({e})/2)*2)':eval=frame,",
                                e = ex
                            );
                        } else if (user_scale - 1.0).abs() > 0.0005 {
                            let _ = write!(
                                f,
                                "scale=w='max(2,trunc(iw*{:.5}/2)*2)':h='max(2,trunc(ih*{:.5}/2)*2)',",
                                user_scale, user_scale
                            );
                        }
                        if c.mirror {
                            f.push_str("hflip,");
                        }
                        let a = &c.adj;
                        let (kf_bright, kf_sat) = (!c.kf.brightness.is_empty(), !c.kf.saturation.is_empty());
                        if !a.is_identity() || kf_bright || kf_sat {
                            if kf_bright || kf_sat {
                                // animated brightness / saturation: `hue` re-reads its expressions every frame.
                                // Its brightness unit is about 29.4 levels (of 255), so 1.0 of ours is 8.67 of its.
                                let sk = wn.skip as f64 / 1e6;
                                let be = if kf_bright { format!("clip(({})*8.67,-10,10)", kf_expr(&c.kf.brightness, "t", sk)) } else { format!("{:.4}", (a.brightness * 8.67).clamp(-10.0, 10.0)) };
                                let se = if kf_sat { format!("clip({},-10,10)", kf_expr(&c.kf.saturation, "t", sk)) } else { format!("{:.4}", a.saturation) };
                                let _ = write!(f, "format={},", yuv_fmt);
                                if (a.contrast - 1.0).abs() > 0.001 {
                                    let _ = write!(f, "lutyuv=y='clip((val-128)*{:.4}+128,0,255)',", a.contrast);
                                }
                                let _ = write!(f, "hue=b='{}':s='{}',", be, se);
                            } else if (a.brightness).abs() > 0.001 || (a.contrast - 1.0).abs() > 0.001 || (a.saturation - 1.0).abs() > 0.001 {
                                // the LGPL FFmpeg build has no `eq`; lutyuv + hue give the same result
                                let _ = write!(
                                    f,
                                    "format={},lutyuv=y='clip((val-128)*{:.4}+128+{:.4},0,255)',hue=s={:.4},",
                                    yuv_fmt, a.contrast, a.brightness * 255.0, a.saturation
                                );
                            }
                            if a.hue.abs() > 0.01 {
                                let _ = write!(f, "hue=h={:.3},", a.hue);
                            }
                            if a.warmth.abs() > 0.001 {
                                let wv = a.warmth * 0.18;
                                let _ = write!(f, "format={},colorbalance=rs={:.4}:gs={:.4}:bs={:.4}:rm={:.4}:bm={:.4},", gbr_fmt, wv, wv * 0.25, -wv, wv * 0.6, -wv * 0.6);
                            }
                            if a.blur >= 0.5 {
                                let r = (a.blur * k).clamp(1.0, 40.0);
                                let _ = write!(f, "gblur=sigma={:.1}:steps=2,", (r / 1.5).max(0.5));
                            }
                        }
                        f.push_str("format=rgba,");
                        if !c.kf.opacity.is_empty() {
                            let ex = kf_expr(&c.kf.opacity, "T", wn.skip as f64 / 1e6);
                            let _ = write!(f, "geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='alpha(X,Y)*clip({},0,1)',", ex);
                        } else if c.opacity < 0.999 {
                            let _ = write!(f, "colorchannelmixer=aa={:.4},", c.opacity);
                        }
                        if !c.kf.rot.is_empty() {
                            // fixed square canvas big enough for any angle and scale, so the size never changes mid-stream
                            let max_s = c.kf.scale.iter().map(|p| p.1).fold(c.scale, f64::max).clamp(1.0, 4.0);
                            let side = ((((w * w + h * h) as f64).sqrt() * max_s / 2.0).ceil() * 2.0) as i64;
                            let ex = kf_expr(&c.kf.rot, "t", wn.skip as f64 / 1e6);
                            let _ = write!(f, "rotate=a='({})*PI/180':ow={}:oh={}:c=black@0,", ex, side, side);
                        } else if c.rot.abs() > 0.01 {
                            let rad = c.rot.to_radians();
                            let _ = write!(f, "rotate=a={:.6}:ow='rotw({:.6})':oh='roth({:.6})':c=black@0,", rad, rad, rad);
                        }
                        if let Some(t) = wn.trans {
                            let d = t.dur.min(c.dur) as f64 / 1e6;
                            if t.kind == "dissolve" || t.kind == "zoom" {
                                let _ = write!(f, "fade=t=in:st=0:d={:.4}:alpha=1,", d);
                            }
                        }
                        if wn.tail > 0 {
                            let _ = write!(f, "tpad=stop_mode=clone:stop_duration={},", secs(wn.tail));
                        }
                        f.push_str(&zoom_scale);
                        let _ = write!(f, "setpts=PTS+{}/TB[v{}];\n", secs(wn.start), idx);
                        g.push_str(&f);

                        // overlay position
                        let cx = c.x * k;
                        let cy = c.y * k;
                        let (mut xe, mut ye) = (format!("(W-w)/2+({:.3})", cx), format!("(H-h)/2+({:.3})", cy));
                        let tl = format!("(t-{:.6})", wn.start as f64 / 1e6);
                        if !c.kf.x.is_empty() {
                            xe = format!("(W-w)/2+({})*{:.5}", kf_expr(&c.kf.x, &tl, wn.skip as f64 / 1e6), k);
                        }
                        if !c.kf.y.is_empty() {
                            ye = format!("(H-h)/2+({})*{:.5}", kf_expr(&c.kf.y, &tl, wn.skip as f64 / 1e6), k);
                        }
                        if let Some(t) = wn.trans {
                            let d = t.dur.min(c.dur) as f64 / 1e6;
                            let prog = format!("(1-min(1,max(0,(t-{:.6})/{:.4})))", wn.start as f64 / 1e6, d);
                            match t.kind.as_str() {
                                "slide-left" => xe = format!("{}+W*{}", xe, prog),
                                "slide-right" => xe = format!("{}-W*{}", xe, prog),
                                "slide-up" => ye = format!("{}+H*{}", ye, prog),
                                _ => {}
                            }
                        }
                        stage += 1;
                        let _ = write!(
                            g,
                            "[{}][v{}]overlay=x='{}':y='{}':eof_action=pass:repeatlast=0[s{}];\n",
                            cur, idx, xe, ye, stage
                        );
                        cur = format!("s{}", stage);
                    }

                    // ---- audio chain
                    if m.has_audio && !track.muted && m.kind != MediaKind::Image && wn.dur > 0 && !c.freeze {
                        audio_chain(&mut g, idx, c, &wn, &mut audio_labels, gspeed);
                    }
                }
            }
            TrackKind::Audio => {
                for c in &track.clips {
                    let m = match c.media_id.as_ref().and_then(|id| p.media.get(id)) {
                        Some(m) if m.has_audio => m,
                        _ => continue,
                    };
                    let gspeed = project_speed(p, c);
                    let wn = match window(c, 0, t0, t1, gspeed) {
                        Some(x) => x,
                        None => continue,
                    };
                    if track.muted {
                        continue;
                    }
                    let idx = n_inputs;
                    let src_len = wn.src_len;
                    inputs.extend(["-ss".into(), secs(wn.src_in), "-t".into(), secs(src_len + 100_000), "-i".into(), m.path.clone()]);
                    n_inputs += 1;
                    audio_chain(&mut g, idx, c, &wn, &mut audio_labels, gspeed);
                }
            }
            TrackKind::Text => {
                if s.audio_only || track.hidden {
                    continue;
                }
                for c in &track.clips {
                    let t = match &c.text {
                        Some(t) if !t.content.trim().is_empty() => t,
                        _ => continue,
                    };
                    let wn = match window(c, 0, t0, t1, 1.0) {
                        Some(x) => x,
                        None => continue,
                    };
                    stage += 1;
                    let tf = s.work_dir.join(format!("text_{}_{}.txt", unique(), stage));
                    std::fs::write(&tf, t.content.replace("\r\n", "\n")).map_err(|e| format!("could not write a temp file: {}", e))?;
                    files.push(tf.clone());
                    let font = if t.bold { &s.font_bold } else { &s.font_regular };
                    let size = (t.size * h as f64).max(8.0);
                    let mut d = format!(
                        "drawtext=fontfile='{}':textfile='{}':fontsize={:.1}:fontcolor={}:x='(w-text_w)/2+({:.3})':y='(h-text_h)/2+({:.3})':text_align=center",
                        esc_path(font), esc_path(&tf.to_string_lossy()), size, color_hex(&t.color), c.x * k, c.y * k
                    );
                    if t.outline {
                        let _ = write!(d, ":borderw={:.1}:bordercolor=black", (size / 16.0).max(1.0));
                    }
                    if t.shadow {
                        let _ = write!(d, ":shadowx={:.1}:shadowy={:.1}:shadowcolor=black@0.7", (size / 18.0).max(1.0), (size / 18.0).max(1.0));
                    }
                    if t.boxed {
                        let _ = write!(d, ":box=1:boxcolor=black@0.55:boxborderw={:.1}", (size / 4.0).max(2.0));
                    }
                    let _ = write!(d, ":enable='between(t,{},{})'", secs(wn.start), secs(wn.start + wn.dur));
                    let _ = write!(g, "[{}]{}[s{}];\n", cur, d, stage);
                    cur = format!("s{}", stage);
                }
            }
        }
    }

    // ---- final video label
    let mut out_args: Vec<String> = Vec::new();
    if !s.audio_only {
        let _ = write!(g, "[{}]format=yuv420p[vout];\n", cur);
    }
    // ---- mix audio (always present so players get a track)
    let _ = write!(g, "anullsrc=r=48000:cl=stereo,atrim=0:{}[asil];\n", secs(total));
    let mut labels = vec!["[asil]".to_string()];
    labels.extend(audio_labels.iter().cloned());
    let _ = write!(
        g,
        "{}amix=inputs={}:duration=longest:normalize=0:dropout_transition=0,alimiter=limit=0.95,atrim=0:{}[aout]",
        labels.join(""),
        labels.len(),
        secs(total)
    );

    if !s.audio_only {
        out_args.extend(["-map".into(), "[vout]".into()]);
    }
    out_args.extend(["-map".into(), "[aout]".into()]);

    let ext = Path::new(&s.path).extension().and_then(|e| e.to_str()).unwrap_or("mp4").to_ascii_lowercase();
    if s.audio_only {
        match ext.as_str() {
            "wav" => out_args.extend(["-c:a".into(), "pcm_s16le".into()]),
            "mp3" => out_args.extend(["-c:a".into(), "libmp3lame".into(), "-b:a".into(), "192k".into()]),
            _ => out_args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]),
        }
    } else {
        out_args.extend(encoder_args(&s.encoder, &s.quality, w, h, fps));
        out_args.extend(["-r".into(), format!("{:.4}", fps), "-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
        if ext == "mp4" || ext == "mov" || ext == "m4v" {
            out_args.extend(["-movflags".into(), "+faststart".into()]);
        }
    }
    out_args.extend(["-ar".into(), "48000".into(), "-t".into(), secs(total)]);

    Ok(Plan { input_args: inputs, script: g, out_args, total_us: total, files })
}

fn audio_chain(g: &mut String, idx: usize, c: &Clip, wn: &Win, labels: &mut Vec<String>, gspeed: f64) {
    let dur_s = wn.dur as f64 / 1e6;
    let mut f = String::new();
    if let Some(segs) = curve_segs(c, wn, gspeed) {
        let n = segs.len();
        let _ = write!(f, "[{}:a]asetpts=PTS-STARTPTS,aresample=48000,asplit={}", idx, n);
        for i in 0..n {
            let _ = write!(f, "[as{}_{}]", idx, i);
        }
        f.push_str(";\n");
        for (i, sg) in segs.iter().enumerate() {
            let _ = write!(
                f,
                "[as{}_{}]atrim=start={:.6}:end={:.6},asetpts=PTS-STARTPTS,{}[at{}_{}];\n",
                idx, i, sg.0, sg.1, tempo_chain((sg.1 - sg.0) / sg.3.max(1e-6)), idx, i
            );
        }
        for i in 0..n {
            let _ = write!(f, "[at{}_{}]", idx, i);
        }
        let _ = write!(f, "concat=n={}:v=0:a=1,aformat=sample_fmts=fltp:channel_layouts=stereo,", n);
    } else {
        let _ = write!(f, "[{}:a]asetpts=PTS-STARTPTS,{},aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,", idx, tempo_chain(c.speed * gspeed));
    }
    if !c.kf.volume.is_empty() {
        // animated volume: re-evaluated every frame, on the clip's own timeline
        let ex = kf_expr(&c.kf.volume, "t", wn.skip as f64 / 1e6);
        let _ = write!(f, "volume=volume='max(0,{})':eval=frame:precision=float,", ex);
    } else if (c.volume - 1.0).abs() > 0.001 {
        let _ = write!(f, "volume={:.4},", c.volume);
    }
    let fi = (c.fade_in as f64 / 1e6).min(dur_s);
    let fo = (c.fade_out as f64 / 1e6).min(dur_s);
    if fi > 0.01 {
        let _ = write!(f, "afade=t=in:st=0:d={:.4},", fi);
    }
    if fo > 0.01 {
        let _ = write!(f, "afade=t=out:st={:.4}:d={:.4},", (dur_s - fo).max(0.0), fo);
    }
    let delay_ms = (wn.start / 1000).max(0);
    let _ = write!(f, "atrim=0:{:.6},adelay={}|{}[a{}];\n", dur_s, delay_ms, delay_ms, idx);
    g.push_str(&f);
    labels.push(format!("[a{}]", idx));
}

pub fn encoder_args(encoder: &str, quality: &str, w: u32, h: u32, fps: f64) -> Vec<String> {
    let bpp = match quality {
        "low" => 0.06,
        "high" => 0.16,
        _ => 0.10,
    };
    let bitrate = ((w as f64 * h as f64 * fps.max(1.0) * bpp) as u64).clamp(500_000, 120_000_000);
    let kb = format!("{}k", bitrate / 1000);
    let crf = match quality {
        "low" => "28",
        "high" => "18",
        _ => "23",
    };
    let mut a: Vec<String> = vec!["-c:v".into(), encoder.to_string()];
    match encoder {
        "libx264" => a.extend(["-preset".into(), "veryfast".into(), "-crf".into(), crf.into()]),
        "h264_nvenc" => a.extend(["-preset".into(), "p4".into(), "-b:v".into(), kb]),
        "h264_qsv" | "h264_amf" | "h264_mf" | "libopenh264" => a.extend(["-b:v".into(), kb]),
        "mpeg4" => a.extend(["-q:v".into(), (if quality == "high" { "2" } else if quality == "low" { "6" } else { "4" }).into()]),
        _ => a.extend(["-b:v".into(), kb]),
    }
    a.extend(["-pix_fmt".into(), "yuv420p".into()]);
    a
}

pub struct Progress {
    pub pct: Mutex<f64>,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn new() -> Arc<Progress> {
        Arc::new(Progress { pct: Mutex::new(0.0), cancel: AtomicBool::new(false) })
    }
}

pub fn pick_encoder(ff: &Ff, wanted: &str) -> Result<String, String> {
    let usable = ff.usable_h264_encoders();
    if wanted != "auto" && !wanted.is_empty() && usable.iter().any(|e| e == wanted) {
        return Ok(wanted.to_string());
    }
    // best first, but skip mpeg4 unless nothing else works
    usable
        .iter()
        .find(|e| *e != "mpeg4" && *e != "libvpx")
        .or_else(|| usable.iter().find(|e| *e == "mpeg4"))
        .cloned()
        .ok_or_else(|| "no video encoder is available in the bundled FFmpeg".to_string())
}

static SLASH_SYNTAX: Mutex<Option<bool>> = Mutex::new(None);

/// FFmpeg 7+ replaced `-filter_complex_script <file>` with `-/filter_complex <file>`, and newer builds
/// drop the old option entirely. Older builds only know the old one. Ask the bundled FFmpeg once.
fn uses_slash_syntax(ff: &Ff, work_dir: &Path) -> bool {
    if let Some(v) = *SLASH_SYNTAX.lock().unwrap() {
        return v;
    }
    let probe = work_dir.join(format!("probe_{}.txt", unique()));
    let ok = std::fs::write(&probe, "color=c=black:s=16x16:d=0.1[o]").is_ok()
        && ff
            .ffmpeg()
            .arg("-/filter_complex")
            .arg(&probe)
            .args(["-map", "[o]", "-f", "null", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    let _ = std::fs::remove_file(&probe);
    *SLASH_SYNTAX.lock().unwrap() = Some(ok);
    ok
}

/// Runs the plan. Blocks until finished, cancelled or failed.
pub fn run(ff: &Ff, plan: &Plan, out_path: &str, work_dir: &Path, prog: &Progress) -> Result<(), String> {
    std::fs::create_dir_all(work_dir).ok();
    let script_path = work_dir.join(format!("graph_{}.txt", unique()));
    std::fs::write(&script_path, &plan.script).map_err(|e| format!("could not write a temp file: {}", e))?;
    let tmp_out = format!("{}.part", out_path);
    let ext = Path::new(out_path).extension().and_then(|e| e.to_str()).unwrap_or("mp4").to_string();

    let mut cmd = ff.ffmpeg();
    cmd.args(["-y", "-progress", "pipe:1", "-nostats"]);
    cmd.args(&plan.input_args);
    cmd.arg(if uses_slash_syntax(ff, work_dir) { "-/filter_complex" } else { "-filter_complex_script" }).arg(&script_path);
    cmd.args(&plan.out_args);
    // keep the partial file's extension so ffmpeg picks the right muxer
    let fmt = match ext.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => "mp4",
        "mov" => "mov",
        "m4a" => "ipod",
        "mp3" => "mp3",
        "wav" => "wav",
        _ => "mp4",
    };
    cmd.args(["-f", fmt]).arg(&tmp_out);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("could not start FFmpeg: {}", e))?;

    let err_buf = Arc::new(Mutex::new(String::new()));
    let mut stderr = child.stderr.take().unwrap();
    let eb = err_buf.clone();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let mut chunk = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut chunk) {
            if n == 0 {
                break;
            }
            s.push_str(&String::from_utf8_lossy(&chunk[..n]));
            if s.len() > 12_000 {
                let cut = s.len() - 8_000;
                s = s[cut..].to_string();
            }
        }
        *eb.lock().unwrap() = s;
    });

    let stdout = child.stdout.take().unwrap();
    // cancellation is checked each time FFmpeg reports progress (about twice a second)
    let total = plan.total_us.max(1) as f64;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut killed = false;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if let Some(v) = line.trim().strip_prefix("out_time_us=").or_else(|| line.trim().strip_prefix("out_time_ms=")) {
            if let Ok(us) = v.parse::<i64>() {
                *prog.pct.lock().unwrap() = (us as f64 / total * 100.0).clamp(0.0, 99.0);
            }
        }
        if prog.cancel.load(Ordering::Relaxed) && !killed {
            let _ = child.kill();
            killed = true;
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let _ = err_thread.join();
    if std::env::var("LITE_DEBUG_EXPORT").is_ok() && !status.success() {
        eprintln!("--- script ---\n{}\n--- log ---\n{}", std::fs::read_to_string(&script_path).unwrap_or_default(), err_buf.lock().unwrap());
    }
    let _ = std::fs::remove_file(&script_path);
    for f in &plan.files {
        let _ = std::fs::remove_file(f);
    }
    if killed || prog.cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&tmp_out);
        return Err("cancelled".into());
    }
    if !status.success() {
        let _ = std::fs::remove_file(&tmp_out);
        let log = err_buf.lock().unwrap().clone();
        let tail: Vec<&str> = log.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(format!("export failed: {}", tail.join(" | ")));
    }
    std::fs::rename(&tmp_out, out_path).map_err(|e| format!("could not save the file: {}", e))?;
    *prog.pct.lock().unwrap() = 100.0;
    Ok(())
}
