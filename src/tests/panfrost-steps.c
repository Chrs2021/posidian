/*
 * Panfrost bring-up test with raw ioctls (no Mesa): each step is printed and
 * followed by a pause, so when the machine dies the last line shows where.
 *
 *   panfrost-steps [last-step]   (1 params, 2 create BO, 3 mmap, 4 submit NULL job, 5 wait)
 */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <drm.h>
#include "panfrost_drm.h"

#define STEP(n, ...) do { printf("step %d: ", n); printf(__VA_ARGS__); printf("\n"); \
	fflush(stdout); sync(); sleep(1); if (n >= last) return 0; } while (0)

int main(int argc, char **argv)
{
	int last = argc > 1 ? atoi(argv[1]) : 5;
	struct drm_panfrost_get_param gp = { .param = DRM_PANFROST_PARAM_GPU_PROD_ID };
	struct drm_panfrost_create_bo cb = { .size = 4096 };
	struct drm_panfrost_mmap_bo mb = { 0 };
	struct drm_panfrost_submit sub = { 0 };
	struct drm_panfrost_wait_bo wb = { 0 };
	struct timespec ts;
	uint8_t *p;
	uint32_t handles[1];
	int fd, ret;

	fd = open("/dev/dri/renderD128", O_RDWR);
	if (fd < 0) { perror("open"); return 1; }
	ret = ioctl(fd, DRM_IOCTL_PANFROST_GET_PARAM, &gp);
	STEP(1, "GET_PARAM prod_id ret=%d value=0x%llx", ret, (unsigned long long)gp.value);

	ret = ioctl(fd, DRM_IOCTL_PANFROST_CREATE_BO, &cb);
	STEP(2, "CREATE_BO ret=%d handle=%u gpu_va=0x%llx", ret, cb.handle, (unsigned long long)cb.offset);

	mb.handle = cb.handle;
	ret = ioctl(fd, DRM_IOCTL_PANFROST_MMAP_BO, &mb);
	p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, mb.offset);
	if (p == MAP_FAILED) { perror("mmap"); return 1; }
	memset(p, 0, 4096);
	/* job descriptor header: 64-bit descriptor, job_type NULL (1), index 1 */
	p[0x10] = (1 << 1) | 1;
	p[0x12] = 1;
	STEP(3, "MMAP_BO ret=%d, NULL job descriptor written", ret);

	handles[0] = cb.handle;
	sub.jc = cb.offset;
	sub.bo_handles = (uintptr_t)handles;
	sub.bo_handle_count = 1;
	sub.requirements = 0;	/* vertex/compute job slot */
	ret = ioctl(fd, DRM_IOCTL_PANFROST_SUBMIT, &sub);
	STEP(4, "SUBMIT ret=%d", ret);

	clock_gettime(CLOCK_MONOTONIC, &ts);
	wb.handle = cb.handle;
	wb.timeout_ns = ts.tv_sec * 1000000000LL + ts.tv_nsec + 2000000000LL;
	ret = ioctl(fd, DRM_IOCTL_PANFROST_WAIT_BO, &wb);
	STEP(5, "WAIT_BO ret=%d, exception_status=0x%02x (0x01 = DONE)", ret, p[0]);
	return 0;
}
