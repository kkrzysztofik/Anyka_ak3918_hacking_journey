#!/bin/sh
# P0: the only phase that must never fail.
#
# Called by the vendor's /usr/sbin/service.sh:91 when /mnt/Factory exists.
# Deliberately shell, not the ELF: anyka-init.bin needs the bundled uClibc
# loader at /mnt/anyka_hack/lib/ld-uClibc.so.1, and if that is missing the
# kernel cannot even start it. Shell has no such dependency, so telnet comes up
# regardless.
#
# service.sh:85 runs `killall telnetd` immediately before calling us, killing
# the telnetd that rcS:8 started. Restarting it here restores the only remote
# recovery channel.

telnetd -p 24 -l /bin/sh 2>/dev/null &

# The paths below are overridable only so the host test in
# tests/p0_wrapper.rs can stub them. Production never sets these.
#
# A/B slot selection. /mnt is vfat and has no symlinks, so the pointer is a
# one-byte file. Unreadable or unrecognized reads as slot a.
#
# Second line is the fallback: a slot whose supervisor will not exec is the
# exact failure an update must survive, and it costs one test to handle here
# rather than waiting 240s for the deadman below to restore the vendor path.
SLOT_ROOT=${ANYKA_SLOT_ROOT:-/mnt/anyka_hack}
SLOT=$(cat "$SLOT_ROOT/active" 2>/dev/null) || SLOT=a
[ "$SLOT" = b ] || SLOT=a
# An explicit ANYKA_INIT_BIN (host tests) must not fall through to the other
# slot — that would rewrite a deliberate missing-path probe into the
# production /mnt/anyka_hack layout.
if [ -n "${ANYKA_INIT_BIN:-}" ]; then
  BIN=$ANYKA_INIT_BIN
else
  BIN=$SLOT_ROOT/slots/$SLOT/anyka-init.bin
  if [ ! -x "$BIN" ]; then
    OTHER=$([ "$SLOT" = a ] && echo b || echo a)
    BIN=$SLOT_ROOT/slots/$OTHER/anyka-init.bin
  fi
fi
WIFI_MANAGE=${ANYKA_WIFI_MANAGE:-/usr/sbin/wifi_manage.sh}
BAK=${ANYKA_CONFIG_BAK:-/mnt/Factory/config.sh.gerge.bak}
VENDOR_ONCE=${ANYKA_VENDOR_ONCE:-/mnt/Factory/vendor-once}

# One-boot vendor fallback, requested by the deadman below. The marker is
# consumed before the vendor path runs, so the next boot is ours again: on
# 2026-12-30 a ten-minute AP outage moved three cameras to the vendor stack for
# good, because the deadman used to overwrite this file.
#
# The timed reboot is what brings us back; the vendor stack cannot be relied on
# to reboot itself. To stay on the vendor path deliberately, copy $BAK over config.sh.
# ponytail: fixed 30 min per attempt; back off if ours is ever broken for long.
#
# Older wrappers saved as $BAK carry a deadman that overwrites config.sh, so
# point theirs at a scratch file.
if [ -e "$VENDOR_ONCE" ] && [ -r "$BAK" ] && rm -f "$VENDOR_ONCE" && [ ! -e "$VENDOR_ONCE" ]; then
  sync
  ( sleep 1800; sync; reboot ) &
  export ANYKA_CONFIG_SELF=/tmp/config.sh.vendor
  exec /bin/sh "$BAK"
fi

# Deadman. P1 (main.rs:16) parks forever on a config error, and wifi bring-up
# is P2 (main.rs:62) — so a bad anyka.toml leaves telnet listening on an
# interface with no link. .121 has no serial console and no non-jumphost
# access, which would make that an on-site SD pull.
#
# Costs nothing when the supervisor is healthy: the first grep matches and the
# subshell exits before doing anything.
#
# Two stages, because the 2026-08-03 dry run proved one is not enough. A failed
# bring-up can leave the radio wedged — module loaded, netdev destroyed, chip ID
# reading back as 0x57F7FFFF — and in that state `wifi_manage.sh start` fails
# exactly the way anyka-init's own fallback_to_vendor did. Only a reboot clears
# it. So: try the vendor chain, and if the link is still down a minute later,
# reboot into the vendor boot path for one boot (see VENDOR_ONCE above). The
# camera returns on gergehack.sh in ~5 minutes instead of waiting for someone to
# drive out, and retries ours half an hour later.
#
# Armed BEFORE the -x guard on purpose. A missing or corrupt binary exits
# non-zero, and service.sh's FACTORY_TEST branch then returns without ever
# starting wifi — the same stranding this exists to prevent.
( sleep 180
  ifconfig wlan0 | grep -q "inet addr" && exit 0
  "$WIFI_MANAGE" start
  sleep 60
  ifconfig wlan0 | grep -q "inet addr" && exit 0
  # Reboot only once the request is on disk: otherwise we would come straight
  # back here and loop.
  if [ -r "$BAK" ] && echo 1 2>/dev/null > "$VENDOR_ONCE" && sync && [ -e "$VENDOR_ONCE" ]; then
    reboot
  else
    echo "anyka-init: could not request the vendor boot path" >&2
  fi ) &

if [ ! -x "$BIN" ]; then
  echo "anyka-init: missing or non-executable $BIN" >&2
  exit 1
fi

# service.sh has no respawn. If the supervisor dies, every service is
# orphaned and only a power cycle recovers. anyka-init's own reboot path
# uses libc::reboot and does not return, so this loop cannot fight it.
while :; do
  "$BIN"
  sleep 5
done &

