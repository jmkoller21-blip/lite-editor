use engine::export::{self, Progress, Settings};
use engine::ff::Ff;
use engine::json::Json;
use engine::model::Project;
use std::path::{Path, PathBuf};
use std::process::Command;

/// An H.264 encoder that really works on this machine (libx264 on Linux; h264_mf or openh264 on Windows).
fn vcodec() -> String {
    Ff::locate().usable_h264_encoders().into_iter().find(|e| e != "mpeg4").unwrap_or_else(|| "mpeg4".to_string())
}

/// The repo's bundled fonts, found relative to this crate so it works on any OS.
fn font_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("ui").join("fonts")
}

fn work() -> PathBuf {
    let d = std::env::temp_dir().join(format!("lite-engine-test-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn gen(dir: &Path, name: &str, src: &str, secs: u32, audio: bool) -> String {
    let path = dir.join(name);
    let mut c = Ff::locate().command("ffmpeg");
    c.args(["-y", "-v", "error", "-f", "lavfi", "-i", &format!("{}:s=640x360:r=30:d={}", src, secs)]);
    if audio {
        c.args(["-f", "lavfi", "-i", &format!("sine=frequency=440:d={}", secs), "-c:a", "aac", "-shortest"]);
    }
    c.args(["-c:v", &vcodec(), "-pix_fmt", "yuv420p"]).arg(&path);
    assert!(c.status().unwrap().success());
    path.to_string_lossy().replace('\\', "/")
}

fn fonts() -> (String, String) {
    let d = font_dir();
    (d.join("Inter-Regular.otf").to_string_lossy().to_string(), d.join("Inter-Bold.otf").to_string_lossy().to_string())
}

fn settings(out: &str, dir: &Path) -> Settings {
    let (r, b) = fonts();
    Settings { path: out.into(), width: 640, height: 360, fps: 30.0, quality: "medium".into(), encoder: vcodec(), audio_only: false, font_regular: r, font_bold: b, work_dir: dir.to_path_buf() }
}

fn pixel(video: &str, t: f64, x: u32, y: u32) -> (u8, u8, u8) {
    let out = Ff::locate().command("ffmpeg")
        .args(["-v", "error", "-ss", &format!("{}", t), "-i", video, "-frames:v", "1", "-vf", &format!("format=rgb24,crop=1:1:{}:{}", x, y), "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output().unwrap();
    assert_eq!(out.stdout.len(), 3, "could not read pixel at {}s", t);
    (out.stdout[0], out.stdout[1], out.stdout[2])
}

fn project(dir: &Path) -> Project {
    let red = gen(dir, "red.mp4", "color=c=red", 4, true);
    let blue = gen(dir, "blue.mp4", "color=c=blue", 4, true);
    let j = format!(r##"{{
      "name":"t","width":640,"height":360,"fps":30,
      "media":[
        {{"id":"m1","path":"{red}","kind":"video","dur":4000000,"w":640,"h":360,"has_audio":true}},
        {{"id":"m2","path":"{blue}","kind":"video","dur":4000000,"w":640,"h":360,"has_audio":true}}],
      "tracks":[
        {{"id":"v1","kind":"video","clips":[
          {{"id":"c1","media":"m1","start":0,"dur":2000000,"in":0}},
          {{"id":"c2","media":"m2","start":2000000,"dur":2000000,"in":500000}}]}},
        {{"id":"t1","kind":"text","clips":[
          {{"id":"x1","start":500000,"dur":1000000,"text":{{"content":"Hello","size":0.2,"color":"#ffffff"}}}}]}}
      ]}}"##, red = red, blue = blue);
    Project::from_json(&Json::parse(&j).unwrap()).unwrap()
}

#[test]
fn exports_two_clips_with_text() {
    let ff = Ff::locate();
    assert!(ff.available(), "ffmpeg is required for this test");
    let dir = work();
    let p = project(&dir);
    let out = dir.join("out.mp4").to_string_lossy().to_string();
    let s = settings(&out, &dir);
    let plan = export::plan(&p, &s, 0, p.duration()).unwrap();
    let prog = Progress::new();
    export::run(&ff, &plan, &out, &dir, &prog).unwrap();
    let info = ff.probe(&out).unwrap();
    assert!(info.has_audio, "output has audio");
    assert!((info.dur as f64 / 1e6 - 4.0).abs() < 0.2, "duration {}", info.dur);
    let a = pixel(&out, 1.0, 5, 5);
    assert!(a.0 > 200 && a.1 < 60 && a.2 < 60, "first clip should be red, got {:?}", a);
    let b = pixel(&out, 3.0, 5, 5);
    assert!(b.2 > 200 && b.0 < 60, "second clip should be blue, got {:?}", b);
    // text is drawn in the middle between 0.5s and 1.5s: some near-white pixels in the centre area
    let t = pixel(&out, 1.0, 320, 180);
    let t2 = pixel(&out, 1.8, 320, 180);
    assert!(t != t2 || t.0 > 100, "text region should differ while text is shown: {:?} vs {:?}", t, t2);
}

fn run_export(p: &Project, dir: &Path, name: &str, audio_only: bool) -> Result<String, String> {
    let ff = Ff::locate();
    let ext = if audio_only { "m4a" } else { "mp4" };
    let out = dir.join(format!("{}.{}", name, ext)).to_string_lossy().to_string();
    let mut s = settings(&out, dir);
    s.audio_only = audio_only;
    let plan = export::plan(p, &s, 0, p.duration())?;
    let prog = Progress::new();
    export::run(&ff, &plan, &out, dir, &prog)?;
    Ok(out)
}

fn png(dir: &Path, name: &str) -> String {
    let path = dir.join(name);
    let st = Ff::locate().command("ffmpeg").args(["-y", "-v", "error", "-f", "lavfi", "-i", "color=c=green:s=320x180:d=1", "-frames:v", "1"]).arg(&path).status().unwrap();
    assert!(st.success());
    path.to_string_lossy().replace('\\', "/")
}

#[test]
fn every_effect_and_transition_builds_and_runs() {
    let dir = work();
    let red = gen(&dir, "r2.mp4", "color=c=red", 4, true);
    let blue = gen(&dir, "b2.mp4", "color=c=blue", 4, true);
    let img = png(&dir, "g.png");
    let tone = dir.join("tone.wav").to_string_lossy().replace('\\', "/");
    assert!(Ff::locate().command("ffmpeg").args(["-y", "-v", "error", "-f", "lavfi", "-i", "sine=frequency=880:d=3", &tone]).status().unwrap().success());

    for tr in ["dissolve", "slide-left", "slide-right", "slide-up", "zoom"] {
        let j = format!(r##"{{
          "name":"t","width":640,"height":360,"fps":30,
          "media":[
            {{"id":"m1","path":"{red}","kind":"video","dur":4000000,"w":640,"h":360,"has_audio":true}},
            {{"id":"m2","path":"{blue}","kind":"video","dur":4000000,"w":640,"h":360,"has_audio":true}}],
          "tracks":[{{"id":"v1","kind":"video","clips":[
            {{"id":"c1","media":"m1","start":0,"dur":2000000}},
            {{"id":"c2","media":"m2","start":2000000,"dur":2000000,"transition_in":{{"kind":"{tr}","dur":800000}}}}]}}]}}"##,
            red = red, blue = blue, tr = tr);
        let p = Project::from_json(&Json::parse(&j).unwrap()).unwrap();
        let out = run_export(&p, &dir, &format!("tr_{}", tr), false).unwrap_or_else(|e| panic!("transition {} failed: {}", tr, e));
        // before the transition: red. well after it: blue.
        let a = pixel(&out, 1.5, 320, 180);
        let b = pixel(&out, 3.5, 320, 180);
        assert!(a.0 > 200 && a.2 < 60, "{}: red before ({:?})", tr, a);
        assert!(b.2 > 200 && b.0 < 60, "{}: blue after ({:?})", tr, b);
        // mid-transition for dissolve: neither pure red nor pure blue
        if tr == "dissolve" {
            let m = pixel(&out, 2.4, 320, 180);
            assert!(m.0 > 40 && m.2 > 40, "dissolve mid should blend red+blue, got {:?}", m);
        }
        if tr == "slide-left" {
            // at 2.1s B is mostly off to the right: centre still shows the held red frame of A
            let m = pixel(&out, 2.1, 100, 180);
            assert!(m.0 > 200 && m.2 < 60, "slide-left: left side still red early in the slide, got {:?}", m);
        }
    }

    // transform, opacity, rotation, mirror, speed, adjust, blur, warmth, image, audio track, fades
    let j = format!(r##"{{
      "name":"t","width":640,"height":360,"fps":30,
      "media":[
        {{"id":"m1","path":"{red}","kind":"video","dur":4000000,"w":640,"h":360,"has_audio":true}},
        {{"id":"m2","path":"{blue}","kind":"video","dur":4000000,"w":640,"h":360,"has_audio":true}},
        {{"id":"im","path":"{img}","kind":"image","dur":5000000,"w":320,"h":180,"has_audio":false}},
        {{"id":"au","path":"{tone}","kind":"audio","dur":3000000,"has_audio":true}}],
      "tracks":[
        {{"id":"v1","kind":"video","clips":[
          {{"id":"c1","media":"m1","start":0,"dur":2000000,"speed":2.0,
            "adj":{{"brightness":0.1,"contrast":1.2,"saturation":1.3,"hue":10,"warmth":0.5,"blur":4}}}},
          {{"id":"c2","media":"im","start":2000000,"dur":2000000}}]}},
        {{"id":"v2","kind":"video","clips":[
          {{"id":"c3","media":"m2","start":500000,"dur":3000000,"scale":0.5,"x":100,"y":-50,"rot":15,"opacity":0.8,"mirror":true,"volume":0.5,"fade_in":500000,"fade_out":500000}}]}},
        {{"id":"a1","kind":"audio","clips":[{{"id":"c4","media":"au","start":0,"dur":3000000,"volume":1.5,"speed":0.5}}]}},
        {{"id":"t1","kind":"text","clips":[
          {{"id":"x1","start":0,"dur":2000000,"y":100,"text":{{"content":"Line one\nLine two","size":0.1,"color":"#ffcc00","bold":true,"outline":true,"shadow":true,"boxed":true}}}}]}}
      ]}}"##, red = red, blue = blue, img = img, tone = tone);
    let p = Project::from_json(&Json::parse(&j).unwrap()).unwrap();
    let out = run_export(&p, &dir, "combo", false).unwrap_or_else(|e| panic!("combo failed: {}", e));
    let ff = Ff::locate();
    let info = ff.probe(&out).unwrap();
    assert!(info.has_audio && info.w == 640);
    // image clip in the second half is green at a corner not covered by the blue overlay clip (overlay is half-size, offset right/up)
    let g = pixel(&out, 3.2, 20, 340);
    assert!(g.1 > 90 && g.0 < 60 && g.2 < 60, "image clip should be green, got {:?}", g);

    // audio-only export
    let a = run_export(&p, &dir, "audio", true).unwrap_or_else(|e| panic!("audio export failed: {}", e));
    let ai = ff.probe(&a).unwrap();
    assert!(ai.has_audio && ai.w == 0, "audio-only file has no video");

    // cancel
    let ff2 = Ff::locate();
    let out2 = dir.join("cancel.mp4").to_string_lossy().to_string();
    let s = settings(&out2, &dir);
    let plan = export::plan(&p, &s, 0, p.duration()).unwrap();
    let prog = Progress::new();
    prog.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let r = export::run(&ff2, &plan, &out2, &dir, &prog);
    assert_eq!(r, Err("cancelled".to_string()));
    assert!(!Path::new(&out2).exists() && !Path::new(&format!("{}.part", out2)).exists(), "no partial file left");
}

#[test]
fn reports_missing_media() {
    let dir = work();
    let j = r#"{"width":640,"height":360,"fps":30,"media":[{"id":"m","path":"/nope/missing.mp4","kind":"video","dur":1000000,"has_audio":false}],
      "tracks":[{"id":"v","kind":"video","clips":[{"id":"c","media":"m","start":0,"dur":1000000}]}]}"#;
    let p = Project::from_json(&Json::parse(j).unwrap()).unwrap();
    let e = run_export(&p, &dir, "missing", false).unwrap_err();
    assert!(e.contains("missing.mp4"), "{}", e);
}

#[test]
fn empty_timeline_is_an_error() {
    let dir = work();
    let p = Project::from_json(&Json::parse(r#"{"width":640,"height":360,"tracks":[]}"#).unwrap()).unwrap();
    assert!(run_export(&p, &dir, "empty", false).is_err());
}

#[test]
fn speed_curve_retimes_the_clip() {
    let ff = Ff::locate();
    assert!(ff.available(), "ffmpeg is required for this test");
    let dir = work();
    // source: 2 s red then 2 s blue, with a tone
    let src = dir.join("rb.mp4").to_string_lossy().replace('\\', "/");
    let st = ff.command("ffmpeg")
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", "color=c=red:s=640x360:r=30:d=2", "-f", "lavfi", "-i", "color=c=blue:s=640x360:r=30:d=2",
               "-f", "lavfi", "-i", "sine=frequency=440:d=4", "-filter_complex", "[0:v][1:v]concat=n=2:v=1:a=0[v]", "-map", "[v]", "-map", "2:a",
               "-c:v", &vcodec(), "-pix_fmt", "yuv420p", "-c:a", "aac", &src])
        .status().unwrap();
    assert!(st.success());
    // speed goes 0.5x -> 2x over a 2 s clip, so it uses 2.5 s of footage and the colour flips at about 1.74 s
    let j = format!(r##"{{
      "name":"c","width":640,"height":360,"fps":30,
      "media":[{{"id":"m1","path":"{src}","kind":"video","dur":4000000,"w":640,"h":360,"has_audio":true}}],
      "tracks":[{{"id":"v1","kind":"video","clips":[
        {{"id":"c1","media":"m1","start":0,"dur":2000000,"in":0,"speed":1.25,"curve":[[0,0.5],[1,2]]}}]}}]}}"##, src = src);
    let p = Project::from_json(&Json::parse(&j).unwrap()).unwrap();
    let out = run_export(&p, &dir, "curve", false).unwrap_or_else(|e| panic!("curve export failed: {}", e));
    let info = ff.probe(&out).unwrap();
    assert!(info.has_audio);
    assert!((info.dur as f64 / 1e6 - 2.0).abs() < 0.2, "duration {}", info.dur);
    let a = pixel(&out, 1.68, 5, 5);
    assert!(a.0 > 200 && a.2 < 60, "still red at 1.68 s, got {:?}", a);
    let b = pixel(&out, 1.82, 5, 5);
    assert!(b.2 > 200 && b.0 < 60, "blue by 1.82 s, got {:?}", b);
    let early = pixel(&out, 0.3, 5, 5);
    assert!(early.0 > 200, "red at 0.3 s, got {:?}", early);
}

#[test]
fn keyframes_move_scale_rotate_and_fade() {
    let ff = Ff::locate();
    assert!(ff.available());
    let dir = work();
    let red = gen(&dir, "kfred.mp4", "color=c=red", 2, false);
    let j = format!(r##"{{
      "name":"k","width":640,"height":360,"fps":30,
      "media":[{{"id":"m1","path":"{red}","kind":"video","dur":2000000,"w":640,"h":360,"has_audio":false}}],
      "tracks":[{{"id":"v1","kind":"video","clips":[
        {{"id":"c1","media":"m1","start":0,"dur":2000000,"in":0,"speed":1,
          "kf":{{"x":[[0,-200],[1,200]],"scale":[[0,0.3],[1,0.3]],"rot":[[0,0],[1,45]],"opacity":[[0,1],[1,1]]}}}}]}}]}}"##, red = red);
    let p = Project::from_json(&Json::parse(&j).unwrap()).unwrap();
    let out = run_export(&p, &dir, "kf", false).unwrap_or_else(|e| panic!("keyframe export failed: {}", e));
    let early = pixel(&out, 0.1, 320, 180);
    assert!(early.0 < 60, "box starts left, centre should be empty, got {:?}", early);
    let mid = pixel(&out, 1.0, 320, 180);
    assert!(mid.0 > 200 && mid.1 < 60, "box passes the centre at 1 s, got {:?}", mid);
    let late = pixel(&out, 1.9, 320, 180);
    assert!(late.0 < 60, "box ends right, centre should be empty, got {:?}", late);
}

#[test]
fn keyframe_easing_changes_the_motion() {
    let ff = Ff::locate();
    assert!(ff.available());
    let dir = work();
    let red = gen(&dir, "kfease.mp4", "color=c=red", 2, false);
    let mk = |ease: &str| {
        let kf = if ease.is_empty() {
            r#"{"x":[[0,-200],[1,200]],"scale":[[0,0.3],[1,0.3]]}"#.to_string()
        } else {
            format!(r#"{{"x":[[0,-200,"{}"],[1,200]],"scale":[[0,0.3],[1,0.3]]}}"#, ease)
        };
        format!(r##"{{
          "name":"k","width":640,"height":360,"fps":30,
          "media":[{{"id":"m1","path":"{red}","kind":"video","dur":2000000,"w":640,"h":360,"has_audio":false}}],
          "tracks":[{{"id":"v1","kind":"video","clips":[
            {{"id":"c1","media":"m1","start":0,"dur":2000000,"in":0,"speed":1,"kf":{kf}}}]}}]}}"##, red = red, kf = kf)
    };
    // box is 192 px wide; at the middle of the clip a linear move has it centred (x = 0)
    // hold: stays at the start (x = -200) until the next keyframe
    let p = Project::from_json(&Json::parse(&mk("hold")).unwrap()).unwrap();
    let out = run_export(&p, &dir, "ease_hold", false).unwrap_or_else(|e| panic!("hold export failed: {}", e));
    let centre = pixel(&out, 1.0, 320, 180);
    let left = pixel(&out, 1.0, 120, 180);
    assert!(centre.0 < 60, "hold: the centre stays empty at 1 s, got {:?}", centre);
    assert!(left.0 > 200 && left.1 < 60, "hold: the box is still at the left at 1 s, got {:?}", left);
    // ease out: fast start, so at the middle it is already past the centre (x = 100)
    let p = Project::from_json(&Json::parse(&mk("out")).unwrap()).unwrap();
    let out = run_export(&p, &dir, "ease_out", false).unwrap_or_else(|e| panic!("ease-out export failed: {}", e));
    let right = pixel(&out, 1.0, 480, 180);
    let left = pixel(&out, 1.0, 120, 180);
    assert!(right.0 > 200 && right.1 < 60, "ease out: the box is right of centre at 1 s, got {:?}", right);
    assert!(left.0 < 60, "ease out: the left side is empty at 1 s, got {:?}", left);
    // no easing: still centred at the middle (unchanged behaviour)
    let p = Project::from_json(&Json::parse(&mk("")).unwrap()).unwrap();
    let out = run_export(&p, &dir, "ease_lin", false).unwrap_or_else(|e| panic!("linear export failed: {}", e));
    let centre = pixel(&out, 1.0, 320, 180);
    assert!(centre.0 > 200 && centre.1 < 60, "linear: centred at 1 s, got {:?}", centre);
}

#[test]
fn freeze_frame_holds_one_picture_without_sound() {
    let ff = Ff::locate();
    assert!(ff.available());
    let dir = work();
    // red for 2 s then blue for 2 s, with sound
    let src = dir.join("fz.mp4").to_string_lossy().replace('\\', "/");
    let st = ff.command("ffmpeg")
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", "color=c=red:s=640x360:r=30:d=2", "-f", "lavfi", "-i", "color=c=blue:s=640x360:r=30:d=2",
               "-f", "lavfi", "-i", "sine=frequency=440:d=4",
               "-filter_complex", "[0:v][1:v]concat=n=2:v=1:a=0[v]", "-map", "[v]", "-map", "2:a",
               "-c:v", &vcodec(), "-pix_fmt", "yuv420p", "-c:a", "aac", &src])
        .status().unwrap();
    assert!(st.success());
    // clip 0..1.5 s plays normally (red); the freeze holds the frame at source 1.9 s (red) for 2 s; then the rest
    // of the source from 1.9 s (red for 0.1 s, then blue) follows
    let j = format!(r##"{{
      "name":"f","width":640,"height":360,"fps":30,
      "media":[{{"id":"m1","path":"{src}","kind":"video","dur":4000000,"w":640,"h":360,"has_audio":true}}],
      "tracks":[{{"id":"v1","kind":"video","clips":[
        {{"id":"a","media":"m1","start":0,"dur":1900000,"in":0,"speed":1}},
        {{"id":"f","media":"m1","start":1900000,"dur":2000000,"in":1900000,"speed":1,"freeze":true,"volume":0}},
        {{"id":"b","media":"m1","start":3900000,"dur":2100000,"in":1900000,"speed":1}}]}}]}}"##, src = src);
    let p = Project::from_json(&Json::parse(&j).unwrap()).unwrap();
    let out = run_export(&p, &dir, "freeze", false).unwrap_or_else(|e| panic!("freeze export failed: {}", e));
    let info = ff.probe(&out).unwrap();
    assert!((info.dur as f64 / 1e6 - 6.0).abs() < 0.25, "duration {}", info.dur);
    // during the freeze the picture stays red (the source turns blue at 2 s, which would show at 2.2 s if it kept playing)
    let during = pixel(&out, 3.0, 5, 5);
    assert!(during.0 > 200 && during.2 < 60, "frozen picture stays red at 3.0 s, got {:?}", during);
    let late_freeze = pixel(&out, 3.8, 5, 5);
    assert!(late_freeze.0 > 200 && late_freeze.2 < 60, "still red at 3.8 s, got {:?}", late_freeze);
    // after the freeze the source continues: blue by 4.2 s
    let after = pixel(&out, 4.5, 5, 5);
    assert!(after.2 > 200 && after.0 < 60, "blue after the freeze, got {:?}", after);
}

#[test]
fn shape_masks_cut_the_clip() {
    let ff = Ff::locate();
    assert!(ff.available());
    let dir = work();
    let red = gen(&dir, "mred.mp4", "color=c=red", 2, false);
    let blue = gen(&dir, "mblue.mp4", "color=c=blue", 2, false);
    let mk = |mask: &str| format!(r##"{{
      "name":"k","width":640,"height":360,"fps":30,
      "media":[{{"id":"m1","path":"{red}","kind":"video","dur":2000000,"w":640,"h":360,"has_audio":false}},
               {{"id":"m2","path":"{blue}","kind":"video","dur":2000000,"w":640,"h":360,"has_audio":false}}],
      "tracks":[{{"id":"v1","kind":"video","clips":[{{"id":"b","media":"m2","start":0,"dur":2000000}}]}},
                {{"id":"v2","kind":"video","clips":[{{"id":"r","media":"m1","start":0,"dur":2000000,"mask":{mask}}}]}}]}}"##, red = red, blue = blue, mask = mask);
    // a circle in the middle: centre red, corner blue
    let p = Project::from_json(&Json::parse(&mk(r#"{"shape":"ellipse","x":0,"y":0,"w":0.5,"h":0.5,"feather":0.05}"#)).unwrap()).unwrap();
    let out = run_export(&p, &dir, "mask1", false).unwrap_or_else(|e| panic!("mask export failed: {}", e));
    let c = pixel(&out, 0.5, 320, 180);
    let k = pixel(&out, 0.5, 20, 20);
    assert!(c.0 > 200 && c.2 < 60, "centre of the circle shows the red clip, got {:?}", c);
    assert!(k.2 > 200 && k.0 < 60, "corner shows the blue clip underneath, got {:?}", k);
    // inverted: the other way round; moved right: left of centre is blue
    let p = Project::from_json(&Json::parse(&mk(r#"{"shape":"rect","x":0.25,"y":0,"w":0.4,"h":0.8,"feather":0.02,"invert":true}"#)).unwrap()).unwrap();
    let out = run_export(&p, &dir, "mask2", false).unwrap_or_else(|e| panic!("mask export failed: {}", e));
    let hole = pixel(&out, 0.5, 480, 180); // inside the (inverted) rectangle: blue shows
    let outside = pixel(&out, 0.5, 100, 180);
    assert!(hole.2 > 200 && hole.0 < 60, "inverted rectangle cuts a hole, got {:?}", hole);
    assert!(outside.0 > 200 && outside.2 < 60, "outside the rectangle stays red, got {:?}", outside);
    // heart, line and mirror just have to run
    for shape in ["heart", "linear", "mirror"] {
        let p = Project::from_json(&Json::parse(&mk(&format!(r#"{{"shape":"{}","w":0.6,"h":0.6,"rot":20,"feather":0.2}}"#, shape))).unwrap()).unwrap();
        run_export(&p, &dir, "mask3", false).unwrap_or_else(|e| panic!("{} mask export failed: {}", shape, e));
    }
}

/// Mean volume (dB) of `t` seconds of `file` starting at `ss`, read with ffmpeg's volumedetect.
fn mean_volume(file: &str, ss: f64, t: f64) -> f64 {
    let out = Ff::locate().command("ffmpeg")
        .args(["-v", "info", "-ss", &format!("{}", ss), "-t", &format!("{}", t), "-i", file, "-af", "volumedetect", "-f", "null", "-"])
        .output().unwrap();
    let text = String::from_utf8_lossy(&out.stderr).to_string();
    let at = text.find("mean_volume:").unwrap_or_else(|| panic!("no mean_volume in: {}", text));
    text[at + 12..].trim_start().split_whitespace().next().unwrap().parse().unwrap()
}

fn one_clip_project(media_path: &str, has_audio: bool, clip_extra: &str) -> Project {
    let j = format!(r##"{{
      "name":"k","width":640,"height":360,"fps":30,
      "media":[{{"id":"m1","path":"{p}","kind":"video","dur":2000000,"w":640,"h":360,"has_audio":{a}}}],
      "tracks":[{{"id":"v1","kind":"video","clips":[
        {{"id":"c1","media":"m1","start":0,"dur":2000000,"in":0,"speed":1,{x}}}]}}]}}"##, p = media_path, a = has_audio, x = clip_extra);
    Project::from_json(&Json::parse(&j).unwrap()).unwrap()
}

#[test]
fn keyframes_for_volume_colour_and_mask() {
    let ff = Ff::locate();
    assert!(ff.available());
    let dir = work();

    // saturation: red fades to grey
    let red = gen(&dir, "kfsat.mp4", "color=c=red", 2, false);
    let p = one_clip_project(&red, false, r#""kf":{"saturation":[[0,1],[1,0]]}"#);
    let out = run_export(&p, &dir, "kf_sat", false).unwrap_or_else(|e| panic!("saturation keyframe export failed: {}", e));
    let early = pixel(&out, 0.1, 320, 180);
    let late = pixel(&out, 1.9, 320, 180);
    assert!(early.0 > 180 && early.1 < 90, "saturation: still red at the start, got {:?}", early);
    assert!((late.0 as i32 - late.1 as i32).abs() < 40, "saturation: nearly grey at the end, got {:?}", late);

    // brightness: grey gets darker at the start than at the end
    let grey = gen(&dir, "kfbri.mp4", "color=c=gray", 2, false);
    let p = one_clip_project(&grey, false, r#""kf":{"brightness":[[0,-0.5],[1,0.5]]}"#);
    let out = run_export(&p, &dir, "kf_bri", false).unwrap_or_else(|e| panic!("brightness keyframe export failed: {}", e));
    let early = pixel(&out, 0.1, 320, 180);
    let late = pixel(&out, 1.9, 320, 180);
    assert!(late.0 as i32 - early.0 as i32 > 60, "brightness: much brighter at the end, got {:?} then {:?}", early, late);

    // volume: silent at the start, full at the end
    let tone = gen(&dir, "kfvol.mp4", "color=c=black", 2, true);
    let p = one_clip_project(&tone, true, r#""kf":{"volume":[[0,0],[1,1]]}"#);
    let out = run_export(&p, &dir, "kf_vol", true).unwrap_or_else(|e| panic!("volume keyframe export failed: {}", e));
    let quiet = mean_volume(&out, 0.0, 0.3);
    let loud = mean_volume(&out, 1.6, 0.3);
    assert!(loud - quiet > 12.0, "volume: much louder at the end, got {} dB then {} dB", quiet, loud);

    // mask: a narrow window slides from the left edge to the right edge
    let red2 = gen(&dir, "kfmask.mp4", "color=c=red", 2, false);
    let p = one_clip_project(&red2, false, r#""mask":{"shape":"rect","x":0,"y":0,"w":0.3,"h":1.5,"feather":0.02},"kf":{"mask_x":[[0,-0.4],[1,0.4]]}"#);
    let out = run_export(&p, &dir, "kf_mask", false).unwrap_or_else(|e| panic!("mask keyframe export failed: {}", e));
    let (l0, r0) = (pixel(&out, 0.1, 80, 180), pixel(&out, 0.1, 560, 180));
    let (l1, r1) = (pixel(&out, 1.9, 80, 180), pixel(&out, 1.9, 560, 180));
    assert!(l0.0 > 180 && r0.0 < 60, "mask: window on the left at the start, got {:?} / {:?}", l0, r0);
    assert!(r1.0 > 180 && l1.0 < 60, "mask: window on the right at the end, got {:?} / {:?}", l1, r1);
}

#[test]
fn colour_wheels_grade_shadows_and_gain_highlights() {
    let ff = Ff::locate();
    assert!(ff.available());
    let dir = work();
    // Grey, then a red lift wheel (sat 1, hue 0): red lifts the shadows more than green does.
    let grey = gen(&dir, "wheels_grey.mp4", "color=c=gray", 2, false);
    let p = one_clip_project(&grey, false, r#""adj":{"brightness":0,"contrast":1,"saturation":1,"hue":0,"warmth":0,"blur":0,"wheels":{"lift":{"hue":0,"sat":1,"lum":0}}}"#);
    let out = run_export(&p, &dir, "wheels_lift", false).unwrap_or_else(|e| panic!("colour wheel export failed: {}", e));
    let px = pixel(&out, 1.0, 320, 180);
    assert!(px.0 as i32 - px.1 as i32 > 25, "lift wheel: red above green in the shadows, got {:?}", px);

    // Gain down on all channels (lum -1): the highlights get darker.
    let p = one_clip_project(&grey, false, r#""adj":{"brightness":0,"contrast":1,"saturation":1,"hue":0,"warmth":0,"blur":0,"wheels":{"gain":{"hue":0,"sat":0,"lum":-1}}}"#);
    let out = run_export(&p, &dir, "wheels_gain", false).unwrap_or_else(|e| panic!("gain wheel export failed: {}", e));
    let px = pixel(&out, 1.0, 320, 180);
    assert!(px.0 < 100 && px.1 < 100 && px.2 < 100, "gain wheel: grey got darker, got {:?}", px);
}
