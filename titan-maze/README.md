# titan-maze

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-maze](../screenshots/maze.png)

Tilt the phone to roll a drop of water through a maze, on titan-ui (the Rust port
of the Python titan-maze in the overlay).

A test of the motion sensors as much as a game. The tilt comes from the gyroscope and the
accelerometer together (a complementary filter: the gyro turns the gravity vector at 100 Hz,
the accelerometer pulls it back toward what it measures, time constant ~1 s), so the drop
answers a turn at once and still settles level. The Sensors view shows what each sensor
reports, its rate, and the tilt from the accelerometer alone next to the fused one.

- Reach the glowing ring. Each level is bigger; from level 3 there are holes that send the
  drop back to the start.
- Level: takes the way you hold the phone now as flat.
- Hard knocks on a wall buzz the vibration motor.
- Keys: arrows or WASD tilt too (no sensors needed), R restart, N next level, L level,
  H sensors, Esc quit.

Best times per level: ~/.local/share/titan-maze/best.json.

| | |
|---|---|
| Programs | `titan-maze` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-maze/build.sh  -> out/titan-maze
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
