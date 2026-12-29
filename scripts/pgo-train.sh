#!/usr/bin/env bash
# Record a manual TBC session for profile-guided optimization with `cargo play`.
# Set BENILLA_TBC_LOCAL_DATA to the 2.4.3 Data directory and install rustup's llvm-tools.
# Play a representative session, then quit normally to flush the counters. The merged
# profile replaces the previous profile for the selected LTO mode in benilla-config/pgo.
#
#   scripts/pgo-train.sh
#   BENILLA_PGO_LTO=fat scripts/pgo-train.sh
set -euo pipefail

if [ "$#" -ne 0 ]; then
    echo "usage: scripts/pgo-train.sh" >&2
    exit 1
fi

case "${BENILLA_PGO_LTO:-thin}" in
    thin) mode=thin cargo_profile=play ;;
    fat) mode=fat cargo_profile=release ;;
    *) echo "pgo-train: BENILLA_PGO_LTO=$BENILLA_PGO_LTO: \`thin\` or \`fat\`"; exit 1 ;;
esac

root="$(git -C "$PWD" rev-parse --show-toplevel 2>/dev/null || true)"
if [ -z "$root" ] || [ ! -f "$root/scripts/pgo-train.sh" ]; then
    root="$(cd "$(dirname "$0")/.." && pwd)"
fi
cd "$root"

host="$(rustc -vV | sed -n 's/^host: //p')"
profdata="$(rustc --print sysroot)/lib/rustlib/$host/bin/llvm-profdata"
[ -x "$profdata" ] || [ -x "$profdata.exe" ] || {
    echo "pgo-train: llvm-profdata not found — rustup component add llvm-tools"
    exit 1
}

# The profile lives with the primary checkout's state, shared by every worktree.
primary="$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")"
out="$primary/benilla-config/pgo"
file="$out/benilla-$mode.profdata"
mkdir -p "$out"

# Match cargo play's target and profile. A separate target directory keeps
# training artifacts out of the regular build. Encoded flags support paths with spaces.
train="$root/target/pgo-train"
raw="$train/raw"
rm -rf "$raw"
mkdir -p "$raw"
CARGO_TARGET_DIR="$train" \
    CARGO_ENCODED_RUSTFLAGS="-Cprofile-generate=$raw"$'\x1f'"--cfg"$'\x1f'"pgo_train" \
    cargo build --profile "$cargo_profile" -p benilla --no-default-features --target "$host"

client="$train/$host/$cargo_profile/benilla"
play="${BENILLA_HOME:-$root/target/play/benilla-config}"
echo "pgo-train: play a representative session, then quit the game normally"
BENILLA_HOME="$play" "$client" || true

shopt -s nullglob
profiles=("$raw"/*.profraw)
[ "${#profiles[@]}" -gt 0 ] || {
    echo "pgo-train: the client wrote no profile; quit it from the game, not by killing it"
    exit 1
}
"$profdata" merge --sparse -o "$file.tmp" "${profiles[@]}"
mv "$file.tmp" "$file"
# The commit the profile measured, used to identify the profile.
git rev-parse --short HEAD >"$file.commit"
echo "pgo-train: $file — cargo play builds with it"
