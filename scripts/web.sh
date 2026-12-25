#!/bin/sh
# Builds the browser demo into dist/web, ready to serve as static files.
#
# Needs the wasm32-unknown-unknown target and the wasm-bindgen CLI at Cargo.lock's version.
# Shrinks the wasm with binaryen's wasm-opt when it's installed.
set -eu
cd "$(dirname "$0")/.."

version=$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/"/, "", $3); print $3 }' Cargo.lock)
bindgen=$(command -v wasm-bindgen || echo "${CARGO_HOME:-$HOME/.cargo}/bin/wasm-bindgen")
if [ "$("$bindgen" --version 2>/dev/null)" != "wasm-bindgen $version" ]; then
    echo "web.sh: needs wasm-bindgen $version: cargo install wasm-bindgen-cli --version $version --locked" >&2
    exit 1
fi

# Built for size, with the builder's home folder kept out of panic messages.
export CARGO_PROFILE_RELEASE_OPT_LEVEL=z CARGO_PROFILE_RELEASE_LTO=fat \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_PROFILE_RELEASE_STRIP=debuginfo
target=${CARGO_TARGET_DIR:-target}
cargo rustc --locked --release --lib --crate-type cdylib --target wasm32-unknown-unknown \
    --target-dir "$target" \
    --config "target.wasm32-unknown-unknown.rustflags=['--remap-path-prefix=$HOME=/home']"

out=dist/web
mkdir -p "$out"
"$bindgen" --target web --no-typescript --remove-name-section --out-dir "$out" --out-name app \
    "$target/wasm32-unknown-unknown/release/graft.wasm"
if command -v wasm-opt >/dev/null 2>&1; then
    wasm-opt -Oz --enable-simd --enable-bulk-memory --enable-nontrapping-float-to-int \
        --enable-sign-ext --enable-reference-types --enable-mutable-globals --enable-multivalue \
        --enable-exception-handling "$out/app_bg.wasm" -o "$out/app_bg.opt.wasm"
    mv "$out/app_bg.opt.wasm" "$out/app_bg.wasm"
fi
cp web/index.html docs/still-dark.png docs/still-light.png "$out/"
echo "Built $out"
