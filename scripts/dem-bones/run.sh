#!/usr/bin/env bash
# Build the dem-bones test driver (test only; nothing here ships).
# Fetches dem-bones (BSD-3-Clause) and Eigen (MPL-2.0) into a cache folder.
# Usage: scripts/dem-bones/run.sh            -> prints the driver path
#        then see docs/dem-bones-reference.md for the benchmark command.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
cache="${UNREALIZER_DEM_BONES_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/unrealizer-dem-bones}"
dem_rev="${DEM_BONES_REV:-master}"
eigen_rev="${EIGEN_REV:-3.4.0}"
mkdir -p "$cache"
if [ ! -d "$cache/dem-bones" ]; then
  git -c advice.detachedHead=false clone --depth 1 --branch "$dem_rev" https://github.com/electronicarts/dem-bones.git "$cache/dem-bones" >&2
fi
if [ ! -d "$cache/eigen" ]; then
  git -c advice.detachedHead=false clone --depth 1 --branch "$eigen_rev" https://gitlab.com/libeigen/eigen.git "$cache/eigen" >&2
fi
out="$cache/dem-bones-driver"
if [ ! -x "$out" ] || [ "$here/driver.cpp" -nt "$out" ]; then
  omp=""
  if echo 'int main(){}' | "${CXX:-g++}" -fopenmp -x c++ - -o /dev/null 2>/dev/null; then omp="-fopenmp"; fi
  "${CXX:-g++}" -O2 -std=c++17 $omp -I"$cache/dem-bones/include" -I"$cache/eigen" \
    "$here/driver.cpp" -o "$out" >&2
fi
echo "$out"
