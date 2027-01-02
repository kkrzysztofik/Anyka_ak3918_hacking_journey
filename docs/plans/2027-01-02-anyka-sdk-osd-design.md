# Anyka SDK OSD drawing and ISP overlay — design

Date: 2027-01-02
Status: accepted for implementation
Parent design: `docs/plans/2026-12-31-anyka-sdk-rust-design.md`
Parent plan: `docs/plans/2026-12-31-anyka-sdk-rust.md` (Phase 4)
Reference evidence: `cross-compile/anyka_reference/platform/libmpi/src/osd/`,
`cross-compile/vendor-daemon/src/handlers_osd.c`,
`cross-compile/vendor-daemon/src/osd_vpss_wrap.c`, and
`cross-compile/anyka_reference/component/ispdrv_lib/ak39_isp2.c`

## Intent

Add the used OSD drawing and ISP overlay path to `anyka-sdk` in safe Rust. The
SDK owns font loading, 4bpp canvas drawing, ION-backed canvas buffers, and the
ISP user-parameter ioctls. It does not depend on `libmpi_osd`, `libplat_ipcsrv`,
or the C daemon. The ONVIF layer keeps its existing policy, timezone handling,
and 1 Hz renderer; this module supplies the hardware drawing surface it needs.

## Goals

- Load the camera's GB2312/ASCII font file and expose the ASCII glyph data used
  by the current ONVIF names and timestamps (the policy layer already rejects
  non-ASCII text).
- Draw glyph strings, clear rectangles, and apply the vendor colour/alpha/edge
  semantics into a 4bpp paletted canvas.
- Own one OSD canvas per video channel, backed by ION buffers, and register it
  with the ISP through `AK_ISP_SET_USER_PARAMS`.
- Match the shipped camera behaviour where needed: one composited OSD plane per
  channel (full-frame canvas), main glyphs are twice the file font height,
  sub glyphs use the file height, and OSD canvas widths are capped at 1024
  (main) and 640 (sub).
- Add an `osd_probe` example that renders a static label and timestamp on both
  channels, captures raw I420 frames for enabled/updated/disabled/re-enabled
  states, and checks ION restoration.
- Validate on the bench camera with the C daemon stopped and restored.

## Non-goals

- Multiple silicon OSD rectangles per channel. The `.198` ISP wrapper and driver
  path composites one OSD plane per channel; logical name/datetime slots share
  the full-frame canvas. The SDK API exposes one canvas per channel.
- GB2312/Unicode glyph support beyond ASCII. The shipped font file contains
  GB2312 data, but the current ONVIF configuration validates ASCII names and
  timestamps; non-ASCII glyph codes are rejected.
- OSD policy, timers, timezone formatting, ONVIF commands, or daemon IPC.
  Those stay in `onvif-rust` / the future Rust daemon.
- Custom colour tables, arbitrary font sizes, or live resizing while a frame is
  being composed. The default 16-entry vendor table and font size 16 are used.
- Cache maintenance syscalls: the shipped `akuio_clean_invalidate_dcache()` is
  empty (`cross-compile/anyka_reference/platform/uiolib/akuio.c`) and
  `libmpi_osd` performs no cache operations. The OSD path matches that contract;
  hardware validation checks for stale pixels.

## Hardware and vendor facts

- **One plane per channel.** `libmpi_osd` requests three rects, but
  `osd_vpss_wrap.c` documents that the camera ISP loses the rect index and
  composites only one OSD plane per video channel. Name and datetime are drawn
  into the same full-frame canvas (rect 0).
- **Canvas caps.** `ak_osd_get_max_rect` caps main width at 1024 and sub width
  at 640; the height remains the channel height.
- **Font file.** `/usr/local/ak_font_16.bin`, font size 16. Each ASCII glyph
  (`code < 0x80`) is `size * size / 16` bytes (16 bytes for size 16), laid out
  row-major with MSB-first bits, 8 pixels wide by 16 pixels high. The first
  `128 * glyph_bytes` bytes are the ASCII values used here. Main channel glyph
  height is `2 * file_size` (32) and sub height is `file_size` (16); ASCII
  advance is half the glyph height. Larger glyphs use nearest-neighbour scaling
  of the source bitmap.
- **Canvas format.** Two pixels per byte: even x is the low nibble, odd x is the
  high nibble. Canvas bytes are `width * height / 2`. A drawing cell writes
  foreground/background palette indices; a one-pixel four-neighbour edge is
  painted with the edge palette index after glyphs are drawn.
- **ISP buffers.** For each channel the vendor allocates a drawing canvas of
  `width * height / 2` bytes and a separate OSD DMA buffer of `width * height`
  bytes (the driver keeps two ping-pong copies of the canvas), then sends:
  1. `AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR` with the default 16 u32 table.
  2. `AK_ISP_USER_CID_SET_MAIN/SUB_CHANNEL_OSD_MEM_ATTR`; the wrapper's
     effective data layout is `[u32 dma_paddr][u32 size]` where `size` is
     `width * height`.
  3. `AK_ISP_USER_CID_SET_MAIN/SUB_CHANNEL_OSD_CONTEXT_ATTR`; the wrapper's
     effective data layout is
     `[u32 bitmap_paddr][u32 width][u32 height][u16 x][u16 y][u16 alpha][u16 enable]`.
  All multi-byte fields are little-endian. `enable=0` clears the channel and
  uses zero payload fields.
- **Alpha.** `OsdStyle.alpha` is 1..=100; the value sent to the ISP is
  `alpha * 15 / 100` (the shipped `ak_osd_set_alpha` transform).
- **ISP ioctl ABI.** `AK_ISP_SET_USER_PARAMS = 0x4004496d`; user-parameter
  structs are 132 bytes (`u32 id`, `[u8; 128] data`). OSD CID constants are
  `0x4005490a` (colour table), `0x4005490b` (main context), `0x4005490c` (sub
  context), `0x4005490d` (main memory), and `0x4005490e` (sub memory), derived
  from `ak_isp_char.h`.

## API

`osd` is a public module in `anyka-sdk`:

```rust
pub enum OsdChannel { Main, Sub }

pub struct OsdStyle {
    pub foreground: u8,
    pub background: u8,
    pub edge: u8,
    pub alpha: u8,
}

pub struct Font { /* private */ }
impl Font {
    pub fn load(path: &Path, size: u16) -> Result<Self, OsdError>;
    pub fn size(&self) -> u16;
}

pub struct Osd { /* private */ }
impl Osd {
    pub fn open(pool: IonPool, font: Font, vi: &Vi) -> Result<Self, OsdError>;
    pub fn channel_dims(&self, channel: OsdChannel) -> Resolution;
    pub fn set_style(&mut self, style: OsdStyle) -> Result<(), OsdError>;
    pub fn set_rect(&mut self, channel: OsdChannel, x: i32, y: i32,
        width: u32, height: u32) -> Result<(), OsdError>;
    pub fn draw_str(&mut self, channel: OsdChannel, x: i32, y: i32,
        glyphs: &[u16]) -> Result<(), OsdError>;
    pub fn clear(&mut self, channel: OsdChannel, x: i32, y: i32,
        width: u32, height: u32) -> Result<(), OsdError>;
    pub fn set_enabled(&mut self, channel: OsdChannel, enabled: bool)
        -> Result<(), OsdError>;
}
```

`OsdError` uses `thiserror` and covers I/O, ISP, VI, ION, invalid font,
unsupported glyph, invalid style, invalid rectangle, missing canvas,
out-of-bounds drawing, invalid glyph count, and a second OSD session.
`OsdStyle::default()` is foreground `1`, background `2`, edge `2`, alpha `80`,
matching the current ONVIF defaults.

```rust
pub(crate) struct IspUserParam { pub id: u32, pub data: [u8; 128] }
impl IspDevice {
    pub(crate) fn set_user_param(&self, param: &IspUserParam) -> io::Result<()>;
}
```

## Behaviour

- `Osd::open` reads the VI session's normalized main/sub resolutions through
  `Vi::channel_geometry`, claims the process-wide OSD owner, clones the VI
  session's shared `/dev/isp_char` handle, sends the default colour table, and
  initialises style. A second OSD session is rejected with
  `OsdError::AlreadyOpen` until the first drops. It does not allocate canvases.
  OSD and VI therefore use the same open file description, as the vendor path
  does.
- `channel_dims` returns `(min(video_width, 1024), video_height)` for main and
  `(min(video_width, 640), video_height)` for sub. These are the maximum canvas
  dimensions and match `ak_osd_get_max_rect`.
- `set_rect` validates `x >= 0`, `y >= 0`, positive even width/height at least
  the channel glyph height, canvas dimensions no larger than `channel_dims`, and
  `x + width <= video_width`, `y + height <= video_height`.
  If the dimensions changed, any existing channel context is disabled before
  the new bitmap (`width*height/2`) and DMA ping-pong buffer (`width*height`)
  are registered via the channel MEM attr; on success the new buffers replace
  the old state. The new bitmap is zeroed before publication, matching the
  vendor `request_osd_mem`. A failed allocation or disable leaves the old
  canvas active; a failed MEM after disabling leaves the old canvas allocated
  but disabled until the next draw or enable.
  If dimensions are unchanged, only update x/y (no allocation or MEM ioctl).
- `draw_str` requires a configured canvas, 1..=128 ASCII glyphs (`< 0x80`),
  `x >= 0`, `x < canvas_width`, and `y + glyph_height <= canvas_height`. It
  draws foreground/background pixels for each glyph using the packed MSB-first
  font bits (continuous rows, no byte padding), stopping before a glyph that
  would cross the right edge. If no glyph fits, it returns `OsdError::OutOfBounds`
  without touching the canvas. It then resets the one-pixel halo around the
  drawn cells to the background, computes edge destinations from the unchanged
  foreground pixels (so `edge == foreground` cannot cascade), paints the edge,
  and sends the channel context attr with `enable=1` and the current alpha.
  Non-ASCII or empty glyph lists are rejected before touching the canvas.
  Drawing re-enables a disabled channel; removed trailing cells require
  `clear` or space padding.
- `clear` requires a configured canvas and an origin inside it; zeroes the
  requested rectangle (clamped to the canvas, nibble-aligned when x/width are
  odd), then sends the context attr. It re-enables a disabled channel.
- `set_enabled(false)` sends a zeroed channel context attr (`enable=0`);
  `set_enabled(true)` requires a canvas and re-sends its context attr. Callers
  that need a channel to stay off must disable it again after any draw/clear.
- `set_style` validates palette indices 0..=15 and alpha 1..=100 and stores the
  style. Like the vendor API, existing canvas pixels keep their old indices;
  the next draw or enable uses the new style/alpha.
- `Drop` best-effort disables both channels and releases the ION buffers. The
  capture stream must still be active: the ISP applies OSD context updates
  from the frame interrupt, so disabling after capture stops can block in the
  driver. The process-wide OSD owner is released last.

## Testing

Host tests cover:

- ISP user-param IDs and exact 132-byte/field-offset serialization.
- Font loading from a synthetic ASCII table, truncated/wrong-size rejection,
  glyph lookup, and main/sub glyph heights and advance.
- Canvas drawing/nibble order, foreground/background/edge pixels, odd origins,
  right-edge clipping, no-fit rejection, 2x main-channel scaling, packed 24px
  font rows, stale-outline clearing, `edge == foreground` non-cascade,
  out-of-bounds y rejection, glyph count/ASCII rejection, and clear rectangle
  clamping.
- Style bounds and default; `channel_dims` caps; pure rectangle validation;
  exclusive OSD ownership.
- `Send` assertions for `Osd`/`Font` where applicable.

`osd_probe` is the hardware test: it prints ION usage, writes raw I420 frames
for `on`, `update`, `off`, and `reenable` on both channels, and fails on any
ION leak.

## Hardware validation

Build `osd_probe` for ARM, upload it with the existing camera tooling, stop
`vendor-daemon` through `/tmp/supctl`, run:
`osd_probe /data/sensor /tmp/osd_probe 25`.
Convert the raw I420 outputs to PNG with ffmpeg and verify the static label and
timestamp are visible on both main and sub; the `update` frame differs only in
the changed text; `off` has no overlay; `reenable` restores it. Confirm ION
free equals the pre-open baseline after dropping the OSD and VI. Restore
`vendor-daemon` and check the camera diagnostics.

## Risks and mitigations

- **ISP handle ownership.** OSD uses the VI session's shared `/dev/isp_char`
  handle; the initial separate open was replaced because repeated-session
  behaviour was unreliable and the vendor path uses the VI handle's ISP
  session. A process-wide owner rejects a second `Osd` until the first drops,
  and the probe keeps capture active until the OSD session is dropped.
- **Wrong user-param data layout.** The vendor wrapper rewrites the start of
  `AK_ISP_USER_PARAM`; the serializers pin the layout in host tests and the
  probe is the oracle.
- **Memory pressure** (24 MB): two channels need at most ~1.73 MB of ION
  buffers; the probe checks baseline restoration.
- **Alpha/palette mismatch** can make text hard to see; probe uses the vendor
  defaults and a visible style, and hardware frames are inspected visually.
- **Font file variability**: only ASCII glyphs are used; malformed/truncated
  files fail loudly at `Font::load`.

## Implementation outcome

Implemented on `feat/anyka-sdk-osd` by Strata qwen4 (`b5b0c803`, `1e0ae98b`,
`2b950539`, `4383a538`), with parent review fixes in `6cbcb064` and
`13d4bf36`. Final host gates: 217 `anyka-sdk` tests, `fmt --check`,
`clippy --all-targets -D warnings`, rustdoc `-D warnings`, and the ARM release
library plus `osd_probe` all clean.

Deviations from the plan/design:

- `Osd::open` takes `pool`, `font`, and `&Vi`; it reads the VI session's
  normalized main/sub geometry with `Vi::channel_geometry`, claims a
  process-wide OSD owner, and clones the VI session's shared `/dev/isp_char`
  handle. A second OSD session fails with `OsdError::AlreadyOpen`. The initial
  separate ISP open and caller-supplied resolutions were removed after review.
- `channel_dims` is infallible and returns `Resolution` directly.
- `set_rect` zeroes the new bitmap before publication. When resizing an existing
  canvas it disables the old channel context before registering the new MEM
  attribute and swapping buffers; a failed MEM leaves the old canvas allocated
  but disabled until the next draw or enable.
- The context attribute's `x`/`y` carry the `set_rect` position (vendor
  `draw_osd` `start_xpos`/`start_ypos`); `draw_str` `x`/`y` are canvas-internal
  offsets.
- `draw_str` indexes packed font rows by absolute source bit
  (`src_y * source_width + src_x`), supporting sizes such as 24 whose rows are
  not byte-aligned. It clears the one-pixel halo before edge painting and
  computes edge destinations from unchanged foreground rows, so redrawing at
  the same origin removes stale outline pixels and `edge == foreground` does
  not cascade. A string with no glyph fitting before the right edge returns
  `OutOfBounds` without touching the canvas.
- The OSD session must be dropped while capture is still active: a disable
  ioctl after stopping capture can block waiting for a frame interrupt. The
  probe drops OSD before VI.
- `frames` is the number of frames captured per OSD state after discarding two;
  the last captured frame is written so ISP compositing has settled. Default is
  25. The probe timeout is 15 s because low-light auto-exposure on the bench
  camera ran at roughly 1.3-1.4 fps; the earlier 5 s timeout produced false
  failures.
- The `reenable` state now captures after only `set_enabled(true)`, with no
  redraw, so it verifies the enable path itself.
- The initial `Osd::dma_phys` debug accessor was removed; the DMA allocation
  remains held by the session as `_dma`.
- `draw_str`/`clear` re-enable a disabled channel and `OsdStyle.alpha` is
  documented as more transparent at larger values (vendor
  `CRYSTAL_CLEAR_ALPHA = 15`).
- Strata's task commits also carry gate-only fixes: `is_multiple_of` parity
  checks, a collapsible let-chain, `#[allow(clippy::too_many_arguments)]` on
  the vendor-ABI `osd_context` serializer, validated `as` casts where the
  vendored core lacks `From` conversions, and a manual `Default` for the
  128-byte payload array. `Font` is not `Clone`; the probe reads glyph metrics
  before moving it into `Osd::open`.

Review findings (Claude Code, CodeRabbit, and Copilot) were addressed as above;
no Critical issue was reported. Host `clear` testing is still the only public
method without direct hardware coverage; the probe does not call it.

Hardware validation (2027-01-02, `192.168.2.198`):

- Uploaded the final ARM binary as `/tmp/osd_review` (420,860 bytes, md5
  `9311d192ad1be3ec29a7189d9c42617f`) and ran
  `/tmp/osd_review /data/sensor /tmp/osd_review 25` with `vendor-daemon`
  disabled: exit 0. Raw I420 frames were captured for `on`, `update`, `off`,
  and `reenable` on main (1280x720) and sub (640x360).
- Converted the frames with ffmpeg and inspected them: `on` shows `OSD PROBE`
  at top-left and `2027-01-02 00:00:00` at lower right on both channels;
  `update` shows `00:00:01`; `off` has no overlay; `reenable` restores label and
  timestamp from the existing canvas with no redraw.
- ION free went from 25,165,824 bytes before the session to 10,803,712 after
  `set_rect` and back to 25,165,824 after the OSD and VI were dropped.
- A consecutive second session (`frames = 10`) also exited 0 with all four
  states and returned ION to baseline, confirming the exclusive owner releases
  on drop.
- `vendor-daemon` was re-enabled through the supervisor; all three sockets
  returned and `/api/diagnostics` reported `status: healthy`,
  `degraded_services: []`, and a healthy stream (8 ms frame age).
- Evidence logs and frames are under
  `.superpowers/sdd/2027-01-02-anyka-sdk-osd/` (untracked), including
  `pr-fix-hardware.md`, `pr-fix-probe.log`, `pr-fix-consecutive.log`, and
  `osd_review-*` frames/hashes.

The implementation plan `docs/plans/2027-01-02-anyka-sdk-osd.md` is still
present and awaits retirement; deleting it requires explicit written permission
under repository rule 1.
