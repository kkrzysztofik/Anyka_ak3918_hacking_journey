# Anyka SDK VI/ISP Capture Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a hardware-validated Rust VI/ISP capture path to `anyka-sdk` that loads the camera's sensor config, initializes the ISP, configures main/sub channels, and returns leased V4L2 frames without linking any vendor video library.

**Architecture:** A low-level `sys::v4l2`/`sys::isp` ABI layer owns every ioctl. Pure `isp` modules parse the versioned sensor config and describe the startup write table; `isp::start` applies that table and records non-fatal diagnostics. `vi` owns the capture state machine, shared ION buffers, and RAII frame leases. Host tests use hand-written fakes at the `VideoPort`/`IspPort`/`BufferAllocator` seams. Hardware validation uses `examples/vi_probe.rs` plus a throwaway C oracle against the shipped VI library.

**Tech Stack:** Rust 2024, `libc`, `thiserror`; workspace at `cross-compile/`; host target `x86_64-unknown-linux-gnu`; device target `armv5te-unknown-linux-uclibceabi`.

**Spec:** `docs/plans/2027-01-01-anyka-sdk-vi-isp-design.md`

## Global Constraints

- Run Cargo from `cross-compile/onvif-rust` so its `.cargo/config.toml` is found. In this worktree source `/home/kmk/dev/anyka-dev/setenv.sh` and set `CARGO_HOME=/home/kmk/dev/anyka-dev/.superpowers/cargo-home` because the ignored toolchain lives in the main checkout.
- Host gate: `$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk`.
- Final gates: `$CARGO clippy --target x86_64-unknown-linux-gnu -p anyka-sdk --all-targets -- -D warnings`, `$CARGO fmt -p anyka-sdk --check`, and `$CARGO build --release --target armv5te-unknown-linux-uclibceabi -p anyka-sdk --example vi_probe`.
- Runtime dependencies stay `libc` and `thiserror`; do not add a runtime dependency. Do not add `mockall` if a hand-written fake is enough (the plan uses hand-written fakes).
- All `unsafe` stays in `src/sys/` wrappers with `// SAFETY:` comments. `isp` and `vi` types are safe Rust. ABI structs use fixed-width fields and explicit padding, and carry `#[allow(dead_code)]` for reserved fields that are never read.
- One live `IonPool` per process. `IonPool::new` must fail with `IonError::PoolAlreadyClaimed` before touching sysfs or `/dev/ion` when another pool is alive.
- Only one process may own `/dev/video0` and the ION region. The hardware probe runs only after `disable vendor-daemon` through the supervisor; restore with `enable vendor-daemon` before finishing.
- Live bench geometry: sensor 1280x720, main 1280x720, sub 640x360, crop 1280x720. The shipped library hardcodes the 3D-NR reference geometry as 1280x960 (2,764,800 bytes). A capture slot is 2,306,048 bytes.
- Never use production `unwrap()`/`expect()`. Do not change H.264/AAC behavior or their tests. Do not delete files without explicit permission.
- Preserve the direct-SDK rule: no vendor-daemon wire structs, packet ordering, or compatibility shims enter the SDK API.

## Review Focus

1. Stale or identical ION frames without an explicit cache sync must be caught: `vi_probe` rejects uniform main frames and consecutive identical main-frame hashes (Task 8 behavior; Task 9 validates on camera).
2. A `ViFrame` drop requeue failure must not be silently swallowed: it is stored and returned by the next state-mutating `Vi` call (`Task 7`, `test_frame_drop_requeue_failure_is_reported_on_next_call`).
3. Illegal capture-state transitions must not double-queue or leak: `set_channel_attr` rejects while active, a repeated `capture_on` is idempotent, and `capture_off` rejects outstanding leases (`Task 7` tests).
4. Malformed or overflowing inputs must produce typed errors rather than panics or wrapping: truncated config blocks, oversized files, bad module lengths, alignment overflow, negative/out-of-sensor crop, and 3D-NR address overflow (`Task 3` and `Task 5` tests).
5. A second live ION pool must fail before any sysfs/device access, and dropping the first pool must release the claim (`Task 6`, `test_ion_pool_claim_is_exclusive_and_released`).

## Reference values

These are the 32-bit ARM values pinned by tests. They were extracted with an `arm-unknown-linux-uclibcgnueabi-gcc` helper from the vendored headers: `toolchain/arm-anykav200-crosstool-ng/arm-unknown-linux-uclibcgnueabi/sysroot/usr/include/linux/videodev2.h`, `cross-compile/anyka_reference/platform/libplat/include_inner/ak_isp_char.h`, `.../platform/libplat/src/include/ak_isp_drv.h`, `.../src/include/ak_isp_sdk.h`, `.../src/vi/isp_struct.h`, `.../src/include/isp_basic.h`, `.../src/include/isp_cfg_file.h`.

### V4L2 ABI (32-bit ARM)

```text
sizeof v4l2_buffer = 68
  index 0, type 4, bytesused 8, flags 12, field 16,
  timestamp 20 (tv_sec 20, tv_usec 24), timecode 28..44, sequence 44,
  memory 48, m.userptr 52, length 56, input 60, reserved 64
sizeof v4l2_requestbuffers = 20 (count 0, type 4, memory 8)
sizeof v4l2_format = 204; fmt 4; pix.width 4, height 8, pixelformat 12,
  field 16, bytesperline 20, sizeimage 24, colorspace 28; pix size 32
sizeof v4l2_streamparm = 204; parm 4; raw_data 4
sizeof v4l2_cropcap = 44; bounds 4; bounds.width 12, bounds.height 16
sizeof v4l2_crop = 20; c 4; left 4, top 8, width 12, height 16
sizeof v4l2_capability = 104; capabilities 84
```

```text
V4L2_BUF_TYPE_VIDEO_CAPTURE = 0x1
V4L2_MEMORY_USERPTR         = 0x2
V4L2_FIELD_INTERLACED       = 0x4
V4L2_PIX_FMT_YUYV           = 0x56595559
V4L2_CAP_VIDEO_CAPTURE      = 0x1
VIDIOC_QUERYCAP  = 0x80685600
VIDIOC_CROPCAP   = 0xc02c563a
VIDIOC_S_CROP    = 0x4014563c
VIDIOC_S_FMT     = 0xc0cc5605
VIDIOC_S_PARM    = 0xc0cc5616
VIDIOC_REQBUFS   = 0xc0145608
VIDIOC_QBUF      = 0xc044560f
VIDIOC_DQBUF     = 0xc0445611
VIDIOC_STREAMON  = 0x40045612
VIDIOC_STREAMOFF = 0x40045613
```

### ISP ABI (32-bit ARM)

```text
AK_ISP command encoding for _IOW('I', nr, int): 0x40044900 | nr
AK_ISP_VP_SET_BLC        = 0x40044902
AK_ISP_SET_Y_NR2         = 0x4004492b
AK_ISP_SET_3D_NR_REF     = 0x40044967
AK_ISP_INIT_SENSOR_DEV   = 0x40044969
AK_ISP_SET_SENSOR_REG    = 0x4004496b
sizeof AK_ISP_3D_NR_REF_ATTR = 24: yaddr_3d 0, ysize_3d 4,
  uaddr_3d 8, usize_3d 12, vaddr_3d 16, vsize_3d 20
sizeof AK_ISP_SENSOR_INIT_PARA = 8: num 0, reg_info 4
sizeof AK_ISP_SENSOR_REG_INFO = 4
sizeof cfg_file_head = 512: main_version 0, file_version 4, sensor_id 20,
  year 24, subfile_id 31, style_id 32, subfile_len 36, notes 128
ISP_MODULE_ID_SIZE = 2, ISP_MODULE_LEN_SIZE = 2, header = 4
ISP_MODULE_MAX_SIZE = 12*1024; SENSOR_MODULE_ID = 28; MODULE_COUNT = 24
ISP_CFG_MAX_SIZE = 160*1024; MAX_SUBFILES = 5; DAY_SUBFILE_ID = 0
```

### ISP module table

Each row is `(module_id, full_module_len, [(command, offset, len), ...])`. `full_module_len` includes the 4-byte module header and matches `sizeof(struct ak_isp_init_*)`. Offsets are into that full module buffer.

```text
 0 BB      186  [(0x40044902, 4, 182)]
 1 LSC     192  [(0x40044904, 4, 188)]
 2 RAW_LUT 876  [(0x4004490a, 4, 872)]
 3 NR     2268  [(0x4004490c, 4, 1782), (0x4004492b, 1786, 482)]
 4 3DNR   1128  [(0x4004492f, 4, 1124)]
 5 GB       86  [(0x40044906, 4, 82)]
 6 DEMO     22  [(0x4004490e, 4, 18)]
 7 GAMMA   876  [(0x4004491a, 4, 872)]
 8 CCM     136  [(0x40044912, 4, 132)]
 9 FCS     106  [(0x40044936, 4, 102)]
10 WDR    9966  [(0x4004491b, 4, 9962)]
11 SHARP 11096  [(0x40044925, 4, 11062), (0x40044927, 11066, 30)]
12 SAT     206  [(0x4004493b, 4, 202)]
13 CON     64  [(0x40044939, 4, 60)]
14 RGB2YUV   6  [(0x4004493f, 4, 2)]
15 EFFECT   14  [(0x40044941, 4, 10)]
16 DPC    4188  [(0x40044910, 4, 82)]
17 WEIGHT  260  [(0x4004495e, 4, 256)]
18 AF       46  [(0x40044960, 4, 42)]
19 WB      528  [(0x40044953, 4, 2), (0x40044963, 6, 12), (0x40044955, 18, 184), (0x40044973, 204, 324)]
20 EXP     240  [(0x40044943, 4, 2), (0x40044946, 6, 2), (0x40044949, 8, 2), (0x4004494c, 10, 2), (0x4004494e, 12, 24), (0x40044950, 36, 204)]
21 MISC     38  [(0x4004496e, 4, 34)]
22 Y_GAMMA 306  [(0x40044975, 4, 302)]
23 HUE     996  [(0x40044977, 4, 992)]
```

DPC's second setter (`sdpc`) is a no-op in the shipped `ak_ispsdk.c` (it returns 0 without an ioctl), so it is intentionally not in the write table.

### Fixed layouts

- Live capture slot: main_len `3/2*1280*720 = 1,382,400`; sub_len `3/2*640*360 = 345,600`; main_cap `3/2*1280*720 = 1,382,400`; alloc_sub `3/2*640*480 = 460,800`; ch3_cap `460,800`; md `32*24*2 = 1,536`; reserve 128; raw total `2,305,664`; aligned slot `2,306,048`.
- 3D-NR reference: width 1280, height 960; y_len `1280*960*3/2 = 1,843,200`; u_len = v_len `1280*960/4*3/2 = 460,800`; y_offset 0, u_offset 1,843,200, v_offset 2,304,000; total `2,764,800`.
- At base `0x8000_0000`: yaddr `0x8000_0000`, uaddr `0x801c_2000`, vaddr `0x8023_2800`.

---

## File structure

- `src/sys/v4l2.rs` — fixed-width V4L2 ABI structs, ioctl constants, `V4l2Device` wrappers, and `V4l2Error`. Tests in `src/sys/v4l2/tests.rs`.
- `src/sys/isp.rs` — `/dev/isp_char` fd, `Isp3dNrRef`, and raw ioctl wrappers. Tests in `src/sys/isp/tests.rs`.
- `src/isp/mod.rs` — `SensorCfg`, `IspError`, `IspDiagnostic`, `IspPort`, `IspSession`, and `start`. Tests in `src/isp/tests.rs`.
- `src/isp/config.rs` — pure config parsing/matching and `SensorCfg::load`. Tests in `src/isp/config/tests.rs`.
- `src/isp/modules.rs` — module table and v3-to-v4 normalization. Tests in `src/isp/modules/tests.rs`.
- `src/vi/mod.rs` — `Resolution`, `Rect`, `ChannelAttr`, geometry/layout math, `ViError`, `VideoPort`, `DmaBuffer`, `BufferAllocator`, `IonAllocator`, `Vi`, and capture state. Tests in `src/vi/tests.rs`.
- `src/vi/frame.rs` — `ViFrame` and `FrameLease` drop requeue/finalization.
- `examples/vi_probe.rs` — hardware capture probe.
- Modify `src/lib.rs` (`pub mod isp; pub mod vi;`), `src/sys/mod.rs` (`pub(crate) mod isp; pub(crate) mod v4l2;`), `src/sys/ion/mod.rs`, `src/sys/ion/tests.rs`.
- No `Cargo.toml` change is needed beyond adding the existing `anyka-sdk` package; do not add `mockall`.

---

### Task 1: ARM-layout V4L2 ABI and safe ioctl wrappers

**Files:**
- Create: `cross-compile/anyka-sdk/src/sys/v4l2.rs`
- Create: `cross-compile/anyka-sdk/src/sys/v4l2/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/sys/mod.rs` (`pub(crate) mod v4l2;`)

**Interfaces:**
- Consumes: none.
- Produces: `pub(crate) struct V4l2Device`, `pub(crate) struct V4l2Buffer`, `pub(crate) enum V4l2Error`, and these crate constants: `V4L2_BUF_TYPE_VIDEO_CAPTURE`, `V4L2_MEMORY_USERPTR`, `V4L2_FIELD_INTERLACED`, `V4L2_PIX_FMT_YUYV`, `V4L2_CAP_VIDEO_CAPTURE`, `VIDIOC_QUERYCAP`, `VIDIOC_CROPCAP`, `VIDIOC_S_CROP`, `VIDIOC_S_FMT`, `VIDIOC_S_PARM`, `VIDIOC_REQBUFS`, `VIDIOC_QBUF`, `VIDIOC_DQBUF`, `VIDIOC_STREAMON`, `VIDIOC_STREAMOFF`.
- `V4l2Device` methods: `open()`, `open_path(&Path)`, `querycap() -> Result<u32, V4l2Error>`, `cropcap_bounds() -> Result<(u32, u32), V4l2Error>`, `set_crop(left: i32, top: i32, width: u32, height: u32)`, `set_format(width: u32, height: u32)`, `set_sub_format(width: u32, height: u32)`, `request_buffers(count: u32)`, `queue_buffer(index: u32, userptr: u32, length: u32)`, `dequeue_buffer() -> Result<V4l2Buffer, V4l2Error>`, `stream_on()`, `stream_off()`, `poll_readable(timeout: Duration) -> Result<bool, V4l2Error>`.
- `V4l2Buffer` fields: `index: u32`, `kind: u32`, `bytesused: u32`, `flags: u32`, `field: u32`, `timestamp_sec: i32`, `timestamp_usec: i32`, `timecode: [u8; 16]`, `sequence: u32`, `memory: u32`, `userptr: u32`, `length: u32`, `input: u32`, `reserved: u32`.
- `V4l2Error`: `Open { path: PathBuf, source: io::Error }` and `Ioctl { operation: &'static str, source: io::Error }`.

- [ ] **Step 1: Write the failing ABI tests** in `src/sys/v4l2/tests.rs`.

```rust
assert_eq!(size_of::<V4l2Buffer>(), 68);
assert_eq!(offset_of!(V4l2Buffer, kind), 4);
assert_eq!(offset_of!(V4l2Buffer, timestamp_sec), 20);
assert_eq!(offset_of!(V4l2Buffer, sequence), 44);
assert_eq!(offset_of!(V4l2Buffer, memory), 48);
assert_eq!(offset_of!(V4l2Buffer, userptr), 52);
assert_eq!(offset_of!(V4l2Buffer, length), 56);
assert_eq!(size_of::<V4l2RequestBuffers>(), 20);
assert_eq!(size_of::<V4l2Format>(), 204);
assert_eq!(offset_of!(V4l2Format, pix.width), 4);
assert_eq!(offset_of!(V4l2Format, pix.pixelformat), 12);
assert_eq!(size_of::<V4l2Streamparm>(), 204);
assert_eq!(offset_of!(V4l2Streamparm, raw), 4);
assert_eq!(size_of::<V4l2Cropcap>(), 44);
assert_eq!(offset_of!(V4l2Cropcap, bounds.width), 12);
assert_eq!(size_of::<V4l2Crop>(), 20);
assert_eq!(size_of::<V4l2Capability>(), 104);
assert_eq!(offset_of!(V4l2Capability, capabilities), 84);
```

Name the test `test_v4l2_struct_sizes_and_offsets_match_arm_headers`. Add `test_v4l2_ioctl_numbers_match_arm_headers` asserting every ioctl value in the reference table, and `test_v4l2_ch2_streamparm_encodes_private_payload`: `V4l2Streamparm::ch2_output(640, 360)` has `kind == 1`, and native-endian words at raw offsets 0, 4, 8 are `1`, `640`, `360`. Add `test_v4l2_open_reports_path`: `V4l2Device::open_path(Path::new("/does/not/exist"))` matches `V4l2Error::Open { path, .. }` with that path.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd cross-compile/onvif-rust && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk sys::v4l2`
Expected: fail because the module/types do not exist.

- [ ] **Step 3: Implement `src/sys/v4l2.rs`**

Define `#[repr(C)]` structs with the fixed field order above and explicit `timecode: [u8; 16]` padding. `V4l2Format` contains `kind: u32`, `pix: V4l2PixFormat`, and `reserved: [u8; 168]`; `V4l2PixFormat` has eight `u32` fields in the reference order. `V4l2Streamparm` contains `kind: u32` and `raw: [u8; 200]`; `ch2_output` writes three native-endian `u32` values (`1`, width, height) into `raw[0..12]`. Use `#[allow(dead_code)]` on ABI structs with reserved fields.

`open_path` uses `OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)`. Every ioctl goes through one private helper that returns `V4l2Error::Ioctl { operation, source: io::Error::last_os_error() }` when the syscall returns -1. `set_format` sets kind 1, width, height, `V4L2_PIX_FMT_YUYV`, and `V4L2_FIELD_INTERLACED`. `set_sub_format` uses `V4l2Streamparm::ch2_output`. `request_buffers` sets count, kind 1, memory 2. `queue_buffer` creates `V4l2Buffer { index, kind: 1, memory: 2, userptr, length, ..Default::default() }`. `dequeue_buffer` starts from `V4l2Buffer { kind: 1, memory: 2, ..Default::default() }` and returns the ioctl-filled struct. `poll_readable` uses `libc::poll` with `POLLIN` and converts the timeout to milliseconds clamped to `i32::MAX`; `0` means timeout, `>0` with any of `POLLIN|POLLERR|POLLHUP` means readable.

- [ ] **Step 4: Run the tests to verify they pass**

Run the same test command. Expected: all `sys::v4l2` tests pass.

- [ ] **Step 5: Commit**

```bash
git add cross-compile/anyka-sdk/src/sys/v4l2.rs cross-compile/anyka-sdk/src/sys/v4l2/tests.rs cross-compile/anyka-sdk/src/sys/mod.rs
git commit -m "feat(anyka-sdk): define ARM V4L2 ABI wrappers"
```

### Task 2: ISP module write table and v3 normalization

**Files:**
- Create: `cross-compile/anyka-sdk/src/isp/mod.rs`
- Create: `cross-compile/anyka-sdk/src/isp/modules.rs`
- Create: `cross-compile/anyka-sdk/src/isp/modules/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/lib.rs` (`pub mod isp;`)

**Interfaces:**
- Consumes: none.
- Produces: `pub enum IspError` (full variant set below), `pub(crate) struct ModuleBlock { id: u16, bytes: Vec<u8> }`, `pub(crate) struct ModuleWrite { command: u32, offset: u16, len: u16 }`, `pub(crate) struct ModuleSpec { id: u16, len: u16, writes: &'static [ModuleWrite] }`, `MODULE_SPECS: [ModuleSpec; 24]`, `MODULE_COUNT: usize`, `SENSOR_MODULE_ID: u16`, `MODULE_HEADER_SIZE: usize`, `MODULE_MAX_SIZE: usize`, `spec(module_id: u16) -> Option<&'static ModuleSpec>`, and `normalize_module(module_id: u16, bytes: &[u8], version: u32, spec: &ModuleSpec) -> Result<Vec<u8>, IspError>`.
- `IspError` variants: `ConfigIo { path: PathBuf, source: io::Error }`, `ConfigTooLarge { size: usize, max: usize }`, `Truncated { offset: usize }`, `UnsupportedVersion(u32)`, `InvalidHeaderField { field: &'static str, value: u32 }`, `SensorMismatch { want_sensor: u32, want_style: u8, got_sensor: u32, got_style: u8 }`, `UnexpectedModule { expected: u16, actual: u16, offset: usize }`, `ModuleLength { module_id: u16, actual: u16, expected: u16 }`, `InvalidModuleLength { module_id: u16, length: u16 }`, `ModuleOutOfBounds { module_id: u16, offset: usize }`, `UnknownModule { module_id: u16 }`, `InvalidSensorBlock { length: usize, offset: usize }`, `MissingDaySubfile`, `TooFewSubfiles { count: usize }`, `NoMatchingConfig(PathBuf)`, `DeviceOpen { path: PathBuf, source: io::Error }`, and `Ioctl { operation: &'static str, source: io::Error }`.

- [ ] **Step 1: Write the failing module-table tests**

In `src/isp/modules/tests.rs`:

```rust
// test_module_specs_match_reference_table
let actual: Vec<(u16, u16, Vec<(u32, u16, u16)>)> = MODULE_SPECS
    .iter()
    .map(|s| (s.id, s.len, s.writes.iter().map(|w| (w.command, w.offset, w.len)).collect()))
    .collect();
assert_eq!(actual, GOLDEN);
```

Copy the 24 rows from the reference table into `GOLDEN`. Also add `test_module_writes_fit_module_length`: for every spec, each write has `offset >= 4` and `offset + len <= spec.len`; and `test_sensor_module_id_matches_reference`: `SENSOR_MODULE_ID == 28`, `MODULE_COUNT == 24`, `MODULE_HEADER_SIZE == 4`, `MODULE_MAX_SIZE == 12 * 1024`. Add `test_normalize_module_zero_extends_v3`: with `spec = spec(0)`, `bytes = [0, 0, 8, 0, 0xAA, 0xBB, 0xCC, 0xDD]`, `version = 3`, the result has length `186`, bytes `[0, 0, 0xBA, 0]` at the header, the first four payload bytes preserved, and every byte from offset 8 onward zero. Add `test_normalize_module_preserves_equal_length_v3` (input length 186 returns the same bytes), `test_normalize_module_rejects_short_v3` (3-byte input returns `InvalidModuleLength`), and `test_normalize_module_rejects_unknown_version` (`version = 5` returns `UnsupportedVersion(5)`).

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd cross-compile/onvif-rust && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk isp::modules`
Expected: fail because the module does not exist.

- [ ] **Step 3: Implement `modules.rs` and the `IspError` enum**

`MODULE_SPECS` is a `const` array of 24 `ModuleSpec` rows exactly matching the reference table. `spec(module_id)` returns `MODULE_SPECS.get(module_id as usize).filter(|s| s.id == module_id)`. `normalize_module` behavior: version 4 requires `bytes.len() == spec.len` and clones the bytes; version 3 rejects `bytes.len() < 4` or `bytes.len() > MODULE_MAX_SIZE` with `InvalidModuleLength`, returns the bytes unchanged when their length already equals `spec.len`, otherwise allocates `spec.len` zero bytes, copies the first 4-byte header and the payload prefix up to `spec.len - 4`, rewrites the header length at bytes 2..4 to `spec.len` in little-endian, and returns it. Other versions return `UnsupportedVersion`. Use checked slicing and return `ModuleLength`/`InvalidModuleLength` instead of panicking.

- [ ] **Step 4: Run the tests to verify they pass**

Run the same test command. Expected: all `isp::modules` tests pass.

- [ ] **Step 5: Commit**

```bash
git add cross-compile/anyka-sdk/src/isp/mod.rs cross-compile/anyka-sdk/src/isp/modules.rs cross-compile/anyka-sdk/src/isp/modules/tests.rs cross-compile/anyka-sdk/src/lib.rs
git commit -m "feat(anyka-sdk): add ISP module write table"
```

### Task 3: Sensor ISP config parsing and matching

**Files:**
- Create: `cross-compile/anyka-sdk/src/isp/config.rs`
- Create: `cross-compile/anyka-sdk/src/isp/config/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/isp/mod.rs`

**Interfaces:**
- Consumes: `IspError`, `ModuleBlock`, `MODULE_SPECS`, `spec`, `MODULE_HEADER_SIZE`, `MODULE_MAX_SIZE`, `SENSOR_MODULE_ID` from Task 2.
- Produces: `pub struct SensorCfg { source: PathBuf, version: u32, sensor_id: u32, style_id: u8, modules: Vec<ModuleBlock>, sensor_regs: Vec<u8> }` (all fields `pub(crate)`, derive `Debug, Clone`), `impl SensorCfg { pub fn load(path: &Path) -> Result<Self, IspError> }`, `pub(crate) struct DayConfig { version: u32, modules: Vec<ModuleBlock>, sensor_regs: Vec<u8> }`, `pub(crate) fn parse_config(data: &[u8], sensor_id: u32, style_id: u8) -> Result<DayConfig, IspError>`, `pub(crate) fn candidate_matches(file_name: &str, sensor_if: &str) -> bool`, and `pub(crate) fn parse_sensor_id(text: &str) -> Option<u32>`.

- [ ] **Step 1: Write the failing config tests**

In `src/isp/config/tests.rs`, build fixtures with helpers shaped like this:

```rust
// 512-byte header: main_version 0, sensor_id 20, year 24, month 26, day 27,
// hour 28, minute 29, second 30, subfile_id 31, style_id 32.
fn header(subfile_id: u8, version: u32, sensor_id: u32, style_id: u8) -> Vec<u8>;
// header + one ModuleBlock per MODULE_SPECS row + sensor id 28, sensor length, sensor data.
fn subfile(id: u8, version: u32, fill: u8, sensor_regs: &[u8]) -> Vec<u8>;
```

The header date fields are 2023-03-24 13:56:04. Tests and exact assertions:

- `test_parse_config_selects_day_subfile`: build a day subfile (id 0, fill `0xAA`) and a night subfile (id 1, fill `0xBB`); `parse_config(&file, 0x1084, 0)` succeeds with version 4, 24 modules, every module length equal to its spec length, module 0 payload filled with `0xAA`, and sensor_regs exactly equal to the fixture bytes.
- `test_parse_config_requires_two_subfiles_and_day`: a one-subfile file returns `TooFewSubfiles { count: 1 }`; two subfiles with ids 1 and 2 return `MissingDaySubfile`.
- `test_parse_config_rejects_sensor_and_style_mismatch`: sensor id `0x9999` and style id 1 each return `SensorMismatch` with the wanted and got values.
- `test_parse_config_rejects_truncated_inputs`: truncating inside the 512-byte header, inside a module block, and before the sensor payload each returns `Truncated { offset }`.
- `test_parse_config_rejects_v4_bad_module_length`: set module 0's header length to 187 and assert `ModuleLength { module_id: 0, actual: 187, expected: 186 }`.
- `test_parse_config_accepts_v3_short_modules`: a version-3 file whose module 0 is 8 bytes long parses successfully and preserves the 8-byte block; all other modules may use their spec lengths.
- `test_parse_config_rejects_v3_bad_module_length`: a v3 module with length 0 or length above 12 KiB returns `InvalidModuleLength` or `Truncated` as appropriate.
- `test_parse_config_rejects_oversized_file`: a `160*1024 + 1` byte vec returns `ConfigTooLarge { size: 163841, max: 163840 }`.
- `test_candidate_matches_sensor_interface`: `isp_gc1084.conf` matches DVP, does not match `mipi1`; `mipi_1_isp_gc1084.conf` matches `mipi1` only; `mipi_2_isp_gc1084.conf` matches `mipi2` only; `not_isp.conf` and `isp_gc1084.txt` never match.
- `test_parse_sensor_id_accepts_hex`: `parse_sensor_id("0x1084\n") == Some(0x1084)` and a non-hex string returns `None`.
- `test_sensor_cfg_load_reports_io_error`: `SensorCfg::load(Path::new("/does/not/exist"))` returns `ConfigIo`.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd cross-compile/onvif-rust && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk isp::config`
Expected: fail because the parser does not exist.

- [ ] **Step 3: Implement `SensorCfg::load` and the parser**

`parse_config` enforces `data.len() <= 160*1024` first, then walks subfiles in order (maximum 5). For each 512-byte header it reads little-endian fields at the offsets above, rejects version `!= 3 && != 4` with `UnsupportedVersion`, validates year `>= 1900`, month `1..=12`, day `1..=31`, hour `<= 23`, minute `<= 59`, second `<= 59`, `subfile_id <= 4`, and compares sensor and style ids. For each of the 24 modules it reads `(id, len)` as two little-endian `u16`s from the module start, requires the expected id, validates v4 against `spec.len` and v3 against `4..=MODULE_MAX_SIZE`, stores the full module block, and advances by `len`. It then requires sensor id 28, a little-endian `u16` sensor length, a multiple-of-4 length, and enough bytes for that payload. After the loop it requires at least two subfiles and selects the first with `subfile_id == 0`; anything else is `TooFewSubfiles`/`MissingDaySubfile`. Do not use unchecked indexing; every read returns `Truncated { offset }`.

`SensorCfg::load(path)` uses `fs::metadata(path)`: for a regular file it checks `metadata.len() <= 160*1024`, reads the bytes, calls `parse_config(data, sensor_id, style_id)`, and returns `SensorCfg` with `source = path.to_path_buf()`. For a directory it reads `/sys/ak_info_dump/sensor_id` (`parse_sensor_id`), `/etc/jffs2/styleId` (first byte, missing file means 0), and `/sys/ak_info_dump/sensor_if` (trimmed string); then iterates `fs::read_dir` in iterator order, skipping directories, keeping files where `candidate_matches` is true, reading candidates with the same size limit, and returning the first that parses. A candidate parse failure continues to the next candidate; if none succeed return `NoMatchingConfig(path.to_path_buf())`. Read/open failures use `ConfigIo { path, source }`. Path constants: sensor id `/sys/ak_info_dump/sensor_id`, sensor interface `/sys/ak_info_dump/sensor_if`, style id `/etc/jffs2/styleId`.

`candidate_matches` takes the substring from the first `isp_` in the file name, requires `.conf`, then selects `mipi_1` when `sensor_if` contains `mipi1`, `mipi_2` when it contains `mipi2`, and otherwise requires the tail not to contain `mipi`. `parse_sensor_id` trims whitespace, strips an optional `0x`/`0X`, and parses base 16 into `u32`.

- [ ] **Step 4: Run the tests to verify they pass**

Run the same test command. Expected: all `isp::config` tests pass.

- [ ] **Step 5: Commit**

```bash
git add cross-compile/anyka-sdk/src/isp/config.rs cross-compile/anyka-sdk/src/isp/config/tests.rs cross-compile/anyka-sdk/src/isp/mod.rs
git commit -m "feat(anyka-sdk): parse and match sensor ISP configs"
```

---

### Task 4: ISP device wrapper and startup session

**Files:**
- Create: `cross-compile/anyka-sdk/src/sys/isp.rs`
- Create: `cross-compile/anyka-sdk/src/sys/isp/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/sys/mod.rs` (`pub(crate) mod isp;`)
- Modify: `cross-compile/anyka-sdk/src/isp/mod.rs`
- Create: `cross-compile/anyka-sdk/src/isp/tests.rs`; add `#[cfg(test)] mod tests;` to `isp/mod.rs`

**Interfaces:**
- Consumes: `SensorCfg`, `ModuleBlock`, `IspError`, `MODULE_SPECS`, `spec`, `normalize_module`, and the error enum from Tasks 2-3.
- Produces: `pub(crate) struct Isp3dNrRef` with `#[repr(C)]` fields `y_addr, y_size, u_addr, u_size, v_addr, v_size: u32`; `pub(crate) struct IspDevice` with `open()`, `open_path(&Path)`, `write_module(command: u32, payload: &[u8]) -> io::Result<()>`, `load_sensor(registers: &[u8]) -> io::Result<()>`, `set_3d_nr_ref(attr: &Isp3dNrRef) -> io::Result<()>`.
- Produces: `pub struct IspDiagnostic { pub module_id: u16, pub command: u32, pub errno: i32 }`; `pub(crate) trait IspPort: Send { fn write_module(&mut self, command: u32, payload: &[u8]) -> io::Result<()>; fn load_sensor(&mut self, registers: &[u8]) -> io::Result<()>; fn set_3d_nr_ref(&mut self, attr: &Isp3dNrRef) -> io::Result<()>; }`; `impl IspPort for IspDevice`.
- Produces: `pub(crate) struct IspSession` with `open(cfg: &SensorCfg) -> Result<(Self, Vec<IspDiagnostic>), IspError>` and `set_3d_nr_ref(&mut self, attr: &Isp3dNrRef) -> Result<(), IspError>`; `pub(crate) fn start(cfg: &SensorCfg, port: Box<dyn IspPort>) -> Result<(IspSession, Vec<IspDiagnostic>), IspError>`; `#[cfg(test)] pub(crate) fn fixture_cfg(version: u32) -> SensorCfg`.

- [ ] **Step 1: Write the failing device and startup tests**

In `src/sys/isp/tests.rs`: `test_isp_device_layout_and_commands_match_arm_headers` asserts `size_of::<Isp3dNrRef>() == 24`, field offsets `0,4,8,12,16,20`, `AK_ISP_SET_3D_NR_REF == 0x40044967`, and `AK_ISP_INIT_SENSOR_DEV == 0x40044969`; the private `SensorInitPara` is 8 bytes with `num` at 0 and `reg_info` at 4. `test_isp_device_open_reports_missing_path` asserts `IspDevice::open_path(Path::new("/does/not/exist"))` returns an error.

In `src/isp/tests.rs`, use a hand-written `FakeIsp` implementing `IspPort` that records module payloads, sensor registers, and 3D-NR attributes, and can fail one command or the sensor load. Build the fixture with `fixture_cfg(4)` (24 module blocks from `MODULE_SPECS`, payload fill derived from the module id, `sensor_regs = vec![0x11; 32]`). Add:

- `test_isp_start_writes_modules_in_order_and_loads_sensor`: every module write is in table order, each payload equals the module bytes at the write offset, the sensor load is called once with the fixture registers, and diagnostics are empty.
- `test_isp_start_records_nonfatal_module_failure`: make command `0x40044906` (module 5, GB) fail with `io::Error::from_raw_os_error(libc::EINVAL)`; assert one diagnostic `{ module_id: 5, command: 0x40044906, errno: 22 }`, all later writes still happen, and sensor load still runs.
- `test_isp_start_fails_on_sensor_load`: fail only `load_sensor`; assert `Err(IspError::Ioctl { operation: "AK_ISP_INIT_SENSOR_DEV", .. })` and no session is returned.
- `test_isp_start_zero_extends_v3_module`: set `version = 3` and truncate `modules[0].bytes` to 8 bytes; the first recorded write receives 182 bytes, whose first four bytes equal the original payload and whose remainder is zero.
- `test_isp_set_3d_nr_ref_uses_reference_command`: `session.set_3d_nr_ref(&attr)` records the exact `Isp3dNrRef`; a fake error maps to `IspError::Ioctl { operation: "AK_ISP_SET_3D_NR_REF", .. }`.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd cross-compile/onvif-rust && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk isp::{tests, modules, config, sys}`
Expected: fail because `sys::isp` and the session do not exist.

- [ ] **Step 3: Implement `src/sys/isp.rs`**

`IspDevice` opens `/dev/isp_char` read/write with `O_CLOEXEC`. `write_module` passes the payload pointer to `ioctl`; `set_3d_nr_ref` passes the `Isp3dNrRef` pointer; `load_sensor` builds the 8-byte `SensorInitPara` with `num = registers.len() / 4` and a `reg_info: u32` pointer converted via `u32::try_from(registers.as_ptr() as usize)`, returning `io::ErrorKind::InvalidInput` if the pointer does not fit in 32 bits. Reject `registers.len() % 4 != 0` with `InvalidInput`. Use `AK_ISP_INIT_SENSOR_DEV` for sensor load and `AK_ISP_SET_3D_NR_REF` for the 3D-NR reference. All ioctls return `io::Result` with `last_os_error()`.

`IspSession::open` opens `IspDevice` and calls `start`. `IspSession` stores `port: Box<dyn IspPort>` and `_cfg: SensorCfg` (the config stays alive until close). `start` iterates `cfg.modules`, looks up the spec by id (`UnknownModule` if absent), calls `normalize_module`, and for each table write slices the normalized module and calls `port.write_module`; any error appends `IspDiagnostic` and continues. After all modules it calls `port.load_sensor(&cfg.sensor_regs)` and treats failure as fatal `IspError::Ioctl { operation: "AK_ISP_INIT_SENSOR_DEV", source }`. `set_3d_nr_ref` treats failure as `IspError::Ioctl { operation: "AK_ISP_SET_3D_NR_REF", source }`.

Use checked slicing for all module writes and return `ModuleOutOfBounds { module_id, offset }` rather than panicking. `IspDevice::open` failures map to `IspError::DeviceOpen { path: PathBuf::from("/dev/isp_char"), source }`.

- [ ] **Step 4: Run the tests to verify they pass**

Run the same `sys::isp` and `isp` tests. Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add cross-compile/anyka-sdk/src/sys/isp.rs cross-compile/anyka-sdk/src/sys/isp/tests.rs cross-compile/anyka-sdk/src/sys/mod.rs cross-compile/anyka-sdk/src/isp/mod.rs cross-compile/anyka-sdk/src/isp/tests.rs
git commit -m "feat(anyka-sdk): start the ISP with diagnostics"
```

### Task 5: VI geometry validation and buffer layout math

**Files:**
- Create: `cross-compile/anyka-sdk/src/vi/mod.rs`
- Create: `cross-compile/anyka-sdk/src/vi/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/lib.rs` (`pub mod vi;`)

**Interfaces:**
- Consumes: `IonError` from `sys::ion`, `IspError` from `isp`, `V4l2Error` from `sys::v4l2`, and `Isp3dNrRef` from Task 4.
- Produces public types: `Resolution { pub width: u32, pub height: u32 }`, `Rect { pub left: i32, pub top: i32, pub width: u32, pub height: u32 }`, `ChannelAttr { pub crop: Rect, pub main: Resolution, pub sub: Resolution }`; all derive `Debug, Clone, Copy, PartialEq, Eq`.
- Produces `pub enum ViError`: `Open { path: PathBuf, source: io::Error }`, `V4l2 { operation: &'static str, source: io::Error }`, `UnsupportedDevice { capabilities: u32 }`, `InvalidSensorResolution { width: u32, height: u32 }`, `InvalidGeometry(&'static str)`, `Ion(#[from] IonError)`, `Isp(#[from] IspError)`, `NotConfigured`, `CaptureActive`, `CaptureInactive`, `FramesOutstanding`, `Timeout(Duration)`, `UnexpectedBuffer { index: u32 }`, `BufferTooSmall { needed: usize, actual: usize }`, `LockPoisoned`, plus `impl From<V4l2Error> for ViError` mapping `Open`/`Ioctl` into the matching variants.
- Produces: `pub(crate) struct BufferLayout { pub main_len: usize, pub sub_len: usize, pub slot_len: usize }`, `buffer_layout(main: Resolution, sub: Resolution, sensor: Resolution) -> Result<BufferLayout, ViError>`, `pub(crate) struct ThreeDnrLayout { pub bytes, y_offset, y_len, u_offset, u_len, v_offset, v_len: usize }`, `three_d_nr_layout() -> ThreeDnrLayout`, and `three_d_nr_ref(phys: u32, layout: &ThreeDnrLayout) -> Result<Isp3dNrRef, ViError>`.
- Internal `ChannelAttr::normalize(self, sensor: Resolution) -> Result<ChannelAttr, ViError>` (available to later tasks in the crate).

- [ ] **Step 1: Write the failing geometry and layout tests**

In `src/vi/tests.rs`, add these tests and assertions:

- `test_channel_attr_accepts_live_geometry`: `ChannelAttr { crop: Rect { left: 0, top: 0, width: 1280, height: 720 }, main: Resolution { width: 1280, height: 720 }, sub: Resolution { width: 640, height: 360 } }` normalizes unchanged for sensor `1280x720`.
- `test_channel_attr_aligns_width_to_32_and_height_to_8`: main `640x480`, sub `18x18`, crop `100x50` normalizes to main `640x480`, sub `32x24`, crop `128x56`.
- `test_channel_attr_rejects_main_range`: main `608x480` (after alignment below 640), main `1281x720` with sensor `1920x1080` (after alignment 1312 > 1280), and main `1280x961` with sensor `1280x1080` (968 > 960) all return `InvalidGeometry`; main `1280x720` with sensor `1024x720` also returns `InvalidGeometry`.
- `test_channel_attr_rejects_sub_range`: sub `1x1` with main `640x480` returns `InvalidGeometry` (height aligns to 8, below 18); sub `672x480` with main `1280x720` returns `InvalidGeometry` (above the 640 width cap); sub `640x488` with main `1280x720` returns `InvalidGeometry` (above the 480 height cap); sub `672x360` with main `640x480` returns `InvalidGeometry` (sub width above main).
- `test_channel_attr_rejects_bad_crop`: negative left or top, zero crop width/height, `left=100,width=1200` in a 1280-wide sensor, and `top=100,height=700` in a 720-high sensor all return `InvalidGeometry`.
- `test_channel_attr_rejects_alignment_overflow`: a main width of `u32::MAX` or crop width `u32::MAX` returns `InvalidGeometry` without panicking.
- `test_buffer_layout_live_geometry`: main `1280x720`, sub `640x360`, sensor `1280x720` gives `main_len = 1_382_400`, `sub_len = 345_600`, `slot_len = 2_306_048`.
- `test_buffer_layout_sub_floor`: main `1280x720`, sub `320x240`, sensor `1280x720` gives `sub_len = 115_200` and `slot_len = 2_306_048` (the 640x480 allocation floor still applies).
- `test_buffer_layout_640x480_sub`: main `1280x720`, sub `640x480`, sensor `1280x720` gives `sub_len = 460_800` and `slot_len = 2_306_048`.
- `test_buffer_layout_small_sensor`: main `640x480`, sub `320x240`, sensor `640x480` gives `main_len = 460_800`, `sub_len = 115_200`, `slot_len = 1_384_448`.
- `test_buffer_layout_rejects_overflow`: `Resolution { width: u32::MAX, height: u32::MAX }` returns an error, not a wrapped value.
- `test_three_d_nr_layout_and_ref_addresses`: layout has `bytes = 2_764_800`, `y_len = 1_843_200`, `u_offset = 1_843_200`, `u_len = 460_800`, `v_offset = 2_304_000`, `v_len = 460_800`; with base `0x8000_0000`, `three_d_nr_ref` returns `y_addr = 0x8000_0000`, `y_size = 1_843_200`, `u_addr = 0x801c_2000`, `u_size = 460_800`, `v_addr = 0x8023_2800`, `v_size = 460_800`.
- `test_three_d_nr_ref_rejects_address_overflow`: base `u32::MAX` returns `InvalidGeometry`.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd cross-compile/onvif-rust && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk vi::tests`
Expected: fail because the `vi` module does not exist.

- [ ] **Step 3: Implement the geometry and layout types**

Use alignment constants 32 (width), 8 (height), main range 640..=1280 by 480..=960, sub range 18..=640 by 18..=480 (the shipped setter's sub validation), and crop bounds inside the sensor. `normalize` first aligns main/sub/crop widths and heights upward, then checks: main width in `640..=min(sensor.width, 1280)`, main height in `480..=min(sensor.height, 960)`, sub width in `18..=640`, sub height in `18..=480`, sub width/height `<= main`, crop left/top `>= 0`, crop width/height `> 0`, and `crop.left as u32 + width <= sensor.width` / `crop.top as u32 + height <= sensor.height`. Use checked arithmetic and return `InvalidGeometry` for every violation.

`buffer_layout`: `channel_len(w,h) = w*h*3/2` using checked `u64` arithmetic then `usize::try_from`. `main_len = channel_len(main)`, `sub_len = channel_len(sub)`, `main_cap = channel_len(sensor)`, `alloc_w = max(sub.width, 640)`, `alloc_h = max(sub.height, 480)`, `alloc_sub = channel_len(alloc_w, alloc_h)`, `ch3 = alloc_sub`, `md = 32*24*2`, `reserve = 128`, total is checked-add of `main_cap + alloc_sub + ch3 + md + reserve`, and `slot_len = align_up(total, 4096)`. `three_d_nr_layout` uses fixed 1280x960 and the formula in the reference values; `three_d_nr_ref` uses checked adds and returns `InvalidGeometry` if any address/size does not fit `u32`.

- [ ] **Step 4: Run the tests to verify they pass**

Run the same `vi::tests` command. Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add cross-compile/anyka-sdk/src/vi/mod.rs cross-compile/anyka-sdk/src/vi/tests.rs cross-compile/anyka-sdk/src/lib.rs
git commit -m "feat(anyka-sdk): add VI geometry and buffer layouts"
```

### Task 6: Single ION pool claim and Sync buffer

**Files:**
- Modify: `cross-compile/anyka-sdk/src/sys/ion/mod.rs`
- Modify: `cross-compile/anyka-sdk/src/sys/ion/tests.rs`

**Interfaces:**
- Consumes: existing `IonPool`, `IonBuffer`, `PoolInner`, `IonError`.
- Produces: `IonError::PoolAlreadyClaimed`; a private `PoolClaim` guard and `claim_pool() -> Result<PoolClaim, IonError>`; `unsafe impl Sync for IonBuffer`; `IonPool::new` acquires the guard before any sysfs or `/dev/ion` access and stores it in `PoolInner` last.

- [ ] **Step 1: Write the failing claim test**

In `src/sys/ion/tests.rs`, add `test_ion_pool_claim_is_exclusive_and_released`:

```rust
let claim = claim_pool().expect("first claim");
assert!(matches!(claim_pool(), Err(IonError::PoolAlreadyClaimed)));
assert!(matches!(IonPool::new(), Err(IonError::PoolAlreadyClaimed)));
drop(claim);
let claim = claim_pool().expect("claim released after drop");
drop(claim);
```

Add `test_ion_buffer_is_send_and_sync` using a compile-time `assert_send_sync::<IonBuffer>()` helper. Do not add any other test that touches the claim.

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd cross-compile/onvif-rust && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk sys::ion`
Expected: fail because `claim_pool` and `PoolAlreadyClaimed` do not exist.

- [ ] **Step 3: Implement the claim guard**

Add `static POOL_CLAIMED: AtomicBool = AtomicBool::new(false)`. `PoolClaim::acquire` uses `compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)` and returns `PoolAlreadyClaimed` on failure; its `Drop` stores `false` with `Ordering::Release`. `claim_pool()` returns a new guard. Add `_claim: PoolClaim` as the last field of `PoolInner` so the ION mapping and handle are released before the claim clears. Insert `let claim = claim_pool()?;` as the first statement of `IonPool::new` and move `claim` into `PoolInner`. Add `IonError::PoolAlreadyClaimed` with a message saying another ION pool already owns the reserved region. Add `unsafe impl Sync for IonBuffer` with a `// SAFETY:` comment explaining that shared access only exposes read-only slices and addresses, while mutable access requires `&mut IonBuffer`; the buffer is owned through the pool `Arc`.

- [ ] **Step 4: Run the tests to verify they pass**

Run the same `sys::ion` command. Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add cross-compile/anyka-sdk/src/sys/ion/mod.rs cross-compile/anyka-sdk/src/sys/ion/tests.rs
git commit -m "feat(anyka-sdk): claim the ION pool once"
```

---

### Task 7: VI capture session, frame leases, and fakes

**Files:**
- Modify: `cross-compile/anyka-sdk/src/vi/mod.rs`
- Create: `cross-compile/anyka-sdk/src/vi/frame.rs`
- Modify: `cross-compile/anyka-sdk/src/vi/tests.rs`

**Interfaces:**
- Consumes: `V4l2Device`, `V4l2Buffer`, `V4l2Error` from Task 1; `IspSession`, `IspPort`, `IspDiagnostic`, `SensorCfg` from Tasks 2-4; `Resolution`, `Rect`, `ChannelAttr`, `ViError`, `BufferLayout`, `buffer_layout`, `three_d_nr_layout`, `three_d_nr_ref` from Task 5; `IonPool`, `IonError` from `sys::ion`; `Isp3dNrRef` from Task 4.
- Produces public `Vi`: `open(cfg: &SensorCfg, pool: IonPool) -> Result<Self, ViError>`, `sensor_resolution(&self) -> Result<Resolution, ViError>`, `set_channel_attr(&mut self, attr: ChannelAttr) -> Result<(), ViError>`, `capture_on(&mut self) -> Result<(), ViError>`, `capture_off(&mut self) -> Result<(), ViError>`, `get_frame(&mut self, timeout: Duration) -> Result<ViFrame, ViError>`, `isp_diagnostics(&self) -> &[IspDiagnostic]`.
- Produces public `ViFrame: Clone`: `timestamp_ms(&self) -> u64`, `seq(&self) -> u64`, `main(&self) -> &[u8]`, `sub(&self) -> &[u8]`, `main_len(&self) -> usize`, `sub_len(&self) -> usize`.
- Produces `pub(crate) trait VideoPort: Send` with `querycap(&mut self) -> Result<u32, ViError>`, `cropcap_bounds(&mut self) -> Result<(u32, u32), ViError>`, `set_crop(&mut self, left: i32, top: i32, width: u32, height: u32) -> Result<(), ViError>`, `set_main_format(&mut self, width: u32, height: u32)`, `set_sub_format(&mut self, width: u32, height: u32)`, `request_buffers(&mut self, count: u32)`, `queue_buffer(&mut self, index: u32, userptr: u32, length: u32)`, `dequeue_buffer(&mut self) -> Result<V4l2Buffer, ViError>`, `poll_readable(&mut self, timeout: Duration) -> Result<bool, ViError>`, `stream_on(&mut self)`, `stream_off(&mut self)`; `impl VideoPort for V4l2Device`.
- Produces `pub(crate) trait DmaBuffer: Send + Sync` with `phys(&self) -> u32`, `userptr(&self) -> u32`, `byte_len(&self) -> usize`, `bytes(&self) -> &[u8]`; `impl DmaBuffer for IonBuffer`; `pub(crate) trait BufferAllocator: Send + Sync` with `alloc(&self, len: usize) -> Result<Arc<dyn DmaBuffer>, IonError>`; `pub(crate) struct IonAllocator` with `new(pool: IonPool)` and `impl BufferAllocator`.
- Produces `#[cfg(test)] pub(crate) fn open_with_ports(cfg: &SensorCfg, video: Box<dyn VideoPort>, isp: Box<dyn IspPort>, allocator: Arc<dyn BufferAllocator>) -> Result<Vi, ViError>` which runs `isp::start` (so tests also exercise startup writes) and then builds the session.

- [ ] **Step 1: Write the failing capture tests**

Add hand-written fakes in `src/vi/tests.rs`:

- `FakeVideo` implements `VideoPort`, records crop/main/sub/request/queue/stream calls, echoes queued `(index, userptr, length)` buffers from `dequeue_buffer`, auto-generates increasing millisecond timestamps, supports one-shot `dequeue_buffer` errors (`EAGAIN`, `EINTR`), timestamp overrides, and a `poll_ready` switch.
- `FakeAllocator` implements `BufferAllocator`, records allocation sizes and returns `FakeBuffer` values with synthetic physical addresses, synthetic userptrs, and bytes filled with `index % 251` where `index` is the byte offset. It can be configured to fail an allocation.
- `FakeIsp` implements `IspPort`, records writes/sensor/3D-NR calls, and can fail a specific module command or sensor load.
- `open_with_ports` uses `isp::fixture_cfg(4)`, runs startup, then the tests clear the fake logs before the action under test.

Tests and assertions:

- `test_validate_capabilities_requires_video_capture`: `validate_capabilities(0x1)` is `Ok(())`; `validate_capabilities(0)` and `validate_capabilities(0x0400_0000)` return `UnsupportedDevice { capabilities }`.
- `test_sensor_resolution_returns_cropcap_bounds_and_rejects_zero`: fake bounds `1280x720` returns `Resolution { width: 1280, height: 720 }`; bounds `0x0` returns `InvalidSensorResolution`.
- `test_set_channel_attr_configures_v4l2_and_3dnr_once`: from an opened session with fake allocator base `0x8800_0000`, call `set_channel_attr(live_attr)`. Assert exactly one allocation of `2_764_800` bytes, one 3D-NR write whose `y_addr/u_addr/v_addr` are `0x8800_0000/0x881c_2000/0x8823_2800`, video calls `crop(0,0,1280,720)`, `main(1280,720)`, `sub(640,360)`, and no diagnostics. Call `set_channel_attr(live_attr)` again; assert the 3D-NR allocation and write counts stay at one and the three video calls repeat.
- `test_capture_on_allocates_four_slots_and_drains_four_frames`: after configuration, clear logs and call `capture_on`. Assert four allocations of `2_306_048` bytes, one `request_buffers(4)`, four initial queue calls `(0..=3, buffer.userptr, 2_306_048)`, one `stream_on`, four warmup dequeues, and four warmup requeues. Assert `capture_on` is active by following with a successful `get_frame`.
- `test_capture_on_is_idempotent_while_active`: call `capture_on` twice; the second call adds no `request_buffers`, `queue_buffer`, `stream_on`, or allocation calls and returns `Ok(())`.
- `test_get_frame_drops_three_startup_frames_then_returns_usable_frame`: after `capture_on`, clear logs and call `get_frame(Duration::from_secs(1))`; assert `frame.seq() == 4`, `frame.timestamp_ms() > 0`, `frame.main_len() == 1_382_400`, `frame.sub_len() == 345_600`, `frame.main()[0] == 0`, `frame.sub()[0] == (1_382_400 % 251) as u8`. Assert the fake saw exactly three requeue calls during that `get_frame`, and after dropping the frame exactly one more queue call for its slot.
- `test_frame_clones_requeue_only_on_last_drop`: get a frame, clone it, drop the original, assert no requeue; drop the clone, assert exactly one requeue.
- `test_get_frame_drops_zero_timestamp_frames`: after `capture_on`, queue timestamp overrides `(123,0)`, `(123,0)`, `(123,0)`, `(0,0)`, set the next automatic timestamp to 1000, then call `get_frame`; assert the returned frame has `seq() == 5` and `timestamp_ms() == 1000`, and that the zero-timestamp buffer was requeued.
- `test_get_frame_retries_eagain_and_eintr`: after `capture_on`, script `dequeue_buffer` to return EAGAIN then EINTR then success; `get_frame` returns a usable frame with `seq() == 4` and no error.
- `test_get_frame_times_out_without_a_frame`: after `capture_on`, set `poll_ready = false`; `get_frame(Duration::from_millis(2))` returns `ViError::Timeout`.
- `test_capture_off_rejects_outstanding_frames_and_restart_reuses_buffers`: get a frame; `capture_off` returns `FramesOutstanding`; drop the frame; `capture_off` returns `Ok` and records one `stream_off`; a second `capture_off` returns `Ok` without another `stream_off`. Call `capture_on` again; assert no new allocations, a new `request_buffers(4)`, four queue + four warmup requeue calls, and one `stream_on`. A subsequent `get_frame` has `seq() == 8` (sequence continues across capture cycles, warmup resets).
- `test_vi_drop_without_frames_closes_stream`: after `capture_on`, drop `Vi` with no live frames; assert one `stream_off`.
- `test_vi_drop_with_live_frame_defers_close_until_last_clone`: get a frame, clone it, drop `Vi`, assert zero `stream_off`; drop the first clone, assert still zero; drop the last clone, assert one `stream_off`.
- `test_frame_drop_requeue_failure_is_reported_on_next_call`: get a frame, make `FakeVideo::queue_buffer` fail with an `EIO` error, drop the frame, then call `capture_off`; assert it returns `ViError::V4l2` with operation `VIDIOC_QBUF` (the deferred requeue failure), not `Ok`.
- `test_set_channel_attr_rejects_while_capture_active`: after configuration and `capture_on`, call `set_channel_attr(live_attr)`; assert `CaptureActive`.
- `test_open_with_ports_exposes_isp_diagnostics`: with `FakeIsp` failing command `0x40044906` during `open_with_ports`, assert `vi.isp_diagnostics()` contains the matching diagnostic.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd cross-compile/onvif-rust && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk vi::tests`
Expected: fail because `Vi` and the fakes do not exist.

- [ ] **Step 3: Implement the buffer abstraction and session**

`DmaBuffer::userptr` for `IonBuffer` returns the mapping pointer cast through `usize` to `u32` (the target is 32-bit ARM); `IonBuffer` is already `Send` and becomes `Sync` in Task 6. `IonAllocator::alloc` maps `IonPool::alloc` into `Arc::new(buffer) as Arc<dyn DmaBuffer>`. `VideoPort for V4l2Device` forwards each method and maps `V4l2Error` through the `From` implementation from Task 5.

State model: four slots with `SlotState { Idle, Queued, Leased }`; `CaptureState` holds `video`, `isp`, `allocator`, `attr: Option<ChannelAttr>`, `layout: Option<BufferLayout>`, `buffers: Vec<Arc<dyn DmaBuffer>>`, `slots: [SlotState; 4]`, `active`, `closing`, `drop_remaining`, `next_sequence`, `leased_count`, `three_d_nr: Option<Arc<dyn DmaBuffer>>`, and `deferred_error: Option<ViError>`. Constants: `NUM_SLOTS = 4`, `WARMUP_ON_STREAMON = 4`, `WARMUP_IN_GET = 3`, `CAPTURE_ON_WARMUP_TIMEOUT = Duration::from_secs(2)`.

`Vi::open` starts the ISP (`IspSession::open`), opens `V4l2Device`, checks `querycap()` with `validate_capabilities` (require only `V4L2_CAP_VIDEO_CAPTURE`), creates `IonAllocator`, and calls `from_ready`. `validate_capabilities` returns `UnsupportedDevice { capabilities }` when the capture bit is absent. `Vi` stores the startup diagnostics and returns them from `isp_diagnostics`.

`set_channel_attr` locks state, checks a deferred error, rejects `active` with `CaptureActive`, queries cropcap bounds, rejects zero with `InvalidSensorResolution`, normalizes the attribute, allocates and registers the 3D-NR reference on the first call (allocating `three_d_nr_layout().bytes`, building `three_d_nr_ref(buffer.phys(), &layout)`, calling `isp.set_3d_nr_ref`, then storing the buffer), calls `set_crop`, `set_main_format`, `set_sub_format` in that order, computes `buffer_layout(normalized.main, normalized.sub, sensor)`, and stores normalized attr/layout. On any error return it; do not set `active`.

`capture_on` clears deferred errors, returns `Ok(())` if already active, returns `NotConfigured` without attr/layout, allocates four slots if `buffers` is empty (checking each `byte_len() >= slot_len`, else `BufferTooSmall`), calls `request_buffers(4)`, queues all four with `userptr` and `byte_len` as `u32`, calls `stream_on`, sets `active = true`, drains four warmup frames without incrementing `next_sequence`, and sets `drop_remaining = 3`. If any warmup step fails, best-effort `stream_off`, set `active = false`, reset slots to `Idle`, and return the error.

`dequeue_frame` loops until a deadline: `poll_readable(remaining)`, retry `EAGAIN`/`EINTR` from poll or dequeue, return other errors; on timeout return `ViError::Timeout(original_timeout)`. A dequeued buffer must have kind 1, memory 2, index below four, slot state `Queued`, and `userptr` equal to that slot buffer's userptr; otherwise return `UnexpectedBuffer { index }`. Increment `next_sequence` for each successful `get_frame` dequeue (including dropped frames) when requested by the caller; capture-on warmup dequeues do not increment it.

`get_frame` clears deferred errors, rejects `!active` with `CaptureInactive`, and loops until `timeout` expires. Each dequeued frame: if `drop_remaining > 0`, decrement and requeue; else derive `timestamp_ms = sec*1000 + usec/1000` (negative seconds/microseconds and zero both mean drop), and if zero requeue and continue. For a usable frame mark its slot `Leased`, increment `leased_count`, and return `ViFrame::new(shared, slot, buffer, behavior.main_len, behavior.sub_len, timestamp_ms, next_sequence)`. `main()` returns bytes `[0..main_len]`; `sub()` returns `[main_len..main_len+sub_len]`.

`capture_off` clears deferred errors, rejects `leased_count > 0` with `FramesOutstanding`, returns `Ok(())` when already inactive, otherwise calls `stream_off`, sets `active = false`, clears `drop_remaining`, and resets slots to `Idle`. Buffers remain allocated for the life of the session; geometry changes within the validated range cannot change `slot_len` because main allocation is sensor-sized and sub allocation has the 640x480 floor while sub is capped at 640x480.

`ViFrame` holds an `Arc<FrameLease>` (so clones share it). `FrameLease` holds the `Arc<ViShared>`, slot, `Arc<dyn DmaBuffer>`, lengths, timestamp, and sequence. Its `Drop` calls `ViShared::release_slot`: decrement `leased_count`; if `closing` and the count reaches zero, finalize (stream off if active, mark slots idle); otherwise if active and the slot is `Leased`, queue the buffer again and mark it `Queued`; if that requeue fails, store the `ViError` in `deferred_error`. `Vi::drop` sets `closing = true` and finalizes immediately only when `leased_count == 0`.

- [ ] **Step 4: Run the tests to verify they pass**

Run the same `vi::tests` command. Expected: all pass. Then run the complete host suite: `cd cross-compile/onvif-rust && "$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk`; expected: all existing plus new tests pass.

- [ ] **Step 5: Check formatting and lints for the package**

Run: `cd cross-compile/onvif-rust && "$CARGO" fmt -p anyka-sdk --check` and `"$CARGO" clippy --target x86_64-unknown-linux-gnu -p anyka-sdk --all-targets -- -D warnings`. Fix all warnings.

- [ ] **Step 6: Commit**

```bash
git add cross-compile/anyka-sdk/src/vi/mod.rs cross-compile/anyka-sdk/src/vi/frame.rs cross-compile/anyka-sdk/src/vi/tests.rs
git commit -m "feat(anyka-sdk): add VI capture sessions and frame leases"
```

### Task 8: `vi_probe` hardware example

**Files:**
- Create: `cross-compile/anyka-sdk/examples/vi_probe.rs`

**Interfaces:**
- Consumes: `anyka_sdk::isp::SensorCfg`, `anyka_sdk::sys::ion::IonPool`, `anyka_sdk::vi::{ChannelAttr, Rect, Resolution, Vi}`.
- Produces CLI: `vi_probe [config_path] [frames] [cycles]`, defaults `/data/sensor`, `10`, `1`. Exit code 0 only when every cycle and frame passes the checks below.

- [ ] **Step 1: Implement the example**

The example loads `SensorCfg::load(Path::new(config_path))`, creates one `IonPool`, and for each cycle opens `Vi::open(&cfg, pool.clone())`, prints every `IspDiagnostic` and the sensor resolution, builds `ChannelAttr { crop: Rect { left: 0, top: 0, width: sensor.width, height: sensor.height }, main: sensor, sub: Resolution { width: 640, height: 360 } }`, calls `set_channel_attr`, `capture_on`, and reads `frames` frames with `get_frame(Duration::from_secs(2))`. For every frame print `seq`, `timestamp_ms`, `main_len`, `sub_len`, an FNV-1a 64-bit hash of `main()`, and the minimum/maximum byte of `main()`. Return an error if main or sub lengths differ from `3/2*width*height`, if `main()` is uniform (`min == max`), if the main hash equals the previous frame's hash, if `seq` is not strictly increasing, or if `timestamp_ms` is not strictly increasing. After the frame loop call `capture_off`, print pool `free_bytes()`/`capacity()` after `Vi` is dropped, and return an error unless `free_bytes() == capacity()`.

- [ ] **Step 2: Build the example for host and target**

Run: `cd cross-compile/onvif-rust && "$CARGO" build --target x86_64-unknown-linux-gnu -p anyka-sdk --example vi_probe`
Expected: builds. Then run: `cd cross-compile/onvif-rust && "$CARGO" build --release --target armv5te-unknown-linux-uclibceabi -p anyka-sdk --example vi_probe`
Expected: builds at `cross-compile/target/armv5te-unknown-linux-uclibceabi/release/examples/vi_probe`.

- [ ] **Step 3: Commit**

```bash
git add cross-compile/anyka-sdk/examples/vi_probe.rs
git commit -m "feat(anyka-sdk): add vi_probe example"
```

### Task 9: Hardware validation and phase record

**Files:**
- Modify: `docs/plans/2027-01-01-anyka-sdk-vi-isp-design.md` (add `## Implementation outcome` with measured results)
- Retire `docs/plans/2027-01-01-anyka-sdk-vi-isp.md` per the repository AGENTS.md plan-retirement rule after the work ships.

**Interfaces:**
- Consumes: the ARM `vi_probe` binary from Task 8 and the shipped `/mnt/anyka_hack/vendor-daemon` libraries.
- Produces: recorded camera evidence (sensor resolution, frame lengths, timestamps, sequence behavior, raw chroma layout, freshness result, pool/fd behavior, service recovery) and any deviations folded into the design outcome.

- [ ] **Step 1: Run the final host and build gates before touching the camera**

Run from `cross-compile/onvif-rust` with the worktree environment: `"$CARGO" test --target x86_64-unknown-linux-gnu -p anyka-sdk`, `"$CARGO" clippy --target x86_64-unknown-linux-gnu -p anyka-sdk --all-targets -- -D warnings`, `"$CARGO" fmt -p anyka-sdk --check`, and the ARM example build from Task 8. All must pass.

- [ ] **Step 2: Build and deploy the throwaway supervisor control helper**

The camera's busybox `nc` cannot connect to Unix sockets. Create `/tmp/supctl.c` as a minimal `AF_UNIX` `SOCK_STREAM` client: join `argv[1..]` with spaces, append `\n`, write it to `/tmp/anyka-supervisor.sock`, and copy reads to stdout. Compile with:

```bash
TOOLCHAIN=/home/kmk/dev/anyka-dev/toolchain/arm-anykav200-crosstool-ng/bin
SYSROOT=/home/kmk/dev/anyka-dev/toolchain/arm-anykav200-crosstool-ng/arm-unknown-linux-uclibcgnueabi/sysroot
$TOOLCHAIN/arm-unknown-linux-uclibcgnueabi-gcc --sysroot=$SYSROOT -O2 -o /tmp/supctl /tmp/supctl.c
```

Upload `/tmp/supctl` and the ARM `vi_probe` to `/tmp` using lftp with the camera FTP credentials used by the dev scripts (`root`; `ANYKA_FTP_PASS` is the default in `scripts/debugging/imaging_dod_gate.sh`), then run `chmod 755 /tmp/supctl /tmp/vi_probe` through `scripts/debugging/cam_exec.py --host 192.168.2.198`.

- [ ] **Step 3: Stop vendor-daemon through the supervisor**

Run `python3 scripts/debugging/cam_exec.py --host 192.168.2.198 --timeout 20 '/tmp/supctl disable vendor-daemon'`. Verify with `cam_exec.py` that `ps` shows no `vendor-daemon.bin` and `/tmp/vd-ctrl.sock` is gone. Do not use `killall busybox` or kill `anyka-init`.

- [ ] **Step 4: Run the throwaway C oracle**

Write `/tmp/vi_oracle.c` (not committed) against `cross-compile/vendor-daemon/include/ak_vi.h`: call `ak_vi_match_sensor("/data/sensor")`, `ak_vi_open(VIDEO_DEV0)`, `ak_vi_get_sensor_resolution`, fill `attr.crop` with 0,0,sensor width,height, set `attr.res[0].width/height` to sensor width,height and `attr.res[0].max_width/max_height` to `640/360` (the shipped inverted attribute layout), call `ak_vi_set_channel_attr`, `ak_vi_capture_on`, `ak_vi_get_frame`/`ak_vi_release_frame` at least once, write `vi_frame[0].data/len` to `/tmp/oracle_main.raw` and `vi_frame[1].data/len` to `/tmp/oracle_sub.raw`, print `seq`, timestamp, lengths, and finally `ak_vi_capture_off`/`ak_vi_close`. Compile with the cross compiler using `-I cross-compile/vendor-daemon/include` and the same `LDFLAGS` library list from `cross-compile/vendor-daemon/Makefile`; upload it to `/tmp` and run it with `LD_LIBRARY_PATH=/mnt/anyka_hack/vendor-daemon/lib /tmp/vi_oracle`. Record the main/sub lengths, timestamps, sequence, and whether the chroma bytes are interleaved NV12 (`U,V,U,V`) or planar; keep the raw files on camera for comparison if needed.

- [ ] **Step 5: Run the probe**

Run `python3 scripts/debugging/cam_exec.py --host 192.168.2.198 --timeout 180 '/tmp/vi_probe /data/sensor 10 3'`. Verify the output reports sensor `1280x720`, main `1,382,400`, sub `345,600`, no uniform frames, consecutive main hashes differ, timestamps increase by the sensor frame interval, sequence numbers increase, and `free_bytes == capacity` after every cycle. Run a second invocation with 1 cycle to cover separate-process open/close. If any frame is stale/identical, stop and add the required cache operation to `sys::ion`/the frame read path before continuing.

- [ ] **Step 6: Restore the camera stack and verify**

Run `/tmp/supctl enable vendor-daemon` through `cam_exec.py`; wait for the supervisor tick, verify `ps` shows `vendor-daemon.bin`, `/tmp/vd-ctrl.sock` returns, and `/mnt/logs/vendor_daemon.log` resumes normal frame/encode lines. On the host run `curl -s -u admin:admin http://192.168.2.198/api/diagnostics` and confirm the service/health sections show no degraded vendor-daemon/video entries. Record the result.

- [ ] **Step 7: Record the outcome**

Add `## Implementation outcome` to `docs/plans/2027-01-01-anyka-sdk-vi-isp-design.md` with: the actual sensor/main/sub sizes and 3D-NR/slot sizes, the oracle's raw layout/NV12-or-planar observation, probe freshness/hash/timestamp/sequence results, pool/fd/mapping behavior across cycles and processes, whether the shipped 1280x960 3D-NR geometry and 640x480 sub floor were required, any deviations (for example sub maximum 640x480 from the shipped validation), and the restored-service verification. Retire the plan file per AGENTS.md. Commit the design update.

```bash
git add docs/plans/2027-01-01-anyka-sdk-vi-isp-design.md
git commit -m "docs: record VI/ISP capture validation"
```

---

## Notes for the executor

- Each task ends with its own passing host tests and a commit; do not proceed while the current task fails.
- Do not run the hardware probe while `vendor-daemon` owns `/dev/video0` or the ION region.
- If the hardware shows a required change that contradicts the plan, update the design outcome rather than leaving the plan as the source of truth.
- The plan is retired when the phase ships; durable results belong in the design, not the plan.
