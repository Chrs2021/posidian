# weston.ini without the [drawer-item] sections whose path is p (awk -v p=PATH -f drop-tile.awk):
# a section runs from its [header] line to the next; everything else is kept as it is
function flush() {
	if (buf != "" && !(drawer && hit))
		printf "%s", buf
	buf = ""; hit = 0; drawer = 0
}
/^\[/ { flush(); drawer = ($0 == "[drawer-item]") }
{ buf = buf $0 "\n"; if ($0 == "path=" p) hit = 1 }
END { flush() }
