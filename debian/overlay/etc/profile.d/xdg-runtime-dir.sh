# No logind session (minimal Debian, autologin consoles): provide the
# per-user runtime directory Wayland compositors and clients need.
if [ -z "$XDG_RUNTIME_DIR" ]; then
	XDG_RUNTIME_DIR=/run/user/$(id -u)
	if [ ! -d "$XDG_RUNTIME_DIR" ]; then
		mkdir -p "$XDG_RUNTIME_DIR" 2>/dev/null && chmod 700 "$XDG_RUNTIME_DIR"
	fi
	[ -d "$XDG_RUNTIME_DIR" ] && export XDG_RUNTIME_DIR || unset XDG_RUNTIME_DIR
fi
