#!/usr/bin/env bash

otlyra_bundle_id=com.octofhir.otlyra

# Return 1 when no identity is installed, and 2 when selection failed.
otlyra_signing_identity() {
  if [[ -n ${OTLYRA_CODESIGN_IDENTITY:-} ]]; then
    printf '%s\n' "$OTLYRA_CODESIGN_IDENTITY"
    return
  fi

  local identities kind matches
  identities=$(security find-identity -v -p codesigning) || return 2
  for kind in 'Developer ID Application' 'Apple Development' 'Otlyra Development'; do
    # The keychain search list can report the same certificate more than once.
    # Different certificates can also share a name, so compare fingerprints.
    matches=$(printf '%s\n' "$identities" | awk -F '"' -v kind="$kind" \
      '$2 == kind || index($2, kind ": ") == 1 {
        split($1, fields, " ")
        if (!seen[fields[2]]++) print $2
      }')
    case "$matches" in
      '') continue ;;
      *$'\n'*)
        echo "otlyra: multiple $kind identities; set OTLYRA_CODESIGN_IDENTITY to the desired identity or fingerprint" >&2
        return 2
        ;;
      *) printf '%s\n' "$matches"; return ;;
    esac
  done
  return 1
}

otlyra_sign() {
  # Local signing can run offline and preserves the application's current JIT settings.
  codesign --force --sign "$1" --identifier "$otlyra_bundle_id" --timestamp=none "$2"
}
