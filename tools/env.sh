# Project-local isolation
# ========================
# Everything this project needs lives inside this directory or inside
# ~/.local/opt/flutter.  Nothing is installed into the system Python, the
# system Flutter (there is none), or the shared ~/.pub-cache.
#
#   source tools/env.sh
#
# After that:
#   nvfku ...           # native engine CLI (build with Cargo first)
#   flutter ...         # pinned SDK
#   dart ...            # pinned SDK

# --- resolve the project root from this file's own location ---------------
_DLSS5_ENV_SELF="${BASH_SOURCE[0]:-${(%):-%x}}"
DLSS5_ROOT="$(cd "$(dirname "$_DLSS5_ENV_SELF")/.." && pwd)"
export DLSS5_ROOT

# --- Rust CLI: no interpreter or automatic build at launch --------------
export PATH="$DLSS5_ROOT/tools/bin:$PATH"

# --- Flutter/Dart: pinned SDK + project-local package cache ---------------
export FLUTTER_ROOT="${FLUTTER_ROOT:-$HOME/.local/opt/flutter}"
export PUB_CACHE="$DLSS5_ROOT/.pub-cache"
export PATH="$FLUTTER_ROOT/bin:$FLUTTER_ROOT/bin/cache/dart-sdk/bin:$PATH"

# --- CMake: use the project-local copy when the system has none -----------
# Flutter's Linux desktop build requires CMake, which is not part of a base
# CachyOS install and would otherwise need `sudo pacman -S cmake`. A prebuilt
# archive in ~/.local/opt keeps the toolchain inside this project's isolation
# boundary and needs no root.
if [ -x "$HOME/.local/opt/cmake/bin/cmake" ]; then
  export PATH="$HOME/.local/opt/cmake/bin:$PATH"
  export CMAKE_ROOT="$HOME/.local/opt/cmake/share/cmake-4.2"
fi

# --- keep build output off the NTFS mount's slow paths --------------------
# The project lives on an ntfs3 mount.  Flutter writes a lot of small files
# during a build; keeping the *build* directory on the native filesystem is
# dramatically faster than writing through ntfs3.
export DLSS5_BUILD_DIR="${DLSS5_BUILD_DIR:-$HOME/.cache/nvfku-build}"

# --- engine state (journals, backups, download cache) ---------------------
export DLSS5_STATE_DIR="${DLSS5_STATE_DIR:-$HOME/.local/share/nvfku}"

# --- prefer direct connections for the tool's downloads ------------------
# The engine tries direct HTTPS first by default and may use an ambient proxy
# after transient connection failures. Set DLSS5_HTTP_PROXY to a proxy URL to
# try that proxy first.
export DLSS5_HTTP_PROXY="${DLSS5_HTTP_PROXY:-direct}"

echo "nvfku env ready"
echo "  root      $DLSS5_ROOT"
echo "  engine    $DLSS5_ROOT/engine-rs/target/release/nvfku"
echo "  flutter   $FLUTTER_ROOT"
echo "  pub cache $PUB_CACHE"
echo "  state     $DLSS5_STATE_DIR"
