/* DRM smoke test: version, dumb buffer create/map/write/read, PRIME export. */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <drm/drm.h>
#include <drm/drm_mode.h>

int main(int argc, char **argv)
{
	const char *node = argc > 1 ? argv[1] : "/dev/dri/card0";
	char name[64] = "", date[64] = "", desc[128] = "";
	struct drm_version v = { .name = name, .name_len = sizeof(name) - 1,
		.date = date, .date_len = sizeof(date) - 1, .desc = desc, .desc_len = sizeof(desc) - 1 };
	struct drm_mode_create_dumb c = { .width = 256, .height = 256, .bpp = 32 };
	struct drm_mode_map_dumb m = { 0 };
	struct drm_prime_handle p = { 0 };
	uint32_t *px;
	int fd = open(node, O_RDWR), i;

	if (fd < 0) { perror(node); return 1; }
	if (ioctl(fd, DRM_IOCTL_VERSION, &v)) { perror("VERSION"); return 1; }
	printf("driver %s %d.%d.%d (%s)\n", name, v.version_major, v.version_minor, v.version_patchlevel, desc);
	if (ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &c)) { perror("CREATE_DUMB"); return 1; }
	printf("dumb: handle %u pitch %u size %llu\n", c.handle, c.pitch, (unsigned long long)c.size);
	m.handle = c.handle;
	if (ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &m)) { perror("MAP_DUMB"); return 1; }
	px = mmap(NULL, c.size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, m.offset);
	if (px == MAP_FAILED) { perror("mmap"); return 1; }
	for (i = 0; i < 256 * 256; i++) px[i] = 0x10000000u + i;
	{
		int bad = 0, first = -1;

		for (i = 0; i < 256 * 256; i++)
			if (px[i] != 0x10000000u + i) {
				if (first < 0)
					first = i;
				bad++;
			}
		if (bad) {
			printf("readback: %d of %d words wrong, first %d: got %08x want %08x\n",
			       bad, 256 * 256, first, px[first], 0x10000000u + first);
			for (i = first - 2; i < first + 6; i++)
				printf("  [%d] %08x\n", i, px[i]);
			return 1;
		}
	}
	printf("map/write/readback ok\n");
	p.handle = c.handle; p.flags = DRM_CLOEXEC | DRM_RDWR;
	if (ioctl(fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &p)) perror("PRIME export");
	else printf("prime export fd %d ok\n", p.fd);
	munmap(px, c.size);
	return 0;
}
