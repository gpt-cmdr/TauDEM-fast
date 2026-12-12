#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
set -euo pipefail
export LC_ALL=C

root=$(cd -- "$(dirname -- "$0")/../.." && pwd)
manifest="$root/rust/Cargo.toml"
target=x86_64-unknown-linux-musl
toolchain=+1.99.1
if [[ $(uname -s) != Linux || $(uname -m) != x86_64 ]]; then
    printf 'Run this script on x64 Linux.\n' >&2
    exit 1
fi
revision=$(git -C "$root" rev-parse --verify HEAD)
epoch=$(git -C "$root" show -s --format=%ct "$revision")
if [[ -n $(git -C "$root" status --porcelain --untracked-files=normal) ]]; then
    printf 'Build release assets from a clean checkout.\n' >&2
    exit 1
fi

out=$(realpath -m -- "${1:-$root/dist}")
mkdir -p -- "$out"
export CARGO_TARGET_DIR=$(realpath -m -- "${CARGO_TARGET_DIR:-$root/rust/target}")
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export TAUDEM_FAST_GIT_SHA=$revision
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' "$manifest")
name="taudem-fast-v$version"

cargo "$toolchain" build --manifest-path "$manifest" --release --locked --target "$target"
cargo "$toolchain" test --manifest-path "$manifest" --release --locked --target "$target"
exe="$CARGO_TARGET_DIR/$target/release/taudem-fast"
program_headers=$(readelf --program-headers --wide "$exe")
dynamic_tags=$(readelf --dynamic --wide "$exe")
if [[ "$program_headers" == *INTERP* || "$dynamic_tags" == *'(NEEDED)'* ]]; then
    printf '%s has a runtime shared-library dependency.\n' "$exe" >&2
    exit 1
fi
[[ $("$exe" --version) == "taudem-fast $version" ]]

stage=$(mktemp -d -- "$out/.taudem-fast.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
mkdir -p -- \
    "$stage/binary/licenses/taudem-fast-terrio" \
    "$stage/binary/licenses/lz4_flex-0.14.2" \
    "$stage/binary/licenses/snap-1.1.2" \
    "$stage/binary/licenses/arrow-59.3.3" \
    "$stage/binary/licenses/arrow-array-59.3.3" \
    "$stage/binary/licenses/brotli-8.0.4" \
    "$stage/binary/licenses/encoding_rs-0.8.44" \
    "$stage/binary/licenses/jpeg-encoder-0.7.1" \
    "$stage/$name-source"
install -m 0755 -- "$exe" "$stage/binary/taudem-fast"
install -m 0644 -- "$root/LICENSE" "$stage/binary/LICENSE"
install -m 0644 -- "$root/license.txt" "$stage/binary/UPSTREAM-LICENSE.txt"
install -m 0644 -- "$root/license.txt" "$stage/binary/license.txt"
install -m 0644 -- "$root/THIRD_PARTY_NOTICES.md" "$stage/binary/THIRD_PARTY_NOTICES.md"
install -m 0644 -- "$root/licenses/taudem-fast-terrio/LICENSE" "$stage/binary/licenses/taudem-fast-terrio/LICENSE"
install -m 0644 -- "$root/licenses/taudem-fast-terrio/NOTICE" "$stage/binary/licenses/taudem-fast-terrio/NOTICE"
install -m 0644 -- "$root/licenses/lz4_flex-0.14.2/LICENSE" "$stage/binary/licenses/lz4_flex-0.14.2/LICENSE"
install -m 0644 -- "$root/licenses/snap-1.1.2/COPYING" "$stage/binary/licenses/snap-1.1.2/COPYING"
install -m 0644 -- "$root/licenses/arrow-59.3.3/NOTICE.txt" "$stage/binary/licenses/arrow-59.3.3/NOTICE.txt"
install -m 0644 -- "$root/licenses/arrow-array-59.3.3/LICENSE-MIT" "$stage/binary/licenses/arrow-array-59.3.3/LICENSE-MIT"
install -m 0644 -- "$root/licenses/brotli-8.0.4/LICENSE.BSD-3-Clause" "$stage/binary/licenses/brotli-8.0.4/LICENSE.BSD-3-Clause"
install -m 0644 -- "$root/licenses/brotli-8.0.4/LICENSE.MIT" "$stage/binary/licenses/brotli-8.0.4/LICENSE.MIT"
install -m 0644 -- "$root/licenses/encoding_rs-0.8.44/COPYRIGHT" "$stage/binary/licenses/encoding_rs-0.8.44/COPYRIGHT"
install -m 0644 -- "$root/licenses/encoding_rs-0.8.44/LICENSE-WHATWG" "$stage/binary/licenses/encoding_rs-0.8.44/LICENSE-WHATWG"
install -m 0644 -- "$root/licenses/jpeg-encoder-0.7.1/LICENSE-IJG" "$stage/binary/licenses/jpeg-encoder-0.7.1/LICENSE-IJG"
printf '%s\n' \
    "TauDEM-fast $version ($target)" \
    "Revision $revision" \
    'Corresponding source and third-party notices' \
    "https://github.com/gpt-cmdr/TauDEM-fast/releases/download/v$version/$name-source.tar.gz" \
    > "$stage/binary/SOURCE.txt"

# Git and Cargo provide the exact source tree and dependencies for offline builds.
source_dir="$stage/$name-source"
git -C "$root" archive "$revision" | tar -xf - -C "$source_dir"
install -m 0644 -- "$stage/binary/SOURCE.txt" "$source_dir/SOURCE.txt"
mkdir -p -- "$source_dir/.cargo"
(
    cd -- "$source_dir"
    cargo "$toolchain" vendor --manifest-path rust/Cargo.toml --locked --versioned-dirs \
        vendor > .cargo/config.toml
    cargo "$toolchain" metadata --manifest-path rust/Cargo.toml --frozen --format-version 1 > /dev/null
)

pack() {
    local directory=$1 archive=$2
    shift 2
    tar --sort=name --format=gnu --mtime="@$epoch" --owner=0 --group=0 --numeric-owner \
        -C "$directory" -cf - -- "$@" | gzip -n > "$stage/$archive"
}
pack "$stage/binary" "$name-$target.tar.gz" \
    LICENSE SOURCE.txt THIRD_PARTY_NOTICES.md UPSTREAM-LICENSE.txt license.txt licenses taudem-fast
pack "$stage" "$name-source.tar.gz" "$name-source"
mv -- "$stage/$name-$target.tar.gz" "$stage/$name-source.tar.gz" "$out/"
(
    cd -- "$out"
    sha256sum -- "$name-$target.tar.gz" "$name-source.tar.gz"
)