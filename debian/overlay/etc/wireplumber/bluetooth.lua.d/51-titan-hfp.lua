-- SPDX-License-Identifier: GPL-2.0-or-later
-- Titan Pocket: headset calls are titan-hfp's (the HFP Audio Gateway, with titan-ims). Its
-- voice link's sound runs through the BTCVSD PCM, not SCO sockets, so PipeWire keeps only
-- music (A2DP, LE audio) and leaves the HSP/HFP profiles for titan-hfp to register.
bluez_monitor.properties["bluez5.roles"] = "[ a2dp_sink a2dp_source bap_sink bap_source ]"
bluez_monitor.properties["bluez5.hfphsp-backend"] = "none"
