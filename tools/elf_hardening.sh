#!/usr/bin/env bash
set -euo pipefail

# Shared Linux ELF hardening and optional glibc ceiling verifier.
# Usage: bash tools/elf_hardening.sh [--elf32] [--require-cet] [--max-glibc X.Y[.Z]] <elf-path> [<elf-path>...]

expected_class="ELF64"
require_cet=0
max_glibc=""
files=()

while [ "$#" -gt 0 ]; do
  case "$1" in
    --elf32)
      expected_class="ELF32"
      shift
      ;;
    --require-cet)
      require_cet=1
      shift
      ;;
    --max-glibc)
      if [ "$#" -lt 2 ]; then
        echo "Missing version argument for --max-glibc" >&2
        exit 2
      fi
      max_glibc="$2"
      shift 2
      ;;
    --)
      shift
      while [ "$#" -gt 0 ]; do
        files+=("$1")
        shift
      done
      ;;
    -*)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
    *)
      files+=("$1")
      shift
      ;;
  esac
done

if [ "${#files[@]}" -eq 0 ]; then
  echo "Usage: $0 [--elf32] [--require-cet] [--max-glibc X.Y[.Z]] <elf-path>..." >&2
  exit 2
fi

if ! command -v readelf >/dev/null 2>&1; then
  echo "readelf is required to verify Linux ELF hardening" >&2
  exit 1
fi

verify_one() {
  local elf="$1"
  if [ ! -f "$elf" ]; then
    echo "ELF hardening check failed: file not found: $elf" >&2
    exit 1
  fi

  local hdr phdrs dyn stack_flags
  hdr="$(readelf -h "$elf")"
  if ! grep -qE "^[[:space:]]*Class:[[:space:]]+${expected_class}\b" <<<"$hdr"; then
    echo "ELF hardening check failed: $elf is not ${expected_class}" >&2
    exit 1
  fi
  if ! grep -qE '^[[:space:]]*Type:[[:space:]]+DYN\b' <<<"$hdr"; then
    echo "ELF hardening check failed: $elf is not PIE/shared ET_DYN" >&2
    exit 1
  fi

  phdrs="$(readelf -lW "$elf")"
  if ! grep -q 'GNU_RELRO' <<<"$phdrs"; then
    echo "ELF hardening check failed: $elf is missing GNU_RELRO" >&2
    exit 1
  fi

  dyn="$(readelf -dW "$elf")"
  if ! grep -qE '\b(BIND_NOW|DF_1_NOW)\b|FLAGS_1.*\bNOW\b' <<<"$dyn"; then
    echo "ELF hardening check failed: $elf is missing Full RELRO (BIND_NOW / FLAGS_1 NOW)" >&2
    exit 1
  fi
  if grep -qE '\((RPATH|RUNPATH)\)' <<<"$dyn"; then
    echo "ELF hardening check failed: $elf contains disallowed RPATH/RUNPATH" >&2
    exit 1
  fi

  stack_flags="$(awk '$1 == "GNU_STACK" {
    flags = ""
    for (i = 7; i < NF; i++) flags = flags $i
    print flags
    exit
  }' <<<"$phdrs")"
  if [ -z "$stack_flags" ]; then
    echo "ELF hardening check failed: $elf is missing GNU_STACK header" >&2
    exit 1
  fi
  if [[ "$stack_flags" == *E* ]]; then
    echo "ELF hardening check failed: $elf has executable stack (GNU_STACK flags='$stack_flags')" >&2
    exit 1
  fi

  local cet_note=""
  if [ "$require_cet" -eq 1 ]; then
    local notes x86_features
    notes="$(readelf -nW "$elf")"
    x86_features="$(grep -i 'x86 feature:' <<<"$notes" || true)"
    if ! grep -qE '\bIBT\b' <<<"$x86_features" || ! grep -qE '\bSHSTK\b' <<<"$x86_features"; then
      echo "ELF hardening check failed: $elf is missing CET GNU_PROPERTY_X86_FEATURE_1_AND (IBT and SHSTK)" >&2
      exit 1
    fi
    cet_note=", CET IBT+SHSTK"
  fi

  local glibc_note=""
  if [ -n "$max_glibc" ]; then
    local verinfo result status ver
    verinfo="$(readelf --version-info "$elf")"
    result="$(awk -v limit="$max_glibc" '
      function cmp(a, b,    pa, pb, i, av, bv) {
        split(a, pa, ".")
        split(b, pb, ".")
        for (i = 1; i <= 3; i++) {
          av = (pa[i] == "" ? 0 : pa[i] + 0)
          bv = (pb[i] == "" ? 0 : pb[i] + 0)
          if (av != bv) return (av > bv ? 1 : -1)
        }
        return 0
      }
      {
        s = $0
        while (match(s, /GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?/)) {
          v = substr(s, RSTART + 6, RLENGTH - 6)
          if (max_v == "" || cmp(v, max_v) > 0) max_v = v
          s = substr(s, RSTART + RLENGTH)
        }
      }
      END {
        if (max_v != "" && cmp(max_v, limit) > 0) {
          print "EXCEEDED " max_v
        } else {
          print "OK " (max_v == "" ? "none" : max_v)
        }
      }
    ' <<<"$verinfo")"
    read -r status ver <<<"$result"
    if [ "$status" != "OK" ]; then
      echo "glibc ceiling check failed: $elf requires GLIBC_${ver} (max allowed ${max_glibc})" >&2
      exit 1
    fi
    glibc_note=", max GLIBC_${ver} <= ${max_glibc}"
  fi

  echo "Verified ${elf} (${expected_class}, PIE/ET_DYN, Full RELRO GNU_RELRO+BIND_NOW, no RPATH/RUNPATH, NX GNU_STACK=${stack_flags}${cet_note}${glibc_note})."
}

for elf in "${files[@]}"; do
  verify_one "$elf"
done
