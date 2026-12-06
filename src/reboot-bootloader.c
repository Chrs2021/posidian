/* Reboot into the LK fastboot mode (or another LK target given as argv[1]). */
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>
#include <linux/reboot.h>

int main(int argc, char **argv)
{
	const char *target = argc > 1 ? argv[1] : "bootloader";

	sync();
	syscall(SYS_reboot, LINUX_REBOOT_MAGIC1, LINUX_REBOOT_MAGIC2,
		LINUX_REBOOT_CMD_RESTART2, target);
	perror("reboot");
	return 1;
}
