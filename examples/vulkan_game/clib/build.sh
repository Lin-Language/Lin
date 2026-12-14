#!/bin/sh
# Rebuilds libs/libvkshim.so from clib/vkshim.c. Needs a C compiler, libvulkan-dev, and the SDL3
# headers matching the vendored libSDL3 (SDL3 3.4.10: pass its include dir as $1, default
# /usr/local/include).
set -e
here=$(cd "$(dirname "$0")" && pwd)
inc=${1:-/usr/local/include}
cc -O2 -fPIC -shared -Wall -I"$inc" -o "$here/../libs/libvkshim.so" "$here/vkshim.c" \
  -L"$here/../libs" -lSDL3 -lvulkan -Wl,-rpath,'$ORIGIN' -Wl,-soname,libvkshim.so
