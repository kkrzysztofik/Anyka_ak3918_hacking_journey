# Anyka vendor libraries behind vendor-daemon — reverse-engineering findings

Date: 2026-12-31
Status: initial reverse-engineering pass plus codec/VI deep dive; ABI details remain to verify; no implementation started
Scope: the SDK libraries named by the linker in `cross-compile/vendor-daemon/Makefile`.
Deep dive: `docs/reference/anyka-codec-deep-dive.md`.

## Method

Findings below come from the shipped `.so` files in
`cross-compile/vendor-daemon/lib/`, not only from vendor source. Two vendor source
trees are present and useful, but neither is the exact source of the shipped
binaries:

- `cross-compile/anyka_reference/platform/` is the older platform tree.
- `cross-compile/anyka_reference/component/UVC_check_sensor/platform/` is a newer
  tree and uses the hardware encoder (`VideoStream_Enc_*`).
- `cross-compile/anyka_reference/component/ispsdk_lib/` and `component/ispdrv_lib/`
  cover the ISP.
- `cross-compile/anyka_reference/platform/uiolib/` covers UIO/ION.

Symbol and dependency checks used `nm -D`, `readelf` and the shipped objects in
`cross-compile/vendor-daemon/build/`. Key functions were decompiled with REA
(Ghidra) to confirm the shipped behaviour where the source disagrees.

## What is linked, and what is actually used

The daemon links 18 libraries directly. Symbol resolution from the daemon objects
and the reachable libraries gives a different picture:

### Reachable libraries

| Library | Shipped | Reference source | Role | Treatment |
|---|---|---|---|---|
| `libplat_common` | V2.1.05 | platform V1.0.01 | time/error/log/ring helpers | Rust std + logging/error types |
| `libplat_thread` | V2.0.00 | platform V1.1.00 | pthread wrappers | std threads plus targeted pthread attrs |
| `libakuio` | V3.1.01 | `platform/uiolib` | ION pmem, UIO register maps, IRQ | port the used subset |
| `libakispsdk` | ioctl wrapper | `component/ispsdk_lib` V3.1.02 | opens `/dev/isp_char`, one ioctl per API | direct Rust ioctls |
| `libplat_vi` | V2.3.01 | platform V1.0.05; UVC V2.0.00 | sensor config, V4L2 capture, ISP/VI state, frames | port; shipped binary is the truth |
| `libplat_vpss` | V2.1.03 | platform V1.2.1 | ISP wrappers, OSD/mask/motion wrappers | port the used subset |
| `libmpi_venc` | V2.2.06 | platform V1.0.11 (software encoder); UVC V2.0.12 (hardware encoder) | capture/encode orchestration, stream queue | port orchestration; use the pure-Rust H.264 backend (FFI fallback only) |
| `libmpi_osd` | V1.1.03 | platform V1.1.03 matches | OSD drawing/font/DMA memory | port |
| `libplat_ai` | V2.5.03 | platform V1.3.06 | microphone PCM capture | port PCM path; avoid filter where possible |
| `libplat_ao` | V1.2.02 | platform V1.2.02 matches | speaker PCM playback | port |
| `libmpi_aenc` | V2.2.12 | platform V1.1.09; UVC V2.1.03 | AAC encode stream wrapper | port wrapper; use the fixed-point AAC-LC encoder in `anyka-sdk::audio::aac` |
| `libakstreamenc` | V1.10.07 | no source; UVC header V1.9.18 | hardware H.264/JPEG encoder + bitstream | replace with public Hantro 8290 stack; FFI fallback |
| `libakaudiocodec` | V1.16.00 | no source; UVC header V1.15.00 | audio codec pack | vendored fixed-point `vo-aacenc` now backs `anyka-sdk::audio::aac`; FFI remains the fallback until low-bitrate quality matches the vendor |
| `libplat_ipcsrv` | — | platform | SDK diagnostic command server | drop; daemon never starts a server |
| `libakaudiofilter` | V1.13.09 | no source | AEC/NR/AGC/resampler/ASLC/EQ | drop; shipped AI opens it only when resampling is enabled, which the daemon disables |

Fifteen libraries are reachable by symbol reference. `libplat_ipcsrv` serves only
the unused diagnostic server, and `libakaudiofilter` is not opened on the
daemon's disabled-filter path. The functional target is the other 13.

Some version strings match entries in `docs/reference/juan-flash-dump.md` where
they overlap; matching a version string is not proof of byte identity.

### Linked but unreachable from the daemon

These are named by `LDFLAGS` but no daemon object or reachable SDK library
references any of their exports:

| Library | Exports | Note |
|---|---:|---|
| `libakv_encode` | 591 | software encoder library; the shipped `libmpi_venc` does not call it |
| `libplat_drv` | 34 | IR/PTZ/key/watchdog driver wrappers; the daemon does not use them |
| `libplat_venc_cb` | 28 | unused by the reachable graph |

`libmpi_venc` imports `VideoStream_Enc_*` and `MJPEG_Enc_qlevel` from
`libakstreamenc`, not `AKV_Encoder_*` from `libakv_encode`. That is the single
most important generation difference in this set.

### Direct call surface

The daemon calls 71 vendor symbols in 9 libraries:

| Library | Symbols | Used for |
|---|---:|---|
| `libplat_vi` | 11 | open/match sensor/channel/capture; ISP luminance stats |
| `libplat_vpss` | 3 | ISP AE queries and effect set |
| `libmpi_venc` | 12 | open/request/get/release/cancel stream; RC, GOP, I-frame, method |
| `libmpi_osd` | 10 | OSD init/draw/rect/colour/destroy |
| `libplat_ai` | 10 | PCM capture, source, AEC/NR/AGC/resample toggles |
| `libplat_ao` | 9 | PCM playback, speaker, volume, status |
| `libmpi_aenc` | 7 | AAC open/close/attr/stream |
| `libakispsdk` | 5 | BLC and MWB get/set, WB type |
| `libplat_common` | 4 | error number/string, SDK log levels |

Everything else is internal to the wrappers or comes from libc. The daemon
reaches the SDK through this small surface; a Rust replacement does not need
the full exported API of each library.

### Daemon-side policies that must survive the port

These are in `src/` and are load-bearing even though they are not SDK internals:

- ISP SDK initialisation happens inside `ak_vi_open`. The daemon's direct
  `AK_ISP_*` calls in `handlers_isp.c` rely on that ordering.
- After `ak_venc_open`, the daemon disables scene-change GOP override
  (`set_check_scene(0)`), enables `METHOD_ISIZE_CTRL`, and sets plus reads back the
  GOP length. Scene check otherwise leaves a static scene with one IDR forever;
  the I-size control keeps a keyframe from exceeding the shared-memory ring slot.
- OSD starts from the VI handle, requires the font file, and bounds every rect by
  the channel's max rectangle.
- VENC streams are requested against the VI handle; main and sub encoders share
  the capture service while each has its own stream handle and queue.

## Dependency shape

```text
vendor-daemon
├─ libmpi_venc ─────────────► libakstreamenc  (H.264/JPEG hardware encoder)
│  ├─ libplat_vi ───────────► libakispsdk ───► ioctl(/dev/isp_char)
│  │                        └─ V4L2 /dev/video0 (USERPTR)
│  ├─ libakuio ─────────────► /dev/ion, /dev/uio0
│  └─ libplat_common, libplat_thread
├─ libmpi_osd ──────────────► libplat_vpss ──► libakispsdk
├─ libmpi_aenc ─────────────► libplat_ai ────► ioctl(/dev/akpcm_cdev1)
│                            └─ libakaudiocodec  (AAC)
├─ libplat_ao ──────────────► ioctl(/dev/akpcm_cdev0)
└─ control/frame sockets + shared-memory ring (daemon-owned, not SDK)
```

`libplat_vi` and `libplat_vpss` have a circular dependency: VI calls VPSS OSD
and AE helpers, while VPSS calls VI ISP/config helpers. They should become
modules of one crate, not separate crates.

## Concrete findings

### Video input

- `libplat_vi` opens `/dev/video0` in `isp_vi_open` and uses V4L2 USERPTR, not
  the MMAP path in the older platform source. `get_v4l2_ptr` sets memory type 2
  and uses `VIDIOC_DQBUF`; `isp_vi_capture_on` requests four buffers and
  allocates them as one `akuio_alloc_pmem` block, sliced into four 4 KiB-aligned
  user pointers.
- A buffer size passed by the caller is rounded to 4 KiB pages and multiplied
  by four for the single allocation. This is a large fixed DMA cost on a
  24–36 MB device and must be preserved or measured deliberately.
- `ak_vi_get_frame` keeps a shared frame list with user bitmaps and reference
  counts. Callers must release frames. A Rust port should model frame ownership
  explicitly; copying frames into a per-consumer queue defeats the point.
- `ak_vi_match_sensor` accepts either a config file or a directory; in directory
  mode it scans for `isp_*.conf` and calls `isp_main_match_sensor_cfgfile`.
- `ak_vi_open` registers the device, calls the ISP open/init path, and returns a
  user handle; the device state is shared between users.

### ISP and VPSS

- `libakispsdk` is almost entirely an ioctl wrapper over `/dev/isp_char`; its
  imports are `open`, `ioctl`, `fcntl`, `close`, `printf`, `strerror` and libc.
  So the ISP algorithm is in the kernel driver; the user-space library is
  replaceable with typed Rust ioctl definitions.
- `libplat_vpss` is a thin policy layer over `AK_ISP_*` ioctls plus OSD/mask
  helpers. The OSD setter converts OSD IDs to `AK_ISP_USER_CID_*` and calls
  `Ak_ISP_Set_User_Params`.
- `libplat_vi` imports 94 `AK_ISP_*` symbols, confirming that VI talks to the
  same `/dev/isp_char` interface rather than owning a second ISP stack.

### Hardware encoder orchestration

- `ak_venc_open` initializes `libakstreamenc` with a 0x50-byte callback table
  (`VideoStream_Enc_Init`), allocates 0x50000 bytes of physical memory, then
  calls `VideoStream_Enc_Open`. It keeps an encode-group reference count.
- `VideoStream_Enc_Init` zeroes and copies the 0x50-byte table, fills required
  defaults, and maps `HX280_BASE` at `0x20020000` with length `0x500` through
  the supplied map callback. `libakstreamenc` is therefore a register-level
  hardware driver plus H.264/JPEG bitstream code, not a standalone codec lib.
- `ak_venc_request_stream` creates capture and encode pthreads on first use and
  shares that service for encoders on the same VI handle. The capture/encode
  threads were created with stack size `0x32000` and priority `0x5a`.
- `ak_venc_get_stream` allocates a heap copy of the queued stream and fills the
  caller's `video_stream`; `ak_venc_release_stream` frees that copy. The
  daemon then copies again into its shared-memory ring. Ownership is clear, but
  the current path is at least two copies away from the encoder.
- The hardware encoder library is small enough to wrap (187 dynamic exports).
  The initial plan was to keep it behind FFI, but the public Hantro 8290 stack
  now provides a reuse path: OpenIPC's GPL `ak-venc` kernel driver for
  AK3918EV200 and the MIT userspace `libxmvenc` both implement the same encoder.
  See the deep dive. FFI remains the fallback.

### Audio

- `libplat_ai` and `libplat_ao` talk to `/dev/akpcm_cdev1` and
  `/dev/akpcm_cdev0` with the `akpcm.h` ioctl family (magic `'P'`).
- The daemon's live-audio path opens AI, disables AEC/NR/AGC/resample, encodes
  AAC through `libmpi_aenc`, and reads a list of encoded frames. `libmpi_aenc`
  uses the codec's `_SD_Encode_Open/_SD_Encode/Close/SetFramHeadFlag` API.
- `libplat_ao` is used for event audio. The daemon enables the speaker and
  disables resampling; no filter feature is needed for that path.
- The older platform source's unconditional AI resampler does not exist in
  shipped V2.5.03: `ak_ai_open` does not open the filter, and
  `ak_ai_start_capture` only enters the resample path when its resample switch
  is enabled. The daemon calls `ak_ai_set_resample(...DISABLE)` first, so
  `libakaudiofilter` is not opened. See the deep dive.
- `libakaudiocodec` is a 1.0 MB codec pack with 1136 dynamic exports. The daemon
  only needs AAC encode. AAC encode is software fixed-point code, with no
  hardware AAC path in the SDK/firmware; the codec's only `/dev/mem` use is the
  chip-ID check. `anyka-sdk::audio::aac` now replaces AAC-LC with the vendored
  fixed-point `vo-aacenc` encoder (Apache-2.0) behind the existing API. The
  earlier pure-Rust `rusty_aac` encoder was too slow on ARMv5TE (7.86 s for
  8 s of 8 kHz mono); the integrated fixed-point encoder measured 248/200/280 ms
  of encoder time for 8 kHz mono 8 s, 16 kHz mono 4 s and 48 kHz stereo 1 s on
  the camera. The FFI pack remains the fallback until low-bitrate quality is
  compared with the vendor stream. See the deep dive for the measurements.

### Diagnostic IPC, stubs, and dead weight

- The daemon never calls `ak_cmd_server_register`; the SDK's command server is
  not part of the running design. Some libraries still import registration
  helpers from `libplat_ipcsrv`, and `libmpi_osd`/`libplat_ao` need an old
  `ak_cmd_register_module` pair that the shipped `libplat_ipcsrv` does not
  export. `osd_ipcsrv_stubs.c` supplies no-op replacements.
- A Rust port can omit the diagnostic registration entirely instead of carrying
  the stub or the command server.
- `libakv_encode`, `libplat_drv`, and `libplat_venc_cb` are unused and can be
  removed from the daemon payload once the Rust daemon is the default.

## Source-versus-binary mismatches that matter

- Porting the platform `libmpi_venc` source directly would use the software
  encoder API (`AKV_Encoder_*`) and miss the shipped hardware path.
- The platform `libplat_vi` source uses an MMAP-style V4L2 setup; the shipped
  binary uses USERPTR with four pmem-backed buffers.
- `libplat_vi` V2.3.01 delegates the ISP to `libakispsdk`; the old source has
  more ISP code inside the library.
- The shipped `libmpi_osd` and `libplat_ao` version strings match the platform
  source, but binary behaviour still needs to be checked by tests.
- V1.10.07 of `libakstreamenc` is newer than the 1.9.18 header in the UVC tree.
  Treat every struct offset and ABI detail as unverified until tested.

## Codec hashes for this port

These are the current shipped files in `cross-compile/vendor-daemon/lib/`:

| File | SHA-256 |
|---|---|
| `libakstreamenc.so` | `b36db60d1f795446d3951f78ae9e5e1100abfd409e4b96e307cdc920151aadd2` |
| `libakaudiocodec.so` | `e77c4e6579ac18274037887552b26ab3119d28e4a357ad9b49943de97ff4ac94` |

## Reproduction

Symbol and dependency checks:

```bash
cd cross-compile/vendor-daemon
nm -D --defined-only lib/libmpi_venc.so | grep -E 'ak_venc_|VideoStream_Enc_'
nm -D --undefined-only lib/libmpi_venc.so | grep -E 'VideoStream_Enc_|AKV_Encoder_'
for f in lib/*.so; do strings -a "$f" | grep -E 'libplat|libmpi|Encoder Lib|AudioCodec'; done
```

Representative decompiled entry points (REA/Ghidra):

- `libplat_vi`: `ak_vi_match_sensor`, `ak_vi_open`, `ak_vi_get_frame`, `isp_vi_open`, `isp_vi_capture_on`, `get_v4l2_ptr`.
- `libmpi_venc`: `ak_venc_open`, `ak_venc_request_stream`, `ak_venc_get_stream`, `ak_venc_close`.
- `libakstreamenc`: `VideoStream_Enc_Init` and the `VideoStream_Enc_*` family.

## Still to verify on hardware

- On-target confirmation of the `libakstreamenc` V1.10.07 callback table and
  open/IO struct layout derived in the deep dive (the table itself is mapped;
  struct offsets still need a target-side layout test).
- Exact frame plane/layout, stride, and timestamp units returned by VI.
- OSD and encoder DMA ownership, cache maintenance, and physical alignment.
- Thread priorities, stack sizes, and whether any call blocks indefinitely.
