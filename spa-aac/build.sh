#!/bin/bash
# Build PipeWire's Bluetooth AAC codec plugin (libspa-codec-bluez5-aac.so) for the phone.
# Debian 12's libspa-0.2-bluetooth leaves AAC out because its encoder, fdk-aac, is in non-free.
# This builds fdk-aac 2.0.2 from source as a static, position-independent library and links
# it into the plugin from PipeWire 0.3.65's source (the phone's version; Debian's patches do
# not touch the Bluetooth codecs), in the Debian 12 rootfs tree inside the build container.
# Sources (from deb.debian.org, see docs/desktop.md) are expected in out/aac-src/:
#   pipewire_0.3.65.orig.tar.bz2  fdk-aac_2.0.2.orig.tar.gz
# From the project root:  userspace/spa-aac/build.sh  -> out/libspa-codec-bluez5-aac.so
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.spa-aac-build.sh" <<'IN'
set -euo pipefail
C=/tmp/debian-rootfs
W=$C/tmp/spa-aac
rm -rf $W && mkdir -p $W
tar xjf /workspace/out/aac-src/pipewire_0.3.65.orig.tar.bz2 -C $W
tar xzf /workspace/out/aac-src/fdk-aac_2.0.2.orig.tar.gz -C $W
chroot $C /bin/sh -e -c '
cd /tmp/spa-aac
# fdk-aac: every lib*/src/*.cpp (exactly the list in its Makefile.am), with its own flags
F=fdk-aac-2.0.2
INC=$(for d in $F/lib*/include; do printf -- "-I%s " $d; done)
mkdir -p fdk-obj fdk/include/fdk-aac fdk/lib
for s in $F/lib*/src/*.cpp; do
  echo "g++ -O2 -fPIC -fno-exceptions -fno-rtti -fvisibility=hidden $INC -c $s -o fdk-obj/$(basename $s .cpp).o"
done | xargs -P "$(nproc)" -I{} sh -c "{}"
ar rcs fdk/lib/libfdk-aac.a fdk-obj/*.o
cp $F/libAACenc/include/aacenc_lib.h $F/libAACdec/include/aacdecoder_lib.h \
   $F/libSYS/include/FDK_audio.h $F/libSYS/include/genericStds.h $F/libSYS/include/machine_type.h \
   $F/libSYS/include/syslib_channelMapDescr.h fdk/include/fdk-aac/
B=pipewire-0.3.65/spa/plugins/bluez5
gcc -O2 -fPIC -shared -fvisibility=hidden -DCODEC_PLUGIN -D_GNU_SOURCE \
  -I pipewire-0.3.65/spa/include -I fdk/include -I $B \
  $B/a2dp-codec-aac.c $B/media-codecs.c \
  fdk/lib/libfdk-aac.a -lm -Wl,--no-undefined -Wl,-z,defs \
  -o libspa-codec-bluez5-aac.so
ldd -r libspa-codec-bluez5-aac.so 2>&1 | grep -E "not found|undefined" || echo "all symbols resolve"
nm -D --defined-only libspa-codec-bluez5-aac.so | grep " T "
'
cp $W/libspa-codec-bluez5-aac.so /workspace/out/
ls -la /workspace/out/libspa-codec-bluez5-aac.so
IN
container exec titan_build_ubuntu bash /workspace/out/.spa-aac-build.sh
