#!/usr/bin/env bash
#
# Reapply Otlyra's stable signature after Cargo rebuilds the browser.
set -euo pipefail

binary="$1"
shift

source "$(dirname "$0")/macos-signing.sh"

# Cargo runs every executable it builds through this — tests and examples
# included. Only the browser reads the keychain, and signing the rest would be a
# cost with nothing on the other side of it.
if [ "$(basename "$binary")" = "otlyra" ]; then
  if identity=$(otlyra_signing_identity); then
    # Already ours: a binary that was not rebuilt keeps the signature from last
    # time, and re-signing a quarter-gigabyte debug build for nothing is a
    # second or two of every run.
    signature=$(codesign --display --verbose=2 "$binary" 2>&1) || signature=''
    authority=$(awk -F= '/^Authority=/{ sub(/^Authority=/, ""); print; exit }' <<< "$signature")
    if [[ "$authority" != "$identity" ]] || ! grep -Fxq "Identifier=$otlyra_bundle_id" <<< "$signature"; then
      otlyra_sign "$identity" "$binary"
    fi
  else
    status=$?
    if [[ "$status" != 1 ]]; then
      exit "$status"
    fi
    if [[ -t 2 ]]; then
      echo 'otlyra: no signing identity available; install an Apple signing identity or run `just sign`' >&2
    fi
  fi
elif [[ "$binary" == */deps/* ]]; then
  # Rust's test harness starts new threads on this stack. Give Otter's debug
  # bootstrap the same room as the browser's content owner without weakening
  # its native stack guard or changing the browser's launch environment.
  export RUST_MIN_STACK="${RUST_MIN_STACK:-8388608}"
fi

exec "$binary" "$@"
