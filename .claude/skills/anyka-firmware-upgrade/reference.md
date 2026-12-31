# Firmware upgrade — reference

## On-disk layout (`/mnt/anyka_hack`)

```text
active                     # "a" or "b"
slots/{a,b}/
  manifest.sha256          # sha256sum -c format
  manifest.meta            # version=, requires_config_schema=
  anyka-init.bin
  kill-wpa.sh              # exec target of the supervised wpa_supplicant
  vendor-daemon/
  onvif/{onvif-rust.bin, www/, config.template.toml}
anyka.toml                 # device-local — never in bundle
onvif/config.toml          # device-local — never in bundle
lib/                       # shared uClibc — outside slots/bundle
state/
  trial-<slot>             # exists ⇒ unconfirmed update; name = previous slot
spool/
  bundle.tar
  bundle.trigger           # written last; presence means apply
```

## Apply / trial (summary)

1. Trigger present → untar into inactive slot → `sha256sum -c` → schema check
2. Failure → clear spool, wipe staging, **no flip**
3. Success → `state/trial-<current>`, write `active=<inactive>`, reboot
4. Boot with trial → ports 80/554/8080 LISTEN for hold window → unlink trial (commit) or flip back + reboot (revert)

## Failure matrix

| Failure | Caught by | Result |
|---|---|---|
| Corrupt/truncated transfer | sha256 pre-flip | Both slots intact |
| Schema mismatch | `requires_config_schema` vs `anyka.toml` | Both slots intact |
| New build crashloops / port missing | trial | Revert to previous slot |
| New `anyka-init` will not exec | `config.sh` other-slot fallback | Previous slot |
| Both slots dead, or no wifi 240 s after boot | `config.sh` deadman | Vendor boot path for 30 min, then retries ours |

## HTTP status cheat sheet (`PUT /api/update`)

| Code | Meaning |
|---|---|
| 202 | Queued (`bundle.trigger` written) |
| 401 | Not Administrator / bad Basic auth |
| 409 | In-flight `.part` or trigger already present |
| 413 | Over `MAX_BUNDLE_BYTES` (64 MiB) |
| 500 | I/O / spool failure |

## Bundle contents

Produced by `scripts/package_bundle.sh` from `SD_card_contents/anyka_hack/`:

- `anyka-init.bin`, `kill-wpa.sh`, `vendor-daemon/`, `onvif/onvif-rust.bin`, `onvif/www/`, `onvif/config.template.toml`
- `manifest.sha256`, `manifest.meta` (`version` from `onvif/.build-version`, `requires_config_schema`)

`onvif/.build-version` is written by the onvif-rust build and is the normal
source for `manifest.meta`'s `version`; `scripts/package_bundle.sh` falls back to
`git describe` (with a warning) only when the binary was never built by the
pipeline, so the manifest always matches the binary's reported `FirmwareVersion`.

Not included: `lib/`, live `anyka.toml`, live `onvif/config.toml`.
