/*
 * fbgrab: dump the screen as raw XRGB rows (720x720) to stdout.
 *
 * 4.14: the currently panned area of /dev/fb0 (mtkfb, where Weston's
 * output lands). Linux 6.12: fb0 is the DRM console, not Weston's buffer,
 * so with the mediatek DRM driver the frame comes from the CRTC's current
 * framebuffer instead: GETFB2 (root gets its GEM handle), exported as a
 * dma-buf and mapped. Only the primary plane is read (an overlay plane, if
 * Weston used one, is missing from the picture).
 */
#include <drm/drm.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_mode.h>
#include <fcntl.h>
#include <linux/dma-buf.h>
#include <linux/fb.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

static int fb0(void)
{
	struct fb_var_screeninfo v; struct fb_fix_screeninfo f;
	int fd = open("/dev/fb0", O_RDONLY);
	ioctl(fd, FBIOGET_VSCREENINFO, &v); ioctl(fd, FBIOGET_FSCREENINFO, &f);
	unsigned char *p = mmap(0, f.smem_len, PROT_READ, MAP_SHARED, fd, 0);
	if (p == MAP_FAILED) { perror("mmap"); return 1; }
	fprintf(stderr, "yoffset %u R%u B%u\n", v.yoffset, v.red.offset, v.blue.offset);
	for (unsigned y = 0; y < v.yres; y++)
		fwrite(p + (v.yoffset + y) * f.line_length, 4, v.xres, stdout);
	return 0;
}

/* a DRM card driven by mediatek-drm, or -1 */
static int mediatek_card(void)
{
	char path[32], name[32];

	for (int i = 0; i < 4; i++) {
		struct drm_version ver = { .name = name, .name_len = sizeof(name) - 1 };
		int fd;

		snprintf(path, sizeof(path), "/dev/dri/card%d", i);
		fd = open(path, O_RDWR | O_CLOEXEC);
		if (fd < 0)
			continue;
		memset(name, 0, sizeof(name));
		if (!ioctl(fd, DRM_IOCTL_VERSION, &ver) && !strcmp(name, "mediatek"))
			return fd;
		close(fd);
	}
	return -1;
}

static int drm(int fd)
{
	uint32_t crtcs[8];
	struct drm_mode_card_res res = { .crtc_id_ptr = (uintptr_t)crtcs, .count_crtcs = 8 };

	if (ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &res)) { perror("GETRESOURCES"); return 1; }
	for (unsigned i = 0; i < res.count_crtcs && i < 8; i++) {
		struct drm_mode_crtc crtc = { .crtc_id = crtcs[i] };
		struct drm_mode_fb_cmd2 fb = { 0 };
		struct drm_prime_handle prime = { 0 };
		struct dma_buf_sync sync = { DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ };
		size_t len;
		unsigned char *p;

		if (ioctl(fd, DRM_IOCTL_MODE_GETCRTC, &crtc) || !crtc.mode_valid || !crtc.fb_id)
			continue;
		fb.fb_id = crtc.fb_id;
		if (ioctl(fd, DRM_IOCTL_MODE_GETFB2, &fb) || !fb.handles[0]) {
			perror("GETFB2 (needs root)");
			return 1;
		}
		if (fb.pixel_format != DRM_FORMAT_XRGB8888 && fb.pixel_format != DRM_FORMAT_ARGB8888) {
			fprintf(stderr, "format %.4s, not XRGB\n", (char *)&fb.pixel_format);
			return 1;
		}
		prime.handle = fb.handles[0];
		prime.flags = DRM_CLOEXEC;
		if (ioctl(fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &prime)) { perror("PRIME"); return 1; }
		len = fb.offsets[0] + (size_t)fb.pitches[0] * fb.height;
		p = mmap(0, len, PROT_READ, MAP_SHARED, prime.fd, 0);
		if (p == MAP_FAILED) { perror("mmap dma-buf"); return 1; }
		ioctl(prime.fd, DMA_BUF_IOCTL_SYNC, &sync);
		fprintf(stderr, "drm fb %u %ux%u at %u,%u\n", fb.fb_id, fb.width, fb.height,
			crtc.x, crtc.y);
		for (unsigned y = 0; y < crtc.mode.vdisplay; y++)
			fwrite(p + fb.offsets[0] + (size_t)(crtc.y + y) * fb.pitches[0] + crtc.x * 4,
			       4, crtc.mode.hdisplay, stdout);
		sync.flags = DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ;
		ioctl(prime.fd, DMA_BUF_IOCTL_SYNC, &sync);
		return 0;
	}
	fprintf(stderr, "no active CRTC\n");
	return 1;
}

int main(void)
{
	int fd = mediatek_card();

	return fd >= 0 ? drm(fd) : fb0();
}
