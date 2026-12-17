#!/usr/bin/env bash
# Build a release tarball for the host architecture into dist/.
set -euo pipefail
cd "$(dirname "$0")/.."
version="${PCAST_VERSION:-$(cargo pkgid | sed 's/.*[#@]//')}"
arch="$(uname -m)"
name="pcast-${version#v}-linux-${arch}"
cargo build --release --locked
rm -rf "dist/$name"
mkdir -p "dist/$name"
cp target/release/pcast LICENSE README.md CHANGELOG.md "dist/$name/"
tar -C dist -czf "dist/$name.tar.gz" "$name"
(cd dist && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
rm -rf "dist/$name"
echo "dist/$name.tar.gz"
