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
    pub fn open(pool: IonPool, font: Font, main: Resolution, sub: Resolution,
        vi: &Vi)
        -> Result<Self, OsdError>;
    pub fn channel_dims(&self, channel: OsdChannel) -> Result<Resolution, OsdError>;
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

`OsdError` uses `thiserror` and covers I/O, ISP, ION, invalid font, unsupported
glyph, invalid style, invalid rectangle, missing canvas, out-of-bounds drawing,
and invalid glyph count. `OsdStyle::default()` is foreground `1`, background
`2`, edge `2`, alpha `80`, matching the current ONVIF defaults.

```rust
pub(crate) struct IspUserParam { pub id: u32, pub data: [u8; 128] }
impl IspDevice {
    pub(crate) fn set_user_param(&self, param: &IspUserParam) -> io::Result<()>;
}
```

## Behaviour

- `Osd::open` stores the video resolutions, clones the VI session's shared
  `/dev/isp_char` handle, sends the default colour table, and initialises
  style. It does not allocate canvases. OSD and VI therefore use the same open
  file description, as the vendor path does.
- `channel_dims` returns `(min(video_width, 1024), video_height)` for main and
  `(min(video_width, 640), video_height)` for sub. These are the maximum canvas
  dimensions and match `ak_osd_get_max_rect`.
- `set_rect` validates `x >= 0`, `y >= 0`, positive even width/height at least
  the channel glyph height, canvas dimensions no larger than `channel_dims`, and
  `x + width <= video_width`, `y + height <= video_height`.
  If the dimensions changed, allocate the new bitmap (`width*height/2`) and DMA
  ping-pong buffer (`width*height`) from the pool, then send the channel's MEM
  attr; on success replace the old buffers, otherwise keep the old state.
  The new bitmap is zeroed before it is published, matching the vendor
  `request_osd_mem`.
  If dimensions are unchanged, only update x/y (no allocation or MEM ioctl).
- `draw_str` requires a configured canvas, 1..=128 ASCII glyphs (`< 0x80`),
  `x >= 0`, `x < canvas_width`, and `y + glyph_height <= canvas_height`. It
  draws foreground/background pixels for each glyph (clipping/stopping before a
  glyph that would cross the right edge, matching vendor behaviour), then draws
  the one-pixel edge around front pixels, then sends the channel context attr
  with `enable=1` and the current alpha. Non-ASCII or empty glyph lists are
  rejected before touching the canvas.
- `clear` requires a configured canvas and an origin inside it; zeroes the
  requested rectangle (clamped to the canvas, nibble-aligned when x/width are
  odd), then sends the context attr.
- `set_enabled(false)` sends a zeroed channel context attr (`enable=0`);
  `set_enabled(true)` requires a canvas and re-sends its context attr.
- `set_style` validates palette indices 0..=15 and alpha 1..=100 and stores the
  style. Like the vendor API, existing canvas pixels keep their old indices;
  the next draw or enable uses the new style/alpha.
- `Drop` best-effort disables both channels and releases the ION buffers. The
  capture stream must still be active: the ISP applies OSD context updates
  from the frame interrupt, so disabling after capture stops can block in the
  driver.

## Testing

Host tests cover:

- ISP user-param IDs and exact 132-byte/field-offset serialization.
- Font loading from a synthetic ASCII table, truncated/wrong-size rejection,
  glyph lookup, and main/sub glyph heights and advance.
- Canvas drawing/nibble order, foreground/background/edge pixels, odd origins,
  right-edge clipping, out-of-bounds y rejection, glyph count/ASCII rejection,
  and clear rectangle clamping.
- Style bounds and default; `channel_dims` caps; pure rectangle validation.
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
  session. The probe keeps capture active until the OSD session is dropped.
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
`2b950539`, `4383a538`) with parent review fixes in `6cbcb064`. Final host
gates: 212 `anyka-sdk` tests, `fmt --check`, `clippy --all-targets -D warnings`,
rustdoc `-D warnings`, and the ARM release library plus `osd_probe` all clean.

Deviations from the plan/design:

- `Osd::open` takes `&Vi` and clones the VI session's shared `/dev/isp_char`
  handle instead of opening a second file description. The original separate
  open was replaced after repeated-session hardware behaviour was unreliable;
  sharing the handle matches the vendor OSD path.
- The context attribute's `x`/`y` carry the `set_rect` position (vendor
  `draw_osd` `start_xpos`/`start_ypos`); `draw_str` `x`/`y` are canvas-internal
  offsets.
- `set_rect` zeroes the new bitmap before publishing it, matching vendor
  `request_osd_mem`.
- The OSD session must be dropped while capture is still active: a disable
  ioctl after stopping capture can block waiting for a frame interrupt. The
  probe drops OSD before VI.
- `frames` is the number of frames captured per OSD state after discarding two;
  the last captured frame is written so ISP compositing has settled. Default
  is 25.
- The probe's per-frame timeout is 15 s. Low-light auto-exposure on the bench
  camera ran at roughly 1.3–1.4 fps, and the earlier 5 s timeout produced
  false failures.
- The initial `Osd::dma_phys` debug accessor was removed; the DMA allocation
  remains held by the session as `_dma`.
- Strata's task commits also carry gate-only fixes: `is_multiple_of` parity
  checks, a collapsible let-chain, `#[allow(clippy::too_many_arguments)]` on
  the vendor-ABI `osd_context` serializer, validated `as` casts where the
  vendored core lacks `From` conversions, and a manual `Default` for the
  128-byte payload array. `Font` is not `Clone`; the probe reads glyph metrics
  before moving it into `Osd::open`.

Hardware validation (2027-01-02, `192.168.2.198`):

- Uploaded the final ARM binary as `/tmp/osd_final` (416,764 bytes, md5
  `21f3a1d3895d7e3290f8afa94d7ffa6d`) and ran
  `/tmp/osd_final /data/sensor /tmp/osd_final 25` with `vendor-daemon` disabled:
  exit 0. Raw I420 frames were captured for `on`, `update`, `off`, and
  `reenable` on main (1280x720) and sub (640x360).
- Converted the frames with ffmpeg and inspected them: `on` shows `OSD PROBE`
  at top-left and `2027-01-02 00:00:00` at lower right on both channels;
  `update` shows `00:00:01`; `off` has no overlay; `reenable` restores the
  label and timestamp.
- ION free went from 25,165,824 bytes before the session to 10,803,712 after
  `set_rect` and back to 25,165,824 after the OSD and VI were dropped.
- A consecutive second session (`frames = 10`) also exited 0 with all four
  states and returned ION to 25,165,824.
- `vendor-daemon` was re-enabled through the supervisor; all three sockets
  returned and `/api/diagnostics` reported `status: healthy`,
  `degraded_services: []`, and a healthy stream.
- Evidence logs and frames are under
  `.superpowers/sdd/2027-01-02-anyka-sdk-osd/` (untracked).

The implementation plan `docs/plans/2027-01-02-anyka-sdk-osd.md` is still present
and awaits retirement; deleting it requires explicit written permission under
repository rule 1.
