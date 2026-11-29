#!/usr/bin/env bash
# Builds the AppImage with `cargo appimage` and names it rust-edm-<version>-<arch>.AppImage.
# cargo-appimage always writes target/appimage/rust-edm.AppImage; the version comes from the
# package version in Cargo.toml. Extra arguments are passed on to `cargo appimage`.
set -euo pipefail

cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
if [ -z "$version" ]; then
  echo "error: no package version found in Cargo.toml" >&2
  exit 1
fi
arch=$(uname -m)

cargo appimage "$@"

out="target/appimage/rust-edm-${version}-${arch}.AppImage"
mv -f target/appimage/rust-edm.AppImage "$out"
echo "$out"
