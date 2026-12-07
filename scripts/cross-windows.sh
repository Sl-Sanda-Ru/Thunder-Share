#!/usr/bin/env bash
# Cross-compile Windows binaries from Linux with llvm-mingw (no MSVC needed).
# Requires rustup (default ~/.cargo/bin) with: rustup target add x86_64-pc-windows-gnullvm
# and llvm-mingw (https://github.com/mstorsjo/llvm-mingw), default ~/.local/opt/llvm-mingw.
set -euo pipefail
cd "$(dirname "$0")/.."
LLVM_MINGW="${LLVM_MINGW:-$HOME/.local/opt/llvm-mingw}"
export PATH="$HOME/.cargo/bin:$LLVM_MINGW/bin:$PATH"
for T in ${TARGETS:-x86_64-pc-windows-gnullvm}; do
  A="${T%%-*}"; U=$(echo "$T" | tr 'a-z-' 'A-Z_')
  export "CC_${T//-/_}=$A-w64-mingw32-clang" "AR_${T//-/_}=llvm-ar" "CARGO_TARGET_${U}_LINKER=$A-w64-mingw32-clang"
  rustup run stable cargo build --release --locked -p tshare-gui --target "$T"
  ls -la "${CARGO_TARGET_DIR:-target}/$T/release/"*.exe
done
