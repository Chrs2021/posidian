/*
 * Diagnostic PCM writer: plays a 16-bit stereo WAV to card/device with
 * explicit buffer thresholds and logs every write (frames, result, errno,
 * elapsed time, ALSA avail) so playback problems on the MTK AFE paths are
 * visible. Usage: pcm-probe <wav> [card] [device] [period] [periods] [loops]
 */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <tinyalsa/pcm.h>
/* in tinyalsa's pcm.c, not in its header */
int pcm_state(struct pcm *pcm);

static int avail(struct pcm *pcm)
{
	unsigned int frames = 0;
	struct timespec ts;

	return pcm_get_htimestamp(pcm, &frames, &ts) ? -1 : (int)frames;
}

static double now(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec + ts.tv_nsec / 1e9;
}

int main(int argc, char **argv)
{
	unsigned int card = argc > 2 ? atoi(argv[2]) : 0;
	unsigned int dev = argc > 3 ? atoi(argv[3]) : 7;
	unsigned int period = argc > 4 ? atoi(argv[4]) : 512;
	unsigned int periods = argc > 5 ? atoi(argv[5]) : 4;
	int loops = argc > 6 ? atoi(argv[6]) : 1;
	int verbose = getenv("VERBOSE") != NULL;
	struct pcm_config cfg = {
		.channels = 2, .rate = 48000, .format = PCM_FORMAT_S16_LE,
		.period_size = period, .period_count = periods,
		.start_threshold = period * periods,	/* start with a full buffer */
		.stop_threshold = period * periods,
		.silence_threshold = 0,
	};
	FILE *f = argc > 1 ? fopen(argv[1], "rb") : NULL;
	struct pcm *pcm;
	char *buf;
	size_t n, bytes = period * 4;
	double t0;
	int i = 0, xruns = 0;

	if (!f) {
		fprintf(stderr, "usage: pcm-probe <wav> [card] [dev] [period] [periods] [loops]\n");
		return 1;
	}
	fseek(f, 44, SEEK_SET);	/* canonical WAV header */

	/* NORESTART: report underruns instead of tinyalsa silently re-preparing */
	pcm = pcm_open(card, dev, PCM_OUT | PCM_NORESTART |
		       (getenv("MMAP") ? PCM_MMAP : 0), &cfg);
	if (!pcm || !pcm_is_ready(pcm)) {
		fprintf(stderr, "open: %s\n", pcm ? pcm_get_error(pcm) : "failed");
		return 1;
	}
	printf("opened: buffer=%u frames period=%u\n",
	       pcm_get_buffer_size(pcm), period);

	buf = malloc(bytes);
	t0 = now();
	for (;;) {
		n = fread(buf, 1, bytes, f);
		if (n == 0 && --loops > 0) {
			fseek(f, 44, SEEK_SET);
			continue;
		}
		if (n == 0)
			break;
		int r = pcm_writei(pcm, buf, n / 4);

		if (r < 0 || verbose || i < 5 || i % 50 == 0)
			printf("write %4d: frames=%zu ret=%d errno=%d (%s) t=%.3f avail=%d state=%d\n",
			       i, n / 4, r, r < 0 ? errno : 0,
			       r < 0 ? pcm_get_error(pcm) : "ok", now() - t0,
			       avail(pcm), pcm_state(pcm));
		if (r < 0 && errno == EPIPE) {
			xruns++;
			pcm_prepare(pcm);
			continue;
		}
		if (r < 0)
			break;
		i++;
	}
	printf("done: %d writes, %d underruns in %.3f s (expect ~%.1f s of audio)\n",
	       i, xruns, now() - t0, i * (double)period / cfg.rate);
	/* let the queued buffer play out before closing (close drops it) */
	usleep((unsigned int)((double)pcm_get_buffer_size(pcm) * 1e6 / cfg.rate));
	pcm_close(pcm);
	fclose(f);
	free(buf);
	return 0;
}
