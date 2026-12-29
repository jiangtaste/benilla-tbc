#!/usr/bin/env bash
# Generate a local engine map in target/engine-map.md. The frame section runs a Rust test.
# Keep going when grep finds no modules or binaries in a crate.
set -u
cd "$(dirname "$0")/.." || exit 1
mkdir -p target || exit 1
# One byte order for globs, `sort` and `awk` on every host, so the same tree gives the same map.
export LC_ALL=C

# Extract a quoted `key = "value"` field from a Cargo.toml.
field() { grep -m1 "^$2" "$1" 2>/dev/null | sed -E "s/^$2[[:space:]]*=[[:space:]]*\"//; s/\".*$//"; }

# The crates that build Bevy, one per line: a crate whose `[dependencies]` (target-specific ones
# included, dev- and build-dependencies not) name Bevy or avian3d, or a workspace crate that does.
bevy_crates() {
  awk '
    FNR == 1 { split(FILENAME, p, "/"); c = p[2]; deps = 0 }
    /^\[/ { deps = ($0 ~ /^\[(target\..*\.)?dependencies\]$/); next }
    deps && /^(bevy|bevy_[a-z_]+|avian3d)[.[:space:]=]/ { bevy[c] = 1 }
    deps && match($0, /^benilla[-a-z0-9]*[.[:space:]=]/) {
      d = substr($0, 1, RLENGTH - 1); edge[++n] = c SUBSEP d
    }
    END {
      do {
        grew = 0
        for (i = 1; i <= n; i++) {
          split(edge[i], e, SUBSEP)
          if ((e[2] in bevy) && !(e[1] in bevy)) { bevy[e[1]] = 1; grew = 1 }
        }
      } while (grew)
      for (c in bevy) print c
    }' crates/*/Cargo.toml
}

# The plugins a file registers, in order, one `- Name` line each: its `add_plugins(…)` calls, or
# with a group name the `.add(…)`/`.add_group(…)` members of that `impl PluginGroup`'s `build`. A
# type keeps its last path segment (`ui_movie::player::MoviePlayerPlugin` → `MoviePlayerPlugin`),
# a function plugin its module too (`crate::shaders::plugin` → `shaders::plugin`).
plugins() {
  awk -v grp="${2:-}" '
    BEGIN { pat = grp == "" ? "add_plugins\\(" : "\\.add(_group)?\\(" }
    grp != "" && !on { if (index($0, "impl PluginGroup for " grp " ")) on = 1; next }
    grp != "" && /^    }$/ { exit }
    /^[[:space:]]*\/\// { next }
    { line = held $0; held = "" }
    line ~ (pat "[[:space:]]*$") { held = line; next }
    match(line, pat "[[:space:]]*[A-Za-z_][A-Za-z0-9_:<>]*") {
      s = substr(line, RSTART, RLENGTH); sub(/^[^(]*\([[:space:]]*/, "", s)
      sub(/::(default|new)$/, "", s); gsub(/::</, "<", s)
      n = split(s, p, "::"); s = p[n]
      if (s ~ /^[a-z]/ && n > 1) s = p[n - 1] "::" s
      if (!seen[s]++) print "- " s
    }' "$1"
}

{
  echo "# Benilla TBC engine map"
  echo
  echo "> Run \`scripts/genmap.sh\` to refresh this local index."
  echo

  echo "## Crates"
  echo
  echo "> Bevy: the crate builds Bevy, itself or through a workspace crate it depends on."
  echo
  bevy_set=" $(bevy_crates | tr '\n' ' ')"
  for ct in crates/*/Cargo.toml; do
    name=$(field "$ct" name)
    desc=$(field "$ct" description)
    dir=$(echo "$ct" | sed -E 's@crates/([^/]+)/.*@\1@')
    case "$bevy_set" in *" $dir "*) bevy="Bevy" ;; *) bevy="no Bevy" ;; esac
    echo "- **$name** ($bevy) — ${desc:-—}"
  done
  echo

  echo "## App subsystems — Bevy plugins in load order (\`crates/benilla-app/src/lib.rs\`)"
  echo
  plugins crates/benilla-app/src/lib.rs
  echo

  # `lib.rs` adds each group in one line, so their members are read out of the group's `build`.
  echo "### \`WorldPlugins\`, the engine (\`crates/benilla-world/src/world_plugins.rs\`)"
  echo
  plugins crates/benilla-world/src/world_plugins.rs WorldPlugins
  echo

  echo "### \`GamePlugins\`, the game (\`crates/benilla-app/src/game_plugins.rs\`)"
  echo
  plugins crates/benilla-app/src/game_plugins.rs GamePlugins
  echo

  echo "### \`DevToolsPlugin\` and \`DevProbesPlugin\`, behind the \`dev\` feature (\`crates/benilla-app/src/dev.rs\` — compiled out by \`--no-default-features\`)"
  echo
  plugins crates/benilla-app/src/dev.rs
  echo

  # The frame, read off the built schedule: the game's own test prints it, so this needs a build.
  echo "## Frame update order (\`crates/benilla-app/src/game_loop.rs\`)"
  echo
  echo "> \`game_loop::tests::frame_map\` lists the systems and idle handlers in execution order."
  echo
  frame_map=$(mktemp)
  if BENILLA_FRAME_MAP="$frame_map" WOW_DATA= cargo test -q -p benilla-app --lib       game_loop::tests::frame_map -- --exact >/dev/null 2>&1 && [ -s "$frame_map" ]; then
    cat "$frame_map"
  else
    echo "genmap: the frame map did not build (cargo test -p benilla-app --lib game_loop::tests::frame_map)" >&2
    echo "(not generated: the frame map's test did not run)"
    echo
  fi
  rm -f "$frame_map"

  echo "## Modules (top-level, per crate)"
  echo
  echo "> \`(dev)\`: compiled only with the \`dev\` feature. Test-only modules are left out."
  echo
  for lib in crates/*/src/lib.rs crates/*/src/main.rs; do
    [ -f "$lib" ] || continue
    crate=$(echo "$lib" | sed -E 's@crates/([^/]+)/.*@\1@')
    # A `#[cfg(…)]` line binds the `mod` it heads; other attributes between them keep it bound.
    mods=$(awk '
      /^[[:space:]]*#\[cfg\(test\)\]/ { test = 1; next }
      /^[[:space:]]*#\[cfg\(feature = "dev"\)\]/ { dev = 1; next }
      /^[[:space:]]*(pub(\([a-z]+\))? )?mod [a-z_0-9]+;/ {
        name = $0; sub(/;.*/, "", name); sub(/.*mod /, "", name)
        if (!test) print name (dev ? " (dev)" : "")
        test = dev = 0; next
      }
      /^[[:space:]]*#\[/ { next }
      { test = dev = 0 }' "$lib" | sort | awk '{ printf "%s%s", (NR > 1 ? ", " : ""), $0 }')
    [ -n "$mods" ] && echo "- **$crate** ($(basename "$lib")): $mods"
  done
  echo

  echo "## Binaries"
  echo
  # Cargo's three forms: `src/main.rs` (named after the package; every `[[bin]]` here names its
  # package's `src/main.rs`), `src/bin/<name>.rs` and `src/bin/<name>/main.rs`.
  for b in crates/*/src/main.rs crates/*/src/bin/*.rs crates/*/src/bin/*/main.rs; do
    [ -f "$b" ] || continue
    crate=$(echo "$b" | sed -E 's@crates/([^/]+)/.*@\1@')
    case "$b" in
      */src/main.rs) name=$(field "crates/$crate/Cargo.toml" name) ;;
      */main.rs) name=$(basename "$(dirname "$b")") ;;
      *) name=$(basename "$b" .rs) ;;
    esac
    printf '%s\t%s\n' "$name" "$crate"
  done | sort | awk -F'\t' '{ print "- `" $1 "` (in " $2 ")" }'
  echo

  echo "## Examples (\`cargo run -p <crate> --example <name>\`)"
  echo
  for d in crates/*/examples; do
    [ -d "$d" ] || continue
    crate=$(echo "$d" | sed -E 's@crates/([^/]+)/.*@\1@')
    ex=$(for e in "$d"/*.rs "$d"/*/main.rs; do
      [ -f "$e" ] || continue
      if [[ "$e" == */main.rs ]]; then
        basename "$(dirname "$e")"
      else
        basename "$e" .rs
      fi
    done | sort | awk '{ printf "%s%s", (NR > 1 ? ", " : ""), $0 }')
    [ -n "$ex" ] && echo "- **$crate**: $ex"
  done
  echo

  # Shaders are embedded and addressed by their owning crate, so the crate is part of the name.
  echo "## WGSL shaders (\`crates/*/src/shaders/\`, embedded)"
  echo
  for s in crates/*/src/shaders/*.wgsl; do
    [ -f "$s" ] || continue
    crate=$(echo "$s" | sed -E 's@crates/([^/]+)/.*@\1@' | tr - _)
    echo "- \`embedded://$crate/shaders/$(basename "$s")\`"
  done
  echo

  echo "## Environment variables"
  echo
  echo "> Rust source files referencing \`BENILLA_TBC_*\` and \`WOW_*\` variables."
  echo
  # Match quoted names, including those passed through helpers. Skip bare prefixes.
  # The probe registry `capture/probe_env.rs` is a table, not a read site, so it is left out.
  grep -rHoE --include='*.rs' '"(BENILLA_TBC|WOW)_[A-Z0-9_]*[A-Z0-9]"' crates 2>/dev/null \
    | grep -v '^crates/benilla-app/src/capture/probe_env\.rs:' \
    | sed -E 's@^crates/@@; s/:"/\t/; s/"$//' \
    | awk -F'\t' '{print $2 "\t" $1}' | sort -u \
    | awk -F'\t' '$1 != v { if (v) print line; v = $1; line = "- `" $1 "` — " $2; next }
                  { line = line ", " $2 }
                  END { if (v) print line }'
  echo

  # Every script, with the first sentence of its own header.
  echo "## Scripts (\`scripts/\`)"
  echo
  for f in scripts/*.py scripts/*.sh scripts/*/*.py scripts/*/*.sh scripts/*/*.lua; do
    [ -f "$f" ] || continue
    # The summary: the header's first non-empty content after the shebang, comment or docstring
    # markers stripped, joined until its first blank line, cut at a sentence end or ~150 chars.
    summary=$(awk '
      NR == 1 && /^#!/ { next }
      /^@echo off/ { next }
      { line = $0
        sub(/^[[:space:]]*(r?"""|#|\/\/|--|rem)[[:space:]]?/, "", line)
        if (line ~ /^[[:space:]]*$/) { if (got) exit; else next }
        if (line ~ /^"""/) exit
        got = 1; out = out (out ? " " : "") line }
      END { print out }' "$f" | sed -E 's/\*\*//g; s/^[A-Za-z0-9_.\/-]+ (—|--) //; s/^([^.]*[.!?])([[:space:]]|$).*/\1/; s/^(.{150}).+/\1…/')
    echo "- \`${f#scripts/}\` — $summary"
  done
  echo

} > target/engine-map.md || exit 1

echo "genmap: wrote target/engine-map.md"
