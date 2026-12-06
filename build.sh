#!/bin/bash
# Build the Titan Pocket userspace tools as static aarch64 binaries.
# Runs the compiler inside the titan_build_ubuntu container; output lands in
# userspace/build/bin (ramdisk tools) and userspace/build/android (helpers
# that run on stock Android).
#   ./userspace/build.sh
set -euo pipefail
cd "$(dirname "$0")"

container exec titan_build_ubuntu bash -c '
	set -e
	U=/workspace/userspace
	B=$U/build
	CC="gcc -static -O2 -s"
	mkdir -p $B/bin $B/android

	$CC -o $B/bin/reboot-bootloader $U/src/reboot-bootloader.c
	$CC -o $B/bin/titan-keymap      $U/src/titan-keymap.c
	$CC -o $B/bin/titan-wmt         $U/src/titan-wmt.c
	$CC -o $B/bin/titan-btbridge    $U/src/titan-btbridge.c
	$CC -o $B/bin/titan-fm          $U/src/titan-fm.c
	$CC -o $B/bin/titan-wlan-cmd    $U/src/titan-wlan-cmd.c
	$CC -o $B/bin/fbgrab            $U/src/tests/fbgrab.c
	$CC -o $B/android/fsdump        $U/src/android/fsdump.c

	T=$U/third_party/tinyalsa
	TSRC="$T/src/pcm.c $T/src/pcm_hw.c $T/src/pcm_plugin.c $T/src/mixer.c
	      $T/src/mixer_hw.c $T/src/mixer_plugin.c $T/src/limits.c
	      $T/src/snd_card_plugin.c"
	for t in tinymix tinyplay tinypcminfo tinycap; do
		$CC -I$T/include -o $B/bin/$t $T/utils/$t.c $TSRC -ldl
	done

	$CC -I$T/include -o $B/bin/spk-hold $U/src/spk-hold.c $TSRC -ldl
	$CC -I$T/include -o $B/bin/titan-speakerd $U/src/titan-speakerd.c $TSRC -ldl -lm
	$CC -I$T/include -o $B/bin/pcm-probe $U/src/pcm-probe.c $TSRC -ldl

	cp /usr/bin/busybox $B/bin/busybox

	# e2fsprogs 1.47.1 (static): mke2fs/e2fsck/tune2fs/resize2fs for the root fs
	if [ ! -x $B/bin/mke2fs ]; then
		rm -rf /tmp/e2b && mkdir /tmp/e2b && cd /tmp/e2b
		$U/third_party/e2fsprogs/configure --disable-nls --disable-fuse2fs \
			--disable-defrag --disable-imager --disable-tdb --disable-uuidd \
			--without-libarchive LDFLAGS=-static >/tmp/e2b.log 2>&1
		make -j"$(nproc)" libs >>/tmp/e2b.log 2>&1
		make -j"$(nproc)" -C misc mke2fs tune2fs >>/tmp/e2b.log 2>&1
		make -j"$(nproc)" -C e2fsck e2fsck >>/tmp/e2b.log 2>&1
		make -j"$(nproc)" -C resize resize2fs >>/tmp/e2b.log 2>&1
		for t in misc/mke2fs misc/tune2fs e2fsck/e2fsck resize/resize2fs; do
			strip -o $B/bin/$(basename $t) $t
		done
		ln -sf mke2fs $B/bin/mkfs.ext4
		ln -sf e2fsck $B/bin/fsck.ext4
		cd /
	fi

	# 3 s, 440 Hz, -20 dBFS stereo test tone for speaker bring-up
	mkdir -p $B/share/sounds
	python3 - $B/share/sounds/tone-440-48k.wav <<"PY"
import math, struct, sys, wave
rate, secs, amp = 48000, 3, int(32767 * 0.1)
with wave.open(sys.argv[1], "wb") as w:
    w.setnchannels(2); w.setsampwidth(2); w.setframerate(rate)
    w.writeframes(b"".join(struct.pack("<hh", s, s) for s in
        (int(amp * math.sin(2 * math.pi * 440 * n / rate)) for n in range(rate * secs))))
PY
'
ls -1 build/bin build/android build/share/sounds
