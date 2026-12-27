# AGENTS.md — working notes for the Rust rewrite

Read this before touching the repository. It is the contract for agents; the
product behaviour lives in `docs/BEHAVIOR.md` and must not be invented here.

## What this is

Pegline: screenshots hang on a clothesline along the top of the screen. A
Windows tray app, always-on-top, click-through except over photos, never taking
focus. Being rewritten from C#/WPF to **Rust + Win32 + DirectComposition**.

The WPF implementation is frozen under `archive/wpf-v1/` and still builds. It is
the reference for behaviour and for the numbers to beat.

## Goals: small, light, fast

These are targets, not hard constraints. Ship the MVP first, then optimise in
rounds (see `PLAN.md` §1–§2).

- **Small** — one file, no installer, 3–15 MB.
- **Light** — tens of MB of private memory at rest (MVP ≤ 60 MB, target ≤ 30 MB).
- **Fast** — a stable 60 fps, with 120 fps on 120 Hz displays. Never hardcode
  16.6 ms: the frame loop follows the display, springs integrate by real `dt`,
  and the render budget is 8.3 ms.

Do not gold-plate during MVP. Do not ship an optimisation without a before/after
number.

## Status

**Phase A (M0–M4) is complete and acceptance-checked as of 2026-11-02**: shell, tray,
settings, hotkeys, the DirectComposition line with springs/cards/hover/copy/context
menu, the folder and clipboard capture pipeline (twins merged, real Win+Shift+S
verified), and the flight/drop windows all run. `docs/PARITY.md` records what passed.

**Memory was accepted by the user (2026-11-02)**, and three zero-cost reductions
landed: six cards now sit at **50.7 MB** private before the line is first shown, and
~128 MB after the flight window has been created once (the flight window is now built
lazily). Probe sees 80.9 MB with the line visible. `PLAN.md` §3.2 has the breakdown.
Do not trade features or visual quality for memory; the remaining options (hidden
swap chain, thumbnail atlas, destroying the idle flight window) are optional. Phase B
(M5) is unblocked. Read `PLAN.md` §8 before picking the next task.

**Those numbers were re-measured on 2026-11-06 and have drifted.** Probe
`--mode=line` now reports **92.2–92.5 MB** private (p50 16.67 ms, draw p50 0.80 ms),
`--mode=static` 58.8 MB and `--mode=flight` 76.7 MB. A `git worktree` checkout of
`v2.3.0`'s HEAD measures **92.0–92.3 MB** on the same machine, i.e. the drift
happened between 2026-11-02 and v2.3.0 — during the Phase B work — and not in the
2026-11-06 modularisation, which measured no change in memory, frame rate or draw
time against HEAD. The 50.7 MB and ~128 MB app-level figures above are from
2026-11-02 and were not re-measured; the probe cannot reach that state.

**Phase B (M5) landed on 2026-11-02**: hover preview, sticky notes, the annotation
editor (opened from a picture's right-click "Annotate" command), the drag ghost,
the three sounds, the shortcut recorder and the full tray menu are implemented,
with the new `en/es/zh` strings. Phase C is
measured in `PLAN.md` §3.3: 1.29 MB exe, ~105 ms cold start, 60.5 fps on the line,
200 consecutive captures settling at +3.7%, and pooled helper windows released after
10–30 s idle. The remaining acceptance gaps are a 120 Hz display, a second monitor
and sleep/wake; do not invent numbers for them.

**2.1.1 was released on 2026-11-03** (2.0.0 was the first complete Rust release).
Every launch now drops the line for 2.5 s (5 s on the first run) so a start is
visible; the landing hand-off mirrors the real card's row spring and 2.2° sway
while the flight window fades over an opaque copy, so the two images never
separate. The IME candidate window is also fixed and verified with Microsoft
Pinyin at 200% DPI (`docs/VISUAL-TESTS.md` §3.8); the composition itself is now
drawn inline in the text box — see the 2026-11-06 paragraph below. The 2.0.0
release build, checksum and known limitations are in `docs/RELEASE-2.0.0.md`;
rebuild the portable package with `pwsh tools\package-release.ps1`. The only
open items are hardware specific (120 Hz, a second monitor, sleep/wake) and the
subjective listening check for the three audio cues; see `PLAN.md` §8. Do not
trade features or visual quality for memory to chase the original 60 MB MVP
target — the user accepted the measured trade-offs in `PLAN.md` §3.2–§3.5.

**2.2.0 was released on 2026-11-06**: it folds in the annotation editor 2.0,
the WYSIWYG note editor, the card button/click changes and the editor-flight
round below, plus the removal of the M0 spike binary. The tag is `v2.2.0`; the
portable package is built with `pwsh tools\package-release.ps1`.

**2.3.1 was released on 2026-11-07**: it ships the module split, the
window-lifecycle fixes and the blank-menu fix in `docs/DECISIONS.md` D11, and
measures the same frame rate, draw time and memory as 2.3.0 (`PLAN.md` §10).
Menus, the message-box confirmations, the shortcut recorder and OLE drags all
depend on the rule recorded there: while a modal loop runs, the window procedure
must hand every message it does not queue to `DefWindowProcW` — returning 0 for
those made USER32 paint the popup with no text at all.

**2.3.2 (2026-11-07)**: it adds the tray's **Keep line
on screen** switch (Chinese “挂绳常驻”, `lineAlways`, off by default) and says
Markdown is supported in the note editor's placeholder. The switch keeps the
rope down when empty and after the pointer leaves; a full-screen app still takes
precedence, and hiding the line by hand or clicking the top band pauses the rule
until the next reveal. `src/app/reveal.rs` owns the rule.

**2.8.0 (2026-12-24)** adds automatic display adaptation and a "Open notes
folder" tray item. The hidden message window handles `WM_DISPLAYCHANGE`,
`WM_DPICHANGED` and `WM_SETTINGCHANGE(SPI_SETWORKAREA)`: `src/app/reveal.rs`
picks the line's monitor (the current one while it still exists, else the
pointer's, else the primary), re-places the overlay on the new work area/DPI,
refreshes the frame-cap period, and re-applies capacity only while the line is
up — a `fit_pending` flag defers it while the line is down so cards are not
dropped out of sight. The overlay's `WM_DPICHANGED` posts
`WM_APP_DISPLAY_CHANGE` because a secondary monitor's scale change is not a
display broadcast; the note editor already reflowed, and the annotation editor
now recomputes its 88 % work-area size and centre on the same messages. The
tray menu gains `OpenNotesFolder` (id 14) under Open screenshots folder, opening
`%LOCALAPPDATA%\Pegline\Notes` with en/es/zh labels. 231 lib + 1 main tests,
clippy/fmt clean; local release exe 1,893,376 B (2.7.2 CI: 1,889,280 B). Real
hot-plug and resolution changes remain unmeasured on the single-monitor VM.

**2.8.1 (2026-12-27)** fixes an OLE drag-out hang when another program takes focus
or capture mid-drag. `DoDragDrop` can stop seeing the physical button-up and spin
on an empty message queue while it still owns the `CLIPBRDWNDCLASS` capture
window, leaving the drag ghost following the pointer forever and the UI thread
unable to return from `start_drag`. `IDropSource::QueryContinueDrag` now also
reads the physical primary mouse button (`GetAsyncKeyState`, respecting
`SM_SWAPBUTTON`), and `drag_file` runs a `pegline-drag-watch` thread that, after
the button has been up for 5 s, verifies the capture is still this process's
`CLIPBRDWNDCLASS` and posts `WM_KEYDOWN` / `WM_KEYUP` + `VK_ESCAPE` to cancel it
through OLE's own escape path. The live stuck process recovered by that Escape
post (ghost hidden, capture released, UI thread waiting) before the fix; a
same-class temporary capture window confirmed the watchdog posts the key
messages after the grace. 231 lib + 1 main tests, clippy/fmt clean; release exe
1,914,880 B (2.8.0 local: 1,893,376 B), FileVersion/ProductVersion 2.8.1.0.
Decision D23.

**2.7.2 (2026-11-18)** fixes the two hand-off flashes around the note editor. The
flight window is pooled and hidden without touching its swap chain, so the last
animation's frame stays in it; the next flight shows the window with new bounds on
the UI thread before the render thread repaints, and for those one or two frames
DWM stretches the leftover picture into the new window, clipped. Ordinary flights
end transparent and the drop ends at 2 % opacity, but the tumble's last presented
frame is opaque — its "paper left the window" test runs before drawing — so
"new note → discard → new note again within 30 s" flashed a slice of paper. All
three `run_*` loops now call `clear_frame` (`begin` + `end` + `present`, one fully
transparent frame) before leaving, on the normal and the interrupted paths alike;
it never fails, because it runs after the animation has ended and an error would
skip the `Finished` event that resets `flying_card` and `flight_idle_at`. The
discard's hand-off also joins properly: `run_tumble` calls `DwmFlush` after its
first `present` and only then reports `Started` (`Present` merely queues, three
frames of latency by default), and it holds the start pose for
`TUMBLE_HANDOFF_SECONDS = 0.05` — `holds_start_pose` keeps the first frame there
unconditionally — before resetting the physics clock to that instant. The motion
is unchanged, only shifted: 60–62 frames and 0.90–0.92 s in the trace, three of
them the hand-off. 227 lib + 1 main tests, clippy/fmt clean; probe A/B against a
2.7.1 worktree is identical (line 59.97–60.10 fps, draw p50 0.743–0.783 ms,
private 96.8–97.6 MB); exe 1,889,280 B on CI (2.7.1 CI: 1,886,208 B). Decision
D21 and the report in `audit/261118-note-handoff/` carry the details. The
per-frame captures were skipped at the user's request and checked by eye; the
other three flights still hide their source on `Started`, which D21 records as
out of scope.

**2.7.1 (2026-11-18)** stops a note flight from carrying the line's 4 DIP Mica
glass frame (`draw_glass` + `stroke_card` + shadow) across the whole path. The
frame belongs to the card on the rope, not to the editor's paper, which has no
frame at all: a note entering the editor now fades its frame out over the first
third of the *path* (`ChromeMode::Leave`, gone at `k ≈ 0.366` / t = 0.150 s) and
a note returning to the rope does not show one on its first frame, fading it in
over the last third (`ChromeMode::Arrive`, back at `k ≈ 0.697` / t = 0.267 s).
The curve is read off `k = ease::standard(t)`, not off `t`, because the CSS
`ease` front-loads the travel and a clock-based cut lands visibly wrong. A
discarded note's tumble draws a bare sheet from its first frame. `ChromeMode`
replaces `chrome_full: bool` in `FlightCommand::Fly`, `FlightRequest` and
`FlightPlan` (`FadeIn` = screenshot flight, `Full` = annotation editor, whose
card really does carry the frame); the photo inset and the paper radius are now
passed into `draw_flight_card` instead of being derived from `chrome`, so the
paper rect stays pixel-identical every frame while the radius walks 12 DIP ↔
22 DIP. Screenshot flights and both annotation flights are bit-identical to
2.7.0 (31 exported columns, diff 0); 226 lib + 1 main tests, clippy/fmt clean;
probe 60.04 fps / draw p50 0.624 ms / private 97.4 MB, exe 1,886,208 B on CI
(2.7.0 CI: 1,885,184 B). Decisions D20 and the D10 revision are in
`docs/DECISIONS.md`; the per-frame evidence is in `audit/261118-note-chrome/`.
120 Hz, a second monitor and sleep/wake remain unmeasured.

**2.7.0 (2026-11-17)** ships the animation-continuity round: every phase hand-off
now carries its velocity instead of dropping it. The line's retract/submerge
eases from the current `slide.velocity` (`carry`/`carry_rate` in `spring::ease`),
a gust starts at the card's current angular speed (`smoothstep` base, which
equals `out_quad − 2·carry`), releasing a pin folds the 4° drag lean into the
swing spring instead of zeroing it, a note flight-out inherits the fly-in
velocity, and a drop starts from the published `HitCard` pose (angle + press/lift
scale, about the clothespin) on an `e = t²` curve. The four `FlightPlan` paths
use CSS `ease` (`cubic-bezier(0.25,0.1,0.25,1)`) and the annotation pre-roll
starts at 0.5° of residual tilt (233 → 67 ms). The drag ghost polls with
`try_recv` + a 15 ms sleep (30.8 → 16.4 ms, duplicate frames 66.7 % → 1.0 %),
the note entry re-reads its home every tick, alphas are `1 − exp(−k·dt)`, and a
frame woken from idle keeps one normal `dt`. Landing is mirrored in
`LandingFollow` (0.6519° → 0.00000°). The known trade-offs are recorded in
`docs/DECISIONS.md` D19: a gust starting from rest differs from 2.6.2 by up to
0.94°, and retract→reveal still jumps 38 % at 60 Hz because reveal is a spring
while retract is an ease. 223 lib + 1 main tests, clippy/fmt clean, probe
60.00 fps / draw p50 0.820 ms / private 97.3 MB, exe 1,885,184 B (2.6.2:
1,903,104 B). Tag `v2.7.0`; 120 Hz, a second monitor and sleep/wake remain
unmeasured.

**2.6.2 (2026-11-13)**: it replaces the 2.6.1 pin-drag paper model with direct
manipulation. The dragged card is placed on the pointer 1:1 (no follow spring,
no lag), the neighbour glides one slot on a single critically damped 0.24 s
spring, and the order swaps when the card centre passes the neighbouring slot's
midpoint by 12 DIP (24 DIP hysteresis) — no dwell timer, cooldown or re-arm
distance. A 4° speed lean is the only extra rotation, and release inherits the
pointer velocity (600 DIP/s cap) and settles without overshoot. The paper model
is deleted with its tooling: `src/scene/pendulum.rs`, `src/scene/trace.rs`,
`docs/PAPER-TUNING.md`, `tools/paper-trace.ps1`, `tools/paper-plot.py`,
`tools/paper-sim.html` and every `PEGLINE_PAPER_*` variable; the gesture is now
three springs and two thresholds (`docs/DECISIONS.md` D18, supersedes D16/D17).
It also shrinks the note editor's bottom-right resize anchor from 24×24 to
16×16 DIP (576 → 256 DIP², −56 %), and keeps the “new note” entry out of the way
while a pin is held: the peeking corner retracts on the existing reveal spring and
reappears after release, so dragging across the entry hotspot never drops the full
note. 248 lib + 1 main tests pass, clippy/fmt
clean, probe 60.06 fps / draw p50 0.677 ms / 97.0 MB private (2.6.1: 97.5 MB),
exe 1,903,104 B. Real-mouse check and screenshots in `docs/PARITY.md`.

**2.6.1 (2026-11-13)**: it fixes the last preview leak in the pin gesture — while
 the clothespin is held, the UI no longer reports the card as hovered, hides and
 resets any preview state, and drops a preview decode that finishes mid-drag, so
 the bottom 0.35 s preview cannot appear under the dragged card. Hover preview
 returns on release. It also enlarges the note editor's bottom-right resize
 anchor from the 2 DIP band intersection to a 24×24 DIP rectangle (edge bands
 stay 2 DIP), so the diagonal resize cursor appears much earlier. No geometry,
 physics or persistence change; 255 lib + 1 main tests still pass. See
 `docs/BEHAVIOR.md` §5.5/§10.1 and `docs/RELEASE-2.6.1.md`.

**2.6.0 (2026-11-13)**: it adds pin dragging to the line. Hovering a card's
clothespin highlights it (1.12, warm glow, hot metal); dragging the pin moves
the card with the 0.075 s follow spring, a downward-only Y rubber band (18 DIP
linear, then 0.22x, cap 26 DIP) and an inertial release. The neighbour ahead is
squeezed by the pre-collision penetration (34 DIP, second card 10) and rotates
up to 3 degrees; at 28 DIP for 60 ms the two cards swap slots, the neighbour
springs left at 260 DIP/s with a 6 DIP hop, and the dragged card recoils at
160 DIP/s while still following the pointer, so it floats over its neighbour
until release. Both cards swing like paper, not a rigid iron block: each card
gets `L_eff=(w²/12+h²/3)/(h/2)` (60–220 DIP), a hand-written pendulum integrates
linear damping 1.116 plus quadratic drag 0.279 (1.550/0.589 for tall cards), horizontal
acceleration drives
`atan(a_x/g_eff)` (±6°), the Y drop changes `g_eff`, and a ±1.2° shear adds the
slight bend. A relative-wind torque at `r=h/2` tips the card back while it
moves, so uniform motion is no longer perfectly vertical. A normal stop gives
one visible overshoot and settles within about half a second (the CSV trace counts small-angle
ring separately); the velocity lean is gone, and the hop is only 6 DIP. A 180 ms cooldown and a 43 DIP re-arm stop chattering. The order
is written to `pegged.txt` on release only when it changed, with one `Tink`.
The gesture is hand-written (`Scene.grab`, render-thread `GetCursorPos`
sampling), not OLE: `Command::Dragging` would put the render thread to sleep and
`DoDragDrop` would steal the gesture. Pin hit box is 20×34 DIP and is checked
before the band click, pills and card press; a <4 DIP click is a no-op. See
`docs/BEHAVIOR.md` §5.5, `docs/DECISIONS.md` D14/D16/D17, `PLAN.md` §14 and
`docs/archive/plans/PLAN-2.6.0-20261112-233804.md`. Air drag is per-card (aspect-ratio damping and
a relative-wind torque at `r=h/2`); `PEGLINE_PAPER_TRACE` + `tools/paper-trace.ps1`
and `tools/paper-plot.py` produce the tuning CSV/plot described in
`docs/PAPER-TUNING.md`; those tools were removed in 2.6.2 with the paper model. Measured at 200% DPI: 59.88–60.16 fps, draw p50
0.585–0.701 ms, private 96.9–98.9 MB against the HEAD 97.1–97.4 MB; pin hover draw p50
~1.2 ms; the air-drag re-run measured 60.16 fps / 0.585 ms / 98.4 MB; 255 lib + 1 main tests. 120 Hz, a second monitor, sleep/wake and a 100% DPI screenshot are
still unmeasured; do not mark them as passed.

**2.5.1 (2026-11-12)** was the last release before pin dragging; it changes only the geometry of
the resize drag — see the 2.5.0 paragraph below for the feature itself. The paper
now resizes **around its centre**: the dragged edge tracks the pointer 1:1, the
opposite edge mirrors it, so the size changes by twice the pointer's travel and
the centre never moves (a +100 px drag grows the window by 200 px, 100 on each
side). `frame_for` only centres the window; the work-area edge clamps the size
and does not shift the centre. Verified with a real mouse at 200% DPI:
1000×800 → right +100 px → 1200×800 → bottom +60 px → 1200×920, with
`GetWindowRect` reporting the same centre (3008,1644) all three times; the corner
drag still clamps at the 1000×800 minimum. 237 tests.

**2.5.0 (2026-11-12)**: it makes the note editor
resizable — drag the paper's right edge, bottom edge or bottom-right corner from
460×360 to 820×640 DIP (window 500×400 → 860×680); the dragged edge tracks the
pointer 1:1 and the opposite edge mirrors it, so the paper's centre never moves and
the window grows all four ways (the work area only clamps the size) — highlights
the hovered band with a 2 DIP `COLOR_HIGHLIGHT` strip, and
remembers each note's paper size in `settings.ini` as `noteSize:<file>=WxH`
(whole DIP; dragging back to the default, or archiving, removes the key). The resize
is hand-written (`SetCapture` + `SetWindowPos`, `Hit`/`hit_test` in
`note_editor/display.rs`), not `WS_THICKFRAME`; the shadow became a 9-patch atlas
baked once per DPI, and only a width change reflows the text. Measured at 200% DPI:
`probe --mode=note` opens at 56.5–57.1 MB private for 460×360 and 72–73 MB for
820×640, draw p50 0.20–0.31 ms / p95 0.23–0.33 ms; MAX↔MIN round trips settle at a
one-time 9–15 MB high-water mark, not a leak. `--note-resize-demo` (with
`PEGLINE_NOTE_RESIZE_PAPER` / `PEGLINE_NOTE_RESIZE_HOVER`) drives the bands without a
mouse, and `PEGLINE_NOTE_STORAGE_PAPER=WxH` seeds the storage demo's size to check
the read path. See `docs/RELEASE-2.5.0.md`, `docs/DECISIONS.md` D13 and
`docs/PARITY.md` 7.18–7.21. Untested: 100% DPI screenshots (only a 200% display
here; 96 DPI geometry is unit-tested), 120 Hz, a second monitor, sleep/wake.

**2.4.2 (2026-11-12)**: it gives the note editor the
text-editing I-beam cursor over the paper (arrow over the shadow margin, I-beam
held through a selection drag) and fixes the drag-selection lag: the render loop
drains the queued input each frame and coalesces consecutive pointer moves, so
the queue peaks at 12 instead of 543 and applied-move lag drops from p50 4.5 s
to 0.8 ms. It also fixes the unreachable Ctrl+C in the editor, and
`PEGLINE_ALLOW_SECOND_INSTANCE=1` lets the scripted acceptance runs start a
second copy. See `docs/RELEASE-2.4.2.md`.

**2.4.1 (2026-11-10)** fixes the annotation editor's
disabled Undo/Redo labels, which used `#9A9A9A` and nearly vanished on the light
Mica pills; disabled actions now use `#4A4A4A`, enabled ones stay `#1E1E1E`.
No layout, animation or memory change; see `docs/RELEASE-2.4.1.md`.

**2.4.0 (2026-11-09)** replaced every filled glass surface with a wallpaper-derived
Mica material (`src/mica.rs`, `Renderer::draw_glass`, the annotation editor's
`Surface`), refreshed on wallpaper/display changes and falling back to the old
`#B8F7F7F7` fill when wallpaper or transparency is unavailable. It samples the
wallpaper, not live windows; 4 DIP card frames stay subtle. The decision and
measured costs are in `docs/DECISIONS.md` D12 and `PLAN.md` §11; release notes in
`docs/RELEASE-2.4.0.md`.

**The WYSIWYG note editor is implemented on 2026-11-04** (`docs/NOTE-EDITOR.md`,
`docs/DECISIONS.md` D9): `src/note_editor/{model,display,render,window}.rs`, the
entry hotspot and hover note in `src/app/` + `src/window/preview.rs`, and atomic
write/archive in `src/notes.rs`. It reuses the existing flight window for hover →
centre and editor → card, paints the paper to an opaque D2D bitmap for ClearType,
and keeps notes as `.txt` + BOM + CRLF. Verified by desktop screenshots for the
hover/centre flight, the empty editor, the full Markdown projection (headings,
lists, tasks, quote, inline code, link, code block, Chinese), scrolling, saving a
new note and its card flight. The entry hover is a fixed home slot with a
0.56 s/0.6 damped spring (it overshoots about 7 % and settles, no swing), a
pointer-distance pull capped at 30 DIP and a 15 ms physics timer (0.22 s quick
drop from the peeking corner, 0.42 s fly-out); the blank note wears the same
glass card as a hanging picture
(144×96 DIP frame, the 136×88 paper inset by `PHOTO_INSET`) with an ink add-note
icon above an ink `new_note` label sized and coloured like a short note's body
text; a second spring of the same response and
damping leans that card by up to 5° about its centre — clockwise in the
top-left/bottom-right quadrants, counter-clockwise in the other two, zero on the
crosshair through the centre — so the twist lags and settles with the travel
(`PEGLINE_NOTE_DEMO_POINTER` parks the demo pointer in any quadrant). A window
cannot rotate, so the UI thread keeps moving it with `SetWindowPos` while the
render thread repaints the card only when the lean changes, coalescing the
requests; the flight that carries a brand-new note to the editor passes
`pin = false`, because the note is not hanging yet; the exit test is the fixed
hotspot plus 24 DIP, never the moving note itself, so moving the mouse away
always flies it out. Discarding an empty new note does not close the editor
window in place (that read as a crash): `Flight::tumble` shrinks the paper to
45 %, spins it in a random direction and drops it off the screen under gravity
(2600 DIP/s², integrated by real frame `dt`), and the editor is hidden only
after the flight's first frame (`FlightEvent::Started`); `--note-discard-demo`
reproduces it.
Memory was measured: +46.0 MB while the editor is
open (release, 200 %), and the editor's device/resources are released on close;
see `PLAN.md` §9. Chinese IME was verified with Microsoft Pinyin at 200 % DPI:
the composition run is underlined on the active line, the candidate window sits
at the caret, and Space commits 你好. The existing-note edit/save/archive path was
verified with `--note-storage-demo`: a temporary note is edited, written as
BOM+CRLF, moved to `Notes\Archive`, and cleaned up. Still pending: 200 % DPI
re-centre, three-language menu/balloon checks and the keyboard-to-pixel latency;
do not mark those as passed without a measurement. The old note "Edit" path now
opens this editor instead of Notepad; "Archive" replaces "Discard" for notes.
On 2026-11-05 the entry gained a top-corner peek whenever the pointer is anywhere
over the strip: a card tilted 18° and mostly above the screen, with only its
bottom-right corner (12 DIP) showing. The 120 ms dwell was removed so entering
the hotspot (including the corner column at the top edge) drops the full note in
0.22 s from that off-screen pose and rotates it upright. The line stays pinned
while the editor is open. An edited note now flies back through
a `SetRehang` scene command that keeps the row from reflowing; an editor pass with
no changed text plays the same flight instead of closing in place. See `PLAN.md`
§9.2 and the `docs/visual/note-entry-*` / `note-rehang-*` screenshots.

**The annotation editor was rebuilt as a floating hanging picture on 2026-11-05**
(`docs/BEHAVIOR.md` §11): a frameless, transparent, always-on-top window with no
title bar or caption buttons, an enlarged white-glass card (4 DIP frame, 16 DIP
radius, clothespin, baked nine-patch shadow) and five floating glass pills 18
DIP outside the card, their controls concentric with the pill (circular tools,
colour dots and widths; stadium action buttons), and five tool glyphs imported
from Lucide (ISC/MIT, `assets/icons/`): arrow, rectangle, text, eraser and
`eye-off` for the mosaic. The eraser removes whole marks under a 14 DIP disc
(one undo step per drag, Esc cancels); line widths are 4/8/12 dots. The photo
and marks render into an opaque card bitmap
(ClearType) composited through a rounded mask; the window itself uses a
premultiplied swap chain. Opening from a card first turns its current tilt
upright with a short damped spring, then grows a source decode (up to 2048 px)
out of its slot and shows the editor on landing; clicking outside the card,
losing focus, Ctrl+S or Save writes the PNG and flies a marked 2048 px preview
back to the card, while Esc cancels with a sharp copy of the untouched picture.
The source card is hidden for the whole edit. Restored cards now read their real
pixel size (`wic::pixel_size`)
instead of the thumbnail size, and the note editor hides the edited note's card
under the opening flight and restores it with the return. `--annotate-demo`
drives the card-to-editor round trip without a mouse; the visual evidence is in
`docs/VISUAL-TESTS.md` §3.12 and `docs/visual/editor-2.0.png` / `editor-flight.png`.

**On 2026-11-06 the annotation text tool draws the IME composition itself**
(BEHAVIOR §11): it handles `WM_IME_STARTCOMPOSITION` / `WM_IME_COMPOSITION` /
`WM_IME_ENDCOMPOSITION`, reads `GCS_RESULTSTR` (the single commit path;
`WM_IME_CHAR` is a fallback only for a window with no IME context) and
`GCS_COMPSTR` / `GCS_CURSORPOS`, clears `ISC_SHOWUICOMPOSITIONWINDOW` in
`WM_IME_SETCONTEXT`, and lays out `text + composition` with the pinyin underlined
inside the white box. The box width and the caret follow that composed layout;
`COMPOSITIONFORM` points at the insertion point and `CANDIDATEFORM` at the bottom
of the box, and a `WM_APP_IME_CARET` post from the render thread re-anchors the
candidate list once the new composition has been measured (the IME asks before
the frame is painted). Esc, a click, Save, Ctrl+S or focus loss cancel an open
composition instead of baking pinyin into the picture; a composition never enters
`marks`, the undo history or the saved PNG. Verified with Microsoft Pinyin at
200% DPI on `--editor-demo --editor-hold`; screenshots
`docs/visual/editor-ime-inline.png` / `editor-ime-commit.png`, details in
`docs/VISUAL-TESTS.md` §3.16. IMEs with their own skin (Sogou and friends) still
draw their own composition window; the app can only give them the right insertion
point.

**On 2026-11-06 the card interactions and editor flights changed** (BEHAVIOR
§5.1, §8, §9.5, §10.1, §11; DECISIONS D10): a picture's left hover pill is now
**Annotate** (right stays Open), a note keeps Copy / Open, and a single click on
a note opens its editor while a picture still copies. Editor flights no longer
carry an enlarged thumbnail: a note flight starts moving at once and cross-fades
the card paper into a cached WIC render of the editor paper (same
`paint_paper_on` code, 920×720 at 200 %, 3.7–8.7 ms on the render thread) during
the first 0.12 s; an annotation flight decodes the source at up to 2048 px on the
flight thread. The annotation flight turns a swinging card upright with a 0.16 s
damped angular spring before moving; note flights do that during the travel so
the click has no fade-then-fly pause. The pin belongs to the rope: a returning
note shows it only for the last ~0.18 s, and an existing note leaving for the
editor fades it out during the first 0.12 s. Return flights keep the glass
frame from the first frame. The annotation editor is
kept composed after it reports a result and is hidden only when the return
flight's first frame is up, which removes the exit flicker; its render thread
waits for `Stop` before dropping the surface.

## Read first

1. `PLAN.md` — milestones, budget, decisions, open questions.
2. `docs/ARCHITECTURE.md` — what is being built and why.
3. `docs/BEHAVIOR.md` — the spec; every user-visible detail is there.
4. `docs/RUST-STACK.md` — crates, build flags, packaging.
5. `docs/SPIKE-01.md` — the first task.

## Build and test (once the crate exists)

```powershell
cargo build --release          # target\release\pegline.exe
cargo test                     # pure logic only
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo run --bin probe -- --mode=flight
```

There is no MSBuild, no .NET, no WPF in the new code. The old build scripts under
`archive/wpf-v1/` are for the archived app only.

## Hard rules

- **Do not port WPF idioms.** No retained visual tree, no layout pass, no
  `UpdateLayeredWindow`. The overlay is a GPU swap chain composited by DWM.
- **Never rasterise a whole window on the CPU.** If a frame needs a CPU buffer
  the size of the window, the design is wrong.
- **No per-frame heap allocation** in the render or animation loop. Cache
  brushes, geometries, text layouts; reuse scratch buffers.
- **No CPU readback of GPU surfaces.** Hit-testing is computed from the same
  layout math as drawing, never from pixels.
- **Shadows are baked once**, not blurred per frame.
- **The UI thread never blocks** on decode, encode, compare, file IO, shell
  operations, or `Present`. Use the render thread and the worker pool.
- **`unsafe` is allowed only** around Win32/COM/D3D calls, with a comment stating
  the precondition. COM objects come from the `windows` crate; do not hand-write
  `Release`.
- **No `.unwrap()` / `.expect()`** on IO, COM or user input. Log and degrade.
- Every user-visible string goes through `i18n` with en/es/zh (copy the existing
  translations from `archive/wpf-v1/src`; do not retranslate).
- Comments and identifiers in English; UTF-8 without BOM; CRLF for text files.

## Performance rules (measured on the old app)

- A transparent WPF window cost ~200 MB and 8.7 fps for a full-screen flight.
  The Rust overlay must stay under 80 MB and above 59.5 fps in the same scenario.
- 6K PNG decode is ~40 ms; never do it on the UI thread.
- The window surface is the expensive thing: keep the line strip at 6016×420 and
  the flight window at the path bounding box, and shrink/hide them when idle.
- The card thumbnails are decoded at the card's physical size (136 DIP × screen
  scale, 480 px cap) so the blit is 1:1; the capture flight image is 1600 px,
  editor flights up to 2048 px; the twin compare is 2048 px.

## Workflow

1. One change at a time; keep the diff readable.
2. `cargo build` + `cargo test` + `clippy`.
3. Run the app; check the animation by hand — the animation is the product.
4. Run `probe` for frame rate and private memory; record the numbers in
   `PLAN.md` before starting the next item.
5. Update `docs/PARITY.md` when a checklist item starts passing.

## Git

- `target/` and any generated icons are ignored; never commit build output.
- Commit subjects: short imperative, `feat:` / `fix:` / `perf:` / `docs:`.
- Releases: push a `v*` tag to the `fork` remote (`hermitalap/Pegline-Rust`).
  `.github/workflows/release.yml` then publishes **only `pegline.exe`** — never a
  zip — and uses `docs/RELEASE-<version>.md` (written in Chinese) as the release
  body, so that file must exist and read as the changelog for the release.
- `archive/wpf-v1/` is frozen: do not fix or refactor it. If the reference is
  wrong, change `docs/BEHAVIOR.md` and say why.
