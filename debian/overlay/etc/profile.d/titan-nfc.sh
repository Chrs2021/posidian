# Default MIFARE Classic key dictionary for titan-nfc classic-dump.
# The file is the proxmark/Flipper default-keys list (2475 keys); classic-dump
# tries each key per sector. Override by passing a KEYS file argument, or:
#   TITAN_NFC_KEYS=/path/to/keys titan-nfc classic-dump
[ -z "$TITAN_NFC_KEYS" ] && [ -r /usr/local/share/titan-nfc/mf_classic_dict.nfc ] && \
	export TITAN_NFC_KEYS=/usr/local/share/titan-nfc/mf_classic_dict.nfc
