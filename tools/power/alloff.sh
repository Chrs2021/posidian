#!/bin/sh
# tools/power/alloff.sh off|on: every board chip down for a sleep-current run, and back.
# For sleepcost-nomodem.sh: PRE="sh /root/alloff.sh off" POST="sh /root/alloff.sh on".
# Unbinding alone is not "off" (a driver that puts its chip to sleep at suspend is gone then),
# so each chip loses its power or is held in reset as well:
#   camera      titan_camera unloaded
#   touchscreen Goodix unbound: the driver's remove switches its supply off (GPIO 153, VLDO28)
#   touchpad    RMI4 unbound, then GPIO 158 low: the touchpad's and the fingerprint sensor's switch
#   NFC         st21nfc unbound, GPIO 19 (enable) low: off already while unused
#   keyboard    matrix keypad unbound: no scanning. The AW9523 stays bound and out of reset:
#               held in reset (GPIO 178 low) it never answered on I2C again, the driver's
#               probe failed with -110 and unbinding the I2C controller hung (2026-11-05);
#               only a reboot brought the keyboard back
#   microSD     titan-usb-storage stopped, the controller unbound: the card's supplies off
# The amp (FS1860, no GPIO) and the MT6370 stay as they are. Pins are written through the GPIO
# block's set/clear registers (base 0x10005000, DOUT 0x100 + 0x10 * bank, set +4, clear +8).
G=0x10005000
pin() {		# pin N 0|1
	bank=$(( $1 / 32 )); bit=$(( 1 << ($1 % 32) ))
	busybox devmem $(( G + 0x100 + 0x10 * bank + ($2 ? 4 : 8) )) 32 $bit
}
dout() { echo $(( ($(busybox devmem $(( G + 0x100 + 0x10 * ($1 / 32) ))) >> ($1 % 32)) & 1 )); }
unbind() { [ -e /sys/bus/$1/drivers/$2/$3 ] && echo $3 > /sys/bus/$1/drivers/$2/unbind; }
bind() { [ -e /sys/bus/$1/drivers/$2/$3 ] || echo $3 > /sys/bus/$1/drivers/$2/bind; }
reg() { for r in /sys/class/regulator/regulator.*; do [ "$(cat $r/name)" = "$1" ] && cat $r/state; done; }

case "$1" in
off)
	rmmod titan_camera
	unbind i2c Goodix-TS 0-0014
	unbind i2c rmi4_i2c 1-0020; pin 158 0
	unbind i2c st21nfc 4-0008; pin 19 0
	unbind platform matrix-keypad keyboard
	systemctl stop titan-usb-storage; unbind platform mtk-msdc 11240000.mmc
	sleep 1
	echo "off: gpio 153 $(dout 153), 158 $(dout 158), 19 $(dout 19);" \
	     "touchscreen $(reg touchscreen), vldo28 $(reg vldo28), vmch $(reg vmch), vmc $(reg vmc)," \
	     "camera $(lsmod | grep -c '^titan_camera')"
	;;
on)
	bind platform matrix-keypad keyboard
	bind i2c st21nfc 4-0008
	pin 158 1; sleep 1; bind i2c rmi4_i2c 1-0020
	bind i2c Goodix-TS 0-0014
	bind platform mtk-msdc 11240000.mmc; systemctl start titan-usb-storage
	modprobe titan_camera
	sleep 2
	echo "on: keyboard $(ls /sys/bus/platform/drivers/matrix-keypad | grep -c keyboard)," \
	     "touchpad $(ls /sys/bus/i2c/drivers/rmi4_i2c | grep -c 1-0020)," \
	     "touchscreen $(ls /sys/bus/i2c/drivers/Goodix-TS | grep -c 0-0014)," \
	     "nfc $(ls /sys/bus/i2c/drivers/st21nfc | grep -c 4-0008)," \
	     "sd $(ls /sys/bus/platform/drivers/mtk-msdc | grep -c mmc)," \
	     "camera $(lsmod | grep -c '^titan_camera')"
	;;
*)	echo "usage: alloff.sh off|on" >&2; exit 1 ;;
esac
