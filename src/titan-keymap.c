/*
 * Load the Titan Pocket "Alt" symbol layer into the Linux console keymap.
 *
 * The keyboard's Alt key is reported as KEY_RIGHTALT. The kernel's default
 * keymap treats that as AltGr, but distribution keymaps (e.g. Debian's "us"
 * from console-setup) make it a plain Alt, so it is forced to AltGr here.
 * The AltGr table is then filled with the symbols printed on the keycaps,
 * taken from the stock Android /system/usr/keychars/aw9523-key.kcm.
 */
#include <fcntl.h>
#include <linux/input-event-codes.h>
#include <linux/kd.h>
#include <linux/keyboard.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <unistd.h>

static const struct { unsigned char key; char sym; } alt_layer[] = {
	{ KEY_Q, '0' }, { KEY_W, '1' }, { KEY_E, '2' }, { KEY_R, '3' },
	{ KEY_T, '(' }, { KEY_Y, ')' }, { KEY_U, '-' }, { KEY_I, '_' },
	{ KEY_O, '/' }, { KEY_P, ':' },
	{ KEY_A, '@' }, { KEY_S, '4' }, { KEY_D, '5' }, { KEY_F, '6' },
	{ KEY_G, '*' }, { KEY_H, '#' }, { KEY_J, '+' }, { KEY_K, '"' },
	{ KEY_L, '\'' },
	{ KEY_Z, '!' }, { KEY_X, '7' }, { KEY_C, '8' }, { KEY_V, '9' },
	{ KEY_B, '.' }, { KEY_N, ',' }, { KEY_M, '?' },
};

static int set_entry(int fd, unsigned char table, unsigned char key,
		     unsigned short value)
{
	struct kbentry e = { .kb_table = table, .kb_index = key,
			     .kb_value = value };

	return ioctl(fd, KDSKBENT, &e);
}

int main(int argc, char **argv)
{
	const char *tty = argc > 1 ? argv[1] : "/dev/tty1";
	int fd = open(tty, O_RDWR), err = 0;
	unsigned int i;

	if (fd < 0) {
		perror(tty);
		return 1;
	}
	/* Alt key -> AltGr modifier in the plain/shift/altgr/shift+altgr maps */
	for (i = 0; i < 4; i++)
		err |= set_entry(fd, i, KEY_RIGHTALT, K(KT_SHIFT, KG_ALTGR));

	for (i = 0; i < sizeof(alt_layer) / sizeof(alt_layer[0]); i++) {
		unsigned short v = K(KT_LATIN, alt_layer[i].sym);

		/* AltGr and Shift+AltGr both give the symbol, as on Android */
		err |= set_entry(fd, 1 << KG_ALTGR, alt_layer[i].key, v);
		err |= set_entry(fd, (1 << KG_ALTGR) | (1 << KG_SHIFT),
				 alt_layer[i].key, v);
	}
	if (err)
		perror("KDSKBENT");
	close(fd);
	return err ? 1 : 0;
}
