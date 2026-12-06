/*
 * Read-only register dump of the FS1860 smart amp from stock Android, via the
 * vendor pass-through device /dev/smartpa_i2c (agold fs16xx misc driver).
 * Registers are 16-bit big-endian. Prints "rr=vvvv" lines for 0x00..0xff.
 */
#include <fcntl.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define I2C_SLAVE 0x0706
#define FS1860_ADDR 0x34

int main(void)
{
	int fd = open("/dev/smartpa_i2c", O_RDWR);
	unsigned char buf[2];
	int reg;

	if (fd < 0 || ioctl(fd, I2C_SLAVE, FS1860_ADDR) < 0) {
		perror("smartpa_i2c");
		return 1;
	}
	for (reg = 0; reg < 256; reg++) {
		unsigned char r = reg;

		if (write(fd, &r, 1) != 1 || read(fd, buf, 2) != 2)
			continue;
		printf("%02x=%02x%02x\n", reg, buf[0], buf[1]);
	}
	close(fd);
	return 0;
}
