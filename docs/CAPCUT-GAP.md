# CapCut desktop gap check (2026-12-07)

Source: CapCut's public desktop/tools page (capcut.com/tools/desktop-ai-power) and its PC resource pages. Used only to decide what features to offer. No CapCut code, assets or wording is copied; every item below is built clean-room.

## Already in Lite Editor (v1)
- Timeline with tracks, split, trim, undo/redo, ripple freeze
- Speed curves, freeze frame, detach audio
- Keyframes for position, scale, rotation, opacity, volume, brightness, saturation, mask x/y/w/h, with easing
- Shape masks (rect, ellipse, heart, linear, mirror), feather, invert
- AI background removal (U2-Net-p, local, optional install)
- Text, transitions, filters, stock pack (CC0), voiceover recording, SRT import
- Export to MP4 (H.264 + AAC) through the bundled FFmpeg

## Gaps seen on CapCut's page, ordered by value for a low-end editor
1. **Auto captions** (speech to text, local model). Heavy: needs a speech model and ONNX ops we do not have yet. Start with SRT import (done) and a manual caption editor.
2. **Scene detection** (split a long clip at cuts). Cheap: FFmpeg `select='gt(scene,0.3)'` plus `showinfo`. Good first candidate.
3. **Auto reframe / aspect ratio** (9:16, 1:1, 16:9 crop with a moving centre). Medium: crop + keyframed x/y already exists, so a preset that sets crop and keyframes is feasible.
4. **Color wheels and LUTs**. LUT: FFmpeg `lut3d` is LGPL-safe. Wheels: map to lift/gamma/gain with `lutyuv` or `colorbalance`.
5. **Chroma key (green screen)**. FFmpeg `chromakey` (LGPL) with tolerance and blend sliders. Low risk.
6. **Remove filler words / pauses**. Needs transcription first, so depends on item 1.
7. **Smart search** (find clips by content). Needs tagging models. Out of scope for v1.

## Recommended next steps (pick with the user)
- Build scene detection (item 2) and chroma key (item 5): both are FFmpeg-only, need no new models, and fit the current engine.
- Then LUTs (item 4).
- Captions and filler removal wait until a speech model is decided (size and licence matter on a 4 GB PC).

## Constraints that still apply
- No new Rust crates or npm packages can be fetched here. Engine changes must stay std-only.
- Windows CI is the only place the `.exe` can be built and tested.
