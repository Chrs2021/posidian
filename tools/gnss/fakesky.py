# made-up titan-gnss-open status for Location app screenshots: no real sky
import json, time, sys
sats = [
    ("G05", 72, 40, 41, True, True, True), ("G13", 55, 120, 38, True, True, True), ("G20", 35, 170, 34, True, True, True),
    ("G29", 25, 60, 31, True, True, True), ("R12", 48, 20, 29, True, False, False), ("C23", 62, 310, 27, False, False, True),
    ("G07", 30, 250, None, False, False, True), ("G11", 18, 280, None, False, False, True), ("R03", 40, 235, None, False, False, False),
    ("C11", 22, 300, None, False, False, True), ("G02", 12, 140, 22, False, False, True), ("C36", 66, 210, 24, True, False, True),
]
end = time.time() + float(sys.argv[2])
while time.time() < end:
    extra = {"G05": ("ok", 2.4, None), "G13": ("ok", 2.8, "GPS TEST MESSAGE"), "R12": ("ok", None, None), "G07": ("unhealthy", None, None)}
    rows = [{"sv": s, "el": el, "az": az, "cn0": c, "lock": lk, "used": u, "orbit": o,
             "health": extra.get(s, ("ok", 2.0, None))[0], "accuracy": extra.get(s, ("ok", 2.0, None))[1],
             "msg": extra.get(s, ("ok", 2.0, None))[2]} for s, el, az, c, lk, u, o in sats]
    st = {"state": "tracking", "at": time.time(), "orbit": "fresh", "heard": 7, "strong": 6, "above": 12, "fixes": 0,
          "orbits": 30, "sats": rows, "time": {"source": "subframes", "ahead": 0.012, "synced": False, "set": True, "leap": 18}}
    open(sys.argv[1] + ".new", "w").write(json.dumps(st))
    import os; os.replace(sys.argv[1] + ".new", sys.argv[1])
    time.sleep(1)
