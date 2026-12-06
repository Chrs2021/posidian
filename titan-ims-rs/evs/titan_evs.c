/*
 * titan_evs.c: a frame-at-a-time interface to the 3GPP EVS floating-point reference codec
 * (TS 26.443), for titan-ims (src/evs.rs loads libtitan-evs.so with dlopen). The codec's own
 * sources are not part of this tree: build.sh compiles them from the 3GPP archive with this
 * file. EVS is patent-encumbered; the library is built for the phone only, never published.
 *
 * Encoder and decoder setup follow the reference programs (lib_enc/encoder.c and io_enc.c,
 * lib_dec/EvsRXlib.c and io_dec.c); a frame's bits are the codec's own order, MSB first, which
 * is the EVS RTP payload's order for the primary modes (TS 26.445 A.2).
 */
#include <stdlib.h>
#include <string.h>
#include "options.h"
#include "cnst.h"
#include "prot.h"

/* the reference programs' frame counter, which the library only prints (voip_client.c) */
long frame = 0;

struct titan_evs_enc {
    Encoder_State st;
    Indice ind[MAX_NUM_INDICES];
};

struct titan_evs_dec {
    Decoder_State st;
};

/* EVS primary bit rates and the core each runs in (io_enc.c) */
static int mode_of(int brate)
{
    switch (brate) {
    case 9600: case 16400: case 24400: case 48000: case 96000: case 128000:
        return MODE2;
    default:
        return MODE1;
    }
}

static int known_rate(int brate)
{
    static const int r[] = { 7200, 8000, 9600, 13200, 16400, 24400, 32000, 48000, 64000, 96000, 128000 };
    for (unsigned i = 0; i < sizeof r / sizeof r[0]; i++)
        if (r[i] == brate)
            return 1;
    return 0;
}

/* bw: 0 NB, 1 WB, 2 SWB, 3 FB; held to what fs and the rate allow, as io_enc.c does */
static void set_rate(Encoder_State *st, int brate, int bw)
{
    short max_bw = bw <= 0 ? NB : bw == 1 ? WB : bw == 2 ? SWB : FB;
    if (st->input_Fs == 8000 && max_bw > NB) max_bw = NB;
    else if (st->input_Fs == 16000 && max_bw > WB) max_bw = WB;
    else if (st->input_Fs == 32000 && max_bw > SWB) max_bw = SWB;
    if ((st->input_Fs == 8000 || max_bw == NB) && brate > ACELP_24k40)
        brate = ACELP_24k40;
    st->max_bwidth = max_bw;
    st->total_brate = brate; /* (5.9 kbit/s SC-VBR, which needs DTX and its own setup, isn't offered) */
    st->codec_mode = mode_of(st->total_brate);
}

/* fs 8000/16000/32000/48000; brate an EVS primary rate (bit/s); dtx 0/1. NULL on bad input */
struct titan_evs_enc *titan_evs_enc_new(int fs, int brate, int bw, int dtx)
{
    if ((fs != 8000 && fs != 16000 && fs != 32000 && fs != 48000) || !known_rate(brate))
        return NULL;
    struct titan_evs_enc *e = calloc(1, sizeof *e);
    if (!e)
        return NULL;
    Encoder_State *st = &e->st;
    /* io_ini_enc's defaults */
    st->input_Fs = fs;
    st->Opt_AMR_WB = 0;
    st->Opt_DTX_ON = dtx ? 1 : 0;
    st->Opt_RF_ON = 0;
    st->rf_fec_offset = 0;
    st->rf_fec_indicator = 1;
    st->interval_SID = FIXED_SID_RATE;
    st->var_SID_rate_flag = 1;
    st->Opt_SC_VBR = 0;
    st->last_Opt_SC_VBR = 0;
    st->bitstreamformat = MIME;
    set_rate(st, brate, bw);
    st->last_Opt_SC_VBR = st->Opt_SC_VBR;
    st->last_codec_mode = st->codec_mode;
    st->ind_list = e->ind;
    init_encoder(st);
    return e;
}

/* change rate or bandwidth between frames (a codec mode request); -1 on a rate EVS lacks */
int titan_evs_enc_set(struct titan_evs_enc *e, int brate, int bw)
{
    if (!known_rate(brate))
        return -1;
    set_rate(&e->st, brate, bw);
    return 0;
}

/* one 20 ms frame (fs/50 samples) in; the frame's bits out (MSB first, at most 320 bytes);
 * returns the number of bits: 0 for NO_DATA under DTX, 48 for a SID */
int titan_evs_enc(struct titan_evs_enc *e, const short *pcm, unsigned char *out)
{
    Encoder_State *st = &e->st;
    short n = (short)(st->input_Fs / 50);
    Word16 bits = 0;
    evs_enc(st, pcm, n);
    memset(out, 0, (st->nb_bits_tot + 7) / 8);
    indices_to_serial(st, out, &bits);
    reset_indices_enc(st);
    return bits;
}

void titan_evs_enc_free(struct titan_evs_enc *e)
{
    if (e) {
        destroy_encoder(&e->st);
        free(e);
    }
}

/* output at fs (8000/16000/32000/48000) */
struct titan_evs_dec *titan_evs_dec_new(int fs)
{
    if (fs != 8000 && fs != 16000 && fs != 32000 && fs != 48000)
        return NULL;
    struct titan_evs_dec *d = calloc(1, sizeof *d);
    if (!d)
        return NULL;
    Decoder_State *st = &d->st;
    st->cldfbAna = st->cldfbBPF = st->cldfbSyn = NULL;
    st->hFdCngDec = NULL;
    /* io_ini_dec's defaults, as the VoIP receiver uses them */
    st->writeFECoffset = 0;
    st->codec_mode = 0; /* unknown before the first frame */
    st->Opt_AMR_WB = 0;
    st->Opt_VOIP = 1;
    st->bitstreamformat = VOIP_RTPDUMP;
    st->sdp_hf_only = 0;
    st->amrwb_rfc4867_flag = -1;
    st->output_Fs = fs;
    return d;
}

/* one frame: `nbits` bits of an EVS primary frame (0 with `lost`=1: a frame that didn't come,
 * concealed; 0 with `lost`=0: NO_DATA between SIDs). Writes fs/50 samples; returns that count,
 * or 0 when nothing has been received yet (the caller plays silence) */
int titan_evs_dec(struct titan_evs_dec *d, const unsigned char *bits, int nbits, int lost, short *pcm)
{
    Decoder_State *st = &d->st;
    float out[L_FRAME48k];
    int n = st->output_Fs / 50;
    unsigned char buf[MAX_BITS_PER_FRAME / 8 + 1];
    if (nbits > 0) {
        if (nbits > MAX_BITS_PER_FRAME)
            return -1;
        memcpy(buf, bits, (nbits + 7) / 8);
    }
    if (st->codec_mode == 0) {
        if (lost || nbits <= 0)
            return 0;
        /* initialise with the first frame (EvsRXlib.c) */
        st->ini_frame = 0;
        st->prev_use_partial_copy = 0;
        init_decoder(st);
        read_indices_from_djb(st, buf, nbits, 0, 0, 1, 0, 0);
    } else if (lost) {
        read_indices_from_djb(st, NULL, 0, 0, 0, 0, 0, 0);
    } else {
        read_indices_from_djb(st, nbits > 0 ? buf : NULL, nbits, 0, 0, 1, 0, 0);
    }
    if (st->codec_mode == MODE1) {
        evs_dec(st, out, FRAMEMODE_NORMAL);
    } else if (st->codec_mode == MODE2) {
        evs_dec(st, out, st->bfi == 0 ? FRAMEMODE_NORMAL : st->bfi == 2 ? FRAMEMODE_FUTURE : FRAMEMODE_MISSING);
    } else {
        return 0;
    }
    syn_output(out, (short)n, pcm);
    if (st->ini_frame < MAX_FRAME_COUNTER)
        st->ini_frame++;
    return n;
}

void titan_evs_dec_free(struct titan_evs_dec *d)
{
    if (d) {
        if (d->st.codec_mode != 0)
            destroy_decoder(&d->st);
        free(d);
    }
}
