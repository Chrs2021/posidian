# titan-ui

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's app frame and water controls for GTK 4 apps in Rust, a port of
titan_ui4.py and titan_water4.py (docs/desktop.md, "The GTK 4 app frame" and "GTK 4 and GPU
water"). Both libraries read the same shared files from /usr/local/share/titan/ui (the
theme's CSS, the water's GLSL, the icons, the wallpapers' recipes), so Python and Rust apps
look alike pixel for pixel; userspace/titan-comp/pixdiff.py checks that.

Ported so far: assets, theme, paint (wallpapers, icons, the `Wallpaper` widget), physics
(Spring, Membrane, fourier), water (the droplet shader, push_drop, backdrops), Droplet,
springy (Springy's ticker), text (cached Pango labels), glass (push_vial, GlassButton), frame (AppWindow, Header,
round_button, Choice, row, section, edge_top, scroll), slosh (the tilt; sensors: the
accelerometer), check (WaterCheck), slider (WaterSlider), radio (WaterRadio), nav (NavSlider),
scroll (WaterScrollBar, water_scroll). That's all of titan_ui4 and titan_water4's widgets; app
(titan_ui4.run: one copy at a time, on the big cores) starts an app.

| | |
|---|---|
| Programs | `titan-ui-demo` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
tree. From the project root:  userspace/titan-ui/build.sh  -> out/titan-ui-demo
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
