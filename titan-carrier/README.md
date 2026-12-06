# titan-carrier

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

What differs between carriers, found from the SIM's MCC and MNC, so the phone stack
(titan-ims, titan-ltedata) carries no carrier's names in its code (docs/modem.md,
"Carriers"). Each value comes from the first of:

1. **The override file** `/etc/titan/carrier.conf`: `key = value` lines, optionally under a
   `[MCCMNC]` section that applies only to that network (keys below); for a carrier nothing
   else knows, or to try another value without a rebuild.
2. **Quirks** (QUIRKS): what a carrier does its own way and we have met. Only T-Mobile US
   today: its XCAP and BSF hosts, the IMEI header and the feature token its servers want.
3. **Debian's provider database** (mobile-broadband-provider-info): the data APN (the
   `internet` one), the IMS APN where it lists one (`…ims`), the carrier's name.
4. **The standards**: the IMS APN `ims` (GSMA IR.92), the home domain and the XCAP and BSF
   hosts built from the MCC and MNC (3GPP TS 23.003 13.2, 13.9, 16.2).

Keys: `data_apn`, `ims_apn`, `xcap`, `bsf`, `xcap_imei_header`, `xcap_ua`, `name`.

The MNC's length (2 or 3 digits) can't be told from the IMSI: it is on the SIM (EF_AD's
fourth byte, `mnc_len_from_ad`); a SIM without it falls back to the country's custom
(`mnc_len_guess`). Splitting it wrong gives the wrong home domain and no APN.

| | |
|---|---|
| Programs | none (a library) |
| Library | yes |
| License | GPL-2.0-or-later |

## Building

`cargo build --release` in `titan-carrier/`, or as part of the crates that use it.

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
