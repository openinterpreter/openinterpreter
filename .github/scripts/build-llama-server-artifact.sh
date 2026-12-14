#!/usr/bin/env bash
set -euo pipefail

: "${TARGET:?TARGET is required}"
: "${GITHUB_WORKSPACE:?GITHUB_WORKSPACE is required}"
: "${RUNNER_TEMP:?RUNNER_TEMP is required}"

source_dir="${GITHUB_WORKSPACE}/llama.cpp"
expected_commit=171527522610996f5f0acf12334e185156ca8f44
[[ "$(git -C "$source_dir" rev-parse HEAD)" == "$expected_commit" ]] || {
  echo 'Unexpected llama.cpp source revision' >&2
  exit 1
}

build_dir="${RUNNER_TEMP}/llama-server-build-${TARGET}"
artifact_dir="${GITHUB_WORKSPACE}/dist/llama-server/${TARGET}"
mkdir -p "$artifact_dir"
cmake_args=(
  -S "$source_dir" -B "$build_dir" -DCMAKE_BUILD_TYPE=Release
  -DBUILD_SHARED_LIBS=OFF -DGGML_BACKEND_DL=OFF -DGGML_NATIVE=OFF
  -DGGML_OPENMP=OFF -DGGML_BLAS=OFF -DGGML_LLAMAFILE=OFF
  -DLLAMA_OPENSSL=OFF -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_APP=OFF
  -DLLAMA_BUILD_UI=OFF -DLLAMA_USE_PREBUILT_UI=OFF
  -DLLAMA_BUILD_EXAMPLES=OFF -DLLAMA_BUILD_SERVER=ON
)

case "$TARGET" in
  x86_64-unknown-linux-musl|aarch64-unknown-linux-musl)
    arch="${TARGET%%-*}"
    export LLAMA_LINK_DIR="$build_dir"
    link_launcher="python3;${GITHUB_WORKSPACE}/.github/scripts/llama_linux_link.py"
    cmake_args+=(
      "-DCMAKE_CXX_LINKER_LAUNCHER=$link_launcher"
      -DCMAKE_C_COMPILER=zig -DCMAKE_C_COMPILER_ARG1=cc
      -DCMAKE_CXX_COMPILER=zig -DCMAKE_CXX_COMPILER_ARG1=c++
      -DCMAKE_C_FLAGS="-target ${arch}-linux-musl"
      -DCMAKE_CXX_FLAGS="-target ${arch}-linux-musl"
      -DCMAKE_EXE_LINKER_FLAGS="-target ${arch}-linux-musl -static"
      -DGGML_METAL=OFF
    )
    ;;
  x86_64-apple-darwin|aarch64-apple-darwin)
    cmake_args+=(-DGGML_METAL=ON -DGGML_METAL_EMBED_LIBRARY=ON)
    ;;
  x86_64-pc-windows-msvc|aarch64-pc-windows-msvc)
    cmake_args+=(-DCMAKE_POLICY_DEFAULT_CMP0091=NEW -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded -DGGML_METAL=OFF)
    # Upstream's cl.exe ARM backend probes the runner and rejects non-native
    # builds. clang-cl accepts an explicit baseline without dotprod or i8mm.
    if [[ "$TARGET" == aarch64-pc-windows-msvc ]]; then
      command -v clang-cl >/dev/null || { echo 'clang-cl is required for the Windows ARM64 baseline' >&2; exit 1; }
      command -v ninja >/dev/null || { echo 'ninja is required for the Windows ARM64 baseline' >&2; exit 1; }
      cmake_args+=(-G Ninja -DCMAKE_C_COMPILER=clang-cl -DCMAKE_CXX_COMPILER=clang-cl -DGGML_CPU_ARM_ARCH=armv8-a)
    fi
    ;;
  *) echo "Unsupported target: $TARGET" >&2; exit 1 ;;
esac

python_command=python3
if ! command -v python3 >/dev/null 2>&1; then python_command=python; fi
if [[ "$TARGET" == *-linux-musl ]]; then
  "$python_command" "${GITHUB_WORKSPACE}/.github/scripts/llama_server_artifacts.py" collect-musl-notice \
    "${artifact_dir}/LICENSE-musl"
  "$python_command" "${GITHUB_WORKSPACE}/.github/scripts/llama_server_artifacts.py" toolchain-notices \
    "${GITHUB_WORKSPACE}/zig-notices" "$artifact_dir"
fi
cmake "${cmake_args[@]}"
if [[ "$TARGET" == aarch64-pc-windows-msvc ]]; then
  bash "${GITHUB_WORKSPACE}/.github/scripts/check-llama-arm64-baseline.sh" "$build_dir/CMakeCache.txt"
fi
cmake --build "$build_dir" --config Release --target llama-server --parallel 2
binary="${build_dir}/bin/llama-server"
suffix=""
if [[ "$TARGET" == *windows* ]]; then
  if [[ "$TARGET" == aarch64-pc-windows-msvc ]]; then
    binary="${build_dir}/bin/llama-server.exe"
  else
    binary="${build_dir}/bin/Release/llama-server.exe"
  fi
  suffix=.exe
fi
[[ -f "$binary" ]] || { echo "Build did not create $binary" >&2; exit 1; }
# Preserve the pre-strip defined-symbol inventory in the target CI log. A
# negative result cannot prove absence of optimized or header-only components.
"$python_command" "${GITHUB_WORKSPACE}/.github/scripts/llama_server_artifacts.py" symbol-linkage "$binary"
case "$TARGET" in
  *apple*) strip -x "$binary" ;;
  *windows*)
    command -v llvm-strip >/dev/null || { echo 'llvm-strip is required' >&2; exit 1; }
    llvm-strip --strip-debug "$binary" ;;
  *linux-musl) ;; # Check the final link identity before stripping the staged file.
esac
cp "$binary" "${artifact_dir}/llama-server-${TARGET}${suffix}"
if [[ "$TARGET" == *-linux-musl ]]; then
  "$python_command" "${GITHUB_WORKSPACE}/.github/scripts/llama_linux_link.py" finish \
    "${artifact_dir}/llama-server-${TARGET}"
fi
cp "${source_dir}/LICENSE" "${artifact_dir}/LICENSE-llama.cpp"
cp "${source_dir}/licenses/LICENSE-jsonhpp" "${artifact_dir}/LICENSE-jsonhpp"
cp "${source_dir}/vendor/cpp-httplib/LICENSE" "${artifact_dir}/LICENSE-httplib"

"$python_command" "${GITHUB_WORKSPACE}/.github/scripts/llama_server_artifacts.py" vendor-notices \
  "$source_dir" "${artifact_dir}/LICENSE-vendors"
"$python_command" "${GITHUB_WORKSPACE}/.github/scripts/llama_server_artifacts.py" normalize-notices "$artifact_dir"
"$python_command" "${GITHUB_WORKSPACE}/.github/scripts/llama_server_artifacts.py" check \
  "$TARGET" "${artifact_dir}/llama-server-${TARGET}${suffix}"
