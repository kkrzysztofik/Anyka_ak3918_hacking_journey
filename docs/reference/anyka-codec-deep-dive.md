# Deep dive: the hard Anyka libraries

Date: 2026-12-31
Companion: `docs/reference/anyka-sdk-inventory.md`
Status: binary analysis plus H.264/AAC Rust implementation in `anyka-sdk`

## Verdict

| Component | Shipped | What it is | Rust replacement verdict |
|---|---|---|---|
| `libakstreamenc` | V1.10.07 | full H.264/JPEG encoder + HX280 ASIC controller | replace with a public Hantro 8290 implementation; FFI is the fallback |
| `libakaudiocodec` | V1.16.00 | 1 MB codec pack; daemon needs only AAC-LC encode | vendored fixed-point `vo-aacenc` backs `anyka-sdk::audio::aac`; FFI remains the fallback until low-bitrate quality matches the vendor |
| `libplat_vi` + `libakispsdk` | V2.3.01 / ioctl wrapper | V4L2 capture, sensor/ISP setup, 94 ISP ioctl wrappers | port to Rust; the surface is wide but mechanical |
| `libplat_ai` / `libplat_ao` | V2.5.03 / V1.2.02 | PCM devices plus optional filter | port PCM; drop `libakaudiofilter` for the daemon's disabled-filter configuration |

## What the Rust tree currently supplies

At the initial review the `cross-compile` workspace had no H.264 or AAC encoder
and no codec crate in `Cargo.lock`. The new `anyka-sdk` crate now supplies both
backends; the older libraries below still only parse, packetize, or exercise
the vendor daemon:

- `streaming-lib/src/codec/h264/{sps.rs,pps.rs}` parse SPS/PPS; the SPS/PPS
  writers are `#[cfg(test)]` test builders, not a frame encoder.
- `streaming-lib/src/container/flv/mpeg4_aac.rs` parses/builds ADTS and
  AudioSpecificConfig metadata; `rtp_aac.rs` and `rtp_h264.rs` only packetize.
- `streaming-lib/src/validation/{h264_file_reader.rs,aac_file_reader.rs}` read
  existing files; `onvif-rust/tests/fixtures/generate_test_*.rs` write synthetic
  ADTS/Annex-B test data, not encoded audio/video.
- `onvif-rust/src/platform/anyka/{video_encoder.rs,audio_encoder.rs}` are IPC/SDK
  clients for the vendor daemon, not encoders.
- The only codec-adjacent external tool was host-side `ffmpeg-sidecar` in
  `validation/rust`, used to validate streams, not to encode on the camera.

So the statement that the repo already contains most of H.264/AAC is not true for
this checkout. If a separate Rust base supplies complete encoders, that is a
different starting point: it would remove the codec-FFI need but still require
ARMv5TE performance/quality validation and integration, and it would be a
software encoder (not HX280 hardware unless the HX280 interface is also
implemented).

## `libakstreamenc` — the hard hardware encoder

### Size and shape

- File is 190 KB; `.text` is 109,472 bytes with 305 code symbols; `.rodata`
  is 36,216 bytes. It is not stripped, so internal function names survive.
  By symbol name there are 74 H264-prefixed functions, 37 JPEG functions, and
  37 ASIC/EWL functions; the rest are API, rate-control, and support code.
- Three layers sit inside one library:
  1. `VideoStream_Enc_*` — the stream-facing API used by `libmpi_venc`.
  2. `VideoEncoder_*` / `_AKVD_*` — codec selection and instance lifecycle.
  3. `EncAsic*` / `EWL*` — the HX280 ASIC controller and register access.
- Embedded source names show the H.264 implementation is a substantial
  codec, not glue: `H264EncApi.c`, `H264Init.c`, `H264CodeFrame.c`,
  `H264Slice.c`, `H264Cabac.c`, `H264RateControl.c`, `H264SequenceParameterSet.c`,
  `H264PictureParameterSet.c`, `H264Sei.c`, `H264NalUnit.c`, `H264PutBits.c`,
  plus JPEG (`EncJpeg*`, `JpegEnc*`) and ASIC code (`encasiccontroller_v2.c`,
  `encasiccontroller.c`, `ewl.c`).
- CBR and VBR rate-control functions are both present. The daemon opens the
  encoder through `libmpi_venc`, so those modes are reachable even though the
  current configuration uses one path.

### Chosen encoder implementation

- `VideoStream_Enc_Open` accepts type 4 (H.264) or type 7 (JPEG). For H.264 it
  builds a 0xa8-byte configuration structure and calls `VideoEncoder_Open`.
- `VideoEncoder_Open` allocates a 0x130-byte H.264 handle plus a 0x84-byte
  secondary structure, then calls `_AKVD_Enc_Init`. The JPEG path allocates a
  0xc8-byte handle plus the same 0x84-byte structure.
- `_AKVD_Enc_Init` initialises the H.264 encoder, applies rate control, coding
  control, and preprocessing, allocates 0x80 bytes of stream storage, and calls
  `H264EncStrmStart` to produce the initial stream headers.
- The public stream API can drive one or two codec instances in one encode
  call; `_AKVD_Enc_Frame` has an explicit second-instance branch. The daemon's
  `VideoStream_Enc_Encode(handle, NULL, &io, NULL)` path uses one.

### Callback table ABI (V1.10.07)

This is the exact 0x50-byte table the shipped `libmpi_venc` passes to
`VideoStream_Enc_Init`. Offsets are bytes; all values are 32-bit pointers on
this target. Two slots are reserved and zero.

| Offset | Callback | Meaning in the daemon |
|---:|---|---|
| 0x00 | `print_normal` | log/printf |
| 0x04 | `venc_malloc_cb` | general allocator |
| 0x08 | `venc_free_cb` | general free |
| 0x0C | zero | unused |
| 0x10 | `akuio_clean_invalidate_dcache` | cache clean/invalidate |
| 0x14 | zero | unused |
| 0x18 | `ak_enc_delay` | delay in milliseconds |
| 0x1C | `akuio_alloc_pmem` | DMA allocation |
| 0x20 | `akuio_free_pmem` | DMA free |
| 0x24 | `akuio_vaddr2paddr` | virtual to physical |
| 0x28 | `akuio_map_regs` | map ASIC register window |
| 0x2C | `akuio_unmap_regs` | unmap register window |
| 0x30 | `akuio_sysreg_write` | system-register write |
| 0x34 | `enc_hw_lock_cb` | hardware lock |
| 0x38 | `enc_hw_unlock_cb` | hardware unlock |
| 0x3C | `enc_mutex_create` | mutex create |
| 0x40 | `enc_mutex_lock` | mutex lock |
| 0x44 | `enc_mutex_unlock` | mutex unlock |
| 0x48 | `enc_mutex_release` | mutex release |
| 0x4C | `set_gop_cb` | GOP callback |

`VideoStream_Enc_Init` requires non-null callbacks at 0x04, 0x08, 0x18, 0x1C and
0x20. It fills defaults at 0x10 (clean/invalidate) and 0x24–0x38 (DMA/map/reg/
hardware locking) when those are null. The two zero slots at 0x0C and 0x14 are
not defaulted and are zero in the shipped table.

### Hardware boundary

- `VideoStream_Enc_Init` maps `HX280_BASE` at physical `0x20020000`, length
  `0x500`, through callback 0x28. It fails if that mapping fails.
- `EWLReadAsicID` reads base+0x00. `EWLReadAsicConfig` reads base+0xFC and
  decodes a 12-bit ID plus capability bits. `EWLWaitHwRdy` polls base+0x04 for
  bits 0x1fd and clears bit 0 through `EWLWriteReg`.
- `EWLWriteReg` mirrors writes to offset 0x04 into `asic_status`. It writes the
  register word to `HX280_BASE + (offset & ~3)`.
- `EncAsicCheckStatus_V2` maps base+0x04 status bits to internal completion/
  error/timeout outcomes (bits 0x08, 0x10, 0x04, 0x20); the dual-instance path
  in `_AKVD_Enc_Frame` also uses base+0x400–0x430 and waits for bits 0x02 and
  0x04 before releasing the hardware.
- The `.data.rel.ro` table `asicRegisterDesc` is 0x13f8 bytes, used by the
  register-dump/check machinery.

### Why FFI was the initial baseline

This is not because Rust cannot access the hardware. The register bank is mapped
from `/dev/uio0` and DMA comes from `/dev/ion`; both are ordinary mmap/ioctl
operations that a Rust port can perform. Before the public Hantro 8290 code was
found, the vendor blob was the only complete implementation: it couples the
ASIC controller with a ~305-function H.264/JPEG bitstream and rate-control
stack, and the repo has no source or register specification for it. The host is
a single ARMv5TE core, and this library is the part that makes 720p encoding
practical. The public reuse path below supersedes the hard FFI recommendation;
FFI remains the fallback.

## Reusing the public Hantro 8290 stack

The AK3918EV200 (our board reports chip ID `0x20150200`) uses the Hantro/On2
**8290** encoder core (ASIC ID `0x82900760`). The public Anyka driver documents
the split: the core writes the slice NALs, while the CPU writes SPS/PPS and
applies rate control. Two public implementations target this same core:

- **OpenIPC/linux `ak-venc` driver** — GPL-2.0-or-later V4L2 mem2mem encoder
  for the Anyka AK3918EV200/EV300. It includes an H.264/JPEG job path, SPS/PPS
  and Annex B generation (`ak-venc-h264.c`), fixed-point rate control
  (`ak-venc-rc.c`), and the Hantro field/register layer (`ak-venc-hw.c`,
  `ak-venc-regs.h`). The driver source is at
  [`OpenIPC/linux`](https://github.com/OpenIPC/linux/blob/anyka-ak3918ev300/drivers/media/platform/anyka/ak-venc.c).
  It is a kernel driver; our vendor kernel is 3.10.103+, so using it means a
  backport or moving to OpenIPC's kernel.
- **OpenIPC/openxiongmai `libxmvenc`** — MIT-licensed userspace library for
  Hantro 8290 (with Apache-2.0 CABAC tables). It supports H.264 CAVLC/CABAC,
  fixed QP or frame-level rate control, CBR/VBR, IDR intervals and JPEG, and
  writes only the software SPS/PPS while the hardware writes the slice. Source:
  [`libraries/libxmvenc`](https://github.com/OpenIPC/openxiongmai/tree/main/libraries/libxmvenc).
  It targets Xiongmai SoCs and expects `/dev/h264`, `/dev/mmz` and `/dev/mem`;
  on Anyka those become the existing UIO register mapping and ION memory.

A generic H.264 encoder (x264, OpenH264, a pure-Rust encoder) does not expose a
HX280/Hantro 8290 back end. The reusable part is the Hantro-specific header,
rate-control and register code, not a complete software codec. The public
stacks are much smaller than `libakstreamenc` and have host-test/capture
material around them. The inspected OpenIPC driver TODO still flags some
H.264/rate-control stages as awaiting hardware validation on that revision, so
treat this as a validated-spike path, not as already-proven production code.

**Chosen path.** We port the GPL-2.0-or-later `ak-venc` H.264/rate-control/
register code into `anyka-sdk` rather than reusing XM's userspace plumbing. The
Anyka source is exact for this SoC, modular, and its license is compatible with
this GPLv3 repository; `libxmvenc` remains a reference. The ported stack in
`anyka-sdk` now contains:

- the SPS/PPS and Annex B writer (`h264`), the fixed-point rate controller
  (`h264::rc`), the Hantro field table, H.264 config, frame stores and register
  sequence (`h264::registers`), and GOP plus per-picture session state
  (`h264::gop`, `h264::job`);
- Anyka userspace hardware plumbing: `/dev/uio0` mapping of `0x20020000`,
  system-register clock/reset writes through the vendor UIO ioctl, an ION PMEM
  pool suballocator (physical base `0x80000000`), and status polling/result
  readback (`sys`, `venc::hantro`);
- a `venc_probe` example that encodes synthetic 1280x720 YUV with the real
  hardware backend and writes Annex B.

On 2027-01-01 the bench camera (`192.168.2.198`, AK3918EV200) ran
`venc_probe`: 10 frames of 1280x720 Constrained Baseline level 3.0 (one IDR
plus nine P frames), 20,219 bytes, all ten decoded cleanly by ffmpeg. The C
daemon was disabled through the supervisor for the probe and re-enabled
afterward; onvif-rust reattached and normal encoding resumed.

The EV200 UIO driver (`drivers/uio/uio_video_codec.c` in the public EV200
kernel source) requests the IRQ on open but leaves it disabled until
`AKUIO_WAIT_IRQ`; its handler only wakes the waiter and does not clear the
Hantro status register. The Rust backend therefore polls swreg1 bit 0 and
clears it by writing the status word with bit 0 dropped, without depending on
the UIO IRQ path.

The remaining work is validation and integration: verify GOP and rate-control
behavior against the vendor library, measure per-frame encode time (`venc_probe`
prints it; the status poll sleeps between reads, so timer granularity counts), and
replace the daemon's `libakstreamenc` calls. The `libakstreamenc` FFI wrapper
remains the fallback until those checks pass.

The probe also has a camera mode that feeds the VI capture path through the
`VencService`: `venc_probe --vi <sensor-config> <output-prefix> [cycles] [frames]`.
It captures 1280x720 main and 640x360 sub, writes `<prefix>-main.h264` and
`<prefix>-sub.h264`, exercises `request_intra`, a valid `reconfigure`, and a
rejected `reconfigure`, and fails the run on any dropped input or ION leak.
On 2027-01-02 three cycles of 75 frames per channel on the bench camera
produced two files that both decoded as 225 Constrained Baseline frames at
25 fps, with zero input drops and the ION pool restored after every cycle.
Main keyframes appeared at frames 1 and 19 (the intra request), then every
12 frames after the GOP/bitrate reconfigure; sub kept its 50-frame GOP. The
main payload rate was 1.52 Mbps against the 1.5 Mbps target and sub 0.50 Mbps
against 500 kbps. Both workers reported `SCHED_RR` policy 2, rt_priority 90.

## `libakaudiocodec` — the large, separable audio pack

### Size and shape

- File is 1,082,340 bytes; `.text` is 585,224 bytes with 1,062 code symbols;
  `.rodata` is 295,368 bytes; the dynamic symbol table has 1,136 entries.
- It bundles many codecs in one shared object: AAC (decode + encode), MP3,
  AC3, AMR, Speex/Speex WB, WMA, Vorbis, APE, FLAC, PCM, G.711, ADPCM and
  supporting tables. Most of that is unused by this daemon.
- The daemon's `libmpi_aenc` imports only the generic `_SD_Encode_*` API; the
  only media type it requests is AAC.

### The path the daemon actually uses

1. `libmpi_aenc` calls `_SD_Encode_Open` with a 0x1c4-byte generic encoder
   record. The record contains the callbacks, a 0x11c-byte configuration copy,
   and a media type field at offset 0x1c.
2. `_SD_Register_enCodec` dispatches type 4 to `_SD_AAC_Encode_Open`.
3. `_SD_AAC_Encode_Open` allocates a 200-byte AAC wrapper, calls
   `AacInitDefaultConfig`, selects a default bitrate if none was given, and
   calls `AacEncOpen`.
4. `_SD_Encode` copies the caller's PCM and output-buffer descriptors into the
   generic record and calls the selected `*_Encode_Frame` function.
5. `_SD_AAC_Encode_Frame` accumulates PCM into 1024-sample frames (the daemon
   uses 16-bit PCM, so channels × 2048 bytes), calls `AacEncEncode`, and
   prepends a 7-byte ADTS header unless `_SD_Encode_SetFramHeadFlag` requested
   no header. It rejects an output buffer smaller than 768 bytes per channel.
6. `_SD_AAC_Encode_Close` releases the internal output buffer, calls
   `AacEncClose`, and frees the 200-byte wrapper.

The default AAC bitrate chosen by `_SD_AAC_Encode_Open` is:

| Sample rate | Default bitrate |
|---|---:|
| 8, 11.025, 12 kHz | 16 kbps |
| 16, 22.05, 24 kHz | 32 kbps |
| 32 kHz | 64 kbps |
| 44.1, 48 kHz | 128 kbps |

An explicit `bitrate` from the caller overrides this. The underlying encoder
supports only those nine sample rates (8, 11.025, 12, 16, 22.05, 24, 32,
44.1 and 48 kHz) and mono/stereo element configurations; unsupported values fail
at open.

### AAC encoder internals

- `AacEncOpen` allocates a 0x3744-byte encoder context plus per-element buffers:
  a 0xc80-byte MDCT buffer, a 0x1000-byte spectrum buffer, a 0x800-byte
  quantization buffer, and 0x78-byte scale-factor buffers. A shared 0x1000-byte
  buffer and psychoacoustic state are allocated as well.
- The implementation is fixed-point and uses FFR-style primitives
  (`ffr_Integer_Mult`, `ffr_iLog4`, `ffr_pow2_xy`, `ffr_Sqrt`, and friends).
  It includes psychoacoustic analysis, transform, quantization, M/S stereo,
  TNS, and rate-control modules.
- The API names and source layout match the public VisualOn/Stagefright-family
  AAC encoder. That suggests an open-source ancestor, but this binary is a
  fixed-point build and may be modified; do not treat that as a license or
  source conclusion.

### Hardware check

There is no AAC hardware path in the shipped SDK/firmware path:

- The only `/dev/mem` reference in `libakaudiocodec.so` is in `IS_AK_CHIP`.
  It opens `/dev/mem`, mmaps four bytes at physical `0x08000000`, compares the
  read chip ID against a table, and closes it. `_SD_Encode_Open` calls
  `IS_AK_CHIP` as a chip gate; the AAC encode functions do not call it or use
  its mapping.
- The library imports no `ioctl` and contains no AAC device path. The AAC
  encoder is the fixed-point software code described above.
- The only audio device nodes in the SDK are `/dev/akpcm_cdev1` (input) and
  `/dev/akpcm_cdev0` (output), used for raw PCM by `libplat_ai`/`libplat_ao`.
  No kernel module or library in the firmware exposes an AAC accelerator.
- The public AK3918 audio codec description is an analog front end (DAC/ADC),
  not an AAC compression block. No hardware AAC accelerator is advertised.

So the practical answer is: do not plan on an AAC hardware encoder. If a
complete Rust AAC encoder is adopted, it is a software encoder; no hardware
control work is needed for AAC.

### Replacement status

Unlike the video encoder, the AAC encoder is a separable ~120 KB fixed-point
component inside a much larger pack. Replacing only AAC removes the whole 1 MB
codec library from the daemon payload. `anyka-sdk::audio::aac` now implements
AAC-LC on vendored fixed-point `vo-aacenc` sources (VisualOn/Stagefright,
Apache-2.0, commit `a277487e051e92e99a532294eed3c673f4d879f2`). The crate
compiles the portable C sources statically through `build.rs` and a small C
shim; the optional ARMv5E assembly is not vendored. The public API is
unchanged: interleaved 16-bit PCM, the nine vendor sample rates, mono/stereo,
vendor default bitrates, raw AAC access units or 7-byte ADTS frames, and frame
timestamps in 1024-sample units. Encoding is synchronous: each complete
1024-sample block emits one frame immediately, partial blocks carry across
`push_pcm` calls, and `finish` zero-pads the trailing samples and adds enough
silence to flush the 1600-sample encoder delay (one to three frames). The earlier two-frame streaming lookahead is gone.

The previous pure-Rust `rusty_aac` 2.3.1 prototype (Apache-2.0, scalar) passed
host decode tests but was too slow on the ARMv5TE CPU: 7.86 s wall for 8 s of
8 kHz mono, 7.52 s for 4 s of 16 kHz mono, and 8.72 s for 1 s of 48 kHz stereo.
It remains a test-only dependency used to decode frames in host tests. A
standalone portable-C `vo-aacenc` benchmark on the same clips measured 0.26,
0.20 and 0.30 s wall, and all outputs decoded as AAC-LC.

On 2027-01-01 the bench camera (`192.168.2.198`, vendor daemon left running)
ran the integrated `aac_probe`. Its internal timer covers `push_pcm` and
`finish` only, not the example's soft-float sine generation or file write:

| Input | Encode time | Real-time factor | Output |
|---|---:|---:|---|
| 8 kHz mono, 8 s | 248 ms | ~32x | 63 frames, 16,569 bytes |
| 16 kHz mono, 4 s | 200 ms | ~20x | 63 frames, 16,569 bytes |
| 48 kHz stereo, 1 s | 280 ms | ~3.6x | 47 frames, 16,371 bytes |

The full probe process still took 1.11 s, 1.06 s and 0.92 s wall; most of the
remaining time is tone generation. All three files decode as AAC-LC with
`ffprobe`/`ffmpeg`. Host tests decode the 8 kHz mono and 48 kHz stereo output
and cover all nine sample rates, synchronous cadence, partial-block carry,
flushing finish, and raw/ADTS parity. The portable C build with the project
cross toolchain needs only libc. These runs predate the `finish` flush, which
adds up to two frames per clip.

Quality against the vendor encoder at low mono bitrates has not yet been
compared. Keep `libakaudiocodec` FFI as the runtime fallback in the daemon until
that check passes; once it does, the 1 MB codec pack can be dropped from the
payload.

The repository's `libakaudiocodec.a` archive has per-codec object files and
shows the AAC encoder object split, but the archive's `aacenc.o` sizes are not
identical to the shipped `.so` (for example its `AacEncOpen` is 0x700 bytes vs
0x754 in the `.so`). Do not use the archive as a drop-in build recipe without
version verification.

## `libplat_vi` and the ISP path

`libplat_vi.so` is 29,416 bytes of text and 134 functions, but has the widest
hardware surface: it imports 94 `AK_ISP_*` functions from `libakispsdk`.
`libakispsdk` is only 2,428 bytes of text and 98 small functions; it opens
`/dev/isp_char` and turns each API call into one ioctl. The command numbers and
direction are in `ak_isp_char.h`; the command encoding is a magic plus an
ordinal, with the structure pointer passed as the ioctl argument. This is
mechanical to port but must be generated from one typed command table, not
hand-copied ad hoc.

### Capture path

- `isp_vi_capture_on` requests four V4L2 buffers and allocates them as one
  `akuio_alloc_pmem` block rounded to 4 KiB pages per buffer. The four V4L2
  buffers are USERPTR (memory type 2), not MMAP; each is filled by the kernel
  via its user pointer.
- `get_v4l2_ptr` waits with `select`, issues `VIDIOC_DQBUF`, matches the buffer
  index in the `buffers` array, and adds a metadata frame to the shared frame
  list.
- `ak_vi_get_frame` returns a `video_input_frame` filled by
  `vi_data_to_frame`. The main frame data is at the buffer base, the sub-channel
  follows at `base + main_len`, and the third-channel pointer follows at
  `base + main_len + sub_len`. No pixel copy is made.
- `ak_vi_release_frame` locates the matching frame metadata, decrements its
  reference count, and only calls `isp_vi_release_frame` and frees the metadata
  when the last user releases it.
- `ak_vi_match_sensor` accepts a file or directory. Directory mode scans
  `isp_*.conf` and calls the sensor-config matcher; `ak_vi_open` runs the ISP
  device open/init path and creates an ISP session.


### 3D-NR reference allocation (shipped binary)

The shipped `cross-compile/vendor-daemon/lib/libplat_vi.so` (md5
`f924ed82e70147046ff460e6b543fe86`) is authoritative where its behavior differs
from the repository C source. `ak_vi_set_channel_attr` calls
`isp_3D_NR_create(1280, 960)` with constant arguments:

```text
00005680:	mov	r0, #1280	@ 0x500
00005684:	mov	r1, #960	@ 0x3c0
00005688:	bl	4394 <isp_3D_NR_create@plt>
```

`isp_3D_NR_create` computes `pixels = w*h` (`mul r4, r1, r0`), allocates
`3*w*h` (`lsl r5, r4, #1; add r0, r5, r4`), sets Y size to `2*w*h`, and gives
U and V `w*h/2` each. For 1280x960 that is 3,686,400 bytes total: Y =
2,457,600 and U = V = 614,400. The repository C source implements a smaller
2.25x layout; the SDK matches the shipped `.so`.

```text
000072c4 <isp_3D_NR_create>:
    72c4:	push	{r4, r5, r6, lr}
    72c8:	mul	r4, r1, r0
    72cc:	sub	sp, sp, #24
    72d0:	lsl	r5, r4, #1
    72d4:	add	r0, r5, r4
    72d8:	add	r0, r0, r0, lsr #31
    72dc:	bic	r0, r0, #1
    72e0:	bl	42b0 <akuio_alloc_pmem@plt>
    72e4:	mov	r6, r0
    72e8:	bl	4730 <akuio_vaddr2paddr@plt>
    72ec:	cmp	r0, #0
    72f0:	beq	7330 <isp_3D_NR_create+0x6c>
    72f4:	add	r3, r4, #3
    72f8:	cmp	r4, #0
    72fc:	movlt	r4, r3
    7300:	asr	r4, r4, #2
    7304:	stm	sp, {r0, r5}
    7308:	lsl	r4, r4, #1
    730c:	add	r5, r0, r5
    7310:	str	r5, [sp, #8]
    7314:	mov	r0, sp
    7318:	add	r5, r5, r4
    731c:	str	r4, [sp, #12]
    7320:	str	r5, [sp, #16]
    7324:	str	r4, [sp, #20]
    7328:	bl	45c8 <AK_ISP_set_3d_nr_ref_attr@plt>
    732c:	mov	r0, r6
    7330:	add	sp, sp, #24
    7334:	pop	{r4, r5, r6, pc}
```

These excerpts were produced with the matching toolchain's
`arm-unknown-linux-uclibcgnueabi-objdump -d --no-show-raw-insn` against that
library. Other `libplat_vi.so` copies may differ; verify the md5 first.

Rust can preserve the zero-copy shape: hold four pmem-backed USERPTR buffers,
expose borrowed frame descriptors, and release the V4L2 buffer when the last
encoder drops its view. The first port should not introduce per-frame pixel
copies in the VI layer.

## Audio filter resolution

The earlier open question is resolved in the shipped binaries:

- `libplat_ai` `ak_ai_open` does not call the filter library. It opens
  `/dev/akpcm_cdev1`, allocates its ring and user state, and returns.
- `ak_ai_start_capture` only enters the resample setup when the resample switch
  field is non-zero; within that path it opens `_SD_Filter_Open` only when the
  requested rate differs from the actual device rate. The daemon calls
  `ak_ai_set_resample(AUDIO_FUNC_DISABLE)` before starting capture, so the
  filter is not opened.
- The `ak_ai_set_aec`, `ak_ai_set_nr_agc`, and `ak_ai_set_source` paths in the
  daemon's configuration do not call the filter when the corresponding features
  are disabled.
- `ak_ao_open` does not open the filter. `ak_ao_send_frame` can create one only
  in its resample path; the daemon disables resampling for event audio.

Therefore `libakaudiofilter` can be dropped for the daemon's current feature
set. If a future configuration enables AEC/NR/AGC or non-equal-rate resampling,
that becomes a new requirement; do not port the whole filter library in
advance.

## Evidence

Useful decompiled functions (REA/Ghidra):

- `libakstreamenc`: `VideoStream_Enc_Init`, `VideoStream_Enc_Open`,
  `VideoStream_Enc_Encode`, `VideoEncoder_Open`, `_AKVD_Enc_Init`,
  `_AKVD_Enc_Frame`, `EWLReadAsicID`, `EWLReadAsicConfig`, `EWLWaitHwRdy`,
  `EWLWriteReg`, `EncAsicCheckStatus_V2`.
- `libakaudiocodec`: `_SD_Encode_Open`, `_SD_Encode`,`_SD_Encode_Close`,
  `_SD_Register_enCodec`, `_SD_AAC_Encode_Open`, `_SD_AAC_Encode_Frame`,
  `_SD_AAC_Encode_Close`, `AacInitDefaultConfig`, `AacEncOpen`.
- `libplat_vi`: `ak_vi_match_sensor`, `ak_vi_open`, `ak_vi_get_frame`,
  `ak_vi_release_frame`, `vi_data_to_frame`, `isp_vi_open`, `get_v4l2_ptr`,
  `isp_vi_capture_on`.
- `libplat_ai`: `ak_ai_open`, `ak_ai_start_capture`, `ak_ai_set_resample`.

The callback mapping is taken from `libmpi_venc.so`'s `.data.rel.ro` table and
its `R_ARM_ABS32`/`R_ARM_RELATIVE` relocations, not from the older header.

## Remaining verification

- On-target ABI layout tests for `VideoStream_Enc_*` structures and the callback
  table before enabling the Rust FFI layer.
- A direct A/B decode of the AAC/VENC output against the C daemon; do not
  assume bit-identical compressed frames.
- A/B the vendored fixed-point AAC output against the vendor stream at the
  daemon's low mono bitrates before removing the `libakaudiocodec` fallback;
  real-time performance and decode conformance are already validated on the
  camera.
