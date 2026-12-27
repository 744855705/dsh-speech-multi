#!/usr/bin/env bash
# Read-only macOS shared-engine lock diagnostic collector.
# Prints host facts, relevant processes, lock files (contents + lsof holders),
# GPU coordination files and engine binary SHA-256 consistency.
# Output can include local IPC tokens from lock files; do not publish it publicly.
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: scripts/diagnose-macos-lock.sh [--data-root <path>]

Collect a read-only diagnostic report for the shared dsh-speech-multi engine.
  --data-root <path>  Shared DSH data root (default: $DSH_HOME/speech-to-text/multi or ~/.dsh/speech-to-text/multi)
  -h, --help          Show this help
USAGE
}

data_root=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --data-root)
      if [ "$#" -lt 2 ]; then
        echo "error: --data-root requires a path" >&2
        exit 2
      fi
      data_root="$2"
      shift 2
      ;;
    --data-root=*)
      data_root="${1#--data-root=}"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

detect_data_root() {
  local candidate
  if [ -n "${DSH_SPEECH_DATA_ROOT:-}" ] && [ -d "${DSH_SPEECH_DATA_ROOT}" ]; then
    printf '%s\n' "${DSH_SPEECH_DATA_ROOT}"
    return 0
  fi
  if [ -n "${DSH_HOME:-}" ]; then
    candidate="${DSH_HOME%/}/speech-to-text/multi"
    if [ -d "$candidate" ]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  fi
  candidate="${HOME:-$HOME}/.dsh/speech-to-text/multi"
  if [ -d "$candidate" ]; then
    printf '%s\n' "$candidate"
    return 0
  fi
  if [ -n "${DSH_HOME:-}" ]; then
    printf '%s\n' "${DSH_HOME%/}/speech-to-text/multi"
  else
    printf '%s\n' "$candidate"
  fi
}

if [ -z "$data_root" ]; then
  data_root="$(detect_data_root)"
fi
if [ -z "$data_root" ]; then
  echo "error: could not determine a data root; pass --data-root <path>" >&2
  exit 2
fi

script_dir="$(cd "$(dirname "$0")" 2>/dev/null && pwd || true)"
repo_root="$(cd "${script_dir:-.}/.." 2>/dev/null && pwd || true)"

echo "=== [1/5] Host information ==="
echo "dataRoot: $data_root"
echo "hostname: $(hostname 2>/dev/null || printf 'unknown')"
if command -v scutil >/dev/null 2>&1; then
  echo "LocalHostName: $(scutil --get LocalHostName 2>/dev/null || printf 'unavailable')"
else
  echo "LocalHostName: (scutil unavailable)"
fi
echo "uname: $(uname -a 2>/dev/null || printf 'unknown')"

echo
echo "=== [2/5] Relevant processes ==="
echo "ps -axo pid,ppid,stat,lstart,command (dsh-speech-engine, dsh-speech-ime-helper, llama-server, crispasr):"
ps -axo pid,ppid,stat,lstart,command 2>/dev/null \
  | grep -E '[d]sh-speech-engine|[d]sh-speech-ime-helper|[l]lama-server|[c]rispasr' \
  || true

echo
echo "=== [3/5] Lock files ==="
for lock_dir in "$data_root/run" "$data_root/locks" "$data_root/gpu"; do
  echo "--- lock directory: $lock_dir ---"
  if [ ! -d "$lock_dir" ]; then
    echo "(missing)"
    continue
  fi
  ls -la "$lock_dir" 2>/dev/null || true
  find "$lock_dir" -maxdepth 1 -type f \( -name '*.lock' -o -name '*.lock.oslock' \) -print 2>/dev/null \
    | sort \
    | while IFS= read -r lock_file; do
        [ -n "$lock_file" ] || continue
        echo "--- lock file: $lock_file ---"
        if [ -r "$lock_file" ]; then
          cat "$lock_file" 2>/dev/null || true
          printf '\n'
        else
          echo "(unreadable)"
        fi
        if command -v lsof >/dev/null 2>&1; then
          echo "lsof holders for $lock_file:"
          lsof "$lock_file" 2>/dev/null || echo "(no holder reported)"
        else
          echo "lsof: unavailable"
        fi
      done
done

echo
echo "=== [4/5] GPU coordination files ==="
for name in servers.json vram-ledger.json selections.json; do
  path="$data_root/gpu/$name"
  echo "--- $path ---"
  if [ -r "$path" ]; then
    cat "$path" 2>/dev/null || true
    printf '\n'
  else
    echo "(missing)"
  fi
done

file_sha256() {
  local file="$1"
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print $1}'
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print $1}'
  else
    printf 'unavailable'
  fi
}

echo
echo "=== [5/5] Engine binaries and SHA-256 consistency ==="
binaries=()
add_binary() {
  local candidate="$1"
  local existing
  if [ -z "$candidate" ] || [ ! -f "$candidate" ]; then
    return 0
  fi
  if [ "${#binaries[@]}" -gt 0 ]; then
    for existing in "${binaries[@]}"; do
      if [ "$existing" = "$candidate" ]; then
        return 0
      fi
    done
  fi
  binaries+=("$candidate")
}

if [ -n "${DSH_SPEECH_ENGINE_BIN:-}" ]; then
  echo "DSH_SPEECH_ENGINE_BIN: $DSH_SPEECH_ENGINE_BIN"
  if [ ! -f "$DSH_SPEECH_ENGINE_BIN" ]; then
    echo "warning: DSH_SPEECH_ENGINE_BIN does not name an existing file"
  fi
  add_binary "$DSH_SPEECH_ENGINE_BIN"
fi
add_binary "$repo_root/bin/darwin-arm64/dsh-speech-engine"
add_binary "$repo_root/bin/darwin-x64/dsh-speech-engine"
add_binary "${HOME:-}/Library/Input Methods/DSH Speech IME.app/Contents/Resources/app/dsh-speech-engine"
add_binary "/Applications/DSH Speech IME.app/Contents/Resources/app/dsh-speech-engine"
add_binary "/Library/Input Methods/DSH Speech IME.app/Contents/Resources/app/dsh-speech-engine"
add_binary "$repo_root/ime/dist/macos/DSH Speech IME.app/Contents/Resources/app/dsh-speech-engine"
if resolved_bin="$(command -v dsh-speech-engine 2>/dev/null)" && [ -n "$resolved_bin" ]; then
  add_binary "$resolved_bin"
fi
while IFS= read -r running_bin; do
  add_binary "$running_bin"
done < <(ps -ww -axo command= 2>/dev/null | sed -n 's/^\(.*\/dsh-speech-engine\).*/\1/p' || true)

first_hash=""
mismatch=0
found=0
if [ "${#binaries[@]}" -gt 0 ]; then
  for binary in "${binaries[@]}"; do
    hash="$(file_sha256 "$binary")"
    echo "$hash  $binary"
    found=$((found + 1))
    if [ -z "$first_hash" ]; then
      first_hash="$hash"
    elif [ "$hash" != "$first_hash" ]; then
      mismatch=1
    fi
  done
fi
if [ "$found" -eq 0 ]; then
  echo "no dsh-speech-engine binary found in known locations"
elif [ "$mismatch" -eq 1 ]; then
  echo "SHA-256 consistency: MISMATCH"
else
  echo "SHA-256 consistency: CONSISTENT ($found binary/binaries)"
fi
