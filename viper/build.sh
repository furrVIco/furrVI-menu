#!/usr/bin/env sh
# Builds dist/:
#   viper_trainer.dll  the example mod, cross-built for x86_64-pc-windows-msvc
#   viper_waypoint.dll the example store mod
#   viper-patch        the patcher for this machine, with the example mod built in as its default
#   viper-patch.exe    the same patcher for Windows (needs x86_64-w64-mingw32-gcc; skipped without it)
#   viper-<version>-windows.zip  viper-patch.exe with README.txt, viper.toml and licenses (the
#                      player download, viper.exe with VIctory built in, is made on Windows by
#                      .github/workflows/release.yml)
#
# Usage: ./build.sh [mod-dir ...]   (extra mod crates to build into dist/ as well)
# Needs a Rust toolchain; the Windows target is added with rustup if missing. No Windows SDK or
# MSVC linker is needed: mods link with rust-lld and use no system libraries.
set -eu
cd "$(dirname "$0")"
rustup target add x86_64-pc-windows-msvc x86_64-pc-windows-gnu >/dev/null 2>&1 || true
root=$(pwd -P)  # resolved, as the compiler records it (/tmp is a symlink on macOS)

# Keep this machine's absolute paths (panic locations, debug info) out of the binaries: rewrite
# them to short relative prefixes. When several match, rustc applies the last one.
remap() {
  printf '"--remap-path-prefix=%s=%s", ' \
    "$HOME" "~" \
    "${CARGO_HOME:-$HOME/.cargo}" "cargo" \
    "$(rustc --print sysroot)" "rust" \
    "$root" "viper"
}
host=$(rustc -vV | sed -n 's/^host: //p')

# Fails if a built file still contains an absolute path from this machine (or any home directory).
check_paths() {
  if LC_ALL=C grep -a -l -e "$HOME" -e "$root" -e "$(id -un)" "$@" ||
     LC_ALL=C grep -a -l -E '/(Users|home)/[^/[:space:]]+/|[A-Za-z]:\\(Users|Documents and Settings)\\' "$@"; then
    echo "build.sh: the files above contain an absolute path; refusing to ship them" >&2
    exit 1
  fi
}

build_mod() {
  (cd "$1" && cargo build --release --config "target.x86_64-pc-windows-msvc.rustflags=[$(remap)]")
  for dll in "$1"/target/x86_64-pc-windows-msvc/release/*.dll; do
    check_paths "$dll"
    cp "$dll" dist/
  done
}

mkdir -p dist
build_mod mods/examples/trainer
# The example store mod (listed in store/mods.toml).
build_mod mods/examples/waypoint
for extra in "$@"; do
  build_mod "$extra"
done
cargo build --release -p viper-patch --config "target.$host.rustflags=[$(remap)]"
check_paths target/release/viper-patch
# Replace rather than overwrite, so a running copy of the old binary is left alone.
cp target/release/viper-patch dist/.viper-patch.new && mv -f dist/.viper-patch.new dist/viper-patch

# The Windows patcher and the release zip.
if command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
  win=x86_64-pc-windows-gnu
  CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
    cargo build --release -p viper-patch --target $win --config "target.$win.rustflags=[$(remap) \"-C\", \"target-feature=+crt-static\"]"
  check_paths target/$win/release/viper-patch.exe
  cp target/$win/release/viper-patch.exe dist/
  version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
  pkg=dist/viper-$version-windows
  rm -rf "$pkg" "$pkg.zip"
  mkdir "$pkg"
  cp dist/viper-patch.exe mods/examples/trainer/viper.toml "$pkg/"
  cp LICENSE "$pkg/LICENSE.txt"
  cp crates/viper/menu/DejaVu-LICENSE "$pkg/DejaVu-LICENSE.txt"
  sed 's/\r*$/\r/' docs/install-windows.txt > "$pkg/README.txt"
  # Flat, so extracting it into the game folder puts viper-patch.exe next to the game.
  (cd "$pkg" && zip -qrX "../viper-$version-windows.zip" .)
  rm -rf "$pkg"
else
  echo "build.sh: x86_64-w64-mingw32-gcc not found; skipping the Windows patcher and release zip" >&2
fi
echo "built: $(ls dist | tr '\n' ' ')"
