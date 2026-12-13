#!/usr/bin/env bash
set -euo pipefail

cache="${1:?CMakeCache.txt path is required}"
[[ -f "$cache" ]] || { echo "Missing CMake cache: $cache" >&2; exit 1; }

require_cache_value() {
  local key="$1" expected="$2" line value
  line="$(grep -E "^${key}:[^=]+=" "$cache")" || {
    echo "Missing CMake cache value: $key" >&2; return 1;
  }
  [[ "$line" != *$'\n'* ]] || { echo "Duplicate CMake cache value: $key" >&2; return 1; }
  value="${line#*=}"
  printf '%s=%s\n' "$key" "$value"
  [[ "$value" == "$expected" ]] || {
    echo "Unexpected CMake cache value: $key" >&2; return 1;
  }
}

require_cache_value GGML_NATIVE OFF
require_cache_value GGML_CPU_ARM_ARCH armv8-a
for feature in DOTPROD MATMUL_INT8 SVE SME FP16_VECTOR_ARITHMETIC; do
  key="HAVE_${feature}"
  line="$(grep -E "^${key}:[^=]+=" "$cache")" || {
    echo "Missing ARM feature probe: $key" >&2; exit 1;
  }
  [[ "$line" != *$'\n'* ]] || { echo "Duplicate ARM feature probe: $key" >&2; exit 1; }
  value="${line#*=}"
  case "$value" in
    ''|0|FALSE|OFF|NO|N|IGNORE|NOTFOUND|*-NOTFOUND)
      printf 'Windows ARM64 observed %s=%s (CMake false)\n' "$key" "${value:-<empty>}" ;;
    *) echo "Windows ARM64 optional feature is enabled: $key=$value" >&2; exit 1 ;;
  esac
done
