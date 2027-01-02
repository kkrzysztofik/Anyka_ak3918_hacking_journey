# Anyka SDK OSD Drawing and ISP Overlay Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add safe Rust OSD font loading, 4bpp canvas drawing, ION-backed per-channel canvases, and direct ISP user-parameter overlay programming to `anyka-sdk`, plus an `osd_probe` example.

**Architecture:** Pure software modules load the ASCII font table and render glyphs/edges/clears into a caller-provided 4bpp canvas. A thin hardware session allocates two ION buffers per channel, serializes the vendor ISP user-parameter payloads, and sends them through `/dev/isp_char`. The host-testable rendering/payload layers do not touch hardware; `osd_probe` exercises the hardware layer on the camera.

**Tech Stack:** Rust 2024, existing `libc` and `thiserror` only, existing `IonPool`/`Resolution` types, `/dev/isp_char` raw ioctl, 4bpp paletted canvas, `/usr/local/ak_font_16.bin`.

**Spec:** `docs/plans/2027-01-02-anyka-sdk-osd-design.md`

## Global Constraints

- Worktree: `/home/kmk/dev/anyka-dev/.worktrees/anyka-sdk-osd`, branch `feat/anyka-sdk-osd` (based on `origin/main` at `94ed1a3f`).
- Target is `armv5te-unknown-linux-uclibceabi`; host checks use `--target x86_64-unknown-linux-gnu` with the vendored toolchain. Use `source /home/kmk/dev/anyka-dev/setenv.sh` and `CARGO_HOME=/home/kmk/dev/anyka-dev/.superpowers/cargo-home`.
- Runtime dependencies stay `libc` and `thiserror`; do not add crates.
- All hardware access and unsafe stays behind `sys` and existing wrappers; no new vendor-library linking.
- No `unwrap()`/`expect()` in production code; public APIs have rustdoc; every unsafe block has a `SAFETY:` reason.
- Files are never deleted without explicit user permission.
- Only the OSD module, its sys ISP helper, and `examples/osd_probe.rs` are changed. Do not modify `onvif-rust`, the C daemon, or other SDK modules.
- Host tests must not open `/dev/isp_char`, `/dev/ion`, `/dev/video0`, or any camera hardware.
- Implement Tasks 1-4 only and stop. Do not run camera hardware validation or Task 5; the parent session performs final hardware acceptance and documentation outcome.

## Review Focus

- A glyph drawn at an odd x origin must not overwrite the wrong nibble or wrap into the next byte/row.
- Drawing past the right or bottom edge must clip safely, never index out of bounds or panic.
- A failed `set_rect` reallocation or ISP ioctl must not lose the previous working canvas or leak ION buffers.
- The ISP user-parameter payload offsets must match the vendor wrapper (`osd_vpss_wrap.c`), including the doubled DMA size and zeroed disabled context.
- `Osd::drop` must release both ION buffers per channel and best-effort disable the ISP context.

---

## Task 1: ISP user parameters and OSD payload serializers

**Files:**
- Modify: `cross-compile/anyka-sdk/src/sys/isp.rs`
- Modify: `cross-compile/anyka-sdk/src/sys/isp/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/lib.rs`
- Create: `cross-compile/anyka-sdk/src/osd/mod.rs`
- Create: `cross-compile/anyka-sdk/src/osd/tests.rs`
- Create: `cross-compile/anyka-sdk/src/osd/user_param.rs`
- Create: `cross-compile/anyka-sdk/src/osd/user_param/tests.rs`

**Interfaces:**
- Consumes: existing `IspDevice` in `sys::isp`.
- Produces: `sys::isp::{AK_ISP_SET_USER_PARAMS, AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR, AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_CONTEXT_ATTR, AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_CONTEXT_ATTR, AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_MEM_ATTR, AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_MEM_ATTR, IspUserParam, IspDevice::set_user_param}`.
- Produces in `osd`: `pub enum OsdChannel { Main, Sub }`, `pub struct OsdStyle { foreground: u8, background: u8, edge: u8, alpha: u8 }` with `Default` and `pub fn validate(&self) -> Result<(), OsdError>`, `pub enum OsdError`, and crate-private `user_param::{color_table, osd_mem, osd_context, osd_disabled, DEFAULT_COLOR_TABLE}`.

- [ ] **Step 1: Add the failing sys ISP tests** in `src/sys/isp/tests.rs`:
  - `test_isp_user_param_constants_match_vendor_headers` asserts `AK_ISP_SET_USER_PARAMS == 0x4004_496d` and the five OSD CIDs equal `0x4005_490a` through `0x4005_490e`.
  - `test_isp_user_param_is_132_bytes` asserts `size_of::<IspUserParam>() == 132` and that `id` plus zeroed `data` construct.
  - Run: `cd /home/kmk/dev/anyka-dev/.worktrees/anyka-sdk-osd && source /home/kmk/dev/anyka-dev/setenv.sh && export CARGO_HOME=/home/kmk/dev/anyka-dev/.superpowers/cargo-home && cd cross-compile/onvif-rust && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk isp::tests` — expect compile failure for missing constants/type.
- [ ] **Step 2: Add the failing OSD payload/style tests** in `src/osd/user_param/tests.rs` and `src/osd/tests.rs`:
  - `test_color_table_encodes_cid_and_little_endian_words`: default table id is `0x4005_490a`, data[0..4] is `0x000000` little-endian, data[4..8] is `0xff7f7f` little-endian, data[60..64] is `0x008080` little-endian.
  - `test_osd_mem_encodes_address_and_double_size`: main/sub ids `0x4005_490d`/`0x4005_490e`; data[0..4] = physical address LE, data[4..8] = `width*height` size LE, remaining bytes zero.
  - `test_osd_context_encodes_canvas_geometry_and_enable`: main/sub ids `0x4005_490b`/`0x4005_490c`; data[0..4]=bitmap address, [4..8]=width, [8..12]=height, [12..14]=x, [14..16]=y, [16..18]=alpha, [18..20]=enable, remaining zero.
  - `test_osd_disabled_zeroes_context_payload`: channel context id is set and the 128-byte data is all zero.
  - `test_style_validation_rejects_bad_palette_and_alpha`: valid foreground/background/edge 0..=15 and alpha 1..=100 accepted; 16 palette index and alpha 0/101 rejected; `OsdStyle::default()` is `{1, 2, 2, 80}` and `validate()` succeeds.
  - `test_internal_alpha_matches_vendor_formula`: `style.internal_alpha()` maps alpha 100 to 15, 80 to 12, 1 to 0 (or use an explicit method/helper in `OsdStyle`; keep it crate-private).
  - Run the same cargo test filtered to `osd::` — expect compile failure.
- [ ] **Step 3: Implement `sys/isp.rs` additions:**
  - Add constants exactly: `AK_ISP_SET_USER_PARAMS = 0x4004_496d`, `AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR = 0x4005_490a`, `AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_CONTEXT_ATTR = 0x4005_490b`, `AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_CONTEXT_ATTR = 0x4005_490c`, `AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_MEM_ATTR = 0x4005_490d`, `AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_MEM_ATTR = 0x4005_490e`.
  - Add `#[repr(C)] #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)] pub(crate) struct IspUserParam { pub(crate) id: u32, pub(crate) data: [u8; 128] }`.
  - Add `impl IspDevice { pub(crate) fn set_user_param(&self, param: &IspUserParam) -> io::Result<()> }` calling `ioctl_raw(AK_ISP_SET_USER_PARAMS, param as *const _ as *mut c_void)`.
- [ ] **Step 4: Implement `osd` types and payload encoders:**
  - In `lib.rs`, add `pub mod osd;`.
  - `osd/mod.rs`: define `OsdChannel` (`Main`, `Sub`), `OsdStyle` with `Default` and validation, `OsdError` (at least `Io`, `Isp`, `Ion(#[from] IonError)`, `InvalidFont`, `UnsupportedGlyph`, `InvalidStyle`, `InvalidRect`, `NotConfigured`, `OutOfBounds`, `GlyphCount`; all public variants documented), and `Default` colour table re-export; declare `mod user_param;` (later tasks add `mod font; mod canvas; mod session;`).
  - `osd/user_param.rs`: implement `DEFAULT_COLOR_TABLE: [u32; 16] = [0x000000, 0xff7f7f, 0x007f7f, 0x4c54ff, 0x952b15, 0x1dff6b, 0x599540, 0x0ec075, 0x34aab5, 0x786085, 0x2c8aa0, 0x68d535, 0x34aa5a, 0x43e9ab, 0x4b55a5, 0x008080]`; implement the four functions using little-endian `to_le_bytes()` and the exact offsets above.
- [ ] **Step 5: Run tests and commit.**
  - Run `"$CARGO" fmt -p anyka-sdk && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk isp::tests && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk osd::`; expect all pass.
  - Commit: `git add cross-compile/anyka-sdk/src/lib.rs cross-compile/anyka-sdk/src/sys/isp.rs cross-compile/anyka-sdk/src/sys/isp/tests.rs cross-compile/anyka-sdk/src/osd && git commit -m "feat(anyka-sdk): add OSD ISP user-parameter payloads"`.

## Task 2: Font loading and 4bpp canvas rendering

**Files:**
- Create: `cross-compile/anyka-sdk/src/osd/font.rs`
- Create: `cross-compile/anyka-sdk/src/osd/font/tests.rs`
- Create: `cross-compile/anyka-sdk/src/osd/canvas.rs`
- Create: `cross-compile/anyka-sdk/src/osd/canvas/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/osd/mod.rs` (add `mod canvas; mod font;` and public `Font` export)

**Interfaces:**
- Consumes: `OsdStyle`, `OsdError` from Task 1.
- Produces: `pub struct Font` with `pub fn load(path: &Path, size: u16) -> Result<Self, OsdError>`, `pub fn size(&self) -> u16`, crate-private `Font::from_ascii_bytes(size: u16, bytes: &[u8]) -> Result<Self, OsdError>`, `Font::glyph(code: u16) -> Option<&[u8]>`, `Font::glyph_height(channel: OsdChannel) -> u32`, and `Font::advance(channel: OsdChannel) -> u32`.
- Produces: crate-private `Canvas<'a>` with `Canvas::new(bytes: &'a mut [u8], width: u32, height: u32) -> Result<Self, OsdError>`, `draw_str(&mut self, font: &Font, glyph_height: u32, style: &OsdStyle, x: i32, y: i32, glyphs: &[u16]) -> Result<(), OsdError>`, and `clear(&mut self, x: i32, y: i32, width: u32, height: u32) -> Result<(), OsdError>`.

- [ ] **Step 1: Write failing font tests** in `osd/font/tests.rs`:
  - Build a synthetic 16px font table (`128 * 16` bytes) with known bytes for `'A'`; `Font::from_ascii_bytes(16, &bytes)` succeeds and `glyph(0x41)` returns the expected 16-byte slice.
  - `test_font_load_rejects_short_file`: `from_ascii_bytes(16, &[0; 16])` returns `OsdError::InvalidFont`.
  - `test_font_rejects_bad_size`: sizes 0, 12, or 100 fail; 16 succeeds.
  - `test_font_glyph_height_and_advance`: main channel height is `2*size` (32) with advance 16; sub height is `size` (16) with advance 8.
  - `test_font_load_reads_ascii_table_from_file`: create a temporary font file with `std::fs` under the host temp dir (or use a test-local unique path; clean it up in the test) and verify `Font::load` reads it; no external dependencies.
- [ ] **Step 2: Implement `font.rs`:**
  - `Font` stores `file_size: u16`, `glyph_bytes: usize = file_size*file_size/16`, and `ascii: Vec<u8>` of `128*glyph_bytes` bytes.
  - `Font::from_ascii_bytes` validates `size` in `16..=96` and `size % 8 == 0` and `bytes.len() >= 128 * glyph_bytes`; otherwise `InvalidFont`.
  - `Font::load` opens the path with `File`, reads exactly `128*glyph_bytes` bytes (use `read_exact`; map I/O to `OsdError::Io` or `InvalidFont` as designed), then calls `from_ascii_bytes`.
  - `glyph` returns `None` for code >= 0x80; `glyph_height(Main) = 2*file_size`, `glyph_height(Sub) = file_size`, `advance = glyph_height/2`.
- [ ] **Step 3: Write failing canvas tests** in `osd/canvas/tests.rs`:
  - `test_canvas_draw_str_writes_front_background_and_edge`: synthetic font glyph with a single front pixel and a known background area; style foreground=1/background=2/edge=3; assert the exact nibble at front/background/edge positions.
  - `test_canvas_draw_str_handles_odd_origin_nibbles`: draw at x=1,y=1 with a known glyph; assert pixel (1,1) goes to the high nibble of byte 0 and (2,1) to the low nibble of byte 1, with no byte/row wrap.
  - `test_canvas_draw_str_clips_right_edge_without_wrap`: draw several glyphs starting near the right edge; assert bytes beyond the canvas row remain zero and no panic/overflow occurs; glyphs that do not fit are not drawn.
  - `test_canvas_draw_str_rejects_bad_y_and_non_ascii`: negative/too-large y, empty glyph list, and code >=0x80 return the specified errors.
  - `test_canvas_clear_clamps_and_handles_odd_rectangles`: clear a rectangle at odd origin with odd width/height; only the requested pixels become zero and other nibbles are preserved.
  - `test_canvas_clear_rejects_origin_outside`: negative or >= canvas origin returns `OutOfBounds`.
- [ ] **Step 4: Implement `canvas.rs`:**
  - `Canvas::new` requires non-empty even width/height and bytes.len() >= width*height/2; otherwise `OsdError::InvalidRect`.
  - Store pixels in row-major order, row bytes = width/2; pixel(x,y) writes low nibble for even absolute x and high nibble for odd absolute x.
  - `draw_str`: validate `x>=0`, `y>=0`, `glyph_height>0`, `y + glyph_height <= height`, `x < width`, non-empty `glyphs.len() <= 128`, all codes < 0x80. For each glyph, stop before a glyph whose `x + advance > width`; for each destination pixel, map source bit `(file_size/2 x file_size)` to destination `(glyph_height/2 x glyph_height)` with nearest-neighbour scaling and write foreground/background. After all glyphs, paint the edge colour on non-front pixels that have at least one four-neighbour front pixel within an expanded bounding box (`x`/`y` minus one where possible), mirroring `draw_edge`; do not overwrite front pixels.
  - `clear`: validate origin inside; clamp width/height to remaining canvas; zero only requested nibbles (exact nibble handling).
- [ ] **Step 5: Run tests and commit.**
  - Run `"$CARGO" fmt -p anyka-sdk && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk osd::`; expect pass.
  - Commit: `git add cross-compile/anyka-sdk/src/osd && git commit -m "feat(anyka-sdk): add OSD font and 4bpp canvas rendering"`.

## Task 3: ION-backed OSD session and ISP overlay control

**Files:**
- Create: `cross-compile/anyka-sdk/src/osd/session.rs`
- Create: `cross-compile/anyka-sdk/src/osd/session/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/osd/mod.rs` (add `mod session; pub use session::{Osd, ...}`)

**Interfaces:**
- Consumes: `Font`, `Canvas`, `OsdChannel`, `OsdStyle`, `OsdError`, `user_param`, `IonPool`, `IspDevice`.
- Produces: `pub struct Osd` with `pub fn open(pool: IonPool, font: Font, main: Resolution, sub: Resolution) -> Result<Self, OsdError>`, `pub fn channel_dims(&self, channel: OsdChannel) -> Result<Resolution, OsdError>`, and the style/rect/draw/clear/enable methods in the design API.
- Produces crate-private pure helpers for testing: `channel_canvas_max(video: Resolution, channel: OsdChannel) -> Resolution` and `validate_rect(video: Resolution, max_canvas: Resolution, glyph_height: u32, x: i32, y: i32, width: u32, height: u32) -> Result<(), OsdError>`.

- [ ] **Step 1: Write failing session tests** in `osd/session/tests.rs`:
  - `test_channel_dims_caps_main_and_sub_width`: main 1280x720 -> 1024x720, sub 640x360 -> 640x360, sub 1280x720 -> 640x720.
  - `test_validate_rect_checks_bounds_size_and_alignment`: valid 0,0,1024,720 passes; odd width, width below glyph height, negative origin, x+width > video width, and canvas larger than max all fail with `InvalidRect`.
  - `test_osd_is_send`: `fn assert_send<T: Send>() {}; assert_send::<Osd>();`.
- [ ] **Step 2: Implement `session.rs`:**
  - Per channel state stores `video: Resolution`, `canvas: Option<CanvasBuffers>` where `CanvasBuffers { width: u32, height: u32, bitmap: IonBuffer, dma: IonBuffer }`, and `x: i32`, `y: i32`.
  - `Osd::open`: validate nonzero resolutions; `IspDevice::open()`; send `user_param::color_table(&DEFAULT_COLOR_TABLE)`; initialize style default; store font and channel states. Map errors to `OsdError::Isp`/`Ion`/`Io` as designed.
  - `channel_dims` uses `channel_canvas_max`.
  - `set_rect`: validate via `validate_rect`; if dimensions unchanged, update x/y and return. Otherwise allocate `bitmap = pool.alloc(width*height/2)` and `dma = pool.alloc(width*height)`; send `osd_mem(channel, dma.phys(), width*height)`; on success replace state, on error drop the new buffers and keep old state.
  - `draw_str`: require configured canvas; construct `Canvas` over `bitmap.bytes_mut()`; call `draw_str` with the channel glyph height; send `osd_context(channel, bitmap.phys(), width,height,x,y, internal_alpha, 1)`.
  - `clear`: require canvas; use `Canvas::clear`; send context.
  - `set_enabled(false)`: send `osd_disabled(channel)`. `set_enabled(true)`: require canvas and send the current context (alpha from style, enable 1).
  - `set_style`: `style.validate()` then store.
  - `Drop`: best-effort `osd_disabled` for both channels; buffers drop with `Osd`.
- [ ] **Step 3: Run host tests and commit.**
  - Run `"$CARGO" fmt -p anyka-sdk && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk osd::`; expect pass.
  - Commit: `git add cross-compile/anyka-sdk/src/osd && git commit -m "feat(anyka-sdk): add ION-backed OSD session"`.

## Task 4: `osd_probe` example and host/ARM gates

**Files:**
- Create: `cross-compile/anyka-sdk/examples/osd_probe.rs`

**Interfaces:**
- Consumes: `anyka_sdk::osd::{Font, Osd, OsdChannel, OsdStyle}`, `SensorCfg`, `IonPool`, `Vi`, `ChannelAttr`.
- Produces: command `osd_probe [sensor-config] [output-prefix] [frames]` (defaults `/data/sensor`, `/tmp/osd_probe`, `25`).

- [ ] **Step 1: Implement `examples/osd_probe.rs`:**
  - Parse optional args; load `SensorCfg::load(Path::new(...))?`; open `IonPool::new()?`; record `capacity` and `baseline = free_bytes()`.
  - Open `Vi::open(&cfg, pool.clone())?`, query sensor resolution (require at least 1280x720, same as VENC probe), set channel attr main 1280x720/sub 640x360, call `capture_on()`.
  - Load font `/usr/local/ak_font_16.bin` with size 16; `Osd::open(pool.clone(), font, main_res, sub_res)?`; print channel dims; set style foreground 1/background 2/edge 2/alpha 80; for both channels set full-frame rect (0,0, dims.width, dims.height).
  - Draw static label `"OSD PROBE"` at upper-left (x=glyph_height, y=0) and timestamp `"2027-01-02 00:00:00"` at lower-right (compute x from glyph advance and dims.width, y=dims.height-glyph_height) on both channels. Use a small helper converting ASCII bytes to `Vec<u16>` with bounds/clamp.
  - Capture helper: discard 2 frames after an OSD change, then capture one frame, write `frame.main()` to `<prefix>-main-<label>.i420` and `frame.sub()` to `<prefix>-sub-<label>.i420`; print sequence/timestamp/bytes. Save labels `on` (initial draw), `update` (redraw timestamp changed to `...00:00:01`), `off` (`set_enabled(false)` both channels), and `reenable` (`set_enabled(true)` then redraw/update).
  - Print ION free/capacity after OSD open, after rect set, after drop; at end drop OSD and VI, then `let free = pool.free_bytes();` print it and return failure if `free != baseline`.
  - Keep all frame leases dropped promptly; no `unwrap`/`expect` in non-test paths (return errors with context).
- [ ] **Step 2: Build and run package gates.**
  - Run host example build: `"$CARGO" build --target x86_64-unknown-linux-gnu -p anyka-sdk --example osd_probe`.
  - Run full host gates: `"$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk`, `"$CARGO" clippy --target x86_64-unknown-linux-gnu -p anyka-sdk --all-targets -- -D warnings`, `"$CARGO" fmt -p anyka-sdk --check`, `RUSTDOCFLAGS="-D warnings" "$CARGO" doc --target x86_64-unknown-linux-gnu -p anyka-sdk --no-deps`.
  - Build ARM release: `"$CARGO" build --release -p anyka-sdk --target armv5te-unknown-linux-uclibceabi --lib --example osd_probe`.
  - Commit: `git add cross-compile/anyka-sdk/examples/osd_probe.rs && git commit -m "feat(anyka-sdk): add OSD camera probe"`.
- [ ] **Step 3: Stop and report.** Do not upload or run the probe on the camera; Task 5 is owner-run. Report changed files, commit hashes, test counts, and any deviations.

## Task 5: Camera validation, outcome, and final gates (parent-run owner task)

**Files:**
- Modify: `docs/plans/2027-01-02-anyka-sdk-osd-design.md` (add `## Implementation outcome`)
- Possibly modify: `docs/reference/anyka-codec-deep-dive.md` (OSD hardware evidence)

- [ ] After Tasks 1-4 pass and parent reviews the diff, build/upload the ARM `osd_probe`, stop `vendor-daemon` via `/tmp/supctl`, run `osd_probe /data/sensor /tmp/osd_probe 25`, download the raw I420 files, convert with ffmpeg, and verify static label + timestamp on main and sub, updated text, disabled, and re-enabled frames.
- [ ] Confirm ION free returns to baseline, restore `vendor-daemon`, and verify diagnostics/health.
- [ ] Record measured results and deviations in the design outcome, run the full gates, commit, review, and push the branch.

