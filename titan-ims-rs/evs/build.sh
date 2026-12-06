#!/bin/bash
# Build libtitan-evs.so (titan_evs.c + the 3GPP EVS floating-point reference, TS 26.443) for
# the phone, and a host copy for titan-ims's tests. The codec's sources are unpacked in
# out/evs/src/c-code from 3GPP's 26443-j00.zip; they and the library stay local (EVS is
# patent-encumbered: never committed or published). Run on the Mac from the project root:
#   userspace/titan-ims-rs/evs/build.sh   -> out/evs/aarch64/libtitan-evs.so
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	set -e
	C=/workspace/out/evs/src/c-code
	W=/workspace/userspace/titan-ims-rs/evs
	SRCS=$(ls $C/lib_com/*.c $C/lib_enc/*.c $C/lib_dec/*.c | grep -vE "/(encoder|decoder)\.c$")
	for t in aarch64; do
		O=/workspace/out/evs/$t; mkdir -p $O/obj
		CC=aarch64-linux-gnu-gcc
		for f in $SRCS $W/titan_evs.c; do
			o=$O/obj/$(basename $(dirname $f))_$(basename $f .c).o
			[ $o -nt $f ] && [ $o -nt $W/titan_evs.c -o $f != $W/titan_evs.c ] || echo "$CC -O2 -fPIC -w -DRELEASE -I$C/lib_com -I$C/lib_enc -I$C/lib_dec -c $f -o $o"
		done | xargs -P8 -I{} sh -c "{}"
		$CC -shared -o $O/libtitan-evs.so $O/obj/*.o -lm
		aarch64-linux-gnu-strip $O/libtitan-evs.so
		ls -la $O/libtitan-evs.so
	done'
